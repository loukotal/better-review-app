//! Views. `view` is the root; each pane lives in its own module.

mod chat;
mod feed;
pub(crate) mod inbox;
mod pr;
mod review;
pub(crate) mod source;
mod settings;

use std::borrow::Cow;

use rune::{Color, Cx, El, KeyEvent, Tx, col, el, row, text};
use rune_kit::shell::{PaneMotion, SidebarToggle, SplitView, Toolbar};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, Callout, ControlSize, Kit, SegmentedControl, Spinner, TextInput};

use crate::state::{Boot, ListFilter, Load, Page, State};
use crate::types::SearchedPr;

/// The AI chat pane, for the pop-out window.
pub fn chat_view(s: &State, k: &'static Kit, layer: &mut Vec<El>) -> El {
    chat::view(s, k, layer)
}

thread_local! {
    /// The syntax palette for this frame's code (set by each window's view).
    static SYNTAX: std::cell::RefCell<Option<rune_kit::syntax::SyntaxTheme>> = const { std::cell::RefCell::new(None) };
    static KIT: std::cell::RefCell<Option<&'static Kit>> = const { std::cell::RefCell::new(None) };
}

/// Sets this frame's code palette from the settings; call at the top of every window's view.
pub fn set_syntax(s: &State, k: &'static Kit) {
    let theme = crate::settings::syntax_theme(&s.settings, k);
    SYNTAX.with_borrow_mut(|t| *t = Some(theme));
    KIT.with_borrow_mut(|slot| *slot = Some(k));
}

pub fn syntax(k: &Kit) -> rune_kit::syntax::SyntaxTheme {
    SYNTAX.with_borrow(|t| t.clone()).unwrap_or_else(|| rune_kit::syntax::SyntaxTheme::from_kit(k))
}

/// Markdown in this frame's kit and code palette.
pub fn md_k(src: impl Into<String>) -> rune_kit::Markdown {
    let style = KIT.with_borrow(|k| k.map(|k| {
        rune_kit::MarkdownStyle::from_kit(k)
            .body_font(k.ty.body)
            .heading_font(1, k.ty.body_medium)
            .heading_font(2, k.ty.body_medium)
            .code_block_font(k.ty.mono)
            .inline_code_font(1.0, k.ty.mono.weight)
            .syntax_theme(syntax(k))
    }));
    let m = rune_kit::Markdown::new(src);
    match style {
        Some(st) => m.style(st),
        None => m,
    }
}

thread_local! {
    /// The open PR's changed files (keyed by PR URL and count), for file links in Markdown.
    static FILES: std::cell::RefCell<(String, std::rc::Rc<Vec<String>>)> = Default::default();
}

/// Records the open PR's file paths for `md_pr`; cheap when nothing changed.
pub fn set_files(s: &State) {
    let Some(p) = s.pr.as_ref() else { return };
    let files = p.diff.files();
    let key = format!("{}#{}", p.url, files.len());
    FILES.with_borrow_mut(|f| {
        if f.0 != key {
            *f = (key, std::rc::Rc::new(files.iter().map(|d| d.path().to_owned()).collect()));
        }
    });
}

/// `path`, `path:12`, `path:12-14`, `path:12:3` or `path#L12` in inline code, when `path` (or a
/// suffix of it) is a file in the PR: the full path and line (0 = none).
pub fn file_ref(code: &str, files: &[String]) -> Option<(String, u32)> {
    let code = code.trim();
    if code.is_empty() || code.contains(char::is_whitespace) {
        return None;
    }
    let (path, line) = match code.split_once("#L") {
        Some((p, l)) => (p, l),
        None => match code.split_once(':') {
            Some((p, l)) => (p, l),
            None => (code, ""),
        },
    };
    let line: u32 = line.split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let path = path.trim_start_matches("./");
    let full = files.iter().find(|f| f.as_str() == path).or_else(|| {
        path.contains('/').then(|| files.iter().find(|f| f.ends_with(&format!("/{path}")))).flatten()
    })?;
    Some((full.clone(), line))
}

/// Markdown for PR text: images load, links open in the browser, and inline code naming a
/// changed file (optionally with a line) jumps to it in the diff.
pub fn md_pr(src: impl Into<String>) -> rune_kit::Markdown {
    let files = FILES.with_borrow(|f| f.1.clone());
    let color = KIT.with_borrow(|k| k.map(|k| k.c.text_accent)).unwrap_or(Color::WHITE);
    md_k(src)
        .images(crate::images::get)
        .code_link(color, move |code| file_ref(code, &files).map(|(p, l)| format!("br-file:{l}:{p}")))
        .on_link_tx(open_md_link)
}

fn md_ai(src: String, k: &Kit) -> rune_kit::Markdown {
    use crate::tokens::Severity;
    let (info, warning, danger) = (k.c.info, k.c.warning, k.c.danger);
    let radius = k.radius.sm;
    md_pr(src).quote_frame(move |quote, frame| {
        let tone = match Severity::from_quote(frame.text) {
            Some(Severity::Info) => info,
            Some(Severity::Warning) => warning,
            Some(Severity::Critical) => danger,
            None => return quote,
        };
        quote.fill(tone.bg).radius(radius).py(12.0).pr(14.0)
    })
}

fn open_md_link(s: &mut State, url: &str, tx: &mut Tx) {
    if let Some((line, path)) = url.strip_prefix("br-file:").and_then(|r| r.split_once(':')) {
        pr::jump_to(s, path, line.parse().unwrap_or(0), tx);
    } else if crate::state::pr_from_link(url).is_some() && !url.contains("/files") {
        s.open_link(url);
    } else if url.starts_with("https://") || url.starts_with("http://") {
        crate::state::open_external(url);
    }
}

pub fn kit(s: &State, cx: &Cx<State>) -> &'static Kit {
    crate::settings::kit(s.settings.theme(), cx.system_dark())
}

pub fn label(s: impl Into<String>, style: rune::TextStyle, color: Color) -> El {
    text(s.into()).font(style).color(color)
}

pub fn spacer() -> El {
    row().grow(1.0)
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    cx.zoom(s.settings.zoom());
    let k = kit(s, cx);
    set_syntax(s, k);
    set_files(s);
    // With a PR list saved by the last run, the sidebar shows it while the server starts.
    let booting = match &s.boot {
        Boot::Ready => None,
        Boot::Starting(msg) if matches!(s.prs, Load::Ready(_)) => Some(msg.as_str()),
        Boot::Starting(msg) => return boot_screen(k, msg, None),
        Boot::Failed(err) => return boot_screen(k, "Could not start the review server", Some(err)),
    };
    let mut layer = Vec::new();
    let main = match s.page {
        _ if booting.is_some() => boot_pane(s, k, booting.unwrap_or_default()),
        Page::Pr if s.pr.is_some() => pr::view(s, k, &mut layer),
        Page::Feed => feed::view(s, k),
        Page::Settings => settings::view(s, k),
        _ => home(s, k),
    };
    let title = match (s.page, s.pr.as_ref()) {
        (Page::Pr, Some(pr)) => pr
            .core
            .ready()
            .map(|c| format!("{}/{} #{}", c.info.owner, c.info.repo, c.info.number()))
            .unwrap_or_else(|| pr.url.trim_start_matches("https://github.com/").to_owned()),
        (Page::Feed, _) => "Comment feed".into(),
        (Page::Settings, _) => "Settings".into(),
        _ => "Better Review".into(),
    };
    let mut toolbar = if s.tabs.is_empty() { Toolbar::new().title(title) } else { Toolbar::new().leading(tab_strip(s, k)) };
    if s.page == Page::Pr && s.pr.is_some() {
        let ai = if s.desktop.chat_popped {
            Button::new("AI Review ↗").on_press_tx(|s: &mut State, tx: &mut Tx| crate::desktop::pop_out_chat(s, tx))
        } else {
            Button::new(if s.inspector.is_open() { "Hide AI" } else { "AI Review" }).on_press(|s: &mut State| s.toggle_ai())
        };
        toolbar = toolbar.trailing(ai.variant(ButtonVariant::Ghost).control_size(ControlSize::Small).shortcut("⌘I").show_shortcut().build(k).key("toggle-ai"));
    }
    let chat_open = s.page == Page::Pr && s.pr.is_some() && !s.desktop.chat_popped && s.inspector.is_open();
    let main = if chat_open {
        // Overlays (open selects) must land in `layer` every frame, so only memoize when closed.
        let chat_version = chat::version(s) ^ (k as *const Kit as u64);
        // Open overlays (selects, menus) live in `layer`, which a memo hit wouldn't refill.
        let overlay_open = s.open_select.is_some() || s.model_picker || s.pr.as_ref().is_some_and(|p| p.chat.actions_open);
        let chat = if !overlay_open { rune::memo("chat-memo", chat_version, || chat::view(s, k, &mut layer)) } else { chat::view(s, k, &mut layer) };
        let chat = col().h_full().min_h(0.0).w_full().fill(k.c.bg_base).child(chat.grow(1.0).min_h(0.0)).key("chat-pane");
        rune_kit::SplitPane::horizontal(s.pr_ratio, main.key("main"), chat)
            .key("agent-split")
            .min_sizes(520.0, 320.0)
            .label("Resize AI chat")
            .on_change(|s: &mut State, r| s.pr_ratio = r)
            .on_double_press(|s: &mut State| s.pr_ratio = 0.64)
            .build(k)
    } else {
        main.key("main")
    };
    let split = SplitView::new(main)
        .sidebar(&s.sidebar, |s: &mut State| &mut s.sidebar, rune::memo("sidebar-memo", sidebar_version(s) ^ (k as *const Kit as u64), || sidebar(s, k)))
        .toolbar(toolbar)
        .titlebar_inset(cx.titlebar_inset())
        .sidebar_toggle(SidebarToggle::new().in_header())
        .pane_motion(PaneMotion::new())
        .reduced_motion(cx.is_reduced_motion());
    shortcuts_sheet(s, k, &mut layer);
    rune_kit::root(split.build(k), layer)
}

/// Every shortcut, grouped, for the ⌘/ sheet.
fn shortcuts_sheet(s: &State, k: &'static Kit, layer: &mut Vec<El>) {
    if !s.shortcuts_open {
        return;
    }
    let c = &k.c;
    let quick = crate::settings::shortcut_label(s.settings.quick_open_shortcut());
    let groups: [(&str, Vec<(String, &str)>); 4] = [
        ("Window", vec![
            ("⌘3".into(), "Focus Inbox · J/K move, Enter open, E done, D switch"),
            ("⌘K".into(), "Open a pull request"),
            (quick, "Quick open from anywhere"),
            ("⌘B".into(), "Show / hide the PR list"),
            ("⌘I".into(), "Show / hide the AI chat"),
            ("⌘R".into(), "Refresh"),
            ("⌘,".into(), "Settings"),
            ("⌘= / ⌘- / ⌘0".into(), "Zoom in / out / reset"),
            ("⌘/".into(), "This list"),
        ]),
        ("Tabs", vec![
            ("⇧⌘] / ⇧⌘[".into(), "Next / previous tab"),
            ("⌘W".into(), "Close tab"),
        ]),
        ("Pull request", vec![
            ("⌘1 / ⌘2".into(), "Overview / Changes"),
            ("⌘E".into(), "Original / Reading view"),
            ("⇧⌘E".into(), "Show / hide the file tree"),
            ("⇧⌘C".into(), "Show / hide GitHub comments in the diff"),
            ("⇧R".into(), "Toggle current file reviewed"),
            ("E".into(), "Expand / fold unchanged lines"),
            ("N / P".into(), "Next / previous thread or finding"),
            ("⌘F".into(), "Find in the diff"),
            ("⇧⌘F".into(), "Search repository at PR revision"),
            ("⌥⌘F".into(), "Filter changed files"),
            ("⌘Click line number".into(), "Open file, blame and history"),
            ("⌘G / ⇧⌘G".into(), "Next / previous match"),
            ("⌘↵ twice".into(), "Approve"),
        ]),
        ("Selected lines", vec![
            ("C".into(), "Comment on them"),
            ("A".into(), "Ask the AI about them"),
            ("Esc".into(), "Close the inline box"),
        ]),
    ];
    let mut body = col().w_full().gap(14.0).px(20.0).pb(20.0).max_h(550.0).scroll(rune::ScrollSpec::default());
    for (title, rows) in groups {
        let mut g = col().w_full().gap(4.0).child(label(title, k.ty.small_medium, c.text_faint));
        for (keys, what) in rows {
            g = g.child(
                row()
                    .w_full()
                    .gap(12.0)
                    .items_center()
                    .child(label(what, k.ty.ui, c.text_base).grow(1.0))
                    .child(label(keys, k.ty.ui_medium, c.text_strong)),
            );
        }
        body = body.child(g);
    }
    rune_kit::Dialog::new("shortcuts", "Keyboard shortcuts")
        .open(true)
        .width(500.0)
        .fit()
        .child(body)
        .on_close(|s: &mut State| s.shortcuts_open = false)
        .build(k, layer);
}

/// Octicons' `git-pull-request-16` (MIT), the mark on each PR tab.
static PR_ICON: rune::Icon = rune::Icon {
    name: "br-pull-request",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M1.5 3.25a2.25 2.25 0 1 1 3 2.122v5.256a2.251 2.251 0 1 1-1.5 0V5.372A2.25 2.25 0 0 1 1.5 3.25Zm5.677-.177L9.573.677A.25.25 0 0 1 10 .854V2.5h1A2.5 2.5 0 0 1 13.5 5v5.628a2.251 2.251 0 1 1-1.5 0V5a1 1 0 0 0-1-1h-1v1.646a.25.25 0 0 1-.427.177L7.177 3.427a.25.25 0 0 1 0-.354ZM3.75 2.5a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm0 9.5a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm8.25.75a.75.75 0 1 0 1.5 0 .75.75 0 0 0-1.5 0Z"/>"#,
};

/// Open PRs as browser-style tabs across the titlebar, each with its AI review's state.
fn tab_strip(s: &State, k: &'static Kit) -> El {
    use rune_kit::shell::{TabItem, TabItemStatus, TabOrientation, TabStrip};
    let active = if s.page == Page::Pr { s.pr.as_ref().map(|p| p.url.as_str()) } else { None };
    let items: Vec<TabItem<'_, State>> = s
        .tabs
        .iter()
        .map(|t| {
            let view = if active == Some(t.url.as_str()) { s.pr.as_ref() } else { t.parked.as_ref() };
            let short = crate::state::parse_pr_url(&t.url).map(|(_, repo, n)| format!("{repo} #{n}")).unwrap_or_else(|| t.url.clone());
            let title = s
                .cache
                .get(&t.url)
                .and_then(|e| e.detail.as_ref())
                .and_then(|d| d.metadata.get())
                .map(|m| m.title.clone())
                .or_else(|| s.prs.ready().and_then(|l| l.iter().find(|p| p.url == t.url)).map(|p| p.title.clone()));
            let chat = view.and_then(|v| v.chat.render.as_ref());
            let running = chat.is_some_and(|r| r.running) || view.is_some_and(|v| v.chat.sending.is_some()) || matches!(s.desktop.prereview.get(&t.url), Some(crate::desktop::PreReview::Running));
            let status = if running {
                Some(TabItemStatus::Busy)
            } else if chat.is_some_and(|r| r.failure.is_some()) {
                Some(TabItemStatus::Failed)
            } else if t.unread {
                Some(TabItemStatus::Unread)
            } else {
                None
            };
            let mut help = match &title {
                Some(title) => format!("{short} · {title}"),
                None => short.clone(),
            };
            if t.preview {
                help.push_str("\nPreview: the next PR you open replaces it. Double-click to keep it open.");
            }
            TabItem::new(t.url.clone(), title.map(|title| format!("#{} {title}", short.rsplit('#').next().unwrap_or_default())).unwrap_or(short)).icon(&PR_ICON).status(status).help(help)
        })
        .collect();
    let strip = TabStrip::new("pr-tabs", TabOrientation::Horizontal)
        .tabs(items)
        .active(active)
        .drag_state(&s.tab_drag, |s: &mut State| &mut s.tab_drag)
        .label("Open pull requests")
        .on_select(|s: &mut State, id: &str, _| s.show_tab(id))
        .on_close(|s: &mut State, id: &str, _| s.close_tab(id))
        .on_double_click(|s: &mut State, id: &str, _| {
            if let Some(t) = s.tabs.iter_mut().find(|t| t.url == id) {
                t.preview = false;
            }
            s.persist_soon();
        })
        .on_reorder(|s: &mut State, r: rune_kit::shell::TabReorder, _| {
            if r.from < s.tabs.len() {
                let t = s.tabs.remove(r.from);
                s.tabs.insert(r.to.min(s.tabs.len()), t);
                s.persist_soon();
            }
        })
        .build(k)
        .key("pr-tabs");
    // In the leading slot, which starts past the traffic lights and the sidebar toggle; a little
    // more room so the first tab does not sit against the toggle.
    row().min_w(0.0).shrink().pl(8.0).child(strip)
}

#[cfg(test)]
mod file_ref_tests {
    #[test]
    fn finds_changed_files() {
        let files = vec!["functions/src/a/b.service.ts".to_string(), "ui/src/x.tsx".to_string()];
        let f = |c| super::file_ref(c, &files);
        assert_eq!(f("functions/src/a/b.service.ts:15"), Some(("functions/src/a/b.service.ts".into(), 15)));
        assert_eq!(f("ui/src/x.tsx"), Some(("ui/src/x.tsx".into(), 0)));
        assert_eq!(f("a/b.service.ts:3-9"), Some(("functions/src/a/b.service.ts".into(), 3)));
        assert_eq!(f("ui/src/x.tsx#L31"), Some(("ui/src/x.tsx".into(), 31)));
        assert_eq!(f("b.service.ts"), None);
        assert_eq!(f("user.paymentAccountId"), None);
    }
}

pub fn edit_hash(e: &rune::TextEdit, h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    (&e.text, e.anchor, e.focus, e.focused).hash(h);
}

fn sidebar_version(s: &State) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (s.prs_version, s.list_filter as u8, s.page as u8, s.prs_refreshing, s.pr.as_ref().map(|p| p.url.as_str())).hash(&mut h);
    (s.desktop.version, s.desktop.unread, matches!(s.prs, Load::Loading), s.feed.ready().map(|f| f.unread_count)).hash(&mut h);
    (s.settings.pull_requests_sidebar, s.inbox.version, &s.user).hash(&mut h);
    edit_hash(&s.pr_query, &mut h);
    edit_hash(&s.url_input, &mut h);
    (s.settings.theme().id, s.settings.appearance(), &s.settings.code_theme).hash(&mut h);
    h.finish()
}

fn boot_screen(k: &Kit, msg: &str, err: Option<&String>) -> El {
    let c = &k.c;
    let mut body = col().gap(14.0).items_center().max_w(560.0).child(label("Better Review", k.ty.body_medium, c.text_strong));
    match err {
        None => {
            body = body.child(row().gap(8.0).items_center().child(Spinner::new().build(k)).child(label(msg, k.ty.ui, c.text_muted)));
        }
        Some(err) => {
            body = body
                .child(Callout::danger().title(msg.to_owned()).description(err.clone()).build(k))
                .child(Button::new("Retry").variant(ButtonVariant::Contrast).on_press_tx(|s: &mut State, _| {
                    s.boot = Boot::Starting("Starting…".into());
                    State::boot(s.handle.clone());
                }).build(k));
        }
    }
    col().w_full().h_full().center().fill(c.bg_base).padding(24.0).child(body)
}

/// The main pane while the server starts behind a saved PR list.
fn boot_pane(s: &State, k: &Kit, msg: &str) -> El {
    let c = &k.c;
    let mut body = col().gap(10.0).items_center().child(row().gap(8.0).items_center().child(Spinner::new().build(k)).child(label(msg, k.ty.ui, c.text_muted)));
    if let Some(url) = &s.pending_pr {
        body = body.child(label(format!("Opens {} when it is ready", url.trim_start_matches("https://github.com/")), k.ty.small, c.text_faint));
    }
    col().w_full().h_full().center().fill(c.bg_base).padding(24.0).child(body)
}

fn home(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let input = TextInput::new(&s.url_input).width(None)
        .placeholder("Paste a GitHub pull request URL and press Enter")
        .on_edit(|s: &mut State| &mut s.url_input)
        .on_submit(|s: &mut State, _| {
            let url = s.url_input.text.trim().to_owned();
            if !url.is_empty() {
                s.url_input = rune::TextEdit::new("");
                s.open_pr(url);
            }
        })
        .build(k)
        .w(520.0);
    let count = match &s.prs {
        Load::Ready(prs) => format!("{} open pull requests involve you", prs.len()),
        Load::Loading => "Loading pull requests…".into(),
        Load::Failed(e) => e.clone(),
        Load::Idle => String::new(),
    };
    col()
        .w_full()
        .h_full()
        .center()
        .gap(14.0)
        .fill(c.bg_base)
        .child(label("Pick a pull request to review", k.ty.body_medium, c.text_strong))
        .child(label(count, k.ty.ui, c.text_muted))
        .child(input)
        .child(label(if s.attached { "Connected to a running better-review server" } else { "Review server running locally" }, k.ty.small, c.text_faint))
}

// ---------------------------------------------------------------------------------------------
// Sidebar
// ---------------------------------------------------------------------------------------------

const ROW_H: f32 = 58.0;

fn pull_request_list(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    match &s.prs {
        Load::Ready(_) => {
            let n = s.visible_prs().len();
            if n == 0 {
                col().w_full().padding(16.0).child(label("Nothing here", k.ty.ui, c.text_faint))
            } else {
                col().key("pr-list").w_full().grow(1.0).min_h(0.0).scroll(rune::ScrollSpec::default()).child(col().key("pr-list-rows").w_full().growth(rune::GrowthSpec::default()).virtual_rows(
                    n,
                    ROW_H,
                    |s: &State, i| Cow::Owned(s.visible_prs().get(i).map(|p| p.url.clone()).unwrap_or_default()),
                    move |s: &State, i| match s.visible_prs().get(i) {
                        Some(p) => pr_row(s, k, p),
                        None => el(),
                    },
                ))
            }
        }
        Load::Loading | Load::Idle => row().padding(16.0).gap(8.0).child(Spinner::new().build(k)).child(label("Loading", k.ty.ui, c.text_muted)),
        Load::Failed(e) => col().padding(12.0).child(Callout::danger().title("Could not load pull requests").description(e.clone()).build(k)),
    }
}

fn sidebar(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let nav = |name: &str, page: Page, badge: Option<String>| {
        let active = s.page == page;
        let mut r = row()
            .key(format!("nav-{name}"))
            .w_full()
            .h(30.0)
            .px(10.0)
            .radius(k.radius.sm)
            .items_center()
            .gap(8.0)
            .role("button")
            .focusable(true)
            .fill(if active { c.surface_raised_base } else { Color::TRANSPARENT })
            .child(label(name, k.ty.ui_medium, if active { c.text_strong } else { c.text_base }).grow(1.0));
        if let Some(b) = badge {
            r = r.child(Badge::new(b).variant(BadgeVariant::Accent).build(k));
        }
        r.on_press(move |s: &mut State| {
            if page == Page::Settings { open_settings(s); } else { s.page = page; }
            if page == Page::Feed && !matches!(s.feed, Load::Ready(_)) {
                s.load_feed(false);
            }
        })
    };
    let unread = Some(s.feed.ready().map(|f| f.unread_count).unwrap_or(0).max(s.desktop.unread)).filter(|n| *n > 0).map(|n| n.to_string());
    let mode = SegmentedControl::new(&["Inbox", "Pull requests"], Some(s.settings.pull_requests_sidebar as usize))
        .width(None)
        .on_pick(|s: &mut State, i, tx| inbox::set_mode(s, i == 1, tx))
        .build(k);
    let (filter, list) = if s.settings.pull_requests_sidebar {
        let filter = SegmentedControl::new(&["Review", "Mine", "All"], Some(s.list_filter as usize))
            .width(None)
            .on_pick(|s: &mut State, i, _| {
                s.list_filter = [ListFilter::Requested, ListFilter::Mine, ListFilter::All][i];
            })
            .build(k);
        (filter, pull_request_list(s, k))
    } else {
        (inbox::filter(s, k), inbox::view(s, k))
    };
    let search = TextInput::new(&s.pr_query).width(None).placeholder("Filter pull requests").on_edit(|s: &mut State| &mut s.pr_query).build(k);
    let url = TextInput::new(&s.url_input).width(None)
        .placeholder("Open PR by URL…")
        .on_edit(|s: &mut State| &mut s.url_input)
        .on_submit(|s: &mut State, _| {
            let url = s.url_input.text.trim().to_owned();
            if !url.is_empty() {
                s.url_input = rune::TextEdit::new("");
                s.open_pr(url);
            }
        })
        .build(k);
    let refresh = Button::new(if s.prs_refreshing { "Refreshing…" } else { "Refresh" })
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .on_press(|s: &mut State| if s.settings.pull_requests_sidebar { s.load_prs(true) } else { inbox::refresh(s) })
        .build(k);
    col()
        .key("sidebar")
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(8.0)
        .px(8.0)
        .pb(8.0)
        .child(mode)
        .child(url)
        .child(row().w_full().gap(6.0).items_center().child(filter.grow(1.0)).child(refresh))
        .child(search)
        .child(list.grow(1.0).min_h(0.0))
        .child(nav("Comment feed", Page::Feed, unread))
        .child(update_pill(s, k))
        .child(nav("Settings", Page::Settings, None))
}

/// "Update to vX" above Settings once a newer release is out.
fn update_pill(s: &State, k: &'static Kit) -> El {
    use crate::update::Update;
    let c = &k.c;
    match &s.update {
        Update::Available(r) => Button::new(format!("Update to v{}", r.version))
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .on_press(crate::update::install)
            .build(k)
            .key("update-pill")
            .w_full(),
        Update::Installing(r) => row()
            .key("update-pill")
            .w_full()
            .px(10.0)
            .py(6.0)
            .gap(8.0)
            .items_center()
            .child(Spinner::new().size(12.0).build(k))
            .child(label(format!("Installing v{}…", r.version), k.ty.small, c.text_muted)),
        Update::Failed(e, Some(_)) => col()
            .key("update-pill")
            .w_full()
            .px(10.0)
            .gap(2.0)
            .child(label("Update failed", k.ty.small_medium, c.danger.icon))
            .child(label(e.clone(), k.ty.small, c.text_faint).wrap())
            .on_press(|s: &mut State| {
                s.page = Page::Settings;
            }),
        _ => el(),
    }
}

pub fn ci_color(k: &Kit, state: &str) -> Color {
    match state {
        "SUCCESS" | "success" => k.c.success.icon,
        "FAILURE" | "ERROR" | "failure" | "timed_out" | "cancelled" | "action_required" => k.c.danger.icon,
        "PENDING" | "EXPECTED" | "pending" | "in_progress" | "queued" => k.c.warning.icon,
        _ => k.c.icon_faint,
    }
}

pub fn dot(color: Color, size: f32) -> El {
    el().size(size, size).radius(size / 2.0).fill(color)
}

fn pr_row(s: &State, k: &'static Kit, p: &SearchedPr) -> El {
    let c = &k.c;
    let selected = s.pr.as_ref().is_some_and(|x| x.url == p.url) && s.page == Page::Pr;
    let url = p.url.clone();
    let (hover_url, focus_url) = (p.url.clone(), p.url.clone());
    let mut meta = row()
        .w_full()
        .gap(6.0)
        .items_center()
        .child(label(format!("{} #{}", p.repository.name, p.number), k.ty.small, c.text_muted).truncate())
        .child(label(format!("· {}", p.author.login), k.ty.small, c.text_faint).truncate());
    meta = meta.child(spacer());
    meta = meta
        .child(label(format!("+{}", p.additions), k.ty.small, c.success.icon))
        .child(label(format!("−{}", p.deletions), k.ty.small, c.danger.icon));
    if let Some(ci) = &p.ci_status {
        meta = meta.child(dot(ci_color(k, &ci.state), 7.0).help(format!("CI {} ({}/{})", ci.state.to_lowercase(), ci.passed, ci.total)));
    }
    let mut title = row().w_full().gap(6.0).items_center();
    if p.is_draft {
        title = title.child(Badge::new("Draft").variant(BadgeVariant::Subtle).build(k));
    }
    match p.my_review_state.as_deref().or(p.review_decision.as_deref()) {
        Some("APPROVED") => title = title.child(dot(c.success.icon, 7.0).help("Approved")),
        Some("CHANGES_REQUESTED") => title = title.child(dot(c.danger.icon, 7.0).help("Changes requested")),
        _ => {}
    }
    title = title.child(label(p.title.clone(), k.ty.ui_medium, if selected { c.text_strong } else { c.text_base }).truncate().grow(1.0));
    match s.desktop.prereview.get(&p.url) {
        Some(crate::desktop::PreReview::Running) => title = title.child(Badge::new("AI …").variant(BadgeVariant::Subtle).build(k).help("AI review running")),
        Some(crate::desktop::PreReview::Done { findings, head, .. }) => {
            let n = match findings {
                1 => "1 finding".to_string(),
                n => format!("{n} findings"),
            };
            if head.as_deref().is_some_and(|h| !p.head_ref_oid.is_empty() && h != p.head_ref_oid) {
                title = title.child(start_ai_button(k, &p.url, &format!("AI {findings} ↻"), format!("AI reviewed an older commit ({n}). Click to review the latest"), true));
            } else {
                title = title.child(Badge::new(format!("✓ AI {findings}")).variant(BadgeVariant::Accent).build(k).help(format!("AI reviewed: {n}")));
            }
        }
        Some(crate::desktop::PreReview::Failed(e)) => title = title.child(start_ai_button(k, &p.url, "AI ↻", format!("AI review failed: {e}. Click to retry"), false)),
        None => title = title.child(start_ai_button(k, &p.url, "AI ▸", "Not reviewed by AI yet. Click to start a review in the background".to_string(), false)),
    }
    col()
        .key(format!("pr-{}", p.url))
        .w_full()
        .h(ROW_H - 4.0)
        .px(10.0)
        .py(8.0)
        .gap(4.0)
        .radius(k.radius.md)
        .role("button")
        .focusable(true)
        .label(p.title.clone())
        .fill(if selected { c.surface_raised_base } else { Color::TRANSPARENT })
        .hover_fill(c.surface_hover)
        .child(title)
        .child(meta)
        .on_press(move |s: &mut State| s.open_pr(url.clone()))
        // Intent to open: start loading it (a short rest, so sweeping across the list doesn't).
        .hover_delays(std::time::Duration::from_millis(60), std::time::Duration::ZERO)
        .on_hover_change(move |s: &mut State, inside, tx| {
            if inside {
                s.prefetch(&hover_url, true);
            }
            tx.live_only();
        })
        .on_focus_change(move |s: &mut State, focused, tx| {
            if focused && tx.focus_visible() {
                s.prefetch(&focus_url, true);
            }
        })
}

/// The PR row's "start AI review" button.
fn start_ai_button(k: &'static Kit, url: &str, text: &str, help: String, again: bool) -> El {
    let key = format!("start-ai-{}", url_key(url));
    let url = url.to_owned();
    Button::new(text)
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |s: &mut State| crate::desktop::start_review_from_list(s, url.clone(), again))
        .build(k)
        .key(key)
        .help(help)
}

fn url_key(url: &str) -> String {
    url.trim_start_matches("https://github.com/").replace('/', "-")
}

// ---------------------------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------------------------

/// Shows Settings, listing the installed monospace fonts the first time.
pub fn open_settings(s: &mut State) {
    if s.page != Page::Settings {
        s.before_settings = s.page;
    }
    s.page = Page::Settings;
    if s.mono_fonts.is_none() {
        let mut fonts: Vec<String> = rune::text::installed_families().iter().filter(|f| f.monospace() && !f.name().to_lowercase().contains("emoji")).map(|f| f.name().to_owned()).collect();
        if !fonts.iter().any(|f| f == crate::settings::DEFAULT_CODE_FONT) {
            fonts.insert(0, crate::settings::DEFAULT_CODE_FONT.to_owned());
        }
        s.mono_fonts = Some(fonts);
    }
}

/// Esc in the diff: closes the comment box, then the Ask AI box, then clears the selection.
pub fn close_inline(s: &mut State) -> bool {
    let Some(p) = s.pr.as_mut().filter(|_| s.page == Page::Pr) else { return false };
    if p.approve_open {
        p.approve_open = false;
        p.review_body.focused = false;
    } else if p.composer.is_some() {
        p.composer = None;
    } else if p.inline_ask.is_some() {
        p.inline_ask = None;
    } else if p.selection.is_some() {
        p.selection = None;
    } else {
        return false;
    }
    p.sync_annotations();
    true
}

/// The shortcuts that work for the whole window, run before a focused text box sees the key:
/// the chat input would otherwise take ⌘I as italic and ⌘B as bold, and swallow the rest.
pub fn on_key_capture(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let window_wide = (ev.is_command('f') && (ev.mods.shift || ev.mods.alt))
        || (ev.key == rune::Key::Escape && s.pr.as_ref().is_some_and(|p| p.source.is_some()))
        || (ev.is_command('i') && !ev.mods.shift)
        || (ev.is_command('b') && !ev.mods.shift && !ev.mods.alt)
        || (ev.is_command('w') && !ev.mods.shift)
        || ev.is_command('3')
        || ev.is_command('=')
        || ev.is_command('+')
        || ev.is_command('-')
        || (ev.is_command('0') && !ev.mods.shift)
        || ev.is_command('/')
        || tab_step(ev, tx).is_some();
    window_wide && on_key(s, ev, tx)
}

/// ⇧⌘] / ⇧⌘[ go to the next / previous tab, as in Safari, Chrome and VS Code.
fn tab_step(ev: &KeyEvent, tx: &Tx) -> Option<bool> {
    use std::sync::LazyLock;
    static NEXT: LazyLock<rune::Chord> = LazyLock::new(|| rune::Chord::parse("mod+shift+]").unwrap());
    static PREV: LazyLock<rune::Chord> = LazyLock::new(|| rune::Chord::parse("mod+shift+[").unwrap());
    if NEXT.matches_tx(ev, tx) || NEXT.matches(ev) {
        Some(true)
    } else if PREV.matches_tx(ev, tx) || PREV.matches(ev) {
        Some(false)
    } else {
        None
    }
}

pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.shortcuts_open && ev.is_command('3') && !ev.mods.shift && !ev.mods.alt {
        inbox::set_mode(s, false, tx);
        return true;
    }
    // ⌘/ shows the keyboard shortcuts.
    if ev.is_command('/') {
        s.shortcuts_open = !s.shortcuts_open;
        return true;
    }
    if ev.key == rune::Key::Escape && s.shortcuts_open {
        s.shortcuts_open = false;
        return true;
    }
    // ⌘B (and Rune's ⇧⌘B / ⌃S) shows or hides the PR list.
    if (ev.is_command('b') && !ev.mods.shift && !ev.mods.alt) || rune_kit::shell::is_sidebar_toggle(ev) {
        s.sidebar.toggle();
        return true;
    }
    // ⇧⌘E shows or hides the changed-files tree.
    if ev.is_command('e') && ev.mods.shift {
        if let Some(p) = s.pr.as_mut() {
            p.show_tree = !p.show_tree;
        }
        return true;
    }
    // ⌘, opens Settings, as in every Mac app, and closes it again.
    if ev.is_command(',') {
        if s.page == Page::Settings {
            s.page = if s.before_settings == Page::Pr && s.pr.is_none() { Page::Home } else { s.before_settings };
        } else {
            open_settings(s);
        }
        return true;
    }
    // ⌘= / ⌘- zoom the whole window in / out, ⌘0 back to 100%, as in a browser.
    if ev.is_command('=') || ev.is_command('+') {
        s.settings.step_zoom(1);
        return true;
    }
    if ev.is_command('-') || ev.is_command('_') {
        s.settings.step_zoom(-1);
        return true;
    }
    if ev.is_command('0') && !ev.mods.shift {
        s.settings.step_zoom(0);
        return true;
    }
    // ⌘W closes the PR's tab; ⇧⌘] / ⇧⌘[ go to the next / previous tab.
    if ev.is_command('w') && !ev.mods.shift && s.page == Page::Pr {
        if let Some(url) = s.pr.as_ref().map(|p| p.url.clone()) {
            s.close_tab(&url);
            return true;
        }
    }
    if let Some(next) = tab_step(ev, tx) {
        if !s.tabs.is_empty() {
            s.cycle_tab(next);
        }
        return true;
    }
    // ⌘F finds in the diff; ⌘G / ⇧⌘G go to the next / previous match.
    if ev.is_command('f') && ev.mods.shift && s.page == Page::Pr {
        source::open_search(s, tx);
        return true;
    }
    if s.page == Page::Pr && s.pr.as_ref().is_some_and(|p| p.source.is_some()) {
        if ev.key == rune::Key::Escape {
            source::back(s, tx);
            return true;
        }
        if ev.is_command('f') || ev.is_command('1') || ev.is_command('2') {
            s.pr.as_mut().unwrap().source = None;
        } else if !matches!(ev.key, rune::Key::Command(_)) || ev.is_command('g') {
            return false;
        }
    }
    if ev.is_command('f') && ev.mods.alt && s.page == Page::Pr && let Some(view) = s.pr.as_mut() {
        view.tab = crate::state::PrTab::Changes;
        view.show_tree = true;
        view.progress.comments = false;
        view.file_filter.set_selection(0, view.file_filter.text.len());
        tx.focus_when_shown("file-filter", false);
        return true;
    }
    if ev.is_command('f') && !ev.mods.shift && s.page == Page::Pr && s.pr.is_some() {
        pr::open_find(s);
        return true;
    }
    if ev.is_command('g') && s.page == Page::Pr && s.pr.as_ref().is_some_and(|p| p.find.is_some() && p.tab == crate::state::PrTab::Changes && p.mode == crate::state::ViewMode::Original) {
        pr::step_find(s, !ev.mods.shift, tx);
        return true;
    }
    if ev.is_command('c') && ev.mods.shift && s.page == Page::Pr {
        pr::toggle_comments(s);
        return true;
    }
    if ev.key == rune::Key::Escape && close_inline(s) {
        return true;
    }
    if ev.is_command('i') {
        if s.desktop.chat_popped {
            crate::desktop::pop_out_chat(s, tx);
        } else if s.pr.is_some() {
            s.toggle_ai();
        }
        return true;
    }
    if ev.is_command('k') || ev.is_command('p') {
        crate::desktop::show_quick(s, tx);
        return true;
    }
    // ⌘↵ approves the open PR; pressed twice within 3 s so a stray chord can't approve.
    let own_pr = s.pr.as_ref().and_then(|p| p.detail.ready()).and_then(|d| d.metadata.get()).and_then(|m| m.viewer_did_author) == Some(true);
    if ev.key == rune::Key::Enter && ev.mods.cmd && !tx.text_focused() && s.page == Page::Pr && !own_pr && let Some(view) = s.pr.as_mut() {
        let Some(head) = view.head_sha() else { return true };
        if s.desktop.confirm_approval(&view.url, &head, std::time::Instant::now()) {
            s.submit_review("approve");
        } else {
            let prompt = if view.drafts.is_empty() { "Press ⌘↵ again to approve" } else { "Press ⌘↵ again to approve and publish all drafts" };
            crate::state::flash(view, prompt);
        }
        return true;
    }
    if ev.is_command('r') {
        match s.page {
            Page::Pr => s.refresh_pr(),
            Page::Feed => s.load_feed(true),
            Page::Home | Page::Settings if !s.settings.pull_requests_sidebar => inbox::refresh(s),
            Page::Home | Page::Settings => s.load_prs(true),
        }
        return true;
    }
    if ev.is_command('e') {
        if let Some(mode) = s.pr.as_ref().map(|p| p.mode) {
            s.set_mode(if mode == crate::state::ViewMode::Reading { crate::state::ViewMode::Original } else { crate::state::ViewMode::Reading });
        }
        return true;
    }
    if ev.is_command('1') || ev.is_command('2') {
        if let Some(pr) = s.pr.as_mut() {
            pr.tab = if ev.is_command('1') { crate::state::PrTab::Overview } else { crate::state::PrTab::Changes };
        }
        return true;
    }
    if tx.text_focused() {
        return false;
    }
    // With lines selected: `c` comments, `a` asks the AI, inline under them.
    if s.page == Page::Pr && s.pr.as_ref().is_some_and(|p| p.tab == crate::state::PrTab::Changes && p.selection.is_some()) && ev.mods == Default::default() {
        if let rune::Key::Text(t) = &ev.key {
            match t.as_str() {
                "c" => {
                    let sel = s.pr.as_ref().and_then(|p| p.selection).unwrap();
                    pr::open_composer(s, sel, String::new(), tx);
                    return true;
                }
                "a" => {
                    s.ask_inline();
                    return true;
                }
                _ => {}
            }
        }
    }
    if let Some(pr) = s.pr.as_mut().filter(|_| s.page == Page::Pr) {
        if pr.tab == crate::state::PrTab::Changes {
            if pr.scope.is_none() && pr.mode == crate::state::ViewMode::Original && ev.mods == Default::default()
                && let rune::Key::Text(key) = &ev.key && matches!(key.as_str(), "n" | "p")
            {
                pr::step_review(s, key == "n", tx);
                return true;
            }
            if pr.tracking() && let rune::Key::Text(key) = &ev.key {
                if ev.mods.shift && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && key.eq_ignore_ascii_case("r") {
                    pr.mark_reviewed(pr.diff.visible_file(), None, tx);
                    return true;
                }
                if key == "e" && ev.mods == Default::default() {
                    if pr.progress.filter == crate::progress::Filter::All {
                        pr.toggle_context();
                    } else {
                        crate::state::flash(pr, "Choose All to expand unchanged lines");
                    }
                    return true;
                }
            }
            return pr.diff.key(ev, tx);
        }
    }
    false
}
