//! Desktop integration: a background watcher feeding the menu-bar item, notifications and the
//! Dock badge; background AI pre-review; the global quick-open panel; the pop-out chat window.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use rune::{
    Align, AppHandle, Color, Cx, DisplayTarget, El, Key, KeyEvent, OverlayPlacement, ScreenEdge, SharedWindowSpec, TextEdit, Tray, TrayEvent,
    TrayIcon, TrayItem, TraySpec, Tx, WindowHandle, WindowOptions, col, row,
};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Kit, TextInput};
use serde_json::{Value, json};

use crate::state::{ChatRender, Load, Page, State, pr_from_link};
use crate::types::*;

pub const APP_ID: &str = "dev.betterreview.desktop";

static TRAY: Mutex<Option<Tray>> = Mutex::new(None);
pub static MAIN_WINDOW: OnceLock<WindowHandle> = OnceLock::new();
pub static QUICK_WINDOW: OnceLock<WindowHandle> = OnceLock::new();
static CHAT_WINDOW: Mutex<Option<WindowHandle>> = Mutex::new(None);

/// How often the watcher looks for new review requests, CI results and comments.
const WATCH_EVERY: Duration = Duration::from_secs(90);
/// Every Nth watch asks GitHub for a fresh PR list instead of the server's cache.
const FRESH_EVERY: u64 = 4;
/// Background pre-reviews running at once.
const MAX_PREREVIEWS: usize = 2;

pub enum PreReview {
    Running,
    /// `head`: the commit it reviewed, when known (an older one means new commits since).
    Done {
        findings: usize,
        head: Option<String>,
        observed: Option<Instant>,
        timestamp: Option<String>,
    },
    Failed(String),
}

impl PreReview {
    fn completed(st: &AutomaticStatus, snapshot: Option<ReviewSnapshot>) -> Self {
        let findings = snapshot.as_ref().map(|snap| ChatRender::from_snapshot(snap).annotations.len()).unwrap_or(0);
        // Settlements have no clock. Use assistant time for history and ties in one poll.
        let timestamp = snapshot.and_then(|snap| snap.messages.into_iter().rev()
            .filter(|m| m.role == "assistant").find_map(|m| m.metadata.map(|meta| meta.timestamp)));
        Self::Done { findings, head: st.head_sha.clone(), observed: None, timestamp }
    }
}

pub struct Desktop {
    seeded: bool,
    requested: HashSet<String>,
    ci: HashMap<String, String>,
    feed_seen: HashSet<String>,
    ticks: u64,
    pub unread: u64,
    pub prereview: HashMap<String, PreReview>,
    /// A 30 s check on running reviews is scheduled.
    polling: bool,
    /// Bumped whenever something the sidebar shows changes (pre-review badges).
    pub version: u64,
    pub quick_query: TextEdit,
    pub quick_picked: usize,
    pub chat_popped: bool,
    approve_armed: Option<(String, String, Instant)>,
}

impl Desktop {
    fn record_status(&mut self, url: String, mut next: PreReview, now: Instant) {
        if let PreReview::Done { observed, .. } = &mut next {
            *observed = match self.prereview.get(&url) {
                Some(PreReview::Running) => Some(now),
                Some(PreReview::Done { observed, .. }) => *observed,
                _ => None,
            };
        }
        self.prereview.insert(url, next);
    }

    pub fn confirm_approval(&mut self, url: &str, head: &str, now: Instant) -> bool {
        if let Some((previous, sha, armed)) = self.approve_armed.take()
            && previous == url && sha == head && now.duration_since(armed) < Duration::from_secs(3)
        {
            return true;
        }
        self.approve_armed = Some((url.to_owned(), head.to_owned(), now));
        false
    }
}

impl Default for Desktop {
    fn default() -> Self {
        Desktop {
            seeded: false,
            requested: HashSet::new(),
            ci: HashMap::new(),
            feed_seen: HashSet::new(),
            ticks: 0,
            unread: 0,
            prereview: HashMap::new(),
            polling: false,
            version: 0,
            quick_query: TextEdit::new(""),
            quick_picked: 0,
            chat_popped: false,
            approve_armed: None,
        }
    }
}

/// Rune's headless tooling runs (`--snap`, `--script`, …) must not touch the real menu bar or
/// post real notifications.
pub fn headless() -> bool {
    std::env::args().any(|a| matches!(a.as_str(), "--snap" | "--tree" | "--script" | "--list-scenes" | "--trace" | "--strip" | "--video" | "--html"))
}

// ---------------------------------------------------------------------------------------------
// Menu bar
// ---------------------------------------------------------------------------------------------

/// A 22pt template glyph (macOS tints it for the menu bar): a minus over a plus, like the icon.
fn tray_icon() -> TrayIcon {
    const N: u32 = 44;
    let mut px = vec![0u8; (N * N * 4) as usize];
    let mut fill = |x0: u32, y0: u32, w: u32, h: u32| {
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                let i = ((y * N + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    };
    fill(10, 11, 24, 5); // minus
    fill(10, 28, 24, 5); // plus: bar
    fill(19, 19, 6, 23); // plus: stem
    TrayIcon::rgba(N, N, px).template(true)
}

pub fn install_tray(handle: AppHandle<State>) {
    if headless() {
        return;
    }
    let spec = TraySpec::new(APP_ID, "Better Review", tray_icon())
        .tooltip("Better Review")
        .menu(vec![TrayItem::action("open", "Open Better Review"), TrayItem::Separator, TrayItem::action("quit", "Quit Better Review")])
        .menu_on_primary_click(true);
    let h = handle.clone();
    match Tray::new(spec, move |event| on_tray(&h, event)) {
        Ok(tray) => *TRAY.lock().unwrap() = Some(tray),
        Err(e) => eprintln!("better-review: menu bar item unavailable: {e}"),
    }
}

fn on_tray(h: &AppHandle<State>, event: TrayEvent) {
    match event {
        TrayEvent::Activate { token } => match token {
            Some(t) => h.activate(t),
            None => h.open(),
        },
        TrayEvent::Menu(id) => match id.as_str() {
            "open" => h.open(),
            "quit" => h.quit(),
            "quick" => h.update(|s, tx| show_quick(s, tx)),
            "feed" => {
                h.update(|s, _| {
                    s.page = Page::Feed;
                    s.load_feed(false);
                });
                h.open();
            }
            "prereview" => h.update(|s, _| {
                s.settings.background_prereview = !s.settings.background_prereview;
                s.settings.save();
                refresh_tray(s);
            }),
            other => {
                if let Some(url) = other.strip_prefix("pr:") {
                    let url = url.to_owned();
                    h.update(move |s, _| s.open_link(&url));
                }
            }
        },
        _ => {}
    }
}

/// PRs where your review was requested and you haven't approved yet.
pub fn waiting(s: &State) -> Vec<&SearchedPr> {
    let Load::Ready(prs) = &s.prs else { return Vec::new() };
    prs.iter().filter(|p| p.review_requested && !p.is_author && p.my_review_state.as_deref() != Some("APPROVED")).collect()
}

/// Menu-bar title and menu, and the Dock badge, from the current state.
pub fn refresh_tray(s: &State) {
    let waiting = waiting(s);
    let n = waiting.len();
    if let Some(w) = MAIN_WINDOW.get() {
        w.set_taskbar(rune::Taskbar::new().badge(n as u32, format!("{n} pull requests waiting for your review")));
    }
    let guard = TRAY.lock().unwrap();
    let Some(tray) = guard.as_ref() else { return };
    tray.set_title(if n > 0 { n.to_string() } else { String::new() });
    tray.set_tooltip(match n {
        0 => "Better Review — nothing waiting on you".to_string(),
        1 => "Better Review — 1 review waiting".to_string(),
        n => format!("Better Review — {n} reviews waiting"),
    });
    let mut menu = vec![TrayItem::action("header", if n == 0 { "Nothing waiting on you".to_string() } else { format!("Waiting on you ({n})") }).enabled(false)];
    for p in waiting.iter().take(10) {
        let mut title: String = p.title.chars().take(56).collect();
        if p.title.chars().count() > 56 {
            title.push('…');
        }
        let ai = match s.desktop.prereview.get(&p.url) {
            Some(PreReview::Done { findings, .. }) => format!("  · AI {findings}"),
            Some(PreReview::Running) => "  · AI …".into(),
            _ => String::new(),
        };
        menu.push(TrayItem::action(format!("pr:{}", p.url), format!("{} #{}  {title}{ai}", p.repository.name, p.number)));
    }
    let shortcut = crate::settings::shortcut_label(s.settings.quick_open_shortcut());
    menu.extend([
        TrayItem::Separator,
        TrayItem::action("feed", if s.desktop.unread > 0 { format!("Unread comments ({})", s.desktop.unread) } else { "Comment feed".into() }),
        TrayItem::action("quick", format!("Quick open…   {shortcut}")),
        TrayItem::action("open", "Open Better Review"),
        TrayItem::Separator,
        TrayItem::check("prereview", "Background AI pre-review", s.settings.background_prereview),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit Better Review"),
    ]);
    tray.set_menu(menu);
}

pub fn drop_tray() {
    drop(TRAY.lock().unwrap().take());
}

// ---------------------------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------------------------

pub fn init_notifications(handle: AppHandle<State>) {
    if headless() {
        return;
    }
    // Only queue work here. The click arrives inside a UserNotifications callback, and touching
    // AppKit windows from it (rune_notify::bring_to_front) aborted the app when its window was
    // closed. `open_link` and `open` show, create and activate the window through Rune.
    rune_notify::on_click(move |click| {
        match click.get("url").map(str::to_owned) {
            Some(url) => handle.update(move |s, _| s.open_link(&url)),
            None => handle.open(),
        }
    });
}

/// Posts off the UI thread (the first post may connect to the notification service).
pub fn notify(id: &str, title: &str, body: &str, url: Option<&str>) {
    if headless() {
        return;
    }
    let mut n = rune_notify::Notification::new(id, title).body(body);
    if let Some(u) = url {
        n = n.info("url", u);
    }
    let _ = rune::task::spawn("notify", move || {
        rune_notify::post(&n);
    });
}

/// Called with each transcript update of the open PR's chat: a review that just finished
/// while you're elsewhere gets a notification.
/// A review in the chat finished: notify unless it was in front of you (a background tab
/// counts as not in front of you).
pub fn chat_settled(s: &State, was_running: bool, render: &ChatRender, url: &str, title: &str, shown: bool) {
    if !was_running || render.running || !s.settings.notify.ai_reviews || (shown && rune_notify::app_focused()) {
        return;
    }
    let n = render.annotations.len();
    let body = match (&render.failure, n) {
        (Some(f), _) => format!("Failed: {f}"),
        (None, 0) => "Finished — no inline findings".into(),
        (None, 1) => "Finished — 1 finding".into(),
        (None, n) => format!("Finished — {n} findings"),
    };
    notify(&format!("ai-{url}"), &format!("AI review · {title}"), &body, Some(url));
}

// ---------------------------------------------------------------------------------------------
// Watcher
// ---------------------------------------------------------------------------------------------

pub fn watch(s: &mut State) {
    s.desktop.ticks += 1;
    let fresh = s.desktop.ticks % FRESH_EVERY == 0;
    s.bg(
        "watch",
        move |api| {
            let prs = if fresh { api.mutate::<PrList>("prs.refresh", Value::Null) } else { api.query::<PrList>("prs.list", Value::Null) };
            let mine: Vec<String> = prs.as_ref().map(|l| l.prs.iter().filter(|p| p.is_author).map(|p| p.url.clone()).take(100).collect()).unwrap_or_default();
            let ci = if mine.is_empty() { Ok(HashMap::new()) } else { api.query::<HashMap<String, Option<CiStatus>>>("prs.ciStatusBatch", json!({ "urls": mine })) };
            let feed = api.query::<FeedList>("commentFeed.list", json!({ "unreadOnly": true, "limit": 50 }));
            (prs, ci, feed)
        },
        |s, (prs, ci, feed), _| {
            on_watch(s, prs, ci, feed);
            let h = s.handle.clone();
            let _ = rune::task::spawn_after("watch-wait", WATCH_EVERY, move || {
                h.update_if(|s, _| {
                    watch(s);
                    false
                });
            });
            true
        },
    );
}

fn on_watch(
    s: &mut State,
    prs: Result<PrList, String>,
    ci: Result<HashMap<String, Option<CiStatus>>, String>,
    feed: Result<FeedList, String>,
) {
    let seeded = s.desktop.seeded;
    let me = s.user.clone();
    if let Ok(mut list) = prs {
        // Keep CI already fetched for rows the fresh list lacks it for.
        if let Load::Ready(old) = &s.prs {
            for p in list.prs.iter_mut().filter(|p| p.ci_status.is_none()) {
                p.ci_status = old.iter().find(|o| o.url == p.url).and_then(|o| o.ci_status.clone());
            }
        }
        let new_requests = new_review_requests(&mut s.desktop.requested, &list.prs, seeded);
        let urls: Vec<String> = list.prs.iter().map(|p| p.url.clone()).collect();
        load_ai_statuses(s, urls, false);
        s.prs = Load::Ready(list.prs);
        s.prs_version += 1;
        if !s.settings.pull_requests_sidebar { crate::ui::inbox::load_reviews(s); }
        s.persist_soon();
        for p in &new_requests {
            if s.settings.notify.review_requests {
                notify(&format!("req-{}", p.url), &format!("{} requested your review", p.author.login), &format!("{} #{} · {}", p.repository.name, p.number, p.title), Some(&p.url));
            }
            if s.settings.background_prereview {
                start_prereview(s, p.url.clone());
            }
        }
    }
    if let Ok(map) = ci {
        if let Load::Ready(prs) = &mut s.prs {
            for p in prs.iter_mut() {
                let Some(Some(status)) = map.get(&p.url) else { continue };
                if ci_newly_failed(&mut s.desktop.ci, &p.url, &status.state, seeded) && s.settings.notify.ci_failures {
                    notify(&format!("ci-{}", p.url), &format!("CI failed · {} #{}", p.repository.name, p.number), &p.title, Some(&p.url));
                }
                p.ci_status = Some(status.clone());
            }
        }
    }
    if let Ok(f) = feed {
        s.desktop.unread = f.unread_count;
        if !s.settings.pull_requests_sidebar { s.load_feed(false); }
        let fresh = new_feed_items(&mut s.desktop.feed_seen, f.items, seeded, me.as_deref());
        if s.settings.notify.comments {
            match fresh.len() {
                0 => {}
                1..=3 => {
                    for i in &fresh {
                        let what = match (i.kind.as_str(), i.review_state.as_deref()) {
                            ("review", Some("APPROVED")) => "approved",
                            ("review", Some("CHANGES_REQUESTED")) => "requested changes on",
                            ("review", _) => "reviewed",
                            _ => "commented on",
                        };
                        let body: String = i.body.chars().take(180).collect();
                        notify(&format!("feed-{}", i.id), &format!("{} {what} #{}", i.author_login, i.pr_number), &body, Some(&i.pr_url));
                    }
                }
                n => notify("feed-batch", &format!("{n} new comments"), "Open the comment feed to catch up", None),
            }
        }
    }
    s.desktop.seeded = true;
    poll_prereviews(s);
    refresh_tray(s);
}

/// Review requests not seen before. The first poll (`seeded == false`) only records what exists.
fn new_review_requests(known: &mut HashSet<String>, prs: &[SearchedPr], seeded: bool) -> Vec<SearchedPr> {
    prs.iter().filter(|p| p.review_requested && !p.is_author).filter(|p| known.insert(p.url.clone()) && seeded).cloned().collect()
}

/// Whether CI just turned red (not on the first poll, and not again while it stays red).
fn ci_newly_failed(known: &mut HashMap<String, String>, url: &str, state: &str, seeded: bool) -> bool {
    let prev = known.insert(url.to_owned(), state.to_owned());
    seeded && state == "FAILURE" && prev.as_deref() != Some("FAILURE")
}

/// Unread feed items not seen before, minus bots and your own.
fn new_feed_items(seen: &mut HashSet<String>, items: Vec<FeedItem>, seeded: bool, me: Option<&str>) -> Vec<FeedItem> {
    items.into_iter().filter(|i| seen.insert(i.id.clone())).filter(|i| seeded && !i.is_bot && Some(i.author_login.as_str()) != me).collect()
}

// ---------------------------------------------------------------------------------------------
// Background AI pre-review
// ---------------------------------------------------------------------------------------------

pub fn start_prereview(s: &mut State, url: String) {
    let running = s.desktop.prereview.values().filter(|p| matches!(p, PreReview::Running)).count();
    if running >= MAX_PREREVIEWS || s.desktop.prereview.contains_key(&url) {
        return;
    }
    begin_ai_review(s, url, false);
}

/// Starts an AI review from the PR list (no concurrency cap; retries a failed one). It runs in
/// the background like a pre-review; the findings are waiting in the diff when you open the PR.
/// `again` reviews a PR whose review is of an older commit.
pub fn start_review_from_list(s: &mut State, url: String, again: bool) {
    let busy = match s.desktop.prereview.get(&url) {
        Some(PreReview::Running) => true,
        Some(PreReview::Done { .. }) => !again,
        _ => false,
    };
    if busy {
        return;
    }
    s.desktop.prereview.remove(&url);
    begin_ai_review(s, url, again);
}

fn begin_ai_review(s: &mut State, url: String, again: bool) {
    // The list (from disk) shows before the server is up; nothing could start the review yet.
    if s.api.is_none() {
        return;
    }
    s.desktop.prereview.insert(url.clone(), PreReview::Running);
    s.desktop.version += 1;
    if again {
        let target = url.clone();
        s.bg("continue-review", move |api| {
            let statuses = api.query::<HashMap<String, AutomaticStatus>>("prReview.automaticStatuses", json!({ "prUrls": [&target] }))?;
            let st = statuses.get(&target).ok_or("Previous review unavailable")?;
            if st.state == "running" || st.state == "starting" { return Ok(None); }
            let sid = st.session_id.as_deref().ok_or("Previous review session unavailable")?;
            let update = api.mutate::<Value>("prReview.pullLatest", json!({ "prUrl": target, "sessionId": sid }))?;
            Ok(Some((sid.to_owned(), update["headSha"].as_str().map(str::to_owned))))
        }, move |s, result, _| {
            match result {
                Ok(update) => {
                    if let Some((sid, head)) = update && let Some(p) = s.pr_by_url(&url)
                        && p.chat.session_id.as_ref() == Some(&sid) {
                        p.chat.revision = head;
                        p.sync_annotations();
                        if s.pr.as_ref().is_some_and(|p| p.url == url) { s.refresh_pr(); }
                    }
                    schedule_prereview_poll(s);
                }
                Err(e) => {
                    s.desktop.prereview.insert(url, PreReview::Failed(e));
                    s.desktop.version += 1;
                }
            }
            true
        });
        return;
    }
    let mut input = json!({ "prUrl": url, "simplifiedEnglish": s.ste100 });
    if let Some(model) = s.model_intent() {
        input["model"] = model;
    }
    s.bg("prReview.startAutomatic", move |api| api.mutate::<AutomaticStatus>("prReview.startAutomatic", input), move |s, r, _| {
        match r {
            // Already reviewed at this head: count its findings now.
            Ok(st) if st.state == "completed" => poll_prereviews(s),
            Ok(_) => schedule_prereview_poll(s),
            Err(e) => {
                s.desktop.prereview.insert(url, PreReview::Failed(e));
                s.desktop.version += 1;
            }
        }
        true
    });
}

/// Learns from the server which PRs already have an AI review (started from the list, the
/// chat, or an earlier run of the app), so the list shows them. `force` asks again about PRs
/// already known. Nothing is notified: these aren't news.
pub fn load_ai_statuses(s: &mut State, urls: Vec<String>, force: bool) {
    let urls: Vec<String> = urls.into_iter().filter(|u| force || !s.desktop.prereview.contains_key(u)).take(200).collect();
    if urls.is_empty() || s.api.is_none() {
        return;
    }
    s.bg(
        "ai-statuses",
        move |api| {
            let statuses = api.query::<HashMap<String, AutomaticStatus>>("prReview.automaticStatuses", json!({ "prUrls": urls })).unwrap_or_default();
            let found: Vec<(String, AutomaticStatus)> = statuses.into_iter().filter(|(_, st)| matches!(st.state.as_str(), "completed" | "running" | "starting")).collect();
            // Count each finished review's findings; the snapshots are local, read a few at once.
            std::thread::scope(|scope| {
                let jobs: Vec<_> = found
                    .chunks(found.len().div_ceil(6).max(1))
                    .map(|chunk| {
                        scope.spawn(move || {
                            chunk
                                .iter()
                                .map(|(url, st)| {
                                    let next = if st.state == "completed" {
                                        PreReview::completed(st, st.session_id.as_deref().and_then(|sid| api.review_snapshot(sid).ok()))
                                    } else {
                                        PreReview::Running
                                    };
                                    (url.clone(), next)
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()).collect::<Vec<_>>()
            })
        },
        move |s, results, _| {
            let now = Instant::now();
            for (url, next) in results {
                if force || !s.desktop.prereview.contains_key(&url) {
                    s.desktop.record_status(url, next, now);
                }
            }
            s.desktop.version += 1;
            if s.desktop.prereview.values().any(|p| matches!(p, PreReview::Running)) {
                schedule_prereview_poll(s);
            }
            refresh_tray(s);
            true
        },
    );
}

/// While pre-reviews run, check on them every 30 s rather than waiting for the watcher.
fn schedule_prereview_poll(s: &mut State) {
    if s.desktop.polling {
        return;
    }
    s.desktop.polling = true;
    let h = s.handle.clone();
    let _ = rune::task::spawn_after("prereview-poll", Duration::from_secs(30), move || {
        h.update_if(|s, _| {
            s.desktop.polling = false;
            if s.desktop.prereview.values().any(|p| matches!(p, PreReview::Running)) {
                poll_prereviews(s);
            }
            false
        });
    });
}

/// Checks running pre-reviews; a finished one gets its findings counted and a notification.
fn poll_prereviews(s: &mut State) {
    let urls: Vec<String> = s.desktop.prereview.iter().filter(|(_, p)| matches!(p, PreReview::Running)).map(|(u, _)| u.clone()).collect();
    if urls.is_empty() {
        return;
    }
    s.bg(
        "prereview-status",
        move |api| {
            let statuses = api.query::<HashMap<String, AutomaticStatus>>("prReview.automaticStatuses", json!({ "prUrls": urls })).unwrap_or_default();
            statuses
                .into_iter()
                .map(|(url, st)| {
                    let next = match st.state.as_str() {
                        "completed" => PreReview::completed(&st, st.session_id.as_deref().and_then(|sid| api.review_snapshot(sid).ok())),
                        "failed" => PreReview::Failed(st.error.unwrap_or_else(|| "failed".into())),
                        _ => PreReview::Running,
                    };
                    (url, next)
                })
                .collect::<Vec<_>>()
        },
        |s, results, _| {
            let now = Instant::now();
            for (url, next) in results {
                if matches!(next, PreReview::Running) || !matches!(s.desktop.prereview.get(&url), Some(PreReview::Running)) {
                    continue;
                }
                if let PreReview::Done { findings, .. } = &next {
                    if s.settings.notify.ai_reviews {
                        let title = match &s.prs {
                            Load::Ready(prs) => prs.iter().find(|p| p.url == url).map(|p| format!("{} #{} · {}", p.repository.name, p.number, p.title)),
                            _ => None,
                        }
                        .unwrap_or_else(|| url.clone());
                        let body = match findings {
                            0 => format!("{title}\nNo inline findings"),
                            1 => format!("{title}\n1 finding"),
                            n => format!("{title}\n{n} findings"),
                        };
                        notify(&format!("pre-{url}"), "AI pre-review ready", &body, Some(&url));
                    }
                }
                s.desktop.record_status(url, next, now);
                s.desktop.version += 1;
            }
            if s.desktop.prereview.values().any(|p| matches!(p, PreReview::Running)) {
                schedule_prereview_poll(s);
            }
            refresh_tray(s);
            true
        },
    );
}

// ---------------------------------------------------------------------------------------------
// Quick open panel
// ---------------------------------------------------------------------------------------------

pub fn quick_window_spec() -> SharedWindowSpec<State> {
    let options = if cfg!(target_os = "macos") {
        WindowOptions::launcher_panel()
    } else {
        WindowOptions { visible: false, borderless: true, transparent: true, always_on_top: true, resizable: false, ..Default::default() }.into()
    };
    SharedWindowSpec::new("quick-open", "Quick open", (640.0, 440.0), quick_view)
        .configured_options(options)
        .keep_running()
        .on_key(quick_key)
        .on_focus(|_, focused, _| {
            if !focused {
                hide_quick();
            }
        })
}

pub fn show_quick(s: &mut State, _: &mut Tx) {
    let mut q = TextEdit::new("");
    q.focused = true;
    s.desktop.quick_query = q;
    s.desktop.quick_picked = 0;
    if let Some(w) = QUICK_WINDOW.get() {
        w.place(DisplayTarget::UnderPointer, OverlayPlacement::Edge { edge: ScreenEdge::Top, margin: 160.0, align: Align::Center, inset: 0.0 });
        w.show();
        w.focus();
    }
}

fn hide_quick() {
    if let Some(w) = QUICK_WINDOW.get() {
        w.hide();
    }
}

struct QuickItem {
    url: String,
    title: String,
    detail: String,
    waiting: bool,
}

fn quick_items(s: &State) -> Vec<QuickItem> {
    let q = s.desktop.quick_query.text.trim().to_lowercase();
    let mut out = Vec::new();
    if let Some(url) = pr_from_link(&s.desktop.quick_query.text) {
        out.push(QuickItem { title: format!("Open {}", url.trim_start_matches("https://github.com/")), detail: "Pasted link".into(), url, waiting: false });
    }
    let Load::Ready(prs) = &s.prs else { return out };
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut hits: Vec<(&SearchedPr, bool)> = prs
        .iter()
        .filter(|p| {
            let hay = format!("{} {} #{} {} {}", p.title, p.repository.name_with_owner, p.number, p.number, p.author.login).to_lowercase();
            words.iter().all(|w| hay.contains(w.trim_start_matches('#')))
        })
        .map(|p| (p, p.review_requested && !p.is_author))
        .collect();
    hits.sort_by_key(|(p, waiting)| (!*waiting, std::cmp::Reverse(p.created_at.clone())));
    out.extend(hits.into_iter().take(6).map(|(p, waiting)| QuickItem {
        url: p.url.clone(),
        title: p.title.clone(),
        detail: format!("{} #{} · {}", p.repository.name, p.number, p.author.login),
        waiting,
    }));
    out
}

fn open_quick(s: &mut State, url: String) {
    hide_quick();
    s.open_link(&url);
}

fn quick_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    let n = quick_items(s).len();
    match ev.key {
        Key::Escape => {
            hide_quick();
            true
        }
        Key::Down => {
            s.desktop.quick_picked = (s.desktop.quick_picked + 1).min(n.saturating_sub(1));
            prefetch_picked(s);
            true
        }
        Key::Up => {
            s.desktop.quick_picked = s.desktop.quick_picked.saturating_sub(1);
            prefetch_picked(s);
            true
        }
        _ => false,
    }
}

/// Starts loading the highlighted quick-open item, as hovering a list row does.
fn prefetch_picked(s: &mut State) {
    let items = quick_items(s);
    if let Some(it) = items.get(s.desktop.quick_picked.min(items.len().saturating_sub(1))) {
        let url = it.url.clone();
        s.prefetch(&url, true);
    }
}

fn quick_view(s: &State, cx: &mut Cx<State>) -> El {
    let k: &'static Kit = crate::ui::kit(s, cx);
    crate::ui::set_syntax(s, k);
    let c = &k.c;
    let items = quick_items(s);
    let picked = s.desktop.quick_picked.min(items.len().saturating_sub(1));
    let input = TextInput::new(&s.desktop.quick_query)
        .width(None)
        .placeholder("Search pull requests or paste a GitHub link")
        .on_edit(|s: &mut State| &mut s.desktop.quick_query)
        .on_change(|s: &mut State, _| {
            s.desktop.quick_picked = 0;
            prefetch_picked(s);
        })
        .on_submit(|s: &mut State, _| {
            let items = quick_items(s);
            if let Some(it) = items.get(s.desktop.quick_picked.min(items.len().saturating_sub(1))) {
                let url = it.url.clone();
                open_quick(s, url);
            }
        })
        .build(k)
        .key("quick-input");
    let mut list = col().w_full().gap(2.0);
    if items.is_empty() {
        list = list.child(crate::ui::label("No matching pull requests", k.ty.ui, c.text_faint).padding(12.0));
    }
    for (i, it) in items.into_iter().enumerate() {
        let url = it.url.clone();
        let hover_url = it.url.clone();
        let mut top = row().w_full().gap(8.0).items_center();
        if it.waiting {
            top = top.child(Badge::new("Review").variant(BadgeVariant::Warning).build(k));
        }
        top = top.child(crate::ui::label(it.title, k.ty.ui_medium, c.text_strong).truncate().grow(1.0));
        list = list.child(
            col()
                .key(format!("quick-{i}"))
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(2.0)
                .radius(k.radius.md)
                .role("button")
                .fill(if i == picked { c.surface_raised_base } else { Color::TRANSPARENT })
                .border(1.0, if i == picked { c.border_focus.alpha(0.7) } else { Color::TRANSPARENT })
                .hover_fill(c.surface_hover)
                .child(top)
                .child(crate::ui::label(it.detail, k.ty.small, c.text_faint).truncate())
                .on_press(move |s: &mut State| open_quick(s, url.clone()))
                .on_hover_change(move |s: &mut State, inside, tx| {
                    if inside {
                        s.prefetch(&hover_url, true);
                    }
                    tx.live_only();
                }),
        );
    }
    col()
        .w_full()
        .h_full()
        .padding(10.0)
        .child(
            col()
                .w_full()
                .max_h(420.0)
                .padding(10.0)
                .gap(8.0)
                .radius(16.0)
                .fill(c.bg_base)
                .border(1.0, c.border_base)
                .shadow(12.0, 40.0, Color::BLACK.alpha(0.35))
                .child(input)
                .child(list),
        )
        // Before the search field sees them: ↑↓ move the highlight and one Esc closes.
        .on_key_preview(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| quick_key(s, ev, tx))
}

// ---------------------------------------------------------------------------------------------
// Pop-out chat
// ---------------------------------------------------------------------------------------------

pub fn pop_out_chat(s: &mut State, tx: &mut Tx) {
    if s.desktop.chat_popped {
        if let Some(w) = CHAT_WINDOW.lock().unwrap().as_ref() {
            w.open();
            w.focus();
        }
        return;
    }
    s.desktop.chat_popped = true;
    s.inspector.set_open(false);
    let spec = SharedWindowSpec::new("chat", "AI Review", (560.0, 860.0), chat_window_view).on_close(|s, _| {
        s.desktop.chat_popped = false;
        *CHAT_WINDOW.lock().unwrap() = None;
    });
    *CHAT_WINDOW.lock().unwrap() = Some(tx.open_shared_window(spec));
}

pub fn dock_chat(s: &mut State, tx: &mut Tx) {
    s.desktop.chat_popped = false;
    s.inspector.set_open(true);
    *CHAT_WINDOW.lock().unwrap() = None;
    tx.close_window();
}

fn chat_window_view(s: &State, cx: &mut Cx<State>) -> El {
    let k: &'static Kit = crate::ui::kit(s, cx);
    crate::ui::set_syntax(s, k);
    let mut layer = Vec::new();
    let head = row()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .child(crate::ui::label(
            s.pr.as_ref().and_then(|p| p.core.ready().map(|c| format!("{}/{} #{}", c.info.owner, c.info.repo, c.info.number()))).unwrap_or_else(|| "AI Review".into()),
            k.ty.ui_medium,
            k.c.text_strong,
        ))
        .child(crate::ui::spacer())
        .child(Button::new("Dock in main window").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press_tx(dock_chat).build(k));
    let body = if s.pr.is_some() {
        crate::ui::chat_view(s, k, &mut layer)
    } else {
        col().w_full().grow(1.0).center().child(crate::ui::label("Open a pull request to chat about it", k.ty.ui, k.c.text_faint))
    };
    rune_kit::root(col().w_full().h_full().min_h(0.0).fill(k.c.bg_base).pt(cx.titlebar_inset()).child(head).child(body.grow(1.0).min_h(0.0)), layer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_running_review_gets_a_new_completion_time() {
        let mut desktop = Desktop::default();
        let now = Instant::now();
        let result = || PreReview::completed(&AutomaticStatus::default(), None);
        desktop.record_status("pr".into(), result(), now);
        assert!(matches!(desktop.prereview["pr"], PreReview::Done { observed: None, .. }));
        desktop.record_status("pr".into(), PreReview::Running, now);
        desktop.record_status("pr".into(), result(), now);
        desktop.record_status("pr".into(), result(), now + Duration::from_secs(30));
        assert!(matches!(desktop.prereview["pr"], PreReview::Done { observed: Some(t), .. } if t == now));
    }

    #[test]
    fn approval_requires_two_presses_on_the_same_revision() {
        let mut desktop = Desktop::default();
        let now = Instant::now();
        assert!(!desktop.confirm_approval("first", "abc", now));
        assert!(!desktop.confirm_approval("second", "abc", now));
        assert!(!desktop.confirm_approval("second", "def", now));
        let later = now + Duration::from_secs(3);
        assert!(!desktop.confirm_approval("second", "def", later));
        assert!(desktop.confirm_approval("second", "def", later));
        assert!(!desktop.confirm_approval("second", "def", later));
    }

    fn pr(url: &str, requested: bool) -> SearchedPr {
        SearchedPr { url: url.into(), review_requested: requested, ..Default::default() }
    }

    fn item(id: &str, author: &str, bot: bool) -> FeedItem {
        FeedItem { id: id.into(), author_login: author.into(), is_bot: bot, ..Default::default() }
    }

    #[test]
    fn first_poll_seeds_then_reports_new_requests_once() {
        let mut known = HashSet::new();
        assert!(new_review_requests(&mut known, &[pr("a", true), pr("b", false)], false).is_empty());
        let new = new_review_requests(&mut known, &[pr("a", true), pr("c", true)], true);
        assert_eq!(new.iter().map(|p| p.url.as_str()).collect::<Vec<_>>(), ["c"]);
        assert!(new_review_requests(&mut known, &[pr("c", true)], true).is_empty());
    }

    #[test]
    fn ci_reports_only_the_transition_to_failure() {
        let mut known = HashMap::new();
        assert!(!ci_newly_failed(&mut known, "a", "FAILURE", false));
        assert!(!ci_newly_failed(&mut known, "a", "FAILURE", true));
        assert!(!ci_newly_failed(&mut known, "a", "PENDING", true));
        assert!(ci_newly_failed(&mut known, "a", "FAILURE", true));
    }

    #[test]
    fn feed_skips_seen_bots_and_me() {
        let mut seen = HashSet::new();
        assert!(new_feed_items(&mut seen, vec![item("1", "jakub", false)], false, Some("me")).is_empty());
        let new = new_feed_items(&mut seen, vec![item("1", "jakub", false), item("2", "me", false), item("3", "ci-bot", true), item("4", "vlasy", false)], true, Some("me"));
        assert_eq!(new.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["4"]);
    }

    /// Posts a real desktop notification; run by hand with `cargo test -- --ignored posts_`.
    #[test]
    #[ignore]
    fn posts_a_real_notification() {
        assert!(rune_notify::available(), "no notification service answered");
        let n = rune_notify::Notification::new("br-test", "Better Review").body("Notifications are working").info("url", "https://github.com/loukotal/better-review/pull/40");
        assert!(rune_notify::post(&n));
    }
}
