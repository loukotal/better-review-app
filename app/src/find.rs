//! Find in the diff (⌘F): every line of the files shown that contains the query, in the order
//! they read top to bottom. A file whose whole text is known (see `expand`) is searched through
//! its hidden lines too; going to such a match opens the fold around it.

use rune::TextEdit;
use rune_kit::diff::{FileDiff, LineKind, LineRef, Side};

pub const MOST: usize = 5000;

#[derive(Default)]
pub struct Find {
    pub edit: TextEdit,
    pub matches: Vec<(usize, LineRef)>,
    pub active: Option<usize>,
    pub changed_only: bool,
}

/// Lowercase queries match any case; one with a capital matches exactly (smart case).
fn matcher(query: &str) -> impl Fn(&str) -> bool + '_ {
    let exact = query.chars().any(char::is_uppercase);
    let lower = query.to_lowercase();
    move |line: &str| if exact { line.contains(query) } else { line.to_lowercase().contains(&lower) }
}

pub fn search(files: &[FileDiff], query: &str, changed_only: bool) -> Vec<(usize, LineRef)> {
    let mut out = Vec::new();
    if query.is_empty() {
        return out;
    }
    let hit = matcher(query);
    for (fi, f) in files.iter().enumerate() {
        match f.text(Side::New).filter(|_| !changed_only && f.expandable()) {
            Some(text) => {
                // (new line it follows, 0 for the new line itself / 1 for a removed line after it)
                let mut found: Vec<((u32, u8), LineRef)> = text
                    .lines()
                    .enumerate()
                    .filter(|(_, l)| hit(l))
                    .map(|(i, _)| ((i as u32 + 1, 0), LineRef::new(Side::New, i as u32 + 1)))
                    .collect();
                for h in &f.hunks {
                    let mut new = h.new_start.saturating_sub(1);
                    for l in &h.lines {
                        if let Some(n) = l.new {
                            new = n;
                        }
                        if l.kind == LineKind::Removed && hit(&l.text) && let Some(o) = l.old {
                            found.push(((new, 1), LineRef::new(Side::Old, o)));
                        }
                    }
                }
                found.sort_by_key(|(k, at)| (*k, at.line));
                out.extend(found.into_iter().map(|(_, at)| (fi, at)));
            }
            None => {
                for l in f.hunks.iter().flat_map(|h| &h.lines) {
                    if (changed_only && l.kind == LineKind::Context) || !hit(&l.text) {
                        continue;
                    }
                    let at = match (l.new, l.old) {
                        (Some(n), _) => LineRef::new(Side::New, n),
                        (None, Some(o)) => LineRef::new(Side::Old, o),
                        _ => continue,
                    };
                    out.push((fi, at));
                    if out.len() == MOST {
                        return out;
                    }
                }
            }
        }
        if out.len() >= MOST {
            out.truncate(MOST);
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_changed_and_hidden_lines_in_reading_order() {
        let old: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        let new = old.replace("line 15\n", "Needle 15\n").replace("line 2\n", "needle 2\n");
        let f = FileDiff::from_texts("a.txt", &(old.clone() + "needle old\n"), &new);
        let hits = search(&[f], "needle", false);
        let lines: Vec<(Side, u32)> = hits.iter().map(|(_, at)| (at.side, at.line)).collect();
        assert_eq!(lines, vec![(Side::New, 2), (Side::New, 15), (Side::Old, 31)]);
    }

    #[test]
    fn a_capital_matches_exactly() {
        let f = FileDiff::from_texts("a.txt", "a\n", "needle\nNeedle\n");
        assert_eq!(search(&[f], "Needle", false).len(), 1);
    }

    #[test]
    fn changed_only_skips_context_and_preserves_sides() {
        let file = FileDiff::from_texts("a.txt", "same\nold\nsame\n", "same\nnew\nsame\n");
        let files = [file];
        assert!(search(&files, "same", true).is_empty());
        assert_eq!(search(&files, "same", false).len(), 2);
        assert_eq!(search(&files, "old", true), [(0, LineRef::new(Side::Old, 2))]);
        assert_eq!(search(&files, "new", true), [(0, LineRef::new(Side::New, 2))]);
    }
}
