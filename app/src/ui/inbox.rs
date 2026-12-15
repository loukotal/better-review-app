//! One action per open PR, showing all the reasons it needs attention.
use std::{collections::HashMap, fs};

use rune::{El, Key, KeyEvent, Tx, col, row};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

use super::{feed, label, spacer};
use crate::{
    desktop::PreReview,
    state::{Load, State},
    types::{FeedItem, SearchedPr},
};

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Activity {
    head: String,
    requested: bool,
    ready: bool,
    ai: Option<usize>,
    comment: Option<(String, String)>,
}

impl Activity {
    // Missing enrichment (e.g. CI or feed still loading) isn't new activity.
    fn newer_than(&self, old: &Self) -> bool {
        (!self.head.is_empty() && self.head != old.head)
            || (self.requested && !old.requested)
            || (self.ready && !old.ready)
            || (self.ai.is_some() && self.ai != old.ai)
            || self.comment > old.comment
    }
}

#[derive(Default)]
pub(crate) struct Inbox {
    done: HashMap<String, Activity>,
    reviewed: HashMap<String, String>,
    generation: u64,
    selected: Option<String>,
    show_done: bool,
    error: Option<String>,
}

impl Inbox {
    pub fn load() -> Self {
        let mut inbox = Self::default();
        match fs::read(crate::sidecar::data_dir().join("inbox.json")) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(done) => inbox.done = done,
                Err(e) => inbox.error = Some(format!("Could not read Done items · {e}")),
            },
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => inbox.error = Some(e.to_string()),
            _ => {}
        }
        inbox
    }

    fn save(&mut self) {
        let dir = crate::sidecar::data_dir();
        let temp = dir.join("inbox.json.tmp");
        let result = fs::write(&temp, serde_json::to_vec(&self.done).unwrap()).and_then(|_| fs::rename(temp, dir.join("inbox.json")));
        self.error = result.err().map(|e| format!("Could not save Done items · {e}"));
    }

    fn index(&self, items: &[Item]) -> usize {
        items.iter().position(|i| Some(&i.url) == self.selected.as_ref()).unwrap_or(0)
    }
}

struct Item {
    url: String,
    title: String,
    meta: String,
    reasons: Vec<&'static str>,
    activity: Activity,
    done: bool,
}

fn classify(pr: &SearchedPr, reviewed: Option<&str>, reply: Option<&FeedItem>, ai: Option<&PreReview>, old: Option<&Activity>) -> Option<Item> {
    let requested = !pr.is_draft && !pr.is_author && pr.review_requested;
    let updated =
        !pr.is_draft && !pr.is_author && !pr.head_ref_oid.is_empty() && reviewed.is_some_and(|sha| !sha.is_empty() && sha != pr.head_ref_oid);
    let ready = pr.is_author
        && !pr.is_draft
        && pr.review_decision.as_deref() == Some("APPROVED")
        && pr.ci_status.as_ref().is_some_and(|ci| ci.state == "SUCCESS");
    let ai = match ai {
        Some(PreReview::Done { findings, head }) if head.as_ref().is_none_or(|h| h == &pr.head_ref_oid) => Some(*findings),
        _ => None,
    };
    let activity = Activity { head: pr.head_ref_oid.clone(), requested, ready, ai, comment: reply.map(|r| (r.created_at.clone(), r.id.clone())) };
    let done = old.is_some_and(|previous| !activity.newer_than(previous));
    let mut reasons = Vec::new();
    if requested {
        reasons.push("Needs review");
    }
    if updated {
        reasons.push("Updated since your review");
    }
    if reply.is_some() {
        reasons.push("Needs reply");
    }
    if ready {
        reasons.push("Ready to merge");
    }
    if ai.is_some() {
        reasons.push("AI finished");
    }
    if reasons.is_empty() && old.is_some_and(|prior| !activity.head.is_empty() && prior.head != activity.head) {
        reasons.push("New commits");
    }
    if reasons.is_empty() && !done {
        return None;
    }
    let mut meta = format!("{} #{} · {}", pr.repository.name_with_owner, pr.number, pr.author.login);
    if let Some(r) = reply {
        meta.push_str(&format!(" · Unread from {} · {}", r.author_login, r.body.lines().next().unwrap_or_default()));
    }
    if ready {
        meta.push_str(" · Approved · CI passed");
    }
    if let Some(n) = ai {
        meta.push_str(&format!(" · AI findings {n}"));
    }
    Some(Item { url: pr.url.clone(), title: pr.title.clone(), meta, reasons, activity, done })
}

fn items(s: &State) -> Vec<Item> {
    let replies = s.feed.ready().zip(s.user.as_deref()).map(|(f, me)| feed::reply_candidates(f, me)).unwrap_or_default();
    s.prs
        .ready()
        .into_iter()
        .flatten()
        .filter_map(|pr| {
            classify(
                pr,
                s.inbox.reviewed.get(&pr.url).map(String::as_str),
                replies.get(pr.url.as_str()).copied(),
                s.desktop.prereview.get(&pr.url),
                s.inbox.done.get(&pr.url),
            )
        })
        .filter(|i| i.done == s.inbox.show_done)
        .collect()
}

// Checkpoints contain full patches. Read once off the UI thread on entry and
// list refresh, never during rendering or keyboard navigation.
pub(crate) fn load_reviews(s: &mut State) {
    let Some(prs) = s.prs.ready() else { return };
    let urls: Vec<_> = prs.iter().filter(|p| !p.is_author).map(|p| p.url.clone()).collect();
    s.inbox.generation += 1;
    let generation = s.inbox.generation;
    s.bg(
        "inbox.reviews",
        move |_| urls.into_iter().filter_map(|url| crate::progress::reviewed_head(&url).map(|head| (url, head))).collect(),
        move |s, reviewed, _| {
            if s.inbox.generation != generation {
                return false;
            }
            s.inbox.reviewed = reviewed;
            true
        },
    );
}

pub(super) fn enter(s: &mut State) {
    s.page = crate::state::Page::Inbox;
    load_reviews(s);
    s.load_feed(false);
}

pub(super) fn refresh(s: &mut State) {
    s.load_prs(true);
    s.load_feed(true);
}

fn switch(s: &mut State, tx: &mut Tx) {
    tx.blur();
    tx.scroll_to_y("inbox-list", 0.0);
    s.inbox.show_done = !s.inbox.show_done;
    s.inbox.selected = None;
}

fn toggle(s: &mut State, url: &str, tx: &mut Tx) {
    let mut rows = items(s);
    let Some(index) = rows.iter().position(|i| i.url == url) else { return };
    let item = rows.remove(index);
    if item.done {
        s.inbox.done.remove(url);
    } else {
        s.inbox.done.insert(item.url, item.activity);
    }
    s.inbox.save();
    select(s, rows.get(index).or_else(|| rows.last()), tx);
}

fn select(s: &mut State, item: Option<&Item>, tx: &mut Tx) {
    tx.blur();
    s.inbox.selected = item.map(|i| i.url.clone());
    if let Some(i) = item {
        tx.scroll_into_view(format!("inbox-{}", i.url));
    }
}

fn open(s: &mut State, url: String) {
    s.inbox.selected = Some(url.clone());
    s.open_pr(url);
}

pub(super) fn key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let key = match &ev.key {
        Key::Up => "k",
        Key::Down => "j",
        Key::Enter => "o",
        Key::Text(t) => t.as_str(),
        _ => return false,
    };
    if key == "d" {
        switch(s, tx);
        return true;
    }
    let rows = items(s);
    let index = s.inbox.index(&rows);
    let Some(item) = rows.get(index) else { return false };
    match key {
        "j" => select(s, rows.get(index + 1).or(Some(item)), tx),
        "k" => select(s, rows.get(index.saturating_sub(1)), tx),
        "o" => open(s, item.url.clone()),
        "e" => toggle(s, &item.url, tx),
        _ => return false,
    }
    true
}

pub(super) fn view(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let rows = items(s);
    let selected = s.inbox.index(&rows);
    let done = s.inbox.show_done;
    let heading = if done { "Done" } else { "Inbox" };
    let mut pane = col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(c.bg_base)
        .child(
            row()
                .w_full()
                .px(16.0)
                .py(10.0)
                .gap(8.0)
                .items_center()
                .child(label(format!("{heading} · {}", rows.len()), k.ty.body_medium, c.text_strong))
                .child(spacer())
                .child(Button::new(if done { "Inbox" } else { "Done" }).on_press_tx(switch).build(k))
                .child(Button::new("Refresh").variant(ButtonVariant::Ghost).on_press(refresh).build(k)),
        )
        .child(label("J/K move   ·   Enter open   ·   E done / restore   ·   D switch list", k.ty.small, c.text_muted).px(16.0).pb(10.0));
    if let Some(error) = &s.inbox.error {
        pane = pane.child(label(error.clone(), k.ty.ui, c.danger.icon).px(16.0));
    }
    for error in [
        match &s.prs {
            Load::Failed(e) => Some(e),
            _ => None,
        },
        match &s.feed {
            Load::Failed(e) => Some(e),
            Load::Ready(f) => f.sync_error.as_ref(),
            _ => None,
        },
    ]
    .into_iter()
    .flatten()
    {
        pane = pane.child(label(error.clone(), k.ty.ui, c.danger.icon).px(16.0));
    }
    if s.user.is_none() && s.feed.ready().is_some() {
        pane = pane.child(label("Waiting for GitHub identity to check replies.", k.ty.small, c.text_muted).px(16.0));
    }
    if rows.is_empty() {
        let message = if s.prs.is_loading() || s.feed.is_loading() {
            "Loading…"
        } else if done {
            "No open pull requests marked done."
        } else {
            "No actions to show."
        };
        return pane.child(label(message, k.ty.ui, c.text_muted).padding(16.0));
    }
    let mut list = col().key("inbox-list").w_full().grow(1.0).min_h(0.0).scroll(rune::ScrollSpec::default());
    for (index, item) in rows.into_iter().enumerate() {
        let url = item.url;
        let action_url = url.clone();
        let reasons = if item.reasons.is_empty() { "Done".into() } else { item.reasons.join("  ·  ") };
        list = list.child(
            row()
                .key(format!("inbox-{url}"))
                .w_full()
                .px(16.0)
                .py(10.0)
                .gap(12.0)
                .items_center()
                .fill(if index == selected { c.surface_raised_base } else { c.bg_base })
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_weak)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .role("button")
                        .hover_fill(c.surface_hover)
                        .child(label(reasons, k.ty.small_medium, c.icon_accent).wrap())
                        .child(label(item.title, k.ty.body_medium, c.text_strong).truncate())
                        .child(label(item.meta, k.ty.small, c.text_muted).truncate())
                        .on_press(move |s: &mut State| open(s, url.clone())),
                )
                .child(
                    Button::new(if done { "Restore" } else { "Done" })
                        .control_size(ControlSize::Small)
                        .on_press_tx(move |s: &mut State, tx| toggle(s, &action_url, tx))
                        .build(k),
                ),
        );
    }
    pane.child(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{CiStatus, FeedList};

    fn pr() -> SearchedPr {
        SearchedPr { url: "pr".into(), head_ref_oid: "new".into(), ..Default::default() }
    }

    #[test]
    fn only_a_known_older_human_review_counts_as_updated() {
        let mut p = pr();
        for head in [None, Some(""), Some("new")] {
            assert!(classify(&p, head, None, None, None).is_none());
        }
        let ai = PreReview::Done { findings: 2, head: Some("old".into()) };
        assert!(classify(&p, None, None, Some(&ai), None).is_none());
        p.review_requested = true;
        let item = classify(&p, Some("old"), None, Some(&ai), None).unwrap();
        assert_eq!(item.reasons, ["Needs review", "Updated since your review"]);
        p.is_draft = true;
        assert!(classify(&p, Some("old"), None, None, None).is_none());
    }

    #[test]
    fn merge_candidate_requires_own_non_draft_approved_and_green() {
        let mut p = pr();
        p.review_decision = Some("APPROVED".into());
        p.is_author = true;
        assert!(classify(&p, None, None, None, None).is_none());
        p.ci_status = Some(CiStatus { state: "SUCCESS".into(), ..Default::default() });
        assert_eq!(classify(&p, None, None, None, None).unwrap().reasons, ["Ready to merge"]);
        p.is_draft = true;
        assert!(classify(&p, None, None, None, None).is_none());
        p.is_author = false;
        p.is_draft = false;
        assert!(classify(&p, None, None, None, None).is_none());
    }

    #[test]
    fn only_latest_unread_human_feedback_counts() {
        let comment =
            FeedItem { pr_url: "pr".into(), author_login: "Alice".into(), body: "Why?".into(), created_at: "2".into(), ..Default::default() };
        let feed = FeedList {
            items: vec![
                comment.clone(),
                FeedItem { created_at: "1".into(), ..comment.clone() },
                FeedItem { created_at: "3".into(), is_bot: true, ..comment.clone() },
                FeedItem { created_at: "4".into(), author_login: "ME".into(), ..comment.clone() },
                FeedItem { created_at: "5".into(), read_at: Some("6".into()), ..comment.clone() },
                FeedItem { created_at: "6".into(), body: " ".into(), ..comment },
            ],
            ..Default::default()
        };
        let replies = feed::reply_candidates(&feed, "me");
        assert_eq!(replies["pr"].created_at, "2");
        assert_eq!(classify(&pr(), None, Some(replies["pr"]), None, None).unwrap().reasons, ["Needs reply"]);
    }

    #[test]
    fn done_survives_reload_until_new_activity() {
        let mut p = pr();
        let mut comment = FeedItem { created_at: "2".into(), ..Default::default() };
        let old = classify(&p, None, Some(&comment), None, None).unwrap().activity;
        let saved: Activity = serde_json::from_slice(&serde_json::to_vec(&old).unwrap()).unwrap();
        let done = |p: &SearchedPr, reply: Option<&FeedItem>, ai: Option<&PreReview>| classify(p, None, reply, ai, Some(&saved)).unwrap().done;
        assert!(done(&p, None, None));
        assert!(done(&p, Some(&comment), None));
        comment.created_at = "1".into();
        assert!(done(&p, Some(&comment), None));
        comment.created_at = "3".into();
        assert!(!done(&p, Some(&comment), None));
        let ai = PreReview::Done { findings: 0, head: Some("new".into()) };
        assert!(!done(&p, None, Some(&ai)));
        p.review_requested = true;
        assert!(!done(&p, None, None));
        p.head_ref_oid = "next".into();
        p.review_requested = false;
        assert_eq!(classify(&p, None, None, None, Some(&saved)).unwrap().reasons, ["New commits"]);
        p.review_requested = true;
        let previous = Activity { requested: true, ..saved };
        assert!(!classify(&p, None, None, None, Some(&previous)).unwrap().done);
    }
}
