//! Local inline drafts. Only the final review leaves the desktop.
use std::io::Write;
use std::process::{Command, Stdio};

use rune_kit::diff::{FileDiff, LineRange, LineRef, Side};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Draft {
    pub path: String,
    pub head: String,
    pub body: String,
    pub left: bool,
    pub start: u32,
    pub end: u32,
}

impl Draft {
    pub fn new(path: String, head: String, range: LineRange, body: String) -> Result<Self, String> {
        if range.start.side != range.end.side {
            return Err("Select lines on one side of the diff.".into());
        }
        let (a, b) = (range.start.line, range.end.line);
        Ok(Self {
            path,
            head,
            body,
            left: range.end.side == Side::Old,
            start: a.min(b),
            end: a.max(b),
        })
    }

    pub fn range(&self, file: usize) -> LineRange {
        let side = if self.left { Side::Old } else { Side::New };
        LineRange {
            file,
            start: LineRef::new(side, self.start),
            end: LineRef::new(side, self.end),
        }
    }

    fn comment(&self) -> Value {
        let side = if self.left { "LEFT" } else { "RIGHT" };
        let mut value = json!({"path":self.path,"body":self.body,"line":self.end,"side":side});
        if self.start != self.end {
            value["start_line"] = json!(self.start);
            value["start_side"] = json!(side);
        }
        value
    }
}

fn file(url: &str) -> std::path::PathBuf {
    crate::sidecar::data_dir().join(format!(
        "drafts-{:x}.json",
        Sha256::digest(url.to_ascii_lowercase())
    ))
}

pub fn load(url: &str) -> std::io::Result<Vec<Draft>> {
    match std::fs::read(file(url)) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

pub fn save(url: &str, drafts: &[Draft]) -> std::io::Result<()> {
    let path = file(url);
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, serde_json::to_vec(drafts)?)?;
    std::fs::rename(temp, path)
}

pub fn suggestion(file: &FileDiff, range: LineRange) -> Option<String> {
    if range.start.side != Side::New || range.end.side != Side::New {
        return None;
    }
    let start = range.start.line.min(range.end.line);
    let end = range.start.line.max(range.end.line);
    let lines: Vec<_> = file
        .hunks
        .iter()
        .flat_map(|h| &h.lines)
        .filter(|l| l.new.is_some_and(|n| (start..=end).contains(&n)))
        .map(|l| l.text.as_str())
        .collect();
    if lines.len() != (end - start + 1) as usize {
        return None;
    }
    let code = lines.join("\n");
    let mut fence = "```".to_string();
    while code.contains(&fence) {
        fence.push('`')
    }
    Some(format!("{fence}suggestion\n{code}\n{fence}"))
}

pub fn review(head: &str, kind: &str, body: &str, drafts: &[Draft]) -> Result<Value, String> {
    let event = match kind {
        "approve" => "APPROVE",
        "request-changes" if !body.trim().is_empty() => "REQUEST_CHANGES",
        "review-comment" => "COMMENT",
        _ => return Err("Write a review summary first.".into()),
    };
    if drafts.iter().any(|d| d.head != head) {
        return Err("Some drafts are on an older revision. Check them in Overview and recreate them on the current diff.".into());
    }
    let comments: Vec<_> = drafts.iter().map(Draft::comment).collect();
    Ok(json!({"commit_id":head,"event":event,"body":body,"comments":comments}))
}

pub fn submit(url: &str, actor: u64, payload: Value) -> Result<(), String> {
    submit_with(url, actor, payload, &crate::sidecar::login_path())
}

fn submit_with(url: &str, actor: u64, payload: Value, path: &str) -> Result<(), String> {
    let (owner, repo, number) =
        crate::state::parse_pr_url(url).ok_or("Invalid pull request URL")?;
    let endpoint = format!("repos/{owner}/{repo}/pulls/{number}");

    let gh = || {
        let mut gh = Command::new("gh");
        gh.env("PATH", path).env("GH_PROMPT_DISABLED", "1").args([
            "api",
            "--hostname",
            "github.com",
        ]);
        gh
    };
    let get = |route: &str| -> Result<Value, String> {
        let out = gh()
            .arg(route)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("Cannot run gh: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).into_owned());
        }
        serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
    };
    if get("user")?["id"].as_u64() != Some(actor) {
        return Err("gh is signed in to a different GitHub account.".into());
    }
    if get(&endpoint)?["head"]["sha"] != payload["commit_id"] {
        return Err("The PR changed. Refresh and check your drafts before submitting.".into());
    }
    let mut child = gh()
        .arg(format!("{endpoint}/reviews"))
        .args(["--method", "POST", "--input", "-", "--silent"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let write = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "Check GitHub before retrying. {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    write.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(side: Side, a: u32, b: u32) -> LineRange {
        LineRange {
            file: 0,
            start: LineRef::new(side, a),
            end: LineRef::new(side, b),
        }
    }

    fn draft(r: LineRange) -> Draft {
        Draft::new("x.rs".into(), "sha".into(), r, "note".into()).unwrap()
    }

    #[test]
    fn one_review_preserves_sides_and_normalizes_reversed_ranges() {
        let drafts = [draft(range(Side::Old, 5, 3)), draft(range(Side::New, 2, 2))];
        let saved = serde_json::to_vec(&drafts).unwrap();
        let restored: Vec<Draft> = serde_json::from_slice(&saved).unwrap();
        assert_eq!(
            review("sha", "review-comment", "", &restored).unwrap(),
            json!({
                "event":"COMMENT","commit_id":"sha","body":"","comments":[
                    {"path":"x.rs","side":"LEFT","line":5,"start_line":3,"start_side":"LEFT","body":"note"},
                    {"path":"x.rs","side":"RIGHT","line":2,"body":"note"}
                ]
            })
        );
        assert_eq!(restored[0].range(0), range(Side::Old, 3, 5));
        assert_eq!(
            review("sha", "approve", "", &restored).unwrap()["event"],
            "APPROVE"
        );
        assert_eq!(
            review("sha", "request-changes", "summary", &restored).unwrap()["event"],
            "REQUEST_CHANGES"
        );
        assert!(review("sha", "request-changes", "  ", &restored).is_err());
        assert!(review("other", "approve", "", &restored).is_err());
        let mut mixed = range(Side::New, 1, 2);
        mixed.start.side = Side::Old;
        assert!(Draft::new("x".into(), "sha".into(), mixed, "body".into()).is_err());
    }

    #[test]
    fn suggestion_uses_new_lines_and_preserves_whitespace_and_fences() {
        let f = FileDiff::from_texts("x", "removed\n", "  first\n\n```\n");
        assert_eq!(
            suggestion(&f, range(Side::New, 3, 1)).unwrap(),
            "````suggestion\n  first\n\n```\n````"
        );
        assert!(suggestion(&f, range(Side::Old, 1, 1)).is_none());
        assert!(suggestion(&f, range(Side::New, 1, 4)).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn fake_gh_checks_actor_and_revision_before_single_post() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = std::env::temp_dir().join(crate::api::uuid());
        fs::create_dir(&dir).unwrap();
        let gh = dir.join("gh");
        fs::write(
            &gh,
            r#"#!/bin/sh
case "$4" in
user) echo '{"id":7}' ;;
repos/a/b/pulls/3) echo '{"head":{"sha":"sha"}}' ;;
repos/a/b/pulls/3/reviews)
    [ "$5 $6 $7 $8" = "--method POST --input -" ] || exit 1
    /bin/cat >> "$PATH/request" ;;
*) exit 1 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(gh, fs::Permissions::from_mode(0o700)).unwrap();
        let post = |actor, payload| {
            submit_with(
                "https://github.com/a/b/pull/3",
                actor,
                payload,
                dir.to_str().unwrap(),
            )
        };
        let payload = review("sha", "approve", "ok", &[draft(range(Side::New, 2, 2))]).unwrap();
        assert!(post(8, payload.clone()).is_err());
        assert!(post(7, json!({"commit_id":"old"})).is_err());
        let request = dir.join("request");
        assert!(!request.exists());
        post(7, payload.clone()).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(request).unwrap()).unwrap(),
            payload
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
