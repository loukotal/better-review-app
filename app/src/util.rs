//! Small helpers.

use std::time::{SystemTime, UNIX_EPOCH};

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parses `2026-12-04T18:25:35Z` (fraction and offset ignored beyond `Z`).
pub fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let days = days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?);
    Some(days * 86400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

pub fn ago(iso: &str) -> String {
    let Some(t) = parse_iso(iso) else { return String::new() };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(t);
    let d = (now - t).max(0);
    match d {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", d / 60),
        3600..86400 => format!("{}h ago", d / 3600),
        86400..2_592_000 => format!("{}d ago", d / 86400),
        _ => format!("{}mo ago", d / 2_592_000),
    }
}

/// GitHub bodies embed pictures as HTML (`<img width=… alt=… src=…>`), which Markdown draws as
/// raw text; turn each into a Markdown image so it renders (see `images.rs`).
pub fn github_assets(body: &str, _api_base: &str) -> String {
    use std::sync::LazyLock;
    static IMG: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"(?is)<img\b[^>]*>"#).unwrap());
    static ATTR: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"(?is)\b(src|alt)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap());
    IMG.replace_all(body, |c: &regex::Captures| {
        let (mut src, mut alt) = (None, String::new());
        for a in ATTR.captures_iter(&c[0]) {
            let v = a.get(2).or(a.get(3)).map_or("", |m| m.as_str());
            if a[1].eq_ignore_ascii_case("src") {
                src = Some(v.to_owned());
            } else {
                alt = v.replace(['[', ']'], "");
            }
        }
        match src {
            Some(src) => format!("\n\n![{alt}](<{src}>)\n\n"),
            None => String::new(),
        }
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn html_images_become_markdown() {
        let body = r#"Look <img width="800" alt="Payment checks" src="https://github.com/user-attachments/assets/abc" /> here"#;
        assert_eq!(super::github_assets(body, ""), "Look \n\n![Payment checks](<https://github.com/user-attachments/assets/abc>)\n\n here");
    }

    #[test]
    fn parses_iso() {
        assert_eq!(super::parse_iso("1970-01-02T00:00:00Z"), Some(86400));
        assert_eq!(super::parse_iso("2026-12-04T18:25:35Z").map(|t| t > 1_790_000_000), Some(true));
    }
}
