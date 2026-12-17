//! One action per open PR, showing all the reasons it needs attention.
use std::{
    collections::{HashMap, HashSet},
    fs,
    time::Instant,
};

use rune::{El, Key, KeyEvent, Tx, col, row};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, SegmentedControl};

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
    ai_timestamp: Option<String>,
    comment: Option<(String, String)>,
}

impl Activity {
    // Missing enrichment (e.g. CI or feed still loading) isn't new activity.
    fn newer_than(&self, old: &Self) -> bool {
        (!self.head.is_empty() && self.head != old.head)
            || (self.requested && !old.requested)
            || (self.ready && !old.ready)
            || (self.ai.is_some() && self.ai != old.ai)
            || (old.ai_timestamp.is_some() && self.ai_timestamp > old.ai_timestamp)
            || self.comment > old.comment
    }
}

#[derive(Default)]
pub(crate) struct Inbox {
    pub version: u64,
    collapsed: HashSet<&'static str>,
    focused: bool,
    done: HashMap<String, Activity>,
    requested_at: HashMap<String, Instant>,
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

    // Compare unfiltered lists so switching tabs or clearing a search never bumps a PR.
    pub(crate) fn update_requests(&mut self, previous: &[SearchedPr], next: &[SearchedPr], now: Instant) {
        let known: HashSet<_> = previous.iter().filter(|pr| needs_review(pr)).map(|pr| pr.url.as_str()).collect();
        self.requested_at = next
            .iter()
            .filter(|pr| needs_review(pr))
            .filter_map(|pr| {
                let at = if known.contains(pr.url.as_str()) {
                    *self.requested_at.get(&pr.url)?
                } else {
                    now
                };
                Some((pr.url.clone(), at))
            })
            .collect();
    }

    fn index(&self, items: &[Item]) -> usize {
        items.iter().position(|i| Some(&i.url) == self.selected.as_ref()).unwrap_or(0)
    }
}

struct Item {
    url: String,
    meta: String,
    reasons: Vec<&'static str>,
    activity: Activity,
    done: bool,
    observed: Option<Instant>,
    review_time: String,
}

fn needs_review(pr: &SearchedPr) -> bool {
    !pr.is_draft && !pr.is_author && pr.review_requested
}

fn classify(pr: &SearchedPr, reviewed: Option<&str>, reply: Option<&FeedItem>, ai: Option<&PreReview>, old: Option<&Activity>) -> Option<Item> {
    let requested = needs_review(pr);
    let updated =
        !pr.is_draft && !pr.is_author && !pr.head_ref_oid.is_empty() && reviewed.is_some_and(|sha| !sha.is_empty() && sha != pr.head_ref_oid);
    let ready = pr.is_author
        && !pr.is_draft
        && pr.review_decision.as_deref() == Some("APPROVED")
        && pr.ci_status.as_ref().is_some_and(|ci| ci.state == "SUCCESS");
    let (ai, observed, ai_timestamp) = match ai {
        Some(PreReview::Done {
            findings,
            head,
            observed,
            timestamp,
        }) if head.as_ref().is_none_or(|h| h == &pr.head_ref_oid) => (Some(*findings), *observed, timestamp.clone()),
        _ => (None, None, None),
    };
    let activity = Activity {
        head: pr.head_ref_oid.clone(),
        requested,
        ready,
        ai,
        ai_timestamp,
        comment: reply.map(|r| (r.created_at.clone(), r.id.clone())),
    };
    let done = old.is_some_and(|previous| !activity.newer_than(previous));
    let mut reasons = Vec::new();
    if ai.is_some() {
        reasons.push("AI finished");
    }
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
    if reasons.is_empty() && old.is_some_and(|prior| !activity.head.is_empty() && prior.head != activity.head) {
        reasons.push("New commits");
    }
    if reasons.is_empty() && !done {
        return None;
    }
    let mut meta = format!("{} #{} · {}", pr.repository.name_with_owner, pr.number, pr.author.login);
    if let Some(r) = reply {
        meta.push_str(&format!(
            " · Unread from {} · {}",
            r.author_login,
            r.body.lines().next().unwrap_or_default()
        ));
    }
    if ready {
        meta.push_str(" · Approved · CI passed");
    }
    if let Some(n) = ai {
        meta.push_str(&format!(" · AI findings {n}"));
    }
    Some(Item {
        url: pr.url.clone(),
        meta,
        reasons,
        // GitHub uses whole UTC seconds, assistant messages include milliseconds.
        review_time: pr
            .created_at
            .trim_end_matches('Z')
            .max(activity.ai_timestamp.as_deref().unwrap_or_default().trim_end_matches('Z'))
            .to_owned(),
        activity,
        done,
        observed,
    })
}

const GROUPS: [&str; 4] = ["Reviews", "Updated", "Needs reply", "Ready to merge"];

impl Item {
    fn group(&self) -> &'static str {
        if self.done {
            return "Done";
        }
        match self.reasons.first().copied() {
            Some("AI finished" | "Needs review") => "Reviews",
            Some("Updated since your review" | "New commits") => "Updated",
            Some(reason) => reason,
            None => "Done",
        }
    }
}

fn items(s: &State) -> Vec<Item> {
    let query = s.pr_query.text.trim().to_lowercase();
    let replies = s
        .feed
        .ready()
        .zip(s.user.as_deref())
        .map(|(f, me)| feed::reply_candidates(f, me))
        .unwrap_or_default();
    let rows: Vec<_> = s
        .prs
        .ready()
        .into_iter()
        .flatten()
        .filter(|pr| pr.matches_query(&query))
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
        .collect();
    grouped(rows, &s.inbox.requested_at)
}

fn grouped(mut rows: Vec<Item>, requested_at: &HashMap<String, Instant>) -> Vec<Item> {
    let latest = |item: &Item| item.observed.max(requested_at.get(&item.url).copied());
    let rank = |item: &Item| GROUPS.iter().position(|g| *g == item.group());
    rows.sort_by(|a, b| {
        rank(a).cmp(&rank(b)).then_with(|| {
            if a.group() == "Reviews" {
                latest(b).cmp(&latest(a)).then_with(|| b.review_time.cmp(&a.review_time))
            } else {
                std::cmp::Ordering::Equal
            }
        })
    });
    rows
}

fn visible(s: &State) -> Vec<Item> {
    items(s).into_iter().filter(|item| !s.inbox.collapsed.contains(item.group())).collect()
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
        move |_| {
            urls.into_iter()
                .filter_map(|url| crate::progress::reviewed_head(&url).map(|head| (url, head)))
                .collect()
        },
        move |s, reviewed, _| {
            if s.inbox.generation != generation {
                return false;
            }
            s.inbox.reviewed = reviewed;
            s.inbox.version += 1;
            true
        },
    );
}

pub(super) fn set_mode(s: &mut State, classic: bool, tx: &mut Tx) {
    s.sidebar.set_open(true);
    if s.settings.pull_requests_sidebar != classic {
        s.settings.pull_requests_sidebar = classic;
        s.settings.save();
    }
    if classic {
        tx.blur();
    } else {
        load_reviews(s);
        s.load_feed(false);
        let rows = visible(s);
        let current = s.pr.as_ref().and_then(|pr| rows.iter().find(|r| r.url == pr.url));
        select(s, current.or_else(|| rows.get(s.inbox.index(&rows))), tx);
        tx.focus_when_shown("inbox-list", true);
    }
}

pub(super) fn filter(s: &State, k: &'static Kit) -> El {
    SegmentedControl::new(&["Active", "Done"], Some(s.inbox.show_done as usize))
        .width(None)
        .on_pick(|s: &mut State, i, tx| {
            if s.inbox.show_done != (i == 1) {
                switch(s, tx);
            }
        })
        .build(k)
}

pub(super) fn refresh(s: &mut State) {
    s.load_prs(true);
    s.load_feed(true);
}

fn switch(s: &mut State, tx: &mut Tx) {
    tx.focus("inbox-list", true);
    s.inbox.version += 1;
    tx.scroll_to_y("inbox-list", 0.0);
    s.inbox.show_done = !s.inbox.show_done;
    s.inbox.selected = None;
}

fn toggle(s: &mut State, url: &str, tx: &mut Tx) {
    let mut rows = visible(s);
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
    tx.focus("inbox-list", true);
    s.inbox.version += 1;
    s.inbox.selected = item.map(|i| i.url.clone());
    if let Some(i) = item {
        tx.scroll_into_view(format!("inbox-{}", i.url));
    }
}

fn open(s: &mut State, url: String) {
    s.inbox.selected = Some(url.clone());
    s.open_pr(url);
}

fn key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.inbox.focused || s.shortcuts_open || ev.mods != Default::default() {
        return false;
    }
    if ev.key == Key::Escape {
        tx.blur();
        return true;
    }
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
    let rows = visible(s);
    let index = s.inbox.index(&rows);
    let Some(item) = rows.get(index) else { return false };
    match key {
        "j" => select(s, rows.get(index + 1).or(Some(item)), tx),
        "k" => select(s, rows.get(index.saturating_sub(1)), tx),
        "o" => {
            tx.blur();
            open(s, item.url.clone());
        }
        "e" => toggle(s, &item.url, tx),
        _ => return false,
    }
    true
}

pub(super) fn view(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let rows = items(s);
    let prs: HashMap<_, _> = s.prs.ready().into_iter().flatten().map(|pr| (pr.url.as_str(), pr)).collect();
    let mut list = col()
        .key("inbox-list")
        .w_full()
        .grow(1.)
        .min_h(0.)
        .focusable(true)
        .on_key_preview(key)
        .on_focus_change(|s: &mut State, focused, _| {
            s.inbox.focused = focused;
            s.inbox.version += 1;
        })
        .scroll(rune::ScrollSpec::default());
    let error = s.inbox.error.as_ref().or_else(|| match (&s.prs, &s.feed) {
        (Load::Failed(e), _) | (_, Load::Failed(e)) => Some(e),
        (_, Load::Ready(f)) => f.sync_error.as_ref(),
        _ => None,
    });
    if let Some(e) = error {
        list = list.child(label(e.clone(), k.ty.small, c.danger.icon).wrap().padding(8.));
    }
    if rows.is_empty() {
        let msg = if s.prs.is_loading() || s.feed.is_loading() {
            "Loading…"
        } else if !s.pr_query.text.trim().is_empty() {
            "No matching pull requests"
        } else if s.inbox.show_done {
            "No pull requests marked done"
        } else {
            "Inbox is clear"
        };
        return list.child(label(msg, k.ty.small, c.text_muted).padding(10.));
    }
    let mut cursor = None;
    if s.inbox.focused {
        let mut shown = rows.iter().filter(|r| !s.inbox.collapsed.contains(r.group()));
        cursor = shown
            .clone()
            .find(|r| Some(&r.url) == s.inbox.selected.as_ref())
            .or_else(|| shown.next())
            .map(|r| &r.url);
    }
    for section in rows.chunk_by(|a, b| a.group() == b.group()) {
        let group = section[0].group();
        let collapsed = s.inbox.collapsed.contains(group);
        list = list.child(
            row()
                .key(format!("section-{group}"))
                .w_full()
                .h(30.)
                .items_center()
                .px(8.)
                .gap(6.)
                .radius(k.radius.sm)
                .role("button")
                .hover_fill(c.surface_hover)
                .child(label(if collapsed { "▸" } else { "▾" }, k.ty.small, c.text_faint))
                .child(label(group, k.ty.small_medium, c.text_muted))
                .child(spacer())
                .child(label(section.len().to_string(), k.ty.small_medium, c.text_faint))
                .on_press(move |s: &mut State| {
                    if !s.inbox.collapsed.remove(group) {
                        s.inbox.collapsed.insert(group);
                    }
                    s.inbox.version += 1;
                }),
        );
        if collapsed {
            continue;
        }
        for item in section {
            let Some(pr) = prs.get(item.url.as_str()) else { continue };
            let url = item.url.clone();
            let action = if item.done { "Restore" } else { "Done" };
            let mut r = row()
                .key(format!("inbox-{url}"))
                .w_full()
                .items_center()
                .radius(k.radius.md)
                .child(
                    super::pr_row(s, k, pr)
                        .grow(1.)
                        .min_w(0.)
                        .help(format!("{} · {}", item.reasons.join(" · "), item.meta)),
                )
                .child(
                    Button::new(if item.done { "↶" } else { "✓" })
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .help(action)
                        .on_press_tx(move |s: &mut State, tx| toggle(s, &url, tx))
                        .build(k),
                );
            if cursor == Some(&item.url) {
                r = r.border(1., c.border_focus);
            }
            list = list.child(r);
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{CiStatus, FeedList};

    fn pr() -> SearchedPr {
        SearchedPr {
            url: "pr".into(),
            head_ref_oid: "new".into(),
            ..Default::default()
        }
    }

    #[test]
    fn sidebar_groups_each_pr_once_and_preserves_secondary_reasons() {
        let mut requested = pr();
        requested.review_requested = true;
        let both = classify(&requested, Some("old"), None, None, None).unwrap();
        let updated = classify(&pr(), Some("old"), None, None, None).unwrap();
        let rows = grouped(vec![updated, both], &HashMap::new());
        assert_eq!(rows.iter().map(Item::group).collect::<Vec<_>>(), ["Reviews", "Updated"]);
        assert_eq!(rows[0].reasons.len(), 2);
    }

    #[test]
    fn completed_reviews_lead_inbox_by_observation_then_message_time() {
        let mut p = pr();
        p.review_requested = true;
        let now = std::time::Instant::now();
        let finished = |observed, time: &str| {
            let ai = PreReview::Done {
                findings: 0,
                head: Some("new".into()),
                observed,
                timestamp: Some(time.into()),
            };
            classify(&p, None, None, Some(&ai), None).unwrap()
        };
        let running = classify(&p, None, None, Some(&PreReview::Running), None).unwrap();
        let rows = grouped(
            vec![
                running,
                finished(None, "4"),
                finished(Some(now), "2"),
                finished(Some(now + std::time::Duration::from_secs(1)), "1"),
                finished(Some(now), "3"),
            ],
            &HashMap::new(),
        );
        assert_eq!(rows[0].reasons, ["AI finished", "Needs review"]);
        assert_eq!(
            rows.iter().map(|r| r.activity.ai_timestamp.as_deref()).collect::<Vec<_>>(),
            [Some("1"), Some("3"), Some("2"), Some("4"), None]
        );
        assert!(rows.iter().all(|row| row.group() == "Reviews"));
    }

    #[test]
    fn new_requests_and_completed_reviews_take_turns_at_the_top() {
        let mut inbox = Inbox::default();
        let start = Instant::now();
        let later = start + std::time::Duration::from_secs(1);
        let request = |url: &str, time: &str| SearchedPr {
            url: url.into(),
            created_at: time.into(),
            review_requested: true,
            ..pr()
        };
        let a = request("a", "2026-12-01T00:00:00Z");
        let b = request("b", "2026-12-03T00:00:00Z");
        let c = request("c", "2026-12-02T00:00:00Z");
        let order = |inbox: &Inbox, prs: &[SearchedPr], observed| {
            let ai = PreReview::Done {
                findings: 0,
                head: None,
                observed,
                timestamp: Some("2026-12-02T00:00:00.500Z".into()),
            };
            let rows = prs
                .iter()
                .map(|p| classify(p, None, None, (p.url == "a").then_some(&ai), None).unwrap())
                .collect();
            grouped(rows, &inbox.requested_at).into_iter().map(|item| item.url).collect::<Vec<_>>()
        };
        let initial = [a.clone(), b.clone()];
        let all = [a, b, c];
        assert_eq!(order(&inbox, &all, None), ["b", "a", "c"]);
        assert_eq!(order(&inbox, &initial, Some(start)), ["a", "b"]);
        inbox.update_requests(&initial, &all, later);
        inbox.update_requests(&all, &all, later + std::time::Duration::from_secs(1));
        assert_eq!(order(&inbox, &all, Some(start)), ["c", "a", "b"]);
        assert_eq!(order(&inbox, &all, Some(later + std::time::Duration::from_secs(2))), ["a", "c", "b"]);
    }

    #[test]
    fn existing_settings_start_in_inbox_and_remember_the_classic_view() {
        use crate::settings::Settings;
        let mut settings: Settings = serde_json::from_str(r#"{"hideAi":true}"#).unwrap();
        assert!(!settings.pull_requests_sidebar);
        settings.pull_requests_sidebar = true;
        let saved: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert!(saved.pull_requests_sidebar && saved.hide_ai);
    }

    #[test]
    fn only_a_known_older_human_review_counts_as_updated() {
        let mut p = pr();
        for head in [None, Some(""), Some("new")] {
            assert!(classify(&p, head, None, None, None).is_none());
        }
        let ai = PreReview::Done {
            observed: None,
            timestamp: None,
            findings: 2,
            head: Some("old".into()),
        };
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
        p.ci_status = Some(CiStatus {
            state: "SUCCESS".into(),
            ..Default::default()
        });
        assert_eq!(classify(&p, None, None, None, None).unwrap().reasons, ["Ready to merge"]);
        p.is_draft = true;
        assert!(classify(&p, None, None, None, None).is_none());
        p.is_author = false;
        p.is_draft = false;
        assert!(classify(&p, None, None, None, None).is_none());
    }

    #[test]
    fn only_latest_unread_human_feedback_counts() {
        let comment = FeedItem {
            pr_url: "pr".into(),
            author_login: "Alice".into(),
            body: "Why?".into(),
            created_at: "2".into(),
            ..Default::default()
        };
        let feed = FeedList {
            items: vec![
                comment.clone(),
                FeedItem {
                    created_at: "1".into(),
                    ..comment.clone()
                },
                FeedItem {
                    created_at: "3".into(),
                    is_bot: true,
                    ..comment.clone()
                },
                FeedItem {
                    created_at: "4".into(),
                    author_login: "ME".into(),
                    ..comment.clone()
                },
                FeedItem {
                    created_at: "5".into(),
                    read_at: Some("6".into()),
                    ..comment.clone()
                },
                FeedItem {
                    created_at: "6".into(),
                    body: " ".into(),
                    ..comment
                },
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
        let mut comment = FeedItem {
            created_at: "2".into(),
            ..Default::default()
        };
        let old = classify(&p, None, Some(&comment), None, None).unwrap().activity;
        let saved: Activity = serde_json::from_slice(&serde_json::to_vec(&old).unwrap()).unwrap();
        let done = |p: &SearchedPr, reply: Option<&FeedItem>, ai: Option<&PreReview>| classify(p, None, reply, ai, Some(&saved)).unwrap().done;
        assert!(done(&p, None, None));
        assert!(done(&p, Some(&comment), None));
        comment.created_at = "1".into();
        assert!(done(&p, Some(&comment), None));
        comment.created_at = "3".into();
        assert!(!done(&p, Some(&comment), None));
        let ai = PreReview::Done {
            observed: None,
            timestamp: None,
            findings: 0,
            head: Some("new".into()),
        };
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
