//! Read the sidecar's bare cache, never a working tree or a moving ref.
use crate::types::PrCore;
use rune_kit::diff::{FileDiff, Side};
use std::{
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Revision {
    dir: PathBuf,
    pub sha: String,
    pub github: String,
}

pub(super) struct Hit {
    pub path: String,
    pub line: usize,
    pub snippet: String,
}

pub(super) struct Commit {
    pub sha: String,
    pub author: String,
    pub title: String,
}

pub(super) const LIMIT: usize = 500;

pub(super) fn target(
    core: &PrCore,
    scope: Option<&str>,
    file: &FileDiff,
    side: Side,
) -> (String, String) {
    match side {
        Side::New => (scope.unwrap_or(&core.head_sha).into(), file.path().into()),
        Side::Old => (
            scope.map_or_else(
                || core.comparison_base_sha.clone(),
                |sha| format!("{sha}^1"),
            ),
            file.old_path.as_deref().unwrap_or(file.path()).into(),
        ),
    }
}

impl Revision {
    pub fn new(core: &PrCore, sha: String) -> Result<Self, String> {
        let (owner, repo) = (&core.info.owner, &core.info.repo);
        for part in [owner, repo] {
            if matches!(part.as_str(), "" | "." | "..")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Err("Invalid GitHub repository".into());
            }
        }
        let hash = sha.strip_suffix("^1").unwrap_or(&sha);
        if !(7..=64).contains(&hash.len()) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Revision unavailable. Refresh the pull request.".into());
        }
        let dir = PathBuf::from(std::env::var_os("HOME").ok_or("Missing home directory")?)
            .join(".local/share/better-review/git-cache/github")
            .join(owner)
            .join(format!("{repo}.git"));
        Ok(Self {
            dir,
            sha,
            github: format!("https://github.com/{owner}/{repo}"),
        })
    }

    // GitHub shows a three-dot comparison for a full PR. The API's base SHA
    // names the base branch tip, which can have moved since the PR branched.
    pub fn resolve(&self, head: Option<&str>) -> Result<String, String> {
        let bytes = if let Some(head) = head {
            if !(7..=64).contains(&head.len()) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Missing pull request head".into());
            }
            self.git(&["merge-base", &self.sha, head])?
        } else if self.sha.ends_with("^1") {
            self.git(&["rev-parse", "--verify", &self.sha])?
        } else {
            return Ok(self.sha.clone());
        };
        Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
    }

    fn git(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let grep = args[0] == "grep";
        let mut child = Command::new("git")
            .arg("--git-dir")
            .arg(&self.dir)
            .args(["--literal-pathspecs", "--no-pager"])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("Could not start Git: {e}"))?;
        // Bound memory even for generated files and common search terms.
        const MAX: usize = 16 * 1024 * 1024;
        let mut bytes = Vec::new();
        let read = child
            .stdout
            .take()
            .unwrap()
            .take((MAX + 1) as u64)
            .read_to_end(&mut bytes);
        if read.is_err() || bytes.len() > MAX {
            let _ = child.kill();
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        read.map_err(|e| e.to_string())?;
        if bytes.len() > MAX {
            if grep && bytes.iter().filter(|&&b| b == b'\n').take(LIMIT).count() >= LIMIT {
                return Ok(bytes);
            }
            return Err("Output exceeds 16 MiB. Narrow the search or open a smaller file.".into());
        }
        if !status.success() && !(grep && status.code() == Some(1)) {
            return Err(format!(
                "Git could not read {}. Check the PR checkout status and retry.",
                self.sha
            ));
        }
        Ok(bytes)
    }

    pub fn lines(&self, path: &str) -> Result<Vec<String>, String> {
        let bytes = self.git(&["cat-file", "blob", &format!("{}:{path}", self.sha)])?;
        if bytes.contains(&0) {
            return Err("Binary file".into());
        }
        let source = String::from_utf8(bytes).map_err(|_| "File is not UTF-8")?;
        Ok(source.lines().map(String::from).collect())
    }

    pub fn search(&self, query: &str) -> Result<Vec<Hit>, String> {
        let output = self.git(&[
            "grep",
            "--no-color",
            "--no-textconv",
            "-n",
            "-z",
            "-I",
            "-F",
            "-i",
            "-e",
            query,
            &self.sha,
            "--",
        ])?;
        let text = String::from_utf8_lossy(&output);
        let mut rest = text.as_ref();
        let mut hits = Vec::new();
        while let Some((name, tail)) = rest.split_once('\0') {
            let Some((number, tail)) = tail.split_once('\0') else {
                break;
            };
            let Some((line, next)) = tail.split_once('\n') else {
                break;
            };
            rest = next;
            let path = name.split_once(':').ok_or("Invalid Git path")?.1;
            hits.push(Hit {
                path: path.into(),
                line: number.parse().map_err(|_| "Invalid Git line number")?,
                snippet: line.trim().chars().take(400).collect(),
            });
            if hits.len() == LIMIT {
                break;
            }
        }
        Ok(hits)
    }

    pub fn history(&self, path: &str) -> Result<Vec<Commit>, String> {
        let output = self.git(&[
            "log",
            "--follow",
            "-50",
            "--format=%H%x00%as · %an%x00%s",
            &self.sha,
            "--",
            path,
        ])?;
        Ok(String::from_utf8_lossy(&output)
            .lines()
            .filter_map(|row| {
                let mut fields = row.splitn(3, '\0');
                Some(Commit {
                    sha: fields.next()?.into(),
                    author: fields.next()?.into(),
                    title: fields.next()?.into(),
                })
            })
            .collect())
    }

    pub fn blame(&self, path: &str) -> Result<Vec<Commit>, String> {
        let output = self.git(&[
            "blame",
            "--no-textconv",
            "--line-porcelain",
            &self.sha,
            "--",
            path,
        ])?;
        let text = String::from_utf8_lossy(&output);
        let mut lines = text.lines();
        let mut commits = Vec::new();
        while let Some(header) = lines.next() {
            let sha = header
                .split_whitespace()
                .next()
                .ok_or("Invalid blame output")?
                .into();
            let (mut author, mut title) = (String::new(), String::new());
            for line in lines.by_ref() {
                if line.starts_with('\t') {
                    break;
                }
                if let Some(name) = line.strip_prefix("author ") {
                    author = name.into()
                }
                if let Some(summary) = line.strip_prefix("summary ") {
                    title = summary.into()
                }
            }
            commits.push(Commit { sha, author, title });
        }
        Ok(commits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn side_and_scope_choose_matching_paths_and_revisions() {
        let core = PrCore {
            head_sha: "head".into(),
            comparison_base_sha: "base".into(),
            ..Default::default()
        };
        let mut file = FileDiff::from_texts("new.rs", "before", "after");
        file.old_path = Some("old.rs".into());
        for (scope, old, new) in [
            (None, "base", "head"),
            (Some("commit"), "commit^1", "commit"),
        ] {
            assert_eq!(
                target(&core, scope, &file, Side::Old),
                (old.into(), "old.rs".into())
            );
            assert_eq!(
                target(&core, scope, &file, Side::New),
                (new.into(), "new.rs".into())
            );
        }
    }

    #[test]
    fn git_reads_the_pinned_tree_even_after_a_rename_and_new_edits() {
        let dir = std::env::temp_dir().join(crate::api::uuid());
        fs::create_dir(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args([
                    "-c",
                    "user.name=Tester",
                    "-c",
                    "user.email=test@example.com",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        fs::write(dir.join("old"), "stable line\nstable line\n").unwrap();
        git(&["add", "old"]);
        git(&["commit", "-qm", "initial"]);
        let first = git(&["rev-parse", "HEAD"]);
        let path = "a:b [test].rs";
        git(&["mv", "old", path]);
        fs::write(dir.join(path), "stable line\nstable line\n-Test.*\n").unwrap();
        fs::write(dir.join("binary"), b"\0-Test.*").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "rename"]);
        git(&["clone", "-q", "--bare", ".", "cache.git"]);
        let rev = Revision {
            dir: dir.join("cache.git"),
            sha: git(&["rev-parse", "HEAD"]),
            github: String::new(),
        };
        fs::write(dir.join(path), "later\n").unwrap();
        git(&["commit", "-qam", "later"]);
        git(&["push", "-q", "cache.git", "HEAD:refs/heads/later"]);
        let tip = git(&["rev-parse", "HEAD"]);
        let parent = Revision {
            sha: format!("{tip}^1"),
            ..rev.clone()
        };
        assert_eq!(parent.resolve(None).unwrap(), rev.sha);
        let base = Revision {
            sha: tip,
            ..rev.clone()
        };
        assert_eq!(base.resolve(Some(&first)).unwrap(), first);
        fs::write(dir.join(path), "dirty\n").unwrap();
        assert_eq!(rev.lines(path).unwrap()[2], "-Test.*");
        assert!(rev.lines("binary").is_err());
        assert!(rev.search("later").unwrap().is_empty());
        let hits = rev.search("-test.*").unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].path.as_str(), hits[0].line), (path, 3));
        let blame = rev.blame(path).unwrap();
        assert_eq!(blame[0].sha, first);
        assert_eq!(blame[2].sha, rev.sha);
        assert_eq!(blame[2].author, "Tester");
        let log = rev.history(path).unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].title, "rename");
        assert_eq!(log[1].sha, first);
        fs::remove_dir_all(dir).unwrap();
    }
}
