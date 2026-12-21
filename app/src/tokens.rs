//! Port of packages/web/src/utils/parseReviewTokens.ts: the AI reviewer's inline tokens.
//!
//! - `<<REVIEW_ORDER>>["a", "b"]<</REVIEW_ORDER>>`
//! - `<<ANNOTATION file="path" line="42" severity="warning">>message<</ANNOTATION>>`
//! - `[[file:path/to/file.ts]]` / `[[file:path/to/file.ts:42]]`

use std::sync::LazyLock;

use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

impl Severity {
    fn parse(s: &str) -> Severity {
        match s {
            "warning" => Severity::Warning,
            "critical" | "error" => Severity::Critical,
            _ => Severity::Info,
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Severity::Info => "ℹ️",
            Severity::Warning => "⚠️",
            Severity::Critical => "⛔",
        }
    }

    /// Rune supplies the plain text of the rendered quote, without Markdown markers.
    pub fn from_quote(text: &str) -> Option<Self> {
        [Self::Info, Self::Warning, Self::Critical].into_iter().find(|severity| {
            text.strip_prefix(severity.icon())
                .and_then(|rest| rest.trim_start().strip_prefix(severity.label()))
                .is_some_and(|rest| rest.starts_with(' '))
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Severity::Info => "Info",
            Severity::Warning => "Warning",
            Severity::Critical => "Critical",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AiAnnotation {
    pub id: String,
    pub file: String,
    pub line: u32,
    pub severity: Severity,
    pub message: String,
}

impl AiAnnotation {
    /// The finding as text to hand an agent: where it points, how serious, and what it says.
    pub fn for_agent(&self) -> String {
        format!("{}:{} ({})\n{}", self.file, self.line, self.severity.label().to_lowercase(), self.message.trim())
    }
}

/// Every finding for an agent, after a line naming the PR they're about.
pub fn findings_for_agent(pr_url: &str, all: &[&AiAnnotation]) -> String {
    let mut out = format!("AI review findings for {pr_url}:\n");
    for (i, a) in all.iter().enumerate() {
        out.push_str(&format!("\n{}. {}\n", i + 1, a.for_agent()));
    }
    out
}

static ORDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<<REVIEW_ORDER>>([\s\S]*?)<{1,2}/REVIEW_ORDER>{1,2}").unwrap());
static ANNOTATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<<ANNOTATION\s+file="([^"]+)"\s+line="([^"]+)"\s+severity="(info|note|warning|critical|error)">>([\s\S]*?)<{1,2}/ANNOTATION>{1,2}"#).unwrap()
});
static FILE_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\*{0,2}\[\[file:([^\]:\s]+)(?::(\d+))?\]\]\*{0,2}").unwrap());

fn stable_id(file: &str, line: u32, sev: Severity, msg: &str) -> String {
    // FNV-1a; only needs to be stable within the app.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in format!("{file}:{line}:{sev:?}:{msg}").bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("ai:{h:x}")
}

fn parse_order(raw: &str) -> Option<Vec<String>> {
    let t = raw.trim();
    let t = t.strip_prefix("```json").or_else(|| t.strip_prefix("```")).map(|s| s.trim_end_matches("```").trim()).unwrap_or(t);
    serde_json::from_str::<Vec<String>>(t).ok()
}

#[derive(Default, Clone, Debug)]
pub struct Parsed {
    /// Markdown with tokens rewritten for display.
    pub markdown: String,
    pub annotations: Vec<AiAnnotation>,
    pub order: Option<Vec<String>>,
}

pub fn parse(content: &str) -> Parsed {
    let mut order = None;
    let text = ORDER.replace_all(content, |c: &regex::Captures| match parse_order(&c[1]) {
        Some(files) => {
            let list = files.iter().enumerate().map(|(i, f)| format!("{}. `{f}`", i + 1)).collect::<Vec<_>>().join("\n");
            order = Some(files);
            format!("\n\n**Suggested review order**\n\n{list}\n\n")
        }
        None => c[0].to_owned(),
    });
    let mut annotations = Vec::new();
    let text = ANNOTATION.replace_all(&text, |c: &regex::Captures| {
        let file = c[1].to_owned();
        let line: u32 = c[2].chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(1);
        let severity = Severity::parse(&c[3]);
        let message = c[4].trim().to_owned();
        let icon = severity.icon();
        let out = format!("\n\n> {icon} **{}** `{file}:{line}`\n>\n> {}\n\n", severity.label(), message.replace('\n', "\n> "));
        annotations.push(AiAnnotation { id: stable_id(&file, line, severity, &message), file, line, severity, message });
        out
    });
    let text = FILE_REF.replace_all(&text, |c: &regex::Captures| match c.get(2) {
        Some(l) => format!("`{}:{}`", &c[1], l.as_str()),
        None => format!("`{}`", &c[1]),
    });
    Parsed { markdown: text.into_owned(), annotations, order }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_annotation_headers_get_severity_colors() {
        for severity in [Severity::Info, Severity::Warning, Severity::Critical] {
            let header = format!("{} {} src/lib.rs:5", severity.icon(), severity.label());
            assert_eq!(Severity::from_quote(&header), Some(severity));
        }
        assert_eq!(Severity::from_quote("Warning about a change"), None);
        assert_eq!(Severity::from_quote("⚠️ WarningSigns"), None);
    }

    #[test]
    fn findings_copy_with_their_place() {
        let a = AiAnnotation { id: "1".into(), file: "src/a.ts".into(), line: 12, severity: Severity::Warning, message: " Null check missing.\n".into() };
        let b = AiAnnotation { id: "2".into(), file: "src/b.ts".into(), line: 3, severity: Severity::Critical, message: "Leaks the token.".into() };
        assert_eq!(a.for_agent(), "src/a.ts:12 (warning)\nNull check missing.");
        assert_eq!(
            findings_for_agent("https://github.com/o/r/pull/1", &[&a, &b]),
            "AI review findings for https://github.com/o/r/pull/1:\n\n1. src/a.ts:12 (warning)\nNull check missing.\n\n2. src/b.ts:3 (critical)\nLeaks the token.\n"
        );
    }

    use super::*;

    #[test]
    fn parses_tokens() {
        let src = r#"Hi <<REVIEW_ORDER>>["a.ts","b.ts"]<</REVIEW_ORDER>> then
<<ANNOTATION file="a.ts" line="12" severity="warning">>Check this<</ANNOTATION>> see [[file:b.ts:3]]"#;
        let p = parse(src);
        assert_eq!(p.order.as_deref(), Some(&["a.ts".to_string(), "b.ts".to_string()][..]));
        assert_eq!(p.annotations.len(), 1);
        assert_eq!(p.annotations[0].line, 12);
        assert_eq!(p.annotations[0].severity, Severity::Warning);
        assert!(p.markdown.contains("`b.ts:3`"));
        assert!(!p.markdown.contains("<<"));
    }
}
