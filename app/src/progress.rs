//! Local review checkpoints. Each accepted hunk is expressed against the PR merge base.
//! This lets us compare sparse patches without fetching a repository or storing full files.
use rune_kit::diff::{FileDiff, Hunk, LineKind, parse};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Default, Serialize, Deserialize)]
struct Checkpoint {
    base: String,
    head: String,
    patches: BTreeMap<String, String>,
    #[serde(default)]
    submitted: Option<String>,
}

fn location(url: &str) -> std::path::PathBuf {
    crate::sidecar::data_dir().join(format!(
        "review-{:x}.json",
        Sha256::digest(url.to_lowercase())
    ))
}

impl Checkpoint {
    fn load(url: &str) -> Self {
        std::fs::read(location(url))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
}

pub fn reviewed_head(url: &str) -> Option<String> {
    let saved = Checkpoint::load(url);
    let head = saved.submitted.unwrap_or(saved.head);
    (!head.is_empty()).then_some(head)
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Remaining,
    Reviewed,
}

#[derive(Default)]
pub struct Progress {
    saved: Checkpoint,
    original: Vec<FileDiff>,
    pub filter: Filter,
    pub comments: bool,
    pub complete: HashSet<String>,
    accepted: HashMap<String, Vec<bool>>,
    pub total: usize,
    pub expanded: bool,
}

impl Progress {
    pub fn load(url: &str) -> Self {
        Self {
            saved: Checkpoint::load(url),
            ..Self::default()
        }
    }
    pub fn has_head_line(&self, path: &str, line: u32) -> bool {
        self.original
            .iter()
            .find(|f| f.path() == path)
            .is_some_and(|f| {
                f.hunks
                    .iter()
                    .any(|h| line >= h.new_start && line - h.new_start < h.new_count)
            })
    }

    pub fn accepted(&self, path: &str, index: usize) -> bool {
        self.accepted
            .get(path)
            .and_then(|v| v.get(index))
            .copied()
            .unwrap_or(false)
    }
    pub fn reset(&mut self, files: Vec<FileDiff>, base: &str, head: &str) -> Vec<FileDiff> {
        self.original = files;
        self.expanded = false;
        self.project(base, head)
    }
    fn project(&mut self, base: &str, head: &str) -> Vec<FileDiff> {
        self.complete.clear();
        self.accepted.clear();
        let mut out = Vec::new();
        let mut missing = self
            .saved
            .patches
            .keys()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>();
        let same_base = self.saved.base == base && (!base.is_empty() || self.saved.head == head);
        for f in &self.original {
            let path = f.path();
            missing.remove(path);
            let Some(patch) = self.saved.patches.get(path) else {
                if self.filter != Filter::Reviewed {
                    out.push(f.clone());
                }
                continue;
            };
            let exact = patch == &f.patch() && (!f.binary || self.saved.head == head);
            if exact {
                self.complete.insert(path.into());
                self.accepted.insert(path.into(), vec![true; f.hunks.len()]);
                if self.filter != Filter::Remaining {
                    out.push(f.clone());
                }
                continue;
            }
            let mut shown = f.clone();
            let Some(before) = parse(patch).into_iter().next() else {
                if self.filter != Filter::Reviewed {
                    out.push(shown);
                }
                continue;
            };
            let mut flags = vec![false; f.hunks.len()];
            if same_base && !f.binary && !before.binary && before.old_path == f.old_path {
                let by_start: HashMap<_, _> = before.hunks.iter().map(|h| (start(h), h)).collect();
                for (i, h) in f.hunks.iter().enumerate() {
                    flags[i] = by_start
                        .get(&start(h))
                        .is_some_and(|old| equivalent(old, h));
                }
                if self.filter == Filter::Remaining
                    && let Some(diff) = delta(&before, f)
                    && !diff.is_empty()
                {
                    shown.hunks = diff;
                }
            }
            if self.filter == Filter::Reviewed {
                shown.hunks = shown
                    .hunks
                    .into_iter()
                    .zip(&flags)
                    .filter_map(|(h, ok)| ok.then_some(h))
                    .collect();
            }
            self.accepted.insert(path.into(), flags);
            if match self.filter {
                Filter::All => true,
                Filter::Remaining => true,
                Filter::Reviewed => !shown.hunks.is_empty(),
            } {
                out.push(shown);
            }
        }
        // A fully reverted edit is absent from the current GitHub patch. Show its inverse.
        self.total = self.original.len();
        if same_base {
            for path in missing {
                let Some(mut f) = parse(&self.saved.patches[path]).into_iter().next() else {
                    continue;
                };
                self.total += 1;
                if self.filter != Filter::Remaining {
                    continue;
                }
                let before = f.clone();
                f.hunks.clear();
                f.hunks = delta(&before, &f).unwrap_or_default();
                std::mem::swap(&mut f.old_path, &mut f.new_path);
                out.push(f);
            }
        }
        out
    }

    pub fn toggle(&mut self, path: &str, hunk: Option<usize>, base: &str, head: &str) {
        if self.saved.head != head {
            // A binary patch carries no content hash. Don't roll its mark forward with another file.
            for f in self.original.iter().filter(|f| f.binary) {
                self.saved.patches.remove(f.path());
            }
        }
        if self.saved.base != base || (base.is_empty() && self.saved.head != head) {
            // Keep identical files across rebases, never apply stale coordinates to a new base.
            self.saved.patches.retain(|p, _| self.complete.contains(p));
        }
        self.saved.base = base.into();
        self.saved.head = head.into();
        self.saved.submitted = None;
        let Some(f) = self.original.iter().find(|f| f.path() == path) else {
            self.saved.patches.remove(path);
            return;
        };
        if let Some(index) = hunk {
            if index >= f.hunks.len() {
                return;
            }
            let mut selected = f.clone();
            selected.hunks = selected
                .hunks
                .into_iter()
                .enumerate()
                .filter_map(|(i, h)| (self.accepted(path, i) ^ (index == i)).then_some(h))
                .collect();
            if !selected.hunks.is_empty() {
                self.saved.patches.insert(path.into(), selected.patch());
                return;
            }
        } else if !self.complete.contains(path) {
            self.saved.patches.insert(path.into(), f.patch());
            return;
        }
        self.saved.patches.remove(path);
        if self.saved.patches.is_empty() {
            self.saved.head.clear();
        }
    }
}

// Zero-based insertion point. Empty ranges use the preceding line number in a unified patch.
fn start(h: &Hunk) -> u32 {
    h.old_start.saturating_sub((h.old_count != 0) as u32)
}
fn equivalent(a: &Hunk, b: &Hunk) -> bool {
    a.lines
        .iter()
        .map(|l| (&l.text, l.kind, l.no_newline))
        .eq(b.lines.iter().map(|l| (&l.text, l.kind, l.no_newline)))
}

// Reconstruct the two revisions only where their base ranges overlap or touch. Outside
// those islands both sides are identical. Carry net line shifts across the skipped gaps.
fn delta(before: &FileDiff, now: &FileDiff) -> Option<Vec<Hunk>> {
    let mut ranges: Vec<_> = before
        .hunks
        .iter()
        .chain(&now.hunks)
        .map(|h| Some((start(h), start(h).checked_add(h.old_count)?)))
        .collect::<Option<_>>()?;
    ranges.sort_unstable();
    let mut groups: Vec<(u32, u32)> = vec![];
    for (lo, hi) in ranges {
        if let Some(last) = groups.last_mut()
            && lo <= last.1
        {
            last.1 = last.1.max(hi)
        } else {
            groups.push((lo, hi))
        }
    }
    let mut result = Vec::new();
    let mut a = before.hunks.as_slice();
    let mut b = now.hunks.as_slice();
    let mut shift = [0i64; 2];
    for (lo, hi) in groups {
        let n = a.partition_point(|h| start(h) <= hi);
        let m = b.partition_point(|h| start(h) <= hi);
        let parts = [&a[..n], &b[..m]];
        a = &a[n..];
        b = &b[m..];
        let mut base = BTreeMap::new();
        for h in parts.iter().flat_map(|v| v.iter()) {
            for l in &h.lines {
                if let Some(i) = l.old
                    && let Some(prev) = base.insert(i.checked_sub(1)?, (&l.text, l.no_newline))
                    && prev != (&l.text, l.no_newline)
                {
                    return None;
                }
            }
        }
        if base.len() != usize::try_from(hi - lo).ok()? {
            return None;
        }
        let mut texts = [String::new(), String::new()];
        let offsets = [i64::from(lo) + shift[0], i64::from(lo) + shift[1]];
        for (i, hunks) in parts.iter().enumerate() {
            let mut pos = lo;
            let mut append = |text: &str, no_nl: bool| {
                texts[i].push_str(text);
                if !no_nl {
                    texts[i].push('\n')
                }
            };
            for h in hunks.iter() {
                if start(h) < pos {
                    return None;
                }
                for (_, &(text, end)) in base.range(pos..start(h)) {
                    append(text, end)
                }
                for l in &h.lines {
                    if l.kind != LineKind::Removed {
                        append(&l.text, l.no_newline)
                    }
                }
                pos = start(h) + h.old_count;
                shift[i] += i64::from(h.new_count) - i64::from(h.old_count);
            }
            for (_, &(text, end)) in base.range(pos..hi) {
                append(text, end)
            }
        }
        if texts[0] == texts[1] {
            continue;
        }
        for mut h in FileDiff::from_texts(now.path(), &texts[0], &texts[1]).hunks {
            let offset = |n: u32, i: usize| u32::try_from(i64::from(n) + offsets[i]).ok();
            h.old_start = offset(h.old_start, 0)?;
            h.new_start = offset(h.new_start, 1)?;
            for l in &mut h.lines {
                if let Some(n) = l.old {
                    l.old = Some(offset(n, 0)?)
                }
                if let Some(n) = l.new {
                    l.new = Some(offset(n, 1)?)
                }
            }
            result.push(h);
        }
    }
    Some(result)
}

impl crate::state::PrView {
    pub fn record_submission(&mut self, head: String) {
        self.progress.saved.submitted = Some(head);
        if let Err(e) = crate::cache::write_atomic(
            &location(&self.url),
            &serde_json::to_vec(&self.progress.saved).unwrap(),
        ) {
            self.notice = Some((
                false,
                format!("Review sent. Could not record the revision for Inbox: {e}"),
            ));
        }
    }

    pub fn tracking(&self) -> bool {
        self.scope.is_none() && self.mode == crate::state::ViewMode::Original
    }
    pub fn incremental(&self) -> bool {
        self.tracking() && self.progress.filter == Filter::Remaining
    }
    pub fn review_filter(&mut self, filter: Filter) {
        if !self.tracking() || self.progress.filter == filter {
            return;
        }
        if self.composer.is_some() || self.inline_ask.is_some() {
            crate::state::flash(self, "Close the inline editor before changing filters");
            return;
        }
        let Some(core) = self.core.ready() else {
            return;
        };
        self.progress.filter = filter;
        self.progress.expanded = false;
        let files = self
            .progress
            .project(&core.comparison_base_sha, &core.head_sha);
        self.display_files(files);
    }

    pub fn mark_reviewed(&mut self, index: usize, hunk: Option<usize>, tx: &mut rune::Tx) {
        if !self.tracking() {
            return;
        }
        if self.composer.is_some() || self.inline_ask.is_some() {
            crate::state::flash(self, "Close the inline editor before marking changes");
            return;
        }
        let Some(core) = self.core.ready() else {
            return;
        };
        let Some(file) = self.diff.files().get(index) else {
            return;
        };
        let path = file.path().to_owned();
        if self.progress.filter == Filter::Reviewed && !self.progress.complete.contains(&path) {
            self.review_filter(Filter::All);
            if let Some(i) = self.diff.file_index(&path) {
                self.diff.scroll_to_file(i, tx);
            }
            return;
        }
        self.progress
            .toggle(&path, hunk, &core.comparison_base_sha, &core.head_sha);
        let bytes = serde_json::to_vec(&self.progress.saved).unwrap();
        if let Err(e) = crate::cache::write_atomic(&location(&self.url), &bytes) {
            self.progress.saved = Checkpoint::load(&self.url);
            self.notice = Some((false, format!("Could not save review progress: {e}")));
            return;
        }
        tx.instant();
        if self.progress.filter == Filter::All {
            // Keep the live diff, syntax cache, scroll and selection intact.
            let flags = self
                .progress
                .accepted
                .entry(path.clone())
                .or_insert_with(|| vec![false; file.hunks.len()]);
            if let Some(i) = hunk {
                if let Some(flag) = flags.get_mut(i) {
                    *flag = !*flag
                }
                if flags.iter().all(|v| *v) {
                    self.progress.complete.insert(path);
                } else {
                    self.progress.complete.remove(&path);
                }
            } else if self.progress.complete.remove(&path) {
                flags.fill(false)
            } else {
                self.progress.complete.insert(path);
                flags.fill(true)
            }
            self.sync_annotations();
        } else {
            let files = self
                .progress
                .project(&core.comparison_base_sha, &core.head_sha);
            self.display_files(files);
            if self.file_count > 0 {
                self.diff.scroll_to_file(index.min(self.file_count - 1), tx);
            }
        }
    }

    pub fn toggle_context(&mut self) {
        if self.progress.expanded {
            let collapsed: Vec<_> = (0..self.file_count)
                .map(|i| self.diff.collapsed(i))
                .collect();
            self.diff.set_files(self.diff.files().to_vec());
            for (i, c) in collapsed.into_iter().enumerate() {
                if c {
                    self.diff.set_collapsed(i, true)
                }
            }
            self.diff.set_selection(self.selection);
            self.sync_annotations();
            self.progress.expanded = false;
        } else {
            self.progress.expanded = true;
            self.expand_context();
        }
    }
    pub fn expand_context(&mut self) {
        for i in 0..self.file_count {
            for gap in 0..=self.diff.files()[i].hunks.len() {
                self.diff.expand(i, gap, rune_kit::diff::Expand::All);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn file(base: &str, head: &str) -> FileDiff {
        parse(&FileDiff::from_texts("src/code.rs", base, head).patch()).remove(0)
    }
    fn base() -> String {
        (1..=60).map(|i| format!("line {i}\n")).collect()
    }

    #[test]
    fn only_the_updated_line_survives_a_restart() {
        let base = base();
        let first = base
            .replace("line 4\n", "alpha\nextra\n")
            .replace("line 42\n", "beta\n");
        let next = first.replace("beta", "gamma");
        let mut p = Progress::default();
        p.reset(vec![file(&base, &first)], "a", "b");
        p.toggle("src/code.rs", None, "a", "b");
        let mut p = Progress {
            saved: serde_json::from_slice(&serde_json::to_vec(&p.saved).unwrap()).unwrap(),
            filter: Filter::Remaining,
            ..Default::default()
        };
        assert!(p.reset(vec![file(&base, &first)], "a", "b").is_empty());
        let shown = p.reset(vec![file(&base, &next)], "a", "c");
        assert_eq!(shown[0].hunks.len(), 1);
        assert_eq!((shown[0].additions(), shown[0].deletions()), (1, 1));
        assert!(shown[0].patch().contains("-beta\n+gamma"));
        assert_eq!(
            shown[0].hunks[0]
                .lines
                .iter()
                .find(|l| l.text == "gamma")
                .unwrap()
                .new,
            Some(43)
        );
    }
    #[test]
    fn hunk_progress_is_independent_and_reversible() {
        let base = base();
        let next = base
            .replace("line 3\n", "first\nextra\n")
            .replace("line 33\n", "second\n");
        let mut p = Progress::default();
        p.reset(vec![file(&base, &next)], "a", "b");
        p.toggle("src/code.rs", Some(1), "a", "b");
        p.filter = Filter::Reviewed;
        let shown = p.project("a", "b");
        assert_eq!(shown[0].hunks.len(), 1);
        assert!(shown[0].patch().contains("+second"));
        p.filter = Filter::Remaining;
        let shown = p.project("a", "b");
        assert!(shown[0].patch().contains("+first"));
        assert!(!shown[0].patch().contains("+second"));
        p.toggle("src/code.rs", Some(0), "a", "b");
        assert!(p.project("a", "b").is_empty());
        p.toggle("src/code.rs", None, "a", "b");
        assert_eq!(p.project("a", "b")[0].hunks.len(), 2);
    }
    #[test]
    fn removed_edits_are_shown_even_if_file_leaves_pr() {
        let mut p = Progress::default();
        p.reset(vec![file("old\n", "new\n")], "a", "b");
        p.toggle("src/code.rs", None, "a", "b");
        p.filter = Filter::Remaining;
        let shown = p.reset(vec![], "a", "c");
        assert!(shown[0].patch().contains("-new\n+old"));
        p.toggle("src/code.rs", None, "a", "c");
        assert!(p.project("a", "c").is_empty());
    }
    #[test]
    fn changed_base_falls_back_to_github_diff() {
        let mut p = Progress::default();
        p.reset(vec![file("old\n", "new\n")], "a", "b");
        p.toggle("src/code.rs", None, "a", "b");
        p.filter = Filter::Remaining;
        let shown = p.reset(vec![file("changed\n", "current\n")], "d", "e");
        assert!(shown[0].patch().contains("-changed\n+current"));
    }
}
