//! App state and actions. Network work runs on Rune's worker pool and lands back on the UI
//! thread through `AppHandle::update_if`; every PR-scoped result is fenced by a generation
//! number so a slow response for a PR you already left is dropped.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use rune::{AppHandle, TextEdit, Tx};
use rune_kit::diff::{Annotation, DiffState, FileDiff, LineRange, LineRef, Side, parse};
use rune_kit::shell::PaneState;
use rune_kit::{FileNode, FileTree, TreeModel};
use serde_json::{Value, json};

use crate::api::{Api, ApiResult, uuid};
use crate::cache::{self, Begin, Part, Policy, PrCache};
use crate::tokens::{self, AiAnnotation};
use crate::types::*;

pub enum Load<T> {
    Idle,
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Load<T> {
    pub fn ready(&self) -> Option<&T> {
        if let Load::Ready(t) = self { Some(t) } else { None }
    }
    pub fn is_loading(&self) -> bool {
        matches!(self, Load::Loading)
    }
}

pub enum Boot {
    Starting(String),
    Ready,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Home,
    Pr,
    Feed,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ListFilter {
    Requested,
    Mine,
    All,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PrTab {
    Overview,
    Changes,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Original,
    Reading,
}

#[derive(Clone, Copy)]
pub struct Change {
    pub added: u32,
    pub removed: u32,
    pub status: char,
}

pub enum ChatPart {
    Markdown(String),
    Reasoning(String),
    Tool { name: String, state: String, detail: String },
}

pub struct ChatMessage {
    pub id: String,
    pub submission_id: Option<String>,
    pub user: bool,
    pub parts: Vec<ChatPart>,
}

/// A snapshot with its tokens already parsed (done on the stream thread).
pub struct ChatRender {
    pub messages: Vec<ChatMessage>,
    pub annotations: Vec<AiAnnotation>,
    pub order: Option<Vec<String>>,
    pub running: bool,
    pub compacting: bool,
    pub failure: Option<String>,
    pub cost: f64,
}

impl ChatRender {
    pub fn from_snapshot(snap: &ReviewSnapshot) -> ChatRender {
        let mut annotations: Vec<AiAnnotation> = Vec::new();
        let mut order = None;
        let messages = snap
            .messages
            .iter()
            .map(|m| {
                let user = m.role == "user";
                // The old transcript is still readable, but its line numbers and reading
                // order belong to the previous checkout, including after a restart.
                if user && m.parts.iter().any(|p| p.text.as_deref().is_some_and(|t| t.starts_with("Pulled the latest full PR into this review session."))) {
                    annotations.clear();
                    order = None;
                }
                let parts = m
                    .parts
                    .iter()
                    .filter_map(|p| match p.kind.as_str() {
                        "text" => {
                            let t = p.text.clone().unwrap_or_default();
                            if user {
                                return Some(ChatPart::Markdown(t));
                            }
                            let parsed = tokens::parse(&t);
                            for a in parsed.annotations {
                                if !annotations.iter().any(|x| x.id == a.id) {
                                    annotations.push(a);
                                }
                            }
                            if parsed.order.is_some() {
                                order = parsed.order;
                            }
                            Some(ChatPart::Markdown(parsed.markdown))
                        }
                        "reasoning" => p.text.clone().filter(|t| !t.trim().is_empty()).map(ChatPart::Reasoning),
                        "dynamic-tool" => {
                            let input = p.input.as_ref().map(summarize_input).unwrap_or_default();
                            Some(ChatPart::Tool {
                                name: p.tool_name.clone().unwrap_or_else(|| "tool".into()),
                                state: p.state.clone().unwrap_or_default(),
                                detail: p.error_text.clone().unwrap_or(input),
                            })
                        }
                        _ => None,
                    })
                    .collect();
                ChatMessage { id: m.id.clone(), submission_id: m.submission_id.clone(), user, parts }
            })
            .collect();
        let failure = snap.settlements.last().filter(|s| s.outcome == "failed").map(|s| s.error.clone().unwrap_or_else(|| "The review failed.".into()));
        ChatRender {
            messages,
            annotations,
            order,
            running: snap.running,
            compacting: snap.compacting,
            failure,
            cost: snap.usage.as_ref().map(|u| u.cost).unwrap_or(0.0),
        }
    }
}

fn summarize_input(v: &Value) -> String {
    let Some(obj) = v.as_object() else { return String::new() };
    let mut out = Vec::new();
    for key in ["path", "query", "pattern", "command", "paths", "files"] {
        if let Some(val) = obj.get(key) {
            let s = match val {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            out.push(s.chars().take(120).collect::<String>());
        }
    }
    out.join(" · ")
}

pub struct Chat {
    pub session_id: Option<String>,
    pub revision: Option<String>,
    pub render: Option<ChatRender>,
    pub stop: Option<Arc<AtomicBool>>,
    pub input: TextEdit,
    pub status: Option<String>,
    pub error: Option<String>,
    pub checkout: String,
    pub starting: bool,
    /// Bumped on every transcript update; keys the memoized chat pane.
    pub version: u64,
    pub actions_open: bool,
    pub pulling: bool,
    /// A sent message shown until the transcript has it: (text, user messages at send time).
    pub sending: Option<(String, usize)>,
    /// A short note under the transcript (pull result, copied feedback).
    pub notice: Option<String>,
}

impl Chat {
    fn new() -> Chat {
        Chat { session_id: None, revision: None, render: None, stop: None, input: TextEdit::new(""), status: None, error: None, checkout: String::new(), starting: false, version: 0, actions_open: false, pulling: false, sending: None, notice: None }
    }
    pub fn running(&self) -> bool {
        self.render.as_ref().is_some_and(|r| r.running)
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        if let Some(stop) = &self.stop {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

pub struct Composer {
    pub draft_index: Option<usize>,
    pub range: LineRange,
    pub path: String,
    pub edit: TextEdit,
}

/// A question about selected lines, asked inline; its answer streams back under the code.
pub struct InlineAsk {
    pub range: LineRange,
    pub path: String,
    pub code: String,
    pub edit: TextEdit,
    pub question: Option<String>,
    pub submission_id: Option<String>,
    pub error: Option<String>,
}

/// Where a comment that hasn't shown up from GitHub yet belongs.
#[derive(Clone, Debug)]
pub enum PendingTarget {
    /// An inline comment on these lines of `path`.
    Inline(LineRange, String),
    /// A reply in the thread with this root comment id.
    Reply(u64),
    /// A conversation comment.
    Issue,
}

/// A comment shown optimistically while it is sent, and until GitHub's copy arrives.
#[derive(Clone, Debug)]
pub struct PendingComment {
    pub id: u64,
    pub target: PendingTarget,
    pub author: String,
    pub body: String,
    action: Value,
    /// The outbox operation of the latest send; GitHub's copy carries it in a hidden marker.
    pub op: String,
    /// Set once GitHub accepted it; the entry goes when the refreshed comments include it.
    pub sent_at: Option<std::time::Instant>,
    pub error: Option<String>,
}

/// An open PR in the tab strip.
pub struct Tab {
    pub url: String,
    /// A preview tab is replaced by the next PR opened, until something is done in it.
    pub preview: bool,
    /// Its view while another tab is shown (`None` for the active tab, or one restored from
    /// disk that hasn't been shown yet).
    pub parked: Option<PrView>,
    /// An AI review finished while the tab was in the background.
    pub unread: bool,
}

/// Stops what a PR view runs in the background (its chat stream) before it is dropped.
fn retire(pr: PrView) {
    if let Some(stop) = &pr.chat.stop {
        stop.store(true, Ordering::Relaxed);
    }
}

pub struct PrView {
    pub source: Option<crate::ui::source::Browser>,
    pub epoch: u64,
    pub url: String,
    pub tab: PrTab,
    /// Shared with the cache, so a large diff is held once.
    pub core: Load<Arc<PrCore>>,
    pub extras: Load<PrExtras>,
    pub detail: Load<PrDetail>,
    /// Parts shown from the cache whose refetch hasn't landed yet (bit = `cache::Part::IDX`).
    pub stale: u8,
    /// `None` is the full PR; otherwise a commit SHA.
    pub scope: Option<String>,
    pub mode: ViewMode,
    pub commit_diffs: HashMap<String, String>,
    pub scope_loading: bool,
    pub reading: Load<ReadingDiff>,
    pub reading_open: bool,
    pub diff: DiffState,
    pub files: TreeModel<FileNode<Change>>,
    pub file_filter: TextEdit,
    pub review_cursor: Option<(usize, LineRef)>,
    pub progress: crate::progress::Progress,
    pub file_count: usize,
    pub show_tree: bool,
    /// GitHub review threads drawn in the diff.
    pub show_comments: bool,
    pub selection: Option<LineRange>,
    pub composer: Option<Composer>,
    pub inline_ask: Option<InlineAsk>,
    pub reply: Option<(u64, TextEdit)>,
    pub drafts: Vec<crate::drafts::Draft>,
    pub sending_review: bool,
    pub review_body: TextEdit,
    pub pending: Vec<PendingComment>,
    pub next_pending: u64,
    /// The approve box under the header (optional comment) is open.
    pub approve_open: bool,
    /// Shown before GitHub confirms: an approval just sent, a draft state just changed.
    pub optimistic_approved: bool,
    pub optimistic_draft: Option<bool>,
    pub conversation: TextEdit,
    pub chat: Chat,
    pub hidden_ai: Vec<String>,
    pub pending_writes: u32,
    pub outbox: crate::outbox::Outbox,
    pub notice: Option<(bool, String)>,
    pub merge_busy: bool,
    pub open_select: Option<&'static str>,
    pub client_id: String,
    /// Each changed file's text at the head commit, by path, so unchanged lines can expand.
    pub heads: HashMap<String, Arc<str>>,
    heads_asked: std::collections::HashSet<String>,
    heads_inflight: usize,
    /// The find bar (⌘F) over the diff, when open.
    pub find: Option<crate::find::Find>,
}

pub struct State {
    pub handle: AppHandle<State>,
    pub api: Option<Arc<Api>>,
    pub boot: Boot,
    pub attached: bool,
    pub page: Page,
    /// Where ⌘, returns to when it closes Settings.
    pub before_settings: Page,
    pub sidebar: PaneState,
    pub inspector: PaneState,
    /// Width share of the AI chat pane, which sits left of the PR.
    pub chat_ratio: f32,
    pub prs: Load<Vec<SearchedPr>>,
    pub prs_refreshing: bool,
    /// Bumped whenever the PR list data changes; keys the memoized sidebar.
    pub prs_version: u64,
    pub list_filter: ListFilter,
    pub pr_query: TextEdit,
    pub url_input: TextEdit,
    /// The PR shown. Other open PRs wait in `tabs`, each holding its view.
    pub pr: Option<PrView>,
    /// Open PRs, in strip order; the active one's view is `pr`.
    pub tabs: Vec<Tab>,
    pub tab_drag: rune_kit::shell::TabDragState,
    /// The keyboard shortcuts sheet (⌘/).
    pub shortcuts_open: bool,
    pub next_epoch: u64,
    pub inbox: crate::ui::inbox::Inbox,
    pub feed: Load<FeedList>,
    pub feed_unread_only: bool,
    pub models: Vec<ModelInfo>,
    pub model: Option<ModelInfo>,
    pub thinking: String,
    pub open_select: Option<&'static str>,
    pub actor: Option<GithubActor>,
    pub user: Option<String>,
    pub ste100: bool,
    pub pending_pr: Option<String>,
    pub model_picker: bool,
    pub model_query: TextEdit,
    pub model_seq: u64,
    pub model_busy: bool,
    pub model_error: Option<String>,
    pub connected_providers: Option<u64>,
    pub settings: crate::settings::Settings,
    pub desktop: crate::desktop::Desktop,
    pub font_input: TextEdit,
    /// Installed monospace families, read once when Settings first opens.
    pub mono_fonts: Option<Vec<String>>,
    /// Targets for editor/diff accessors when no PR is open (handlers may outlive a PR by a frame).
    pub scratch: TextEdit,
    /// Bumped when a Markdown image finishes downloading.
    pub images_version: u64,
    pub update: crate::update::Update,
    pub scratch_review: TextEdit,
    pub fallback_diff: DiffState,
    pub fallback_tree: TreeModel<FileNode<Change>>,
    /// PR data kept between visits, and the prefetch queue.
    pub cache: PrCache,
    persist_generation: u64,
    persist_scheduled: bool,
}

impl State {
    pub fn new(handle: AppHandle<State>) -> State {
        let settings = crate::settings::Settings::load();
        State {
            handle,
            api: None,
            boot: Boot::Starting("Starting…".into()),
            attached: false,
            page: Page::Home,
            before_settings: Page::Home,
            sidebar: PaneState::new(300.0).range(220.0, 560.0),
            inspector: {
                let mut p = PaneState::new(420.0).range(320.0, 820.0);
                p.set_open(!settings.hide_ai);
                p
            },
            chat_ratio: 0.36,
            prs: Load::Idle,
            prs_refreshing: false,
            prs_version: 0,
            list_filter: ListFilter::Requested,
            pr_query: TextEdit::new(""),
            url_input: TextEdit::new(""),
            pr: None,
            tabs: Vec::new(),
            tab_drag: Default::default(),
            shortcuts_open: false,
            next_epoch: 1,
            inbox: crate::ui::inbox::Inbox::load(),
            feed: Load::Idle,
            feed_unread_only: false,
            models: Vec::new(),
            model: None,
            thinking: "medium".into(),
            open_select: None,
            actor: None,
            user: None,
            ste100: false,
            pending_pr: None,
            model_picker: false,
            model_query: TextEdit::new(""),
            model_seq: 0,
            model_busy: false,
            model_error: None,
            connected_providers: None,
            font_input: TextEdit::new(""),
            mono_fonts: None,
            settings,
            desktop: Default::default(),
            scratch: TextEdit::new(""),
            images_version: 0,
            update: Default::default(),
            scratch_review: TextEdit::new(""),
            fallback_diff: DiffState::new(Vec::new()),
            fallback_tree: FileTree::new().build(Vec::<(String, Change)>::new()),
            cache: PrCache::default(),
            persist_generation: 0,
            persist_scheduled: false,
        }
    }

    pub fn api_base(&self) -> &str {
        self.api.as_ref().map(|a| a.base.as_str()).unwrap_or("")
    }

    /// Runs `work` on the worker pool with the API client and lands `done` on the UI thread.
    pub fn bg<T: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce(&Api) -> T + Send + 'static,
        done: impl FnOnce(&mut State, T, &mut Tx) -> bool + Send + 'static,
    ) {
        let Some(api) = self.api.clone() else { return };
        let handle = self.handle.clone();
        let _ = rune::task::spawn(name.to_owned(), move || {
            let result = work(&api);
            handle.update_if(move |s, tx| done(s, result, tx));
        });
    }

    /// Like `bg`, but drops the result unless the same PR is still open.
    pub fn bg_pr<T: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce(&Api) -> T + Send + 'static,
        done: impl FnOnce(&mut PrView, T, &mut Tx) -> bool + Send + 'static,
    ) {
        let Some(epoch) = self.pr.as_ref().map(|p| p.epoch) else { return };
        // A tab moved to the background still gets its results.
        self.bg(name, work, move |s, r, tx| match s.pr_by_epoch(epoch) {
            Some(pr) => done(pr, r, tx),
            None => false,
        });
    }

    // --- startup ---------------------------------------------------------------------------

    pub fn boot(handle: AppHandle<State>) {
        let progress = handle.clone();
        let _ = rune::task::spawn("sidecar", move || {
            let result = crate::sidecar::start(|msg| {
                let msg = msg.to_owned();
                progress.update(move |s, _| s.boot = Boot::Starting(msg));
            });
            handle.update(move |s, tx| match result {
                Ok(started) => {
                    tx.instant();
                    let _ = crate::images::API_BASE.set(started.api.base.clone());
                    s.api = Some(Arc::new(started.api));
                    s.attached = started.attached;
                    s.boot = Boot::Ready;
                    s.after_boot();
                }
                Err(e) => s.boot = Boot::Failed(e),
            });
        });
    }

    /// Shows the PR list and recently opened PRs saved by the last run, read off the UI thread.
    /// What the server has already sent by then wins.
    pub fn restore(handle: AppHandle<State>) {
        let _ = rune::task::spawn("restore", move || {
            let (list, prs) = cache::load(&crate::sidecar::data_dir());
            let tabs = cache::load_tabs(&crate::sidecar::data_dir());
            handle.update(move |s, _| {
                s.cache.restore(prs);
                // Reopen last run's tabs (they load when shown), unless a PR was opened meanwhile.
                if s.tabs.is_empty() {
                    s.tabs = tabs.tabs.into_iter().map(|t| Tab { url: t.url, preview: t.preview, parked: None, unread: false }).collect();
                    let launched = std::env::args().skip(1).any(|a| pr_from_link(&a).is_some());
                    if !launched && s.pr.is_none() && s.pending_pr.is_none() && let Some(url) = tabs.active.filter(|u| s.tabs.iter().any(|t| &t.url == u)) {
                        s.show_tab(&url);
                    }
                }
                if let (Some(list), false) = (list, matches!(s.prs, Load::Ready(_))) {
                    s.prs = Load::Ready(list);
                    s.prs_version += 1;
                    // A `prs.list` is already in flight once the server is up; mark the list as stale until it lands.
                    s.prs_refreshing = s.api.is_some();
                }
            });
        });
    }

    fn after_boot(&mut self) {
        self.load_prs(false);
        // The feed opened while the server was starting.
        if !self.settings.pull_requests_sidebar || matches!(self.feed, Load::Loading) {
            self.load_feed(false);
        }
        self.bg("user", |api| api.query::<Login>("user.current", Value::Null), |s, r, _| {
            s.user = r.ok().map(|u| u.login);
            true
        });
        self.load_identity(0);
        // Same resolution as the web app: the server's current selection (saved, or its default).
        self.bg("models.current", |api| api.query::<ModelInfo>("models.current", Value::Null), |s, r, _| {
            match r {
                Ok(cur) => s.accept_model(cur),
                Err(e) => s.model_error = Some(e),
            }
            true
        });
        // The first watch only records what exists; start it after the initial loads settle.
        let h = self.handle.clone();
        let _ = rune::task::spawn_after("watch-start", std::time::Duration::from_secs(15), move || {
            h.update_if(|s, _| {
                crate::desktop::watch(s);
                false
            });
        });
        // A PR from the command line or a `betterreview://` link that arrived during startup.
        let launch = std::env::args().skip(1).find_map(|a| pr_from_link(&a));
        if let Some(url) = self.pending_pr.take().or(launch) {
            self.open_pr(url);
        }
    }

    /// Opens a PR from a `betterreview://` link or a raw GitHub URL, queueing it until the server is up.
    pub fn open_link(&mut self, link: &str) {
        let Some(url) = pr_from_link(link) else { return };
        self.handle.open();
        if matches!(self.boot, Boot::Ready) {
            self.open_pr(url);
        } else {
            self.pending_pr = Some(url);
        }
    }

    // --- PR list ---------------------------------------------------------------------------

    pub(crate) fn replace_prs(&mut self, prs: Vec<SearchedPr>) {
        if let Load::Ready(previous) = &self.prs {
            self.inbox.update_requests(previous, &prs, std::time::Instant::now());
        }
        self.prs = Load::Ready(prs);
        self.prs_version += 1;
    }

    pub fn load_prs(&mut self, refresh: bool) {
        // A list on screen (possibly from disk) stays while the new one loads.
        if refresh || matches!(self.prs, Load::Ready(_)) {
            self.prs_refreshing = true;
        } else {
            self.prs = Load::Loading;
        }
        self.bg(
            "prs",
            move |api| {
                if refresh {
                    api.mutate::<PrList>("prs.refresh", Value::Null)
                } else {
                    api.query::<PrList>("prs.list", Value::Null)
                }
            },
            |s, r, _| {
                s.prs_refreshing = false;
                match r {
                    Ok(mut list) => {
                        let urls: Vec<String> = list.prs.iter().filter(|p| p.ci_status.is_none()).map(|p| p.url.clone()).take(100).collect();
                        // Keep the CI dot shown (e.g. from disk) until `load_ci` replaces it.
                        if let Load::Ready(old) = &s.prs {
                            for p in list.prs.iter_mut().filter(|p| p.ci_status.is_none()) {
                                p.ci_status = old.iter().find(|o| o.url == p.url).and_then(|o| o.ci_status.clone());
                            }
                        }
                        let all: Vec<String> = list.prs.iter().map(|p| p.url.clone()).collect();
                        s.replace_prs(list.prs);
                        if !s.settings.pull_requests_sidebar {
                            crate::ui::inbox::load_reviews(s);
                        }
                        crate::desktop::load_ai_statuses(s, all, false);
                        if !urls.is_empty() {
                            s.load_ci(urls);
                        }
                        s.persist_soon();
                        // Warm the first few rows so opening one is instant.
                        let warm: Vec<String> = s.visible_prs().iter().take(3).map(|p| p.url.clone()).collect();
                        for url in warm {
                            s.prefetch(&url, false);
                        }
                    }
                    Err(e) => {
                        if !matches!(s.prs, Load::Ready(_)) {
                            s.prs = Load::Failed(e);
                        }
                    }
                }
                true
            },
        );
    }

    fn load_ci(&mut self, urls: Vec<String>) {
        self.bg(
            "ci",
            move |api| api.query::<HashMap<String, Option<CiStatus>>>("prs.ciStatusBatch", json!({ "urls": urls })),
            |s, r, _| {
                let (Ok(map), Load::Ready(prs)) = (r, &mut s.prs) else { return false };
                for pr in prs.iter_mut() {
                    if let Some(Some(ci)) = map.get(&pr.url) {
                        pr.ci_status = Some(ci.clone());
                    }
                }
                s.prs_version += 1;
                s.persist_soon();
                true
            },
        );
    }

    pub fn visible_prs(&self) -> Vec<&SearchedPr> {
        let Load::Ready(prs) = &self.prs else { return Vec::new() };
        let q = self.pr_query.text.trim().to_lowercase();
        prs.iter()
            .filter(|p| match self.list_filter {
                ListFilter::Requested => !p.is_author,
                ListFilter::Mine => p.is_author,
                ListFilter::All => true,
            })
            .filter(|p| p.matches_query(&q))
            .collect()
    }

    // --- PR -------------------------------------------------------------------------------

    /// Opens a PR in a preview tab (replacing the current preview), or shows its tab.
    pub fn open_pr(&mut self, url: String) {
        self.open_pr_tab(url, false);
    }

    /// Opens a PR; `keep` gives it a tab of its own rather than the preview tab.
    pub fn open_pr_tab(&mut self, url: String, keep: bool) {
        let url = canonical_pr_url(&url);
        self.page = Page::Pr;
        if let Some(t) = self.tabs.iter_mut().find(|t| t.url == url) {
            if keep {
                t.preview = false;
            }
            self.show_tab(&url);
            return;
        }
        // The list (from disk) is clickable while the server starts; open it once it is up.
        if self.api.is_none() {
            self.pending_pr = Some(url);
            return;
        }
        let active = self.pr.as_ref().and_then(|p| self.tabs.iter().position(|t| t.url == p.url));
        let tab = Tab { url: url.clone(), preview: !keep, parked: None, unread: false };
        match active {
            // The preview tab gives its place to the new PR.
            Some(i) if self.tabs[i].preview => {
                if let Some(pr) = self.pr.take() {
                    retire(pr);
                }
                self.tabs[i] = tab;
            }
            Some(i) => self.tabs.insert(i + 1, tab),
            None => self.tabs.push(tab),
        }
        self.park();
        self.load_pr(url);
        self.persist_soon();
    }

    /// Puts the shown PR's view back in its tab (or drops it when it has none).
    fn park(&mut self) {
        let Some(pr) = self.pr.take() else { return };
        match self.tabs.iter_mut().find(|t| t.url == pr.url) {
            Some(t) => t.parked = Some(pr),
            None => retire(pr),
        }
    }

    /// Shows an open tab: its parked view as it was left (catching up on anything stale), or
    /// a fresh load when it has none yet.
    pub fn show_tab(&mut self, url: &str) {
        self.page = Page::Pr;
        if self.pr.as_ref().is_some_and(|p| p.url == url) {
            return;
        }
        let Some(i) = self.tabs.iter().position(|t| t.url == url) else { return };
        if self.api.is_none() {
            self.pending_pr = Some(url.to_owned());
            return;
        }
        self.park();
        self.tabs[i].unread = false;
        match self.tabs[i].parked.take() {
            Some(pr) => {
                self.pr = Some(pr);
                self.cache.opened(url);
                // Refetch what went stale while it was hidden; fresh parts are skipped.
                self.fetch_core(url, Policy::Open);
                self.fetch_extras(url, Policy::Open);
                self.fetch_detail(url, Policy::Open, false);
                let pr = self.pr.as_mut().expect("just shown");
                if pr.chat.session_id.is_none() && !pr.chat.starting {
                    self.start_session();
                } else {
                    self.follow_when_ready();
                }
                self.heartbeat_loop();
                self.fill_heads();
            }
            None => self.load_pr(url.to_owned()),
        }
        self.persist_soon();
    }

    /// Closes a tab; closing the shown one shows its neighbour (or the home page).
    pub fn close_tab(&mut self, url: &str) {
        let Some(i) = self.tabs.iter().position(|t| t.url == url) else { return };
        if let Some(pr) = self.pr_by_url(url).filter(|p| p.sending_review) {
            pr.notice = Some((false, "Wait for the review to finish sending before closing this tab.".into()));
            return;
        }
        let tab = self.tabs.remove(i);
        if let Some(pr) = tab.parked {
            retire(pr);
        }
        if self.pr.as_ref().is_some_and(|p| p.url == url) {
            if let Some(pr) = self.pr.take() {
                retire(pr);
            }
            match self.tabs.get(i).or_else(|| i.checked_sub(1).and_then(|j| self.tabs.get(j))).map(|t| t.url.clone()) {
                Some(next) => self.show_tab(&next),
                None => self.page = Page::Home,
            }
        }
        self.persist_soon();
    }

    /// Keeps the shown PR's tab: something was done in it, so the next PR opens beside it.
    pub fn keep_tab(&mut self) {
        let Some(url) = self.pr.as_ref().map(|p| p.url.clone()) else { return };
        if let Some(t) = self.tabs.iter_mut().find(|t| t.url == url && t.preview) {
            t.preview = false;
            self.persist_soon();
        }
    }

    /// Shows the next (or previous) tab, wrapping.
    pub fn cycle_tab(&mut self, forward: bool) {
        let n = self.tabs.len();
        if n == 0 {
            return;
        }
        let at = self.pr.as_ref().and_then(|p| self.tabs.iter().position(|t| t.url == p.url));
        let next = match at {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None => 0,
        };
        let url = self.tabs[next].url.clone();
        self.show_tab(&url);
    }

    /// The view of the PR loaded as `epoch`, shown or parked in a tab.
    pub fn pr_by_epoch(&mut self, epoch: u64) -> Option<&mut PrView> {
        if self.pr.as_ref().is_some_and(|p| p.epoch == epoch) {
            return self.pr.as_mut();
        }
        self.tabs.iter_mut().filter_map(|t| t.parked.as_mut()).find(|p| p.epoch == epoch)
    }

    /// The view of the PR at `url`, shown or parked in a tab.
    pub(crate) fn pr_by_url(&mut self, url: &str) -> Option<&mut PrView> {
        if self.pr.as_ref().is_some_and(|p| p.url == url) {
            return self.pr.as_mut();
        }
        self.tabs.iter_mut().filter_map(|t| t.parked.as_mut()).find(|p| p.url == url)
    }

    fn load_pr(&mut self, url: String) {
        let epoch = self.next_epoch;
        self.next_epoch += 1;
        let mut diff = DiffState::new(Vec::new());
        diff.set_mode(self.settings.diff_mode());
        let (drafts, notice) = match crate::drafts::load(&url) {
            Ok(drafts) => (drafts, None),
            Err(e) => (Vec::new(), Some((false, format!("Could not load review drafts: {e}")))),
        };
        let mut pr = PrView {
            source: None,
            epoch,
            url: url.clone(),
            tab: PrTab::Changes,
            core: Load::Loading,
            extras: Load::Loading,
            detail: Load::Loading,
            stale: 0,
            scope: None,
            mode: ViewMode::Original,
            commit_diffs: HashMap::new(),
            scope_loading: false,
            reading: Load::Idle,
            reading_open: true,
            diff,
            files: FileTree::new().build(Vec::<(String, Change)>::new()),
            file_filter: TextEdit::default(),
            review_cursor: None,
            progress: crate::progress::Progress::load(&url),
            file_count: 0,
            show_tree: true,
            show_comments: !self.settings.hide_diff_comments,
            selection: None,
            composer: None,
            inline_ask: None,
            reply: None,
            drafts,
            sending_review: false,
            review_body: TextEdit::new(""),
            pending: Vec::new(),
            next_pending: 1,
            approve_open: false,
            optimistic_approved: false,
            optimistic_draft: None,
            conversation: TextEdit::new(""),
            chat: Chat::new(),
            hidden_ai: Vec::new(),
            pending_writes: 0,
            outbox: Default::default(),
            notice,
            merge_busy: false,
            open_select: None,
            client_id: uuid(),
            heads: HashMap::new(),
            heads_asked: Default::default(),
            heads_inflight: 0,
            find: None,
        };
        // Show what was cached at once (only successes are cached); the fetches below replace it.
        self.cache.opened(&url);
        let mut seeded = [false; 3];
        if let Some(e) = self.cache.get(&url) {
            if let Some(x) = e.extras.clone() {
                pr.extras = Load::Ready(x);
                seeded[PrExtras::IDX] = true;
            }
            if let Some(d) = e.detail.clone() {
                pr.detail = Load::Ready(d);
                seeded[PrDetail::IDX] = true;
            }
            if let Some(c) = e.core.clone() {
                pr.core = Load::Ready(c.clone());
                pr.set_files(parse(&c.diff));
                seeded[<Arc<PrCore>>::IDX] = true;
            }
            pr.sync_annotations();
        }
        self.pr = Some(pr);
        let begun = [self.fetch_core(&url, Policy::Open), self.fetch_extras(&url, Policy::Open), self.fetch_detail(&url, Policy::Open, false)];
        if let Some(pr) = self.pr.as_mut() {
            for (i, b) in begun.iter().enumerate() {
                if seeded[i] && *b != Begin::Fresh {
                    pr.stale |= 1 << i;
                }
            }
        }
        self.persist_soon();
        self.start_session();
        self.heartbeat_loop();
        self.fill_heads();
    }

    pub fn refresh_extras(&mut self) {
        let Some(url) = self.pr.as_ref().map(|p| p.url.clone()) else { return };
        self.fetch_extras(&url, Policy::Force);
    }

    pub fn refresh_detail(&mut self) {
        let Some(url) = self.pr.as_ref().map(|p| p.url.clone()) else { return };
        self.fetch_detail(&url, Policy::Force, false);
    }

    pub fn refresh_pr(&mut self) {
        let Some(url) = self.pr.as_ref().map(|p| p.url.clone()) else { return };
        self.fetch_detail(&url, Policy::Force, true);
        self.fetch_core(&url, Policy::Force);
        self.fetch_extras(&url, Policy::Force);
    }

    // --- PR data: cache, refetch, prefetch -------------------------------------------------

    /// Fetches one part of a PR into the cache (or joins/skips per `policy`). The response is
    /// applied to the view only while that PR is open and only if no newer response has landed.
    fn fetch<T: Part + Send + 'static>(
        &mut self,
        url: &str,
        policy: Policy,
        name: &str,
        work: impl FnOnce(&Api, &str) -> ApiResult<T> + Send + 'static,
        apply: fn(&mut PrView, Result<T, String>, &mut Tx),
    ) -> Begin {
        // Without a server nothing would land, and a request counted in flight would be joined.
        if self.api.is_none() {
            return Begin::Fresh;
        }
        let begin = self.cache.begin::<T>(url, policy, Instant::now());
        let Begin::Started(seq) = begin else { return begin };
        let (u, u2) = (url.to_owned(), url.to_owned());
        let prefetch = policy == Policy::Prefetch;
        self.bg(name, move |api| work(api, &u), move |s, r, tx| {
            let open = s.pr.as_ref().map(|p| p.url.clone());
            let landed = s.cache.land::<T>(&u2, seq, &r, Instant::now(), open.as_deref());
            if T::IDX != <Arc<PrCore>>::IDX && landed.newest && r.is_ok() && s.cache.is_opened(&u2) {
                s.persist_soon();
            }
            if prefetch && let Some(n) = s.cache.prefetching.get_mut(&u2) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    s.cache.prefetching.remove(&u2);
                }
            }
            let mut changed = false;
            if let Some(pr) = s.pr_by_url(&u2) {
                if landed.idle && pr.stale & (1 << T::IDX) != 0 {
                    pr.stale &= !(1 << T::IDX);
                    changed = true;
                }
                if landed.newest {
                    apply(pr, r, tx);
                    changed = true;
                }
            }
            if changed && T::IDX == <Arc<PrCore>>::IDX && s.pr.as_ref().is_some_and(|p| p.url == u2) {
                s.fill_heads();
            }
            s.pump_prefetch();
            changed
        });
        begin
    }

    fn fetch_core(&mut self, url: &str, policy: Policy) -> Begin {
        self.fetch(url, policy, "pr.core", |api, u| api.query::<PrCore>("pr.core", json!({ "url": u })).map(Arc::new), PrView::apply_core)
    }

    fn fetch_extras(&mut self, url: &str, policy: Policy) -> Begin {
        self.fetch(url, policy, "pr.extras", |api, u| api.query::<PrExtras>("pr.extras", json!({ "url": u })), PrView::apply_extras)
    }

    /// `refresh` asks the server to bypass its own cache (`prDetail.refresh`).
    fn fetch_detail(&mut self, url: &str, policy: Policy, refresh: bool) -> Begin {
        let name = if refresh { "prDetail.refresh" } else { "prDetail" };
        self.fetch(
            url,
            policy,
            name,
            move |api, u| if refresh { api.mutate::<PrDetail>("prDetail.refresh", json!({ "url": u })) } else { api.query::<PrDetail>("prDetail.get", json!({ "url": u })) },
            PrView::apply_detail,
        )
    }

    /// Starts loading a PR the user is likely to open (hover, keyboard selection, list warm-up).
    /// `front` puts direct intent ahead of warm-up. Recently fetched parts are skipped.
    pub fn prefetch(&mut self, url: &str, front: bool) {
        if self.api.is_none() {
            return;
        }
        let url = canonical_pr_url(url);
        if parse_pr_url(&url).is_none() || self.pr.as_ref().is_some_and(|p| p.url == url) {
            return;
        }
        let now = Instant::now();
        let c = &self.cache;
        if !(c.wants::<Arc<PrCore>>(&url, Policy::Prefetch, now) || c.wants::<PrExtras>(&url, Policy::Prefetch, now) || c.wants::<PrDetail>(&url, Policy::Prefetch, now)) {
            return;
        }
        self.cache.enqueue(url, front);
        self.pump_prefetch();
    }

    /// Starts queued prefetches, a few PRs at a time, and none while the open PR is still
    /// loading its first data, so prefetching never delays the PR on screen.
    fn pump_prefetch(&mut self) {
        if self.pr.as_ref().is_some_and(|p| p.core.is_loading() || p.extras.is_loading() || p.detail.is_loading()) {
            return;
        }
        while self.cache.prefetching.len() < cache::PREFETCH_PRS {
            let Some(url) = self.cache.queue.pop_front() else { break };
            if self.pr.as_ref().is_some_and(|p| p.url == url) {
                continue;
            }
            let begun = [self.fetch_core(&url, Policy::Prefetch), self.fetch_extras(&url, Policy::Prefetch), self.fetch_detail(&url, Policy::Prefetch, false)];
            let n = begun.iter().filter(|b| matches!(b, Begin::Started(_))).count() as u8;
            if n > 0 {
                self.cache.prefetching.insert(url, n);
            }
        }
    }

    fn saved_tabs(&self) -> cache::SavedTabs {
        cache::SavedTabs {
            tabs: self.tabs.iter().map(|t| cache::SavedTab { url: t.url.clone(), preview: t.preview }).collect(),
            active: self.pr.as_ref().map(|p| p.url.clone()),
        }
    }

    /// Writes the PR list and recently opened PRs to disk a moment from now (coalesced), off the UI thread.
    pub fn persist_soon(&mut self) {
        if self.persist_scheduled {
            return;
        }
        self.persist_scheduled = true;
        let h = self.handle.clone();
        let _ = rune::task::spawn_after("persist-wait", std::time::Duration::from_secs(2), move || {
            h.update_if(|s, _| {
                s.persist_scheduled = false;
                s.persist_generation += 1;
                let snap = cache::Snapshot { generation: s.persist_generation, list: s.prs.ready().cloned(), prs: s.cache.snapshot() };
                let tabs = s.saved_tabs();
                let _ = rune::task::spawn("persist", move || {
                    if let Err(e) = cache::save(&crate::sidecar::data_dir(), snap) {
                        eprintln!("better-review: could not save the PR cache: {e}");
                    }
                    if let Err(e) = cache::save_tabs(&crate::sidecar::data_dir(), &tabs) {
                        eprintln!("better-review: could not save the open tabs: {e}");
                    }
                });
                false
            });
        });
    }

    /// Keeps a visible-client lease on the GitHub outbox for this PR while it is open.
    fn heartbeat_loop(&mut self) {
        self.refresh_outbox();
        let Some(pr) = self.pr.as_ref() else { return };
        let Some(scope) = pr.scope_json() else { return };
        let epoch = pr.epoch;
        let client = pr.client_id.clone();
        let Some(api) = self.api.clone() else { return };
        let handle = self.handle.clone();
        let _ = rune::task::spawn_after("heartbeat", std::time::Duration::from_secs(0), move || {
            let _ = api.mutate::<Value>("githubOutbox.heartbeat", json!({ "clientId": client, "scope": scope, "visible": true }));
            handle.update_if(move |s, _| {
                if s.pr.as_ref().is_some_and(|p| p.epoch == epoch) {
                    let h = s.handle.clone();
                    let _ = rune::task::spawn_after("heartbeat-wait", std::time::Duration::from_secs(10), move || {
                        h.update_if(move |s, _| {
                            if s.pr.as_ref().is_some_and(|p| p.epoch == epoch) {
                                s.heartbeat_loop();
                            }
                            false
                        });
                    });
                }
                false
            });
        });
    }

    /// Fetches the head text of the files shown (a few at a time), then lets their unchanged
    /// lines expand all at once, so the diff is rebuilt one time.
    pub fn fill_heads(&mut self) {
        const AT_ONCE: usize = 4;
        const MOST: usize = 150;
        let Some(pr) = self.pr.as_mut() else { return };
        if !pr.shows_head() {
            return;
        }
        let Some(sha) = pr.head_sha() else { return };
        let todo: Vec<(String, Option<String>)> = pr
            .diff
            .files()
            .iter()
            .filter(|f| crate::expand::wants_text(f) && !should_collapse(f) && !pr.heads.contains_key(f.path()) && !pr.heads_asked.contains(f.path()))
            .take(AT_ONCE.saturating_sub(pr.heads_inflight))
            .take(MOST.saturating_sub(pr.heads_asked.len()))
            .map(|f| (f.path().to_owned(), f.old_path.clone().filter(|o| o != f.path())))
            .collect();
        if todo.is_empty() {
            if pr.heads_inflight == 0 {
                pr.use_heads();
            }
            return;
        }
        let (epoch, url) = (pr.epoch, pr.url.clone());
        for (path, _) in &todo {
            pr.heads_asked.insert(path.clone());
            pr.heads_inflight += 1;
        }
        for (path, prev) in todo {
            let (url, sha) = (url.clone(), sha.clone());
            self.bg(
                "pr.fileContent",
                {
                    let path = path.clone();
                    move |api| {
                        let mut input = json!({ "url": url, "path": path });
                        if let Some(prev) = prev {
                            input["prevPath"] = json!(prev);
                        }
                        api.query::<Value>("pr.fileContent", input)
                    }
                },
                move |s, r, _| {
                    let Some(pr) = s.pr_by_epoch(epoch) else { return false };
                    pr.heads_inflight = pr.heads_inflight.saturating_sub(1);
                    if let Ok(v) = r
                        && v.get("headSha").and_then(Value::as_str) == Some(sha.as_str())
                        && pr.head_sha().as_deref() == Some(sha.as_str())
                        && let Some(text) = v.get("newContent").and_then(Value::as_str)
                    {
                        pr.heads.insert(path, Arc::from(text));
                    }
                    let before = pr.diff.files().iter().filter(|f| f.expandable()).count();
                    // A background tab carries on when it is shown again.
                    if s.pr.as_ref().is_none_or(|p| p.epoch != epoch) {
                        return false;
                    }
                    s.fill_heads();
                    s.pr.as_ref().is_some_and(|p| p.diff.files().iter().filter(|f| f.expandable()).count() != before)
                },
            );
        }
    }

    pub fn set_scope(&mut self, scope: Option<String>) {
        let Some(pr) = self.pr.as_mut() else { return };
        if pr.scope == scope {
            return;
        }
        pr.scope = scope.clone();
        pr.reading = Load::Idle;
        pr.composer = None;
        pr.selection = None;
        if pr.mode == ViewMode::Reading {
            self.load_reading(false);
            return;
        }
        self.show_scope_diff();
        self.start_session();
    }

    fn show_scope_diff(&mut self) {
        let Some(pr) = self.pr.as_mut() else { return };
        match pr.scope.clone() {
            None => {
                if let Some(diff) = pr.core.ready().map(|c| c.diff.clone()) {
                    pr.set_files(parse(&diff));
                }
                self.fill_heads();
            }
            Some(sha) => {
                if let Some(diff) = pr.commit_diffs.get(&sha) {
                    let files = parse(diff);
                    pr.set_files(files);
                    return;
                }
                pr.scope_loading = true;
                let url = pr.url.clone();
                self.bg_pr(
                    "pr.commitDiff",
                    move |api| {
                        let r = api.query::<Value>("pr.commitDiff", json!({ "url": url, "sha": sha }));
                        r.map(|v| (sha, v.get("diff").and_then(Value::as_str).unwrap_or_default().to_owned()))
                    },
                    |pr, r, _| {
                        pr.scope_loading = false;
                        match r {
                            Ok((sha, diff)) => {
                                if pr.scope.as_deref() == Some(sha.as_str()) {
                                    pr.set_files(parse(&diff));
                                }
                                pr.commit_diffs.insert(sha, diff);
                            }
                            Err(e) => pr.notice = Some((false, e)),
                        }
                        true
                    },
                );
            }
        }
    }

    pub fn set_mode(&mut self, mode: ViewMode) {
        let Some(pr) = self.pr.as_mut() else { return };
        if pr.mode == mode {
            return;
        }
        pr.mode = mode;
        match mode {
            ViewMode::Original => self.show_scope_diff(),
            ViewMode::Reading => {
                if let Some(r) = pr.reading.ready() {
                    let files = parse(&r.smart_diff);
                    pr.set_files(files);
                } else if !pr.reading.is_loading() {
                    self.load_reading(false);
                }
            }
        }
    }

    pub fn load_reading(&mut self, force: bool) {
        let Some(pr) = self.pr.as_mut() else { return };
        pr.reading = Load::Loading;
        let url = pr.url.clone();
        let sha = pr.scope.clone();
        self.bg_pr(
            "pr.readingDiff",
            move |api| {
                let mut input = json!({ "url": url });
                if let Some(sha) = sha {
                    input["sha"] = json!(sha);
                }
                if force {
                    input["force"] = json!(true);
                }
                api.mutate::<ReadingDiff>("pr.readingDiff", input)
            },
            |pr, r, _| {
                match r {
                    Ok(r) => {
                        if pr.mode == ViewMode::Reading {
                            pr.set_files(parse(&r.smart_diff));
                        }
                        pr.reading = Load::Ready(r);
                    }
                    Err(e) => pr.reading = Load::Failed(e),
                }
                true
            },
        );
    }

    // --- AI review session -----------------------------------------------------------------

    pub fn start_session(&mut self) {
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(input) = pr.session_input() else {
            // Core not loaded yet; retried once it is.
            let epoch = pr.epoch;
            let h = self.handle.clone();
            let _ = rune::task::spawn_after("session-retry", std::time::Duration::from_millis(400), move || {
                h.update_if(move |s, _| {
                    if s.pr.as_ref().is_some_and(|p| p.epoch == epoch && !matches!(p.core, Load::Failed(_))) {
                        s.start_session();
                    }
                    false
                });
            });
            return;
        };
        pr.chat = Chat::new();
        pr.chat.starting = true;
        self.bg_pr(
            "prReview.getOrCreateSession",
            move |api| api.mutate::<SessionPayload>("prReview.getOrCreateSession", input),
            |pr, r, _| {
                pr.chat.starting = false;
                match r {
                    Ok(p) => { pr.chat.revision = p.session_head_sha.or(p.head_sha); pr.chat.session_id = Some(p.session.id); },
                    Err(e) => pr.chat.error = Some(e),
                }
                true
            },
        );
        self.follow_when_ready();
    }

    fn follow_when_ready(&mut self) {
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(session) = pr.chat.session_id.clone() else {
            if pr.chat.starting {
                let epoch = pr.epoch;
                let h = self.handle.clone();
                let _ = rune::task::spawn_after("follow-retry", std::time::Duration::from_millis(250), move || {
                    h.update_if(move |s, _| {
                        if s.pr.as_ref().is_some_and(|p| p.epoch == epoch) {
                            s.follow_when_ready();
                        }
                        false
                    });
                });
            }
            return;
        };
        if pr.chat.stop.is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        pr.chat.stop = Some(stop.clone());
        let epoch = pr.epoch;
        let Some(api) = self.api.clone() else { return };
        let (h1, h2) = (self.handle.clone(), self.handle.clone());
        let sid = session.clone();
        let _ = std::thread::Builder::new().name("review-events".into()).spawn(move || {
            api.follow_review(
                &sid,
                stop,
                move |snap| {
                    let render = ChatRender::from_snapshot(&snap);
                    let sid = snap.session_id.clone();
                    h1.update_if(move |s, _| {
                        // The stream runs on while its tab is in the background.
                        let shown = s.pr.as_ref().is_some_and(|p| p.epoch == epoch);
                        let Some(pr) = s.pr_by_epoch(epoch).filter(|pr| pr.chat.session_id.as_deref() == Some(sid.as_str())) else {
                            return false;
                        };
                        let was_running = pr.chat.render.as_ref().is_some_and(|r| r.running);
                        let url = pr.url.clone();
                        let title = pr.core.ready().map(|c| format!("{}#{}", c.info.repo, c.info.number())).unwrap_or_else(|| url.clone());
                        crate::desktop::chat_settled(s, was_running, &render, &url, &title, shown);
                        // A review started or ended in the chat: update the PR list's badge.
                        if was_running != render.running {
                            crate::desktop::load_ai_statuses(s, vec![url.clone()], true);
                            if was_running && !shown && let Some(t) = s.tabs.iter_mut().find(|t| t.url == url) {
                                t.unread = true;
                            }
                        }
                        let Some(pr) = s.pr_by_epoch(epoch) else { return false };
                        let users = render.messages.iter().filter(|m| m.user).count();
                        if pr.chat.sending.as_ref().is_some_and(|(_, before)| users > *before) {
                            pr.chat.sending = None;
                        }
                        pr.chat.render = Some(render);
                        pr.chat.version += 1;
                        pr.sync_annotations();
                        true
                    });
                },
                move |status| {
                    h2.update_if(move |s, _| match s.pr_by_epoch(epoch) {
                        Some(pr) => {
                            pr.chat.status = status;
                            true
                        }
                        None => false,
                    });
                },
            );
        });
        self.poll_checkout(session);
    }

    fn poll_checkout(&mut self, session: String) {
        let sid = session.clone();
        self.bg_pr(
            "checkoutStatus",
            move |api| api.query::<CheckoutStatus>("prReview.checkoutStatus", json!({ "sessionId": sid })),
            move |pr, r, _| {
                let state = r.map(|c| c.state).unwrap_or_default();
                let done = state.is_empty() || state == "ready" || state == "failed" || state == "error";
                pr.chat.checkout = state;
                if !done {
                    let epoch = pr.epoch;
                    pr.after(1500, move |s| {
                        if s.pr.as_ref().is_some_and(|p| p.epoch == epoch) {
                            s.poll_checkout(session);
                        }
                    });
                }
                true
            },
        );
    }

    pub fn model_intent(&self) -> Option<Value> {
        let m = self.model.as_ref()?;
        Some(json!({
            "providerId": m.provider_id,
            "modelId": m.model_id,
            "variant": m.variant,
            "thinkingLevel": if m.reasoning { self.thinking.as_str() } else { "off" },
        }))
    }

    pub fn send_chat(&mut self, body: String) {
        self.keep_tab();
        let model = self.model_intent();
        let Some(pr) = self.pr.as_mut() else { return };
        let body = body.trim().to_owned();
        if body.is_empty() {
            return;
        }
        let Some(session) = pr.chat.session_id.clone() else {
            pr.chat.error = Some("The review session is still starting.".into());
            return;
        };
        pr.chat.error = None;
        pr.chat.notice = None;
        pr.chat.input = TextEdit::new("");
        let users = pr.chat.render.as_ref().map_or(0, |r| r.messages.iter().filter(|m| m.user).count());
        pr.chat.sending = Some((body.clone(), users));
        pr.chat.version += 1;
        let id = uuid();
        self.bg_pr("review.send", move |api| api.review_send(&session, &body, &id, model), |pr, r, _| {
            if let Err(e) = r {
                // Put the text back so nothing is lost.
                if let Some((text, _)) = pr.chat.sending.take() {
                    if pr.chat.input.text.trim().is_empty() {
                        pr.chat.input = TextEdit::new(&text);
                    }
                }
                pr.chat.error = Some(e);
            }
            pr.chat.version += 1;
            true
        });
    }

    pub fn start_review(&mut self, prompt: &str) {
        let prompt = crate::prompts::with_ste(prompt, self.ste100);
        self.send_chat(prompt);
    }

    /// Fetches the PR's new commits into this review session; the server then continues the
    /// review in the same conversation (rechecking earlier findings).
    pub fn pull_latest(&mut self) {
        self.keep_tab();
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(session) = pr.chat.session_id.clone() else { return };
        if pr.chat.pulling || pr.scope.is_some() {
            return;
        }
        pr.chat.pulling = true;
        pr.chat.notice = None;
        pr.chat.error = None;
        let url = pr.url.clone();
        self.bg_pr(
            "prReview.pullLatest",
            move |api| api.mutate::<Value>("prReview.pullLatest", json!({ "prUrl": url, "sessionId": session })),
            |pr, r, _| {
                pr.chat.pulling = false;
                match r {
                    Ok(v) => {
                        pr.chat.revision = v["headSha"].as_str().map(str::to_owned);
                        pr.sync_annotations();
                        let sha: String = v["headSha"].as_str().unwrap_or("").chars().take(7).collect();
                        if v["changed"].as_bool() == Some(true) {
                            pr.chat.notice = Some(format!("Updated to {sha}. Continuing the review in this conversation."));
                            // The diff on screen is still the old revision.
                            let epoch = pr.epoch;
                            pr.after(0, move |s| {
                                if s.pr.as_ref().is_some_and(|p| p.epoch == epoch) { s.refresh_pr(); }
                            });
                        } else {
                            pr.chat.notice = Some(format!("Up to date at {sha}. Run a review again to recheck this revision."));
                        }
                    }
                    Err(e) => pr.chat.error = Some(e),
                }
                true
            },
        );
    }

    /// The assistant's replies as plain text, with the findings still shown in the diff.
    pub fn feedback_text(&self) -> String {
        let Some(pr) = self.pr.as_ref() else { return String::new() };
        let Some(r) = pr.chat.render.as_ref() else { return String::new() };
        let mut parts: Vec<String> = Vec::new();
        for m in r.messages.iter().filter(|m| !m.user) {
            let text: Vec<&str> = m.parts.iter().filter_map(|p| match p { ChatPart::Markdown(t) => Some(t.trim()), _ => None }).filter(|t| !t.is_empty()).collect();
            if !text.is_empty() {
                parts.push(text.join("\n\n"));
            }
        }
        let findings: Vec<String> = pr.ai_annotations().iter().map(|a| format!("[{}] {}:{} - {}", a.severity.label().to_uppercase(), a.file, a.line, a.message.trim())).collect();
        if !findings.is_empty() {
            parts.push(format!("Findings:\n{}", findings.join("\n")));
        }
        parts.join("\n\n---\n\n")
    }

    pub fn abort_chat(&mut self) {
        let Some(session) = self.pr.as_ref().and_then(|p| p.chat.session_id.clone()) else { return };
        self.bg_pr("review.abort", move |api| api.review_abort(&session), |_, _, _| false);
    }

    pub fn compact_chat(&mut self) {
        let Some(session) = self.pr.as_ref().and_then(|p| p.chat.session_id.clone()) else { return };
        self.bg_pr("review.compact", move |api| api.review_compact(&session), |pr, r, _| {
            if let Err(e) = r {
                pr.chat.error = Some(e);
            }
            true
        });
    }

    pub fn new_session(&mut self) {
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(input) = pr.session_input() else { return };
        pr.chat = Chat::new();
        pr.chat.starting = true;
        self.bg_pr("prReview.create", move |api| api.mutate::<SessionPayload>("prReview.create", input), |pr, r, _| {
            pr.chat.starting = false;
            match r {
                Ok(p) => { pr.chat.revision = p.session_head_sha.or(p.head_sha); pr.chat.session_id = Some(p.session.id); },
                Err(e) => pr.chat.error = Some(e),
            }
            true
        });
        self.follow_when_ready();
    }

    fn accept_model(&mut self, model: ModelInfo) {
        self.thinking = model.thinking_level.clone().unwrap_or_else(|| "off".into());
        self.model = Some(model);
        self.model_error = None;
    }

    /// `models.setCurrent`, as the web picker does; the server answers with the resolved model.
    fn set_current(&mut self, input: Value) {
        self.model_busy = true;
        self.bg(
            "models.setCurrent",
            move |api| api.mutate::<SetModelResult>("models.setCurrent", input),
            |s, r, _| {
                s.model_busy = false;
                match r {
                    Ok(SetModelResult { model: Some(m) }) => s.accept_model(m),
                    Ok(_) => {}
                    Err(e) => s.model_error = Some(e),
                }
                true
            },
        );
    }

    pub fn choose_model(&mut self, model: &ModelInfo) {
        let thinking = self.model.as_ref().and_then(|m| m.thinking_level.clone());
        self.model_picker = false;
        self.set_current(json!({ "providerId": model.provider_id, "modelId": model.model_id, "thinkingLevel": thinking }));
    }

    pub fn choose_variant(&mut self, variant: Option<String>) {
        let Some(m) = self.model.clone() else { return };
        self.set_current(json!({ "providerId": m.provider_id, "modelId": m.model_id, "variant": variant, "thinkingLevel": m.thinking_level }));
    }

    pub fn choose_thinking(&mut self, level: String) {
        let Some(m) = self.model.clone() else { return };
        self.thinking = level.clone();
        self.set_current(json!({ "providerId": m.provider_id, "modelId": m.model_id, "variant": m.variant, "thinkingLevel": level }));
    }

    pub fn toggle_model_picker(&mut self) {
        self.model_picker = !self.model_picker;
        if self.model_picker {
            let mut q = TextEdit::new("");
            q.focused = true;
            self.model_query = q;
            self.search_models();
        }
    }

    /// Server-side search over every provider's catalog (connected providers first, top 50).
    pub fn search_models(&mut self) {
        self.model_seq += 1;
        let seq = self.model_seq;
        let q = self.model_query.text.trim().to_owned();
        self.bg("models.search", move |api| api.query::<ModelList>("models.search", json!({ "q": q })), move |s, r, _| {
            if s.model_seq != seq {
                return false;
            }
            if let Ok(list) = r {
                s.models = list.models;
                s.connected_providers = list.connected_providers_count;
            }
            true
        });
    }

    // --- GitHub writes (durable outbox) ---------------------------------------------------

    /// The GitHub account writes go out as. The server resolves it in the background shortly
    /// after it starts (via `gh`), so keep asking until it knows: every few seconds at first,
    /// then every 30 s.
    fn load_identity(&self, attempt: u32) {
        self.bg(
            "identity",
            move |api| {
                if attempt > 0 {
                    std::thread::sleep(std::time::Duration::from_secs(if attempt < 20 { 3 } else { 30 }));
                }
                api.query::<Identity>("githubOutbox.identity", Value::Null)
            },
            move |s, r, _| {
                s.actor = r.ok().and_then(|i| i.actor);
                if s.actor.is_none() {
                    s.load_identity(attempt + 1);
                }
                true
            },
        );
    }

    /// A GitHub write through the server's durable outbox; `done` gets the outcome.
    pub fn github_write_with(&mut self, action: Value, done: impl FnOnce(&mut PrView, Result<(), String>) + Send + 'static) {
        self.github_write_op(uuid(), action, done);
    }

    /// Like `github_write_with`, with the caller's operation id (the server tags comments it
    /// posts with `<!-- better-review:op:{id} -->`).
    pub fn github_write_op(&mut self, op: String, action: Value, done: impl FnOnce(&mut PrView, Result<(), String>) + Send + 'static) {
        self.keep_tab();
        let Some(actor) = self.actor.clone() else {
            // Identity can arrive after the user has switched tabs.
            let Some(epoch) = self.pr.as_ref().map(|pr| pr.epoch) else { return };
            self.bg(
                "identity-now",
                |api| api.query::<Identity>("githubOutbox.identity", Value::Null),
                move |s, r, _| {
                    if !s.pr.as_ref().is_some_and(|pr| pr.epoch == epoch) {
                        if let Some(pr) = s.pr_by_epoch(epoch) {
                            done(pr, Err("PR changed before GitHub identity was confirmed. Nothing was sent.".into()));
                        }
                        return true;
                    }
                    match r.ok().and_then(|i| i.actor) {
                        Some(a) => {
                            s.actor = Some(a);
                            s.github_write_op(op, action, done);
                        }
                        None => {
                            if let Some(pr) = s.pr.as_mut() {
                                done(pr, Err("Couldn't confirm your GitHub account yet, so nothing was sent. Check that `gh auth status` works in a terminal, then try again.".into()));
                            }
                        }
                    }
                    true
                },
            );
            return;
        };
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(scope) = pr.scope_json() else { return };
        pr.pending_writes += 1;
        let command = json!({
            "operationId": op,
            "scope": scope,
            "expectedActor": actor,
            "action": action,
            "dependencies": [],
        });
        let epoch = pr.epoch;
        let handle = self.handle.clone();
        self.bg_pr(
            "githubOutbox.enqueue",
            move |api| {
                let receipt = api.mutate::<OutboxReceipt>("githubOutbox.enqueue", command)?;
                let Some(operation) = receipt.operation else {
                    return Err(receipt.error.map(|e| e.message).unwrap_or_else(|| "GitHub rejected the change".into()));
                };
                // A duplicate receipt can refer to an earlier operation with the same content.
                let id = operation.command.operation_id;
                for i in 0..45u64 {
                    std::thread::sleep(std::time::Duration::from_millis((150 + i * 150).min(750)));
                    let Ok(snapshot) = api.query::<crate::outbox::Snapshot>("githubOutbox.snapshot", &scope) else { break };
                    let outcome = snapshot.outcome(&id);
                    handle.update_if(move |s, _| s.pr_by_epoch(epoch).is_some_and(|pr| pr.update_outbox(Ok(snapshot))));
                    if let Some(result) = outcome {
                        return Ok((id, result));
                    }
                }
                Ok((id, Err("Delivery pending. Check the GitHub outbox.".into())))
            },
            move |pr, r: ApiResult<(String, ApiResult<()>)>, _| {
                pr.pending_writes = pr.pending_writes.saturating_sub(1);
                let result = r.and_then(|(id, result)| {
                    if let Some(pc) = pr.pending.iter_mut().find(|pc| pc.op == op) {
                        pc.op = id;
                    }
                    result
                });
                done(pr, result);
                true
            },
        );
        self.after_write();
    }

    pub(crate) fn after_write(&mut self) {
        let Some(epoch) = self.pr.as_ref().map(|p| p.epoch) else { return };
        let h = self.handle.clone();
        // Refresh comments once the write has had time to land.
        for delay in [2500u64, 8000] {
            let h = h.clone();
            let _ = rune::task::spawn_after("after-write", std::time::Duration::from_millis(delay), move || {
                h.update_if(move |s, _| {
                    if s.pr.as_ref().is_some_and(|p| p.epoch == epoch) {
                        s.refresh_extras();
                        s.refresh_outbox();
                    }
                    false
                });
            });
        }
    }

    pub fn submit_composer(&mut self) {
        if self.pr.as_ref().and_then(|p| p.composer.as_ref()).is_some_and(|c| c.draft_index.is_some()) {
            self.save_draft();
            return;
        }
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(c) = pr.composer.as_ref() else { return };
        let body = c.edit.text.trim().to_owned();
        if body.is_empty() {
            return;
        }
        let Some(head) = pr.head_sha() else { return };
        let side = |s: Side| if s == Side::Old { "LEFT" } else { "RIGHT" };
        let mut anchor = json!({ "path": c.path, "side": side(c.range.end.side), "line": c.range.end.line });
        if c.range.start != c.range.end && c.range.start.side == c.range.end.side {
            anchor["startLine"] = json!(c.range.start.line.min(c.range.end.line));
            anchor["startSide"] = json!(side(c.range.start.side));
            anchor["line"] = json!(c.range.start.line.max(c.range.end.line));
        }
        let action = json!({ "kind": "inline-comment", "expectedHeadSha": head, "anchor": anchor, "body": body });
        let target = PendingTarget::Inline(c.range, c.path.clone());
        pr.composer = None;
        self.post_comment(target, body, action);
    }

    pub fn submit_reply(&mut self) {
        let Some(pr) = self.pr.as_mut() else { return };
        let Some((id, edit)) = pr.reply.as_ref() else { return };
        let (id, body) = (*id, edit.text.trim().to_owned());
        if body.is_empty() {
            return;
        }
        let action = json!({ "kind": "reply", "target": { "source": "remote", "kind": "review-comment", "id": id }, "body": body });
        pr.reply = None;
        self.post_comment(PendingTarget::Reply(id), body, action);
    }

    pub fn submit_conversation(&mut self) {
        let Some(pr) = self.pr.as_mut() else { return };
        let body = pr.conversation.text.trim().to_owned();
        if body.is_empty() {
            return;
        }
        pr.conversation = TextEdit::new("");
        self.post_comment(PendingTarget::Issue, body.clone(), json!({ "kind": "issue-comment", "body": body }));
    }

    /// Shows the comment right away (marked as sending) and sends it.
    fn post_comment(&mut self, target: PendingTarget, body: String, action: Value) {
        let author = self.actor.as_ref().map(|a| a.login.clone()).or_else(|| self.user.clone()).unwrap_or_else(|| "You".into());
        let Some(pr) = self.pr.as_mut() else { return };
        let id = pr.next_pending;
        pr.next_pending += 1;
        pr.pending.push(PendingComment { id, target, author, body, action, op: String::new(), sent_at: None, error: None });
        pr.sync_annotations();
        self.send_pending(id);
    }

    pub fn send_pending(&mut self, id: u64) {
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(pc) = pr.pending.iter_mut().find(|p| p.id == id) else { return };
        if pr.outbox.snapshot.find(&pc.op).is_some() {
            let op = pc.op.clone();
            pr.outbox.open = true;
            self.retry_outbox(op);
            return;
        }
        pc.error = None;
        pc.sent_at = None;
        if pc.op.is_empty() { pc.op = uuid(); }
        let (op, action) = (pc.op.clone(), pc.action.clone());
        self.github_write_op(op, action, move |pr, r| {
            let ok = r.is_ok();
            if let Some(pc) = pr.pending.iter_mut().find(|p| p.id == id) {
                match r {
                    Ok(()) => pc.sent_at = Some(std::time::Instant::now()),
                    Err(e) => pc.error = Some(e),
                }
            }
            // Fetch GitHub's copy now, so the placeholder hands over to it.
            if let (true, Some(h)) = (ok, HANDLE.get()) {
                h.update(|s, _| s.refresh_extras());
            }
        });
    }

    /// Takes a failed comment back into its editor.
    pub fn edit_pending(&mut self, id: u64) {
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(i) = pr.pending.iter().position(|p| p.id == id) else { return };
        let pc = pr.pending.remove(i);
        let mut edit = TextEdit::new(pc.body.clone());
        edit.set_caret(pc.body.len());
        edit.focused = true;
        match pc.target {
            PendingTarget::Inline(mut range, path) => {
                if let Some(i) = pr.diff.file_index(&path) { range.file = i; }
                pr.composer = Some(Composer { range, path, edit, draft_index: None });
            }
            PendingTarget::Reply(root) => pr.reply = Some((root, edit)),
            PendingTarget::Issue => pr.conversation = edit,
        }
        pr.sync_annotations();
    }

    pub fn discard_pending(&mut self, id: u64) {
        if let Some(pr) = self.pr.as_mut() {
            pr.pending.retain(|p| p.id != id);
            pr.sync_annotations();
        }
    }

    /// Resolves or unresolves a thread, showing the new state at once (reverted on failure).
    pub fn set_resolved(&mut self, root: u64, thread_id: String, resolved: bool) {
        let set = move |pr: &mut PrView, v: bool| {
            if let Load::Ready(x) = &mut pr.extras {
                if let Some(c) = x.comments.iter_mut().find(|c| c.id == root) {
                    c.is_resolved = Some(v);
                }
            }
        };
        let Some(pr) = self.pr.as_mut() else { return };
        set(pr, resolved);
        let kind = if resolved { "resolve-thread" } else { "unresolve-thread" };
        self.github_write_with(json!({ "kind": kind, "target": { "source": "remote", "kind": "thread", "nodeId": thread_id } }), move |pr, r| {
            if let Err(e) = r {
                set(pr, !resolved);
                pr.notice = Some((false, e));
            }
        });
    }

    /// Updates one PR in the sidebar list in place (before GitHub confirms the change).
    fn patch_listed(&mut self, url: &str, f: impl FnOnce(&mut SearchedPr)) {
        if let Load::Ready(list) = &mut self.prs {
            if let Some(item) = list.iter_mut().find(|l| l.url == url) {
                f(item);
                self.prs_version += 1;
            }
        }
    }

    /// Marks the PR ready for review (`draft: false`) or converts it back to a draft.
    pub fn set_draft(&mut self, draft: bool) {
        let Some(id) = self.pr.as_ref().and_then(|p| p.detail.ready()).and_then(|d| d.metadata.get()).map(|m| m.id.clone()) else { return };
        let url = self.pr.as_ref().map(|p| p.url.clone()).unwrap_or_default();
        if let Some(p) = self.pr.as_mut() {
            p.optimistic_draft = Some(draft);
        }
        self.patch_listed(&url, move |l| l.is_draft = draft);
        self.github_write_with(json!({ "kind": "set-draft", "pullRequestId": id, "draft": draft }), move |pr, r| match r {
            Ok(()) => flash(pr, if draft { "Converted to draft" } else { "Ready for review" }),
            Err(e) => {
                pr.optimistic_draft = None;
                pr.notice = Some((false, e));
                if let Some(h) = HANDLE.get() {
                    h.update(|s, _| s.load_prs(true));
                }
            }
        });
        let Some(epoch) = self.pr.as_ref().map(|p| p.epoch) else { return };
        let h = self.handle.clone();
        let _ = rune::task::spawn_after("after-draft", std::time::Duration::from_secs(4), move || {
            h.update_if(move |s, _| {
                if s.pr.as_ref().is_some_and(|p| p.epoch == epoch) {
                    s.refresh_detail();
                    s.load_prs(true);
                }
                false
            });
        });
    }

    pub fn save_draft(&mut self) {
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(c) = &pr.composer else { return };
        let Some(head) = pr.head_sha() else { return };
        if pr.sending_review || c.edit.text.trim().is_empty() { return }
        if !pr.tracking() || (pr.incremental() && c.range.end.side == Side::Old) {
            pr.notice = Some((false, "Use the full original diff to draft a review.".into()));
            return;
        }
        let draft = match crate::drafts::Draft::new(c.path.clone(), head, c.range, c.edit.text.trim().into()) {
            Ok(d) => d,
            Err(e) => { pr.notice = Some((false, e)); return }
        };
        let mut next = pr.drafts.clone();
        if let Some(i) = c.draft_index {
            next[i] = draft;
        } else {
            next.push(draft);
        }
        if pr.replace_drafts(next) {
            pr.composer = None;
            pr.sync_annotations();
        }
    }

    pub fn discard_draft(&mut self, i: usize) {
        let Some(pr) = self.pr.as_mut() else { return };
        if pr.sending_review || i >= pr.drafts.len() || pr.composer.as_ref().is_some_and(|c| c.draft_index.is_some()) { return }
        let mut next = pr.drafts.clone();
        next.remove(i);
        if pr.replace_drafts(next) { pr.sync_annotations() }
    }

    fn submit_batch(&mut self, head: String, kind: &str, body: String) {
        self.keep_tab();
        let Some(pr) = self.pr.as_mut() else { return };
        if pr.sending_review { return }
        if pr.composer.as_ref().is_some_and(|c| c.draft_index.is_some() || !c.edit.text.trim().is_empty()) {
            pr.notice = Some((false, "Save or cancel the open inline comment first.".into()));
            return;
        }
        let Some(actor) = self.actor.as_ref().map(|a| a.id) else {
            pr.notice = Some((false, "Waiting for GitHub account verification. Try again shortly.".into()));
            return;
        };
        let payload = match crate::drafts::review(&head, kind, &body, &pr.drafts) {
            Ok(payload) => payload,
            Err(e) => { pr.notice = Some((false, e)); return }
        };
        let epoch = pr.epoch;
        let url = pr.url.clone();
        pr.sending_review = true;
        pr.notice = None;
        self.bg("submit-review", move |_| crate::drafts::submit(&url, actor, payload), move |s, result, _| {
            let Some(pr) = s.pr_by_epoch(epoch) else { return false };
            pr.sending_review = false;
            if let Err(e) = result {
                pr.notice = Some((false, e));
                return true;
            }
            if pr.review_body.text.trim() == body { pr.review_body = TextEdit::new("") }
            pr.drafts.clear();
            pr.record_submission(head);
            pr.sync_annotations();
            match crate::drafts::save(&pr.url, &[]) {
                Ok(()) => flash(pr, "Review sent"),
                Err(e) => pr.notice = Some((false, format!("Review sent, but local drafts may reappear. Do not resend. {e}"))),
            }
            let url = pr.url.clone();
            s.fetch_extras(&url, Policy::Force);
            s.fetch_detail(&url, Policy::Force, true);
            s.load_prs(true);
            true
        });
    }

    pub fn submit_review(&mut self, kind: &str) {
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(head) = pr.head_sha() else { return };
        let body = pr.review_body.text.trim().to_owned();
        if !pr.drafts.is_empty() {
            self.submit_batch(head, kind, body);
            return;
        }
        if kind != "approve" && body.is_empty() {
            pr.notice = Some((false, "Write a review summary first.".into()));
            return;
        }
        let approving = kind == "approve";
        if approving {
            pr.optimistic_approved = true;
            let url = pr.url.clone();
            self.patch_listed(&url, |l| l.my_review_state = Some("APPROVED".into()));
        }
        self.github_write_with(json!({ "kind": kind, "expectedHeadSha": head, "body": body }), move |pr, r| match r {
            Ok(()) => {
                flash(pr, if approving { "Approved" } else { "Review sent" });
                pr.record_submission(head);
                pr.review_body = TextEdit::new("");
            }
            Err(e) => {
                pr.optimistic_approved = false;
                pr.approve_open = approving && !pr.review_body.text.trim().is_empty();
                pr.notice = Some((false, e));
                if let Some(h) = HANDLE.get() {
                    h.update(|s, _| s.load_prs(true));
                }
            }
        });
        // Approval state lives in PR detail.
        let Some(epoch) = self.pr.as_ref().map(|p| p.epoch) else { return };
        let h = self.handle.clone();
        let _ = rune::task::spawn_after("after-review", std::time::Duration::from_secs(5), move || {
            h.update_if(move |s, _| {
                if s.pr.as_ref().is_some_and(|p| p.epoch == epoch) {
                    s.refresh_detail();
                }
                false
            });
        });
    }

    pub fn merge(&mut self, action: MergeAction) {
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(detail) = pr.detail.ready() else { return };
        let (Some(actor), Some(meta)) = (detail.actor.get().cloned(), detail.metadata.get()) else { return };
        let input = json!({
            "url": pr.url,
            "requestId": uuid(),
            "expectedActor": actor,
            "expectedHeadSha": meta.head.sha,
            "action": action,
        });
        pr.merge_busy = true;
        self.bg_pr("prDetail.merge", move |api| api.mutate::<MergeAttempt>("prDetail.merge", input), |pr, r, _| {
            pr.merge_busy = false;
            match r {
                Ok(a) => {
                    let msg = if a.message.is_empty() { a.status.clone() } else { a.message };
                    if a.status == "succeeded" { flash(pr, &msg) } else { pr.notice = Some((false, msg)) }
                }
                Err(e) => pr.notice = Some((false, e)),
            }
            true
        });
        let epoch = self.pr.as_ref().map(|p| p.epoch);
        let h = self.handle.clone();
        let _ = rune::task::spawn_after("after-merge", std::time::Duration::from_secs(4), move || {
            h.update_if(move |s, _| {
                if s.pr.as_ref().map(|p| p.epoch) == epoch {
                    s.refresh_detail();
                }
                false
            });
        });
    }

    /// Opens the inline "Ask AI" box under the selected lines.
    pub fn ask_inline(&mut self) {
        self.keep_tab();
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(sel) = pr.selection else { return };
        let path = pr.diff.files().get(sel.file).map(|f| f.path().to_owned()).unwrap_or_default();
        let code = pr.diff.selected_text().unwrap_or_default();
        let mut edit = TextEdit::new("");
        edit.focused = true;
        pr.inline_ask = Some(InlineAsk { range: sel, path, code, edit, question: None, submission_id: None, error: None });
        pr.sync_annotations();
    }

    /// Sends the inline question to the review session with the selected code as context.
    pub fn send_inline_ask(&mut self) {
        let model = self.model_intent();
        let Some(pr) = self.pr.as_mut() else { return };
        let Some(session) = pr.chat.session_id.clone() else {
            if let Some(a) = pr.inline_ask.as_mut() {
                a.error = Some("The review session is still starting.".into());
            }
            return;
        };
        let Some(a) = pr.inline_ask.as_mut() else { return };
        let question = a.edit.text.trim().to_owned();
        if question.is_empty() || a.question.is_some() {
            return;
        }
        let (lo, hi) = (a.range.start.line.min(a.range.end.line), a.range.start.line.max(a.range.end.line));
        let lines = if lo == hi { format!("line {lo}") } else { format!("lines {lo}–{hi}") };
        let lang = a.path.rsplit('.').next().unwrap_or("");
        let body = format!("About `{}` {lines}:\n\n```{lang}\n{}\n```\n\n{question}", a.path, a.code);
        a.question = Some(question);
        a.error = None;
        let id = uuid();
        self.bg_pr("review.send", move |api| api.review_send(&session, &body, &id, model), |pr, r, _| {
            if let Some(a) = pr.inline_ask.as_mut() {
                match r {
                    Ok(v) => a.submission_id = v.get("submissionId").and_then(Value::as_str).map(str::to_owned),
                    Err(e) => {
                        a.error = Some(e);
                        a.question = None;
                    }
                }
            }
            true
        });
    }

    /// Shows or hides the AI chat pane, remembering the choice for the next launch.
    pub fn toggle_ai(&mut self) {
        self.inspector.toggle();
        self.settings.hide_ai = !self.inspector.is_open();
        self.settings.save();
    }

    // --- comment feed ---------------------------------------------------------------------

    pub fn load_feed(&mut self, refresh: bool) {
        if !matches!(self.feed, Load::Ready(_)) {
            self.feed = Load::Loading;
        }
        let unread = self.feed_unread_only;
        self.bg(
            "feed",
            move |api| {
                if refresh {
                    let _ = api.mutate::<Value>("commentFeed.refresh", Value::Null);
                }
                api.query::<FeedList>("commentFeed.list", json!({ "unreadOnly": unread, "limit": 300 }))
            },
            |s, r, _| {
                s.inbox.version += 1;
                s.feed = match r {
                    Ok(f) => Load::Ready(f),
                    Err(e) => Load::Failed(e),
                };
                true
            },
        );
    }

    pub fn mark_feed_read(&mut self, ids: Vec<String>) {
        if let Load::Ready(feed) = &mut self.feed {
            for item in feed.items.iter_mut().filter(|i| ids.contains(&i.id)) {
                if item.read_at.is_none() {
                    item.read_at = Some("now".into());
                    feed.unread_count = feed.unread_count.saturating_sub(1);
                }
            }
        }
        self.bg("feed.read", move |api| api.mutate::<Value>("commentFeed.markRead", json!({ "ids": ids })), |_, _, _| false);
    }

    pub fn mark_all_feed_read(&mut self) {
        if let Load::Ready(feed) = &mut self.feed {
            for item in feed.items.iter_mut() {
                item.read_at.get_or_insert_with(|| "now".into());
            }
            feed.unread_count = 0;
        }
        self.bg("feed.readAll", |api| api.mutate::<Value>("commentFeed.markAllRead", Value::Null), |_, _, _| false);
    }
}

/// A failed fetch: data already on screen (cached, or from an earlier load) stays and the error
/// shows as the PR's notice; with nothing to show, the part fails as before.
fn fail<T>(slot: &mut Load<T>, notice: &mut Option<(bool, String)>, e: String) {
    if matches!(slot, Load::Ready(_)) {
        *notice = Some((false, e));
    } else {
        *slot = Load::Failed(e);
    }
}

impl PrView {
    fn apply_core(&mut self, r: Result<Arc<PrCore>, String>, tx: &mut Tx) {
        let core = match r {
            Ok(core) => core,
            Err(e) => return fail(&mut self.core, &mut self.notice, e),
        };
        tx.instant();
        let shown = self.core.ready();
        // Same revision: keep the diff state (scroll, selection, collapsed files, composer).
        let changed = shown.is_none_or(|c| c.head_sha != core.head_sha || c.diff != core.diff || c.comparison_base_sha != core.comparison_base_sha);
        if changed && shown.is_some() && self.composer.as_ref().is_some_and(|c| !c.edit.text.trim().is_empty()) {
            // Swapping the diff would drop the comment being written and move its lines; keep
            // the revision it is anchored to (the cache already has the new one).
            self.notice = Some((false, "This pull request changed while you were writing a comment. Send or cancel it, then press Refresh (⌘R) to load the latest changes.".into()));
            return;
        }
        if shown.is_some_and(|c| c.head_sha != core.head_sha) {
            self.heads.clear();
            self.heads_asked.clear();
        }
        self.core = Load::Ready(core.clone());
        if changed && self.tracking() {
            self.set_files(parse(&core.diff));
        }
    }

    fn apply_extras(&mut self, r: Result<PrExtras, String>, _: &mut Tx) {
        match r {
            Ok(x) => self.extras = Load::Ready(x),
            Err(e) => fail(&mut self.extras, &mut self.notice, e),
        }
        self.drop_landed_pending();
        self.sync_annotations();
    }

    fn apply_detail(&mut self, r: Result<PrDetail, String>, _: &mut Tx) {
        match r {
            Ok(d) => self.detail = Load::Ready(d),
            Err(e) => fail(&mut self.detail, &mut self.notice, e),
        }
        self.settle_optimistic();
    }

    fn replace_drafts(&mut self, drafts: Vec<crate::drafts::Draft>) -> bool {
        if let Err(e) = crate::drafts::save(&self.url, &drafts) {
            self.notice = Some((false, format!("Could not save drafts: {e}")));
            return false;
        }
        self.drafts = drafts;
        true
    }

    pub fn head_sha(&self) -> Option<String> {
        self.core.ready().map(|c| c.head_sha.clone()).filter(|s| !s.is_empty())
    }

    pub fn scope_json(&self) -> Option<Value> {
        // The outbox's scope identity is lowercase (matches web/src/lib/github-pr-scope.ts).
        let (owner, repo, number) = parse_pr_url(&self.url)?;
        let (owner, repo) = (owner.to_lowercase(), repo.to_lowercase());
        let url = format!("https://github.com/{owner}/{repo}/pull/{number}");
        Some(json!({ "host": "github.com", "owner": owner, "repo": repo, "number": number, "url": url }))
    }

    fn session_input(&self) -> Option<Value> {
        let core = self.core.ready()?;
        let (owner, repo, number) = parse_pr_url(&self.url)?;
        let files: Vec<String> = parse(&core.diff).iter().map(|f| f.path().to_owned()).collect();
        let mut input = json!({ "prUrl": self.url, "prNumber": number, "repoOwner": owner, "repoName": repo, "files": files });
        if let Some(sha) = &self.scope {
            input["reviewMode"] = json!("commit");
            input["commitSha"] = json!(sha);
        }
        Some(input)
    }

    fn after(&self, ms: u64, f: impl FnOnce(&mut State) + Send + 'static) {
        // Scheduled through the app handle stored on State; PrView has none, so route via a
        // thread-local set by the caller. Simpler: use a global handle slot.
        if let Some(h) = HANDLE.get() {
            let h = h.clone();
            let _ = rune::task::spawn_after("after", std::time::Duration::from_millis(ms), move || {
                h.update_if(move |s, _| {
                    f(s);
                    false
                });
            });
        }
    }

    pub fn set_files(&mut self, files: Vec<FileDiff>) {
        let files = if self.tracking() && let Some(c) = self.core.ready() {
            self.progress.reset(files, &c.comparison_base_sha, &c.head_sha)
        } else {
            self.progress.expanded = false;
            files
        };
        self.display_files(files);
    }

    pub(crate) fn display_files(&mut self, files: Vec<FileDiff>) {
        let mut files = order_files(files);
        if self.shows_head() {
            for f in files.iter_mut() {
                if let Some(whole) = self.heads.get(f.path()).and_then(|t| crate::expand::with_head_text(f, t)) {
                    *f = whole;
                }
            }
        }
        self.file_count = files.len();
        self.review_cursor = None;
        let entries: Vec<(String, Change)> = files
            .iter()
            .map(|f| {
                let status = match (f.text(Side::Old).is_some(), f.text(Side::New).is_some(), f.sole_side()) {
                    (_, _, Some(Side::New)) => 'A',
                    (_, _, Some(Side::Old)) => 'D',
                    _ => 'M',
                };
                (f.path().to_owned(), Change { added: f.additions() as u32, removed: f.deletions() as u32, status })
            })
            .collect();
        let mut tree = FileTree::new().build(entries);
        tree.expand_all();
        self.files = tree;
        self.filter_files();
        // Collapse what nobody reads: lockfiles, generated and very large files.
        let collapse: Vec<usize> = files.iter().enumerate().filter(|(_, f)| should_collapse(f)).map(|(i, _)| i).collect();
        self.diff.set_files(files);
        for i in collapse {
            self.diff.set_collapsed(i, true);
        }
        self.selection = None;
        self.composer = None;
        self.sync_annotations();
        self.refind();
    }

    pub fn filter_files(&mut self) {
        let query = self.file_filter.text.trim().to_lowercase();
        if query.is_empty() {
            self.files.clear_filter();
        } else {
            self.files.filter(|node| !node.dir && node.path.to_lowercase().contains(&query));
        }
    }

    /// Searches the files shown again for the find bar's query.
    pub fn refind(&mut self) {
        if let Some(f) = self.find.as_mut() {
            f.matches = crate::find::search(self.diff.files(), &f.edit.text, f.changed_only);
            f.active = None;
        }
    }

    /// Whether the diff shown is the PR's own (head against base), which the head texts fit.
    fn shows_head(&self) -> bool {
        self.tracking() && self.progress.filter == crate::progress::Filter::All
    }

    /// Puts the fetched head texts behind the files shown, keeping what is collapsed and
    /// selected, so their unchanged lines can expand.
    fn use_heads(&mut self) {
        if !self.shows_head() {
            return;
        }
        let mut upgraded = false;
        let files: Vec<FileDiff> = self
            .diff
            .files()
            .iter()
            .map(|f| match self.heads.get(f.path()).and_then(|t| crate::expand::with_head_text(f, t)) {
                Some(whole) => {
                    upgraded = true;
                    whole
                }
                None => f.clone(),
            })
            .collect();
        if !upgraded {
            return;
        }
        let collapsed: Vec<bool> = (0..files.len()).map(|i| self.diff.collapsed(i)).collect();
        let selection = self.diff.selection();
        self.diff.set_files(files);
        for (i, c) in collapsed.into_iter().enumerate() {
            if c {
                self.diff.set_collapsed(i, true);
            }
        }
        if self.progress.expanded { self.expand_context(); }
        self.diff.set_selection(selection);
        self.sync_annotations();
        self.refind();
    }

    pub fn apply_order(&mut self, order: &[String]) {
        self.review_cursor = None;
        let mut files: Vec<FileDiff> = self.diff.files().to_vec();
        files.sort_by_key(|f| order.iter().position(|p| p == f.path()).unwrap_or(usize::MAX));
        let collapsed: Vec<String> = (0..self.diff.files().len()).filter(|&i| self.diff.collapsed(i)).map(|i| self.diff.files()[i].path().to_owned()).collect();
        let selected = self.selection.and_then(|mut range| {
            let path = self.diff.files().get(range.file)?.path();
            range.file = files.iter().position(|file| file.path() == path)?;
            Some(range)
        });
        self.diff.set_files(files);
        self.selection = selected;
        self.diff.set_selection(selected);
        if let Some(composer) = &mut self.composer && let Some(index) = self.diff.file_index(&composer.path) {
            composer.range.file = index;
        }
        if let Some(ask) = &mut self.inline_ask && let Some(index) = self.diff.file_index(&ask.path) {
            ask.range.file = index;
        }
        self.refind();
        for (i, f) in self.diff.files().to_vec().iter().enumerate() {
            if collapsed.iter().any(|p| p == f.path()) {
                self.diff.set_collapsed(i, true);
            }
        }
        self.sync_annotations();
    }

    /// Drops optimistic state once GitHub's data agrees with it.
    pub fn settle_optimistic(&mut self) {
        let meta = self.detail.ready().and_then(|d| d.metadata.get());
        if self.optimistic_draft.is_some() && meta.map(|m| m.draft) == self.optimistic_draft {
            self.optimistic_draft = None;
        }
        if self.optimistic_approved && self.detail.ready().and_then(|d| d.merge_capabilities.get()).and_then(|m| m.review_decision.as_deref()) == Some("APPROVED") {
            self.optimistic_approved = false;
        }
    }

    pub fn draft(&self) -> bool {
        let meta = self.detail.ready().and_then(|d| d.metadata.get());
        let status = self.extras.ready().map(|x| &x.status);
        self.optimistic_draft.or(meta.map(|m| m.draft)).or(status.map(|st| st.draft)).unwrap_or(false)
    }

    pub fn ai_stale(&self) -> bool {
        self.scope.is_none() && self.chat.revision.as_deref().zip(self.core.ready()).is_some_and(|(sha, c)| sha != c.head_sha)
    }

    pub fn ai_annotations(&self) -> Vec<&AiAnnotation> {
        if self.ai_stale() { return Vec::new(); }
        self.chat.render.as_ref().map(|r| r.annotations.iter().filter(|a| !self.hidden_ai.contains(&a.id)).collect()).unwrap_or_default()
    }

    pub fn threads(&self) -> Vec<&PrComment> {
        self.extras.ready().map(|x| x.comments.iter().filter(|c| c.in_reply_to_id.is_none()).collect()).unwrap_or_default()
    }

    /// Drops sent comments once GitHub's copy is in the loaded comments (or after a minute,
    /// in case GitHub changed the text).
    pub fn drop_landed_pending(&mut self) {
        let Some(x) = self.extras.ready() else { return };
        let gone: Vec<u64> = self
            .pending
            .iter()
            .filter(|pc| pc.sent_at.is_some_and(|t| t.elapsed() > std::time::Duration::from_secs(60) || landed(x, pc)))
            .map(|pc| pc.id)
            .collect();
        self.pending.retain(|pc| !gone.contains(&pc.id));
    }

    pub fn pending_for(&self, f: impl Fn(&PendingTarget) -> bool) -> Vec<&PendingComment> {
        self.pending.iter().filter(|p| f(&p.target)).collect()
    }

    pub fn replies(&self, root: u64) -> Vec<&PrComment> {
        self.extras.ready().map(|x| x.comments.iter().filter(|c| c.in_reply_to_id == Some(root)).collect()).unwrap_or_default()
    }

    pub fn comment(&self, id: u64) -> Option<&PrComment> {
        self.extras.ready()?.comments.iter().find(|c| c.id == id)
    }

    pub fn ai_annotation(&self, id: &str) -> Option<&AiAnnotation> {
        self.chat.render.as_ref()?.annotations.iter().find(|a| a.id == id)
    }

    /// Rebuilds the diff's inline rows: GitHub threads, AI findings, and the open composer.
    pub fn sync_annotations(&mut self) {
        let mut out = Vec::new();
        let in_full_scope = self.scope.is_none();
        if in_full_scope && self.mode == ViewMode::Original && let Some(head) = self.head_sha() {
            for (i, d) in self.drafts.iter().enumerate() {
                if d.head == head && !(self.incremental() && d.range(0).end.side == Side::Old) && let Some(file) = self.diff.file_index(&d.path) {
                    out.push(Annotation::new(file, d.range(file).end, format!("draft:{i}")));
                }
            }
        }
        for c in self.threads().into_iter().filter(|_| self.show_comments) {
            let Some(line) = c.line else { continue };
            // GitHub anchors comments against the PR head; commit-scoped diffs can't place them.
            if (!in_full_scope && self.mode == ViewMode::Original) || (self.incremental() && c.side == "LEFT") {
                continue;
            }
            if let Some(file) = self.diff.file_index(&c.path) {
                let side = if c.side == "LEFT" { Side::Old } else { Side::New };
                out.push(Annotation::new(file, LineRef::new(side, line), format!("gh:{}", c.id)));
            }
        }
        for a in self.ai_annotations() {
            if let Some(file) = self.diff.file_index(&a.file) {
                out.push(Annotation::new(file, LineRef::new(Side::New, a.line), a.id.clone()));
            }
        }
        // Inline actions under the selected lines, unless a composer or question is open there.
        if let Some(sel) = self.selection {
            let busy = self.composer.as_ref().is_some_and(|c| c.range == sel) || self.inline_ask.as_ref().is_some_and(|a| a.range == sel);
            if !busy {
                out.push(Annotation::new(sel.file, sel.end, "sel-actions"));
            }
        }
        if let Some(a) = &self.inline_ask {
            out.push(Annotation::new(a.range.file, a.range.end, "inline-ask"));
        }
        if let Some(c) = &self.composer {
            out.push(Annotation::new(c.range.file, c.range.end, "composer"));
        }
        for pc in &self.pending {
            if let PendingTarget::Inline(range, path) = &pc.target && !(self.incremental() && range.end.side == Side::Old) {
                if let Some(file) = self.diff.file_index(path) {
                    out.push(Annotation::new(file, range.end, format!("pending:{}", pc.id)));
                }
            }
        }
        self.diff.set_annotations(out);
    }
}

/// Whether GitHub's copy of a pending comment is in the loaded comments.
fn landed(x: &PrExtras, pc: &PendingComment) -> bool {
    let tag = format!("better-review:op:{}", pc.op);
    if !pc.op.is_empty() && (x.comments.iter().any(|c| c.body.contains(&tag)) || x.issue_comments.iter().any(|c| c.body.contains(&tag))) {
        return true;
    }
    let norm = |s: &str| strip_op_marker(&s.replace("\r\n", "\n")).trim().to_owned();
    let body = norm(&pc.body);
    let by = |login: &str| pc.author == "You" || login.eq_ignore_ascii_case(&pc.author);
    match &pc.target {
        PendingTarget::Inline(_, path) => x.comments.iter().any(|c| c.in_reply_to_id.is_none() && &c.path == path && by(&c.user.login) && norm(&c.body) == body),
        PendingTarget::Reply(root) => x.comments.iter().any(|c| c.in_reply_to_id == Some(*root) && by(&c.user.login) && norm(&c.body) == body),
        PendingTarget::Issue => x.issue_comments.iter().any(|c| by(&c.user.login) && norm(&c.body) == body),
    }
}

/// Drops the server's trailing `<!-- better-review:op:… -->` tag from a comment body.
pub fn strip_op_marker(body: &str) -> &str {
    match body.rfind("<!-- better-review:op:") {
        Some(i) if body[i..].trim_end().ends_with("-->") => body[..i].trim_end(),
        _ => body,
    }
}

pub static HANDLE: std::sync::OnceLock<AppHandle<State>> = std::sync::OnceLock::new();

/// A quiet confirmation next to the PR's actions that clears itself after a few seconds
/// (errors stay as a banner until dismissed).
pub fn flash(pr: &mut PrView, msg: &str) {
    let msg = msg.to_owned();
    pr.notice = Some((true, msg.clone()));
    let epoch = pr.epoch;
    let _ = rune::task::spawn_after("flash", std::time::Duration::from_secs(3), move || {
        if let Some(h) = HANDLE.get() {
            h.update(move |s, _| {
                if let Some(p) = s.pr_by_epoch(epoch).filter(|p| p.notice.as_ref().is_some_and(|n| n.0 && n.1 == msg)) {
                    p.notice = None;
                }
            });
        }
    });
}

fn order_files(files: Vec<FileDiff>) -> Vec<FileDiff> {
    // GitHub's order is alphabetical by path already; keep it.
    files
}

fn should_collapse(f: &FileDiff) -> bool {
    let p = f.path();
    let name = p.rsplit('/').next().unwrap_or(p);
    let lock = matches!(
        name,
        "pnpm-lock.yaml" | "package-lock.json" | "yarn.lock" | "Cargo.lock" | "bun.lock" | "bun.lockb" | "poetry.lock" | "Gemfile.lock" | "go.sum" | "composer.lock" | "uv.lock"
    );
    lock || p.contains("/generated/") || p.ends_with(".min.js") || p.ends_with(".snap") || f.additions() + f.deletions() > 3000
}

pub fn parse_pr_url(url: &str) -> Option<(String, String, u64)> {
    let rest = url.split("github.com/").nth(1)?;
    let mut parts = rest.split('/');
    let owner = parts.next()?.to_owned();
    let repo = parts.next()?.to_owned();
    if parts.next()? != "pull" {
        return None;
    }
    let number = parts.next()?.split(['#', '?']).next()?.parse().ok()?;
    Some((owner, repo, number))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                match s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Accept a browser router's scheme rewrite, a quicklink, or a pasted PR reference.
pub fn pr_from_link(link: &str) -> Option<String> {
    static PR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^(?:(?i:https?://github\.com/|github\.com/))?([a-zA-Z0-9-]+)/([a-zA-Z0-9_.-]+)(?:/pull/|#)([0-9]+)(?:[/?#]|$)").unwrap()
    });
    let link = link.trim();
    let target = if let Some(query) = link.strip_prefix("betterreview://open?") {
        query.split('&').find_map(|part| part.strip_prefix("url="))?
    } else {
        link.strip_prefix("betterreview://open/").or_else(|| link.strip_prefix("betterreview://")).unwrap_or(link)
    };
    let decoded = percent_decode(target);
    let captures = PR.captures(&decoded)?;
    let (owner, repo) = (&captures[1], &captures[2]);
    let number = captures[3].parse::<u64>().ok()?;
    if number == 0 || matches!(repo, "." | "..") {
        return None;
    }
    Some(format!("https://github.com/{owner}/{repo}/pull/{number}"))
}

pub fn canonical_pr_url(url: &str) -> String {
    match parse_pr_url(url.trim()) {
        Some((o, r, n)) => format!("https://github.com/{o}/{r}/pull/{n}"),
        None => url.trim().to_owned(),
    }
}

pub fn open_external(url: &str) {
    let cmd = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(cmd).arg(url).spawn();
}

#[cfg(test)]
mod link_tests {
    use super::pr_from_link;

    #[test]
    fn browser_router_links() {
        let want = Some("https://github.com/acme/widgets/pull/42".to_owned());
        assert_eq!(pr_from_link("betterreview://github.com/acme/widgets/pull/42/files?diff=split#x"), want);
        assert_eq!(pr_from_link("betterreview://acme/widgets/pull/42"), want);
        assert_eq!(pr_from_link("betterreview://open?source=test&url=acme/widgets%2342"), want);
        for bad in ["https://notgithub.com/a/b/pull/1", "https://example.com/?url=https://github.com/a/b/pull/1",
                    "betterreview://github.com/a/b/issues/1", "betterreview://github.com/a/b/pull/0",
                    "betterreview://github.com/a/b/pull/1x", "betterreview://open?url=a/..%231"] {
            assert_eq!(pr_from_link(bad), None, "{bad}");
        }
    }

    #[test]
    fn parses_links() {
        let want = Some("https://github.com/acme/widgets/pull/17369".to_string());
        assert_eq!(pr_from_link("betterreview://open?url=https%3A%2F%2Fgithub.com%2Facme%2Fwidgets%2Fpull%2F17369"), want);
        assert_eq!(pr_from_link("betterreview://open?url=https://github.com/acme/widgets/pull/17369/files"), want);
        assert_eq!(pr_from_link("betterreview://open/https://github.com/acme/widgets/pull/17369"), want);
        assert_eq!(pr_from_link("https://github.com/acme/widgets/pull/17369#discussion_r1"), want);
        assert_eq!(pr_from_link("  github.com/acme/widgets/pull/17369 "), want);
        assert_eq!(pr_from_link("betterreview://open?url=acme/widgets%2317369"), want);
        assert_eq!(pr_from_link("betterreview://open?url=nonsense"), None);
    }
}

#[cfg(test)]
mod pending_tests {
    use super::{PendingComment, PendingTarget, landed};
    use crate::types::{GhUser, IssueComment, PrComment, PrExtras};
    use rune_kit::diff::{LineRange, LineRef, Side};

    #[test]
    fn pending_comments_hand_over_to_githubs_copy() {
        let pc = |target, body: &str| PendingComment { id: 1, target, author: "loukotal".into(), body: body.into(), action: serde_json::Value::Null, op: String::new(), sent_at: None, error: None };
        let user = GhUser { login: "LoukoTal".into(), ..Default::default() };
        let x = PrExtras {
            comments: vec![
                PrComment { id: 10, path: "a.rs".into(), body: "Looks off\r\n".into(), user: user.clone(), ..Default::default() },
                PrComment { id: 11, path: "a.rs".into(), in_reply_to_id: Some(10), body: "Fixed".into(), user: user.clone(), ..Default::default() },
            ],
            issue_comments: vec![IssueComment { id: 20, body: "LGTM".into(), user: user.clone(), ..Default::default() }],
            ..Default::default()
        };
        let range = LineRange::line(0, LineRef::new(Side::New, 3));
        assert!(landed(&x, &pc(PendingTarget::Inline(range, "a.rs".into()), "Looks off")));
        assert!(!landed(&x, &pc(PendingTarget::Inline(range, "b.rs".into()), "Looks off")));
        assert!(landed(&x, &pc(PendingTarget::Reply(10), " Fixed ")));
        assert!(!landed(&x, &pc(PendingTarget::Reply(99), "Fixed")));
        assert!(landed(&x, &pc(PendingTarget::Issue, "LGTM")));
        assert!(!landed(&x, &pc(PendingTarget::Issue, "Ship it")));
    }

    /// The server tags what it posts: `{body}\n\n<!-- better-review:op:{operationId} -->`.
    #[test]
    fn matches_comments_tagged_by_the_outbox() {
        let user = GhUser { login: "loukotal".into(), ..Default::default() };
        let op = "2be7b00b-f475-4798-8cb1-304754103892";
        let x = PrExtras {
            comments: vec![
                PrComment { id: 10, path: "a.sql".into(), body: format!("whoa whoa whoa\n\n<!-- better-review:op:{op} -->"), user: user.clone(), ..Default::default() },
                PrComment { id: 11, path: "a.sql".into(), in_reply_to_id: Some(10), body: "sound the alarm\n\n<!-- better-review:op:30239e16-c50f-4ea3-b10f-a78564a046d5 -->".into(), user: user.clone(), ..Default::default() },
            ],
            ..Default::default()
        };
        let range = LineRange::line(0, LineRef::new(Side::New, 10));
        let tagged = PendingComment { id: 1, target: PendingTarget::Issue, author: "someone-else".into(), body: "edited by GitHub?".into(), action: serde_json::Value::Null, op: op.into(), sent_at: None, error: None };
        assert!(landed(&x, &tagged), "matched by operation id regardless of text");
        let untagged = |target, body: &str| PendingComment { id: 2, target, author: "loukotal".into(), body: body.into(), action: serde_json::Value::Null, op: String::new(), sent_at: None, error: None };
        assert!(landed(&x, &untagged(PendingTarget::Inline(range, "a.sql".into()), "whoa whoa whoa")), "marker stripped before comparing");
        assert!(landed(&x, &untagged(PendingTarget::Reply(10), "sound the alarm")));
        assert_eq!(super::strip_op_marker("hi <!-- not ours -->"), "hi <!-- not ours -->");
    }
}

#[cfg(test)]
mod review_revision_tests {
    use super::*;

    #[test]
    fn continuation_keeps_transcript_but_only_anchors_current_findings() {
        let message = |role: &str, body: &str| ReviewMessage {
            role: role.to_owned(),
            parts: vec![ReviewPart { kind: "text".into(), text: Some(body.into()), ..Default::default() }],
            ..Default::default()
        };
        let render = ChatRender::from_snapshot(&ReviewSnapshot {
            messages: vec![
                message("assistant", r#"<<ANNOTATION file="a" line="4" severity="warning">>Old<</ANNOTATION>>"#),
                message("user", "Pulled the latest full PR into this review session. Previous revision: abc."),
                message("assistant", r#"<<ANNOTATION file="a" line="9" severity="warning">>Current<</ANNOTATION>>"#),
            ],
            ..Default::default()
        });
        assert_eq!(render.messages.len(), 3);
        assert_eq!(render.annotations.len(), 1);
        assert_eq!(render.annotations[0].line, 9);
    }
}


impl SearchedPr {
    pub fn matches_query(&self, q: &str) -> bool {
        q.is_empty()
            || self.title.to_lowercase().contains(q)
            || self.repository.name_with_owner.to_lowercase().contains(q)
            || self.author.login.to_lowercase().contains(q)
            || self.number.to_string() == q.trim_start_matches('#')
    }
}
