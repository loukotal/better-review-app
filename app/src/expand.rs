//! Expanding unchanged lines. A diff parsed from GitHub's patch has only its hunks, so the
//! fold rows between them can't open. With the file's text at the head commit the hunks are
//! joined into one hunk holding the whole file (the patch's own lines, unchanged lines filled in
//! between), then folded back to three lines of context by rune-kit, which keeps the texts so
//! every fold can expand. The changes stay exactly as GitHub shows them.

use rune_kit::diff::{FileDiff, LineKind};

/// Whether the file is worth fetching the text of: changed in place (not added, deleted or
/// binary), with lines that are hidden.
pub fn wants_text(f: &FileDiff) -> bool {
    !f.binary && !f.expandable() && f.sole_side().is_none() && !f.hunks.is_empty() && f.additions() + f.deletions() < 5000
}

/// `f` with `head` (the whole file at the head commit) behind it, or `None` when the text
/// doesn't match the patch.
pub fn with_head_text(f: &FileDiff, head: &str) -> Option<FileDiff> {
    if !wants_text(f) || head.contains('\0') {
        return None;
    }
    let ends_nl = head.ends_with('\n');
    let mut lines: Vec<&str> = head.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    if ends_nl {
        lines.pop();
    }
    // Every line the patch has on the new side must be that line of the text.
    let matches = f.hunks.iter().flat_map(|h| &h.lines).all(|l| l.new.is_none_or(|n| n >= 1 && lines.get(n as usize - 1) == Some(&l.text.as_str())));
    if !matches {
        return None;
    }
    let template = f.hunks.iter().flat_map(|h| &h.lines).next()?.clone();
    let context = |old: u32, new: u32, text: &str| {
        let mut l = template.clone();
        l.kind = LineKind::Context;
        l.old = Some(old);
        l.new = Some(new);
        l.text = text.to_owned();
        l.changes.clear();
        l.pair = None;
        l.no_newline = false;
        l
    };
    let (mut old, mut new) = (0u32, 0u32);
    let mut out = Vec::new();
    for h in &f.hunks {
        let first_new = if h.new_count == 0 { h.new_start + 1 } else { h.new_start.max(1) };
        let first_old = if h.old_count == 0 { h.old_start + 1 } else { h.old_start.max(1) };
        while new + 1 < first_new {
            old += 1;
            new += 1;
            out.push(context(old, new, lines.get(new as usize - 1)?));
        }
        // Unchanged lines are the same on both sides, so the old numbering lines up too.
        if old + 1 != first_old || out.last().is_some_and(|l: &rune_kit::diff::Line| l.no_newline) {
            return None;
        }
        for l in &h.lines {
            let mut l = l.clone();
            l.pair = None;
            old = l.old.unwrap_or(old);
            new = l.new.unwrap_or(new);
            out.push(l);
        }
    }
    let ended = out.iter().any(|l| l.no_newline && l.kind != LineKind::Removed);
    while (new as usize) < lines.len() {
        if ended {
            return None;
        }
        old += 1;
        new += 1;
        out.push(context(old, new, lines[new as usize - 1]));
    }
    if !ends_nl && let Some(l) = out.iter_mut().rev().find(|l| l.kind == LineKind::Context && l.new == Some(new)) {
        l.no_newline = true;
    }
    let mut hunk = f.hunks[0].clone();
    hunk.old_start = if old == 0 { 0 } else { 1 };
    hunk.old_count = old;
    hunk.new_start = if new == 0 { 0 } else { 1 };
    hunk.new_count = new;
    hunk.section.clear();
    hunk.lines = out;
    let mut whole = f.clone();
    whole.hunks = vec![hunk];
    let folded = whole.fold(3);
    let same = folded.expandable() && folded.additions() == f.additions() && folded.deletions() == f.deletions();
    same.then_some(folded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune_kit::diff::{Side, parse};

    fn numbered(n: u32, changed: &[u32]) -> String {
        (1..=n).map(|i| if changed.contains(&i) { format!("changed {i}\n") } else { format!("line {i}\n") }).collect()
    }

    #[test]
    fn joins_patch_hunks_with_the_head_text() {
        let old = numbered(40, &[]);
        let new = numbered(40, &[10, 30]);
        let patch = FileDiff::from_texts("a.txt", &old, &new).patch();
        let parsed = parse(&patch).remove(0);
        assert!(!parsed.expandable());
        assert_eq!(parsed.hunks.len(), 2);
        let f = with_head_text(&parsed, &new).expect("joins");
        assert!(f.expandable());
        assert_eq!(f.hunks.len(), 2);
        assert_eq!((f.additions(), f.deletions()), (2, 2));
        assert_eq!(f.text(Side::Old), Some(old.as_str()));
        assert_eq!(f.text(Side::New), Some(new.as_str()));
        let first = &f.hunks[0];
        assert_eq!((first.old_start, first.new_start), (parsed.hunks[0].old_start, parsed.hunks[0].new_start));
    }

    #[test]
    fn refuses_a_text_that_does_not_match() {
        let new = numbered(40, &[10]);
        let patch = FileDiff::from_texts("a.txt", &numbered(40, &[]), &new).patch();
        let parsed = parse(&patch).remove(0);
        assert!(with_head_text(&parsed, &numbered(40, &[11])).is_none());
    }

    #[test]
    fn keeps_a_missing_final_newline() {
        let old = numbered(20, &[]);
        let new = numbered(20, &[3]).trim_end().to_owned();
        let patch = FileDiff::from_texts("a.txt", &old, &new).patch();
        let parsed = parse(&patch).remove(0);
        let f = with_head_text(&parsed, &new).expect("joins");
        assert_eq!(f.text(Side::New), Some(new.as_str()));
    }
}
