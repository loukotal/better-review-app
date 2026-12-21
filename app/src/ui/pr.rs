//! The PR pane: header, Overview tab, and Changes tab (file tree + virtualized diff with GitHub
//! threads, AI findings and the inline comment composer as diff annotations).

use rune_kit::ScrollBar as _;
use rune::{El, ScrollSpec, TextEdit, Tx, col, row};
use rune_kit::diff::{Annotation, DiffMode, DiffView, FoldRow, LineRange, LineRef, Side};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, Callout, ControlSize, FileNode, Kit, SegmentedControl, Select, SelectOption, Spinner,
    State as KitState, TextArea, Tree, TreeItem,
};

use super::{ci_color, dot, label, spacer};
use crate::state::{Change, Composer, Load, PrTab, PrView, State, ViewMode, open_external};
use crate::tokens::Severity;
use crate::types::*;

fn pr(s: &State) -> &PrView {
    s.pr.as_ref().expect("pr view without a PR")
}

pub fn view(s: &State, k: &'static Kit, layer: &mut Vec<El>) -> El {
    let c = &k.c;
    let p = pr(s);
    if let Some(browser) = &p.source { return super::source::view(browser, k); }
    let body = match p.tab {
        PrTab::Overview => overview(s, k),
        PrTab::Changes => changes(s, k, layer),
    };
    let mut page = col().w_full().h_full().min_h(0.0).fill(c.bg_base).child(header(s, k).key("pr-header"));
    if p.outbox.open {
        page = page.child(outbox_panel(p, k));
    }
    if let Some((false, msg)) = &p.notice {
        let callout = Callout::danger();
        page = page.child(
            row().w_full().px(16.0).pb(8.0).child(
                callout
                    .title(msg.clone())
                    .trailing(Button::new("Dismiss").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| {
                        if let Some(p) = s.pr.as_mut() {
                            p.notice = None;
                        }
                    }).build(k))
                    .build(k)
                    .w_full(),
            ).key("pr-notice"),
        );
    }
    if p.approve_open {
        page = page.child(approve_box(s, k));
    }
    page.child(body.key(if p.tab == PrTab::Overview { "pr-overview" } else { "pr-changes" }))
}

fn outbox_panel(p: &PrView, k: &'static Kit) -> El {
    let c = &k.c;
    let queue = &p.outbox;
    let mut list = col().w_full().gap(6.0).px(16.0).pb(8.0).max_h(180.0).scroll(ScrollSpec::default());
    if queue.unavailable {
        list = list.child(label("GitHub outbox unavailable. Showing last known state.", k.ty.small, c.danger.icon));
    }
    let mut active = queue.snapshot.operations.iter().filter(|op| op.active()).peekable();
    if active.peek().is_none() && !queue.unavailable {
        list = list.child(label("No pending GitHub writes", k.ty.small, c.text_muted));
    }
    let revision = queue.snapshot.revision;
    let count = queue.snapshot.operations.iter().filter(|op| op.can_cancel()).count();
    if queue.busy {
        list = list.child(row().gap(6.0).items_center().child(Spinner::new().size(12.0).build(k))
            .child(label("Updating outbox…", k.ty.small, c.text_muted)));
    } else if count > 0 && !queue.unavailable {
        let mut actions = row().w_full().items_center().gap(8.0);
        if queue.confirm_all {
            actions = actions.child(label(format!("Cancel {count} unsent on this PR?"), k.ty.small_medium, c.text_strong))
                .child(spacer())
                .child(Button::new("Keep").variant(ButtonVariant::Ghost).control_size(ControlSize::Small)
                    .on_press(|s: &mut State| { if let Some(p) = s.pr.as_mut() { p.outbox.confirm_all = false; } }).build(k))
                .child(Button::new("Confirm cancel all").control_size(ControlSize::Small)
                    .on_press(move |s: &mut State| s.cancel_outbox(None, revision)).build(k));
        } else {
            actions = actions.child(label("Queued and failed writes", k.ty.small_medium, c.text_muted))
                .child(spacer())
                .child(Button::new("Cancel all").control_size(ControlSize::Small)
                    .on_press(|s: &mut State| { if let Some(p) = s.pr.as_mut() { p.outbox.confirm_all = true; } }).build(k));
        }
        list = list.child(actions);
    }
    for op in active {
        let id = op.command.operation_id.clone();
        let action = &op.command.action;
        let status = match op.status.as_str() {
            "queued" => "Queued",
            "inflight" => "Sending",
            "retry-failed" => "Failed",
            "uncertain" => "Delivery uncertain · Check GitHub before posting again",
            other => other,
        };
        let mut line = row().w_full().gap(8.0).items_center()
            .child(label(format!("{} · {status} · Attempts {}", action.kind.replace('-', " "), op.attempts), k.ty.small_medium, c.text_strong));
        if let Some(body) = &action.body {
            line = line.child(label(body.lines().next().unwrap_or_default().to_owned(), k.ty.small, c.text_muted).truncate());
        }
        line = line.child(spacer());
        if !queue.busy && !queue.confirm_all && !queue.unavailable {
            if op.can_retry() {
                let retry = id.clone();
                line = line.child(Button::new("Retry").control_size(ControlSize::Small)
                    .on_press(move |s: &mut State| s.retry_outbox(retry.clone())).build(k));
            }
            if op.can_cancel() {
                line = line.child(Button::new("Cancel").variant(ButtonVariant::Ghost).control_size(ControlSize::Small)
                    .on_press(move |s: &mut State| s.cancel_outbox(Some(&id), revision)).build(k)
                    .help("Cancel this write. Other queued writes may send immediately."));
            }
        }
        list = list.child(line.key(op.command.operation_id.clone()));
        if let Some(error) = &op.error {
            list = list.child(label(error.message.clone(), k.ty.small, c.danger.icon).wrap());
        }
    }
    list.scroll_bar(k).key("github-outbox")
}

fn toggle_approve(s: &mut State) {
    if let Some(p) = s.pr.as_mut() {
        p.approve_open = !p.approve_open;
        p.review_body.focused = p.approve_open;
    }
}

fn approve_now(s: &mut State) {
    s.submit_review("approve");
    if let Some(p) = s.pr.as_mut() {
        p.approve_open = false;
    }
}

/// Approve with an optional comment, under the header.
fn approve_box(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let p = pr(s);
    let area = TextArea::new(&p.review_body)
        .width(None)
        .placeholder("Leave a comment (optional, Markdown). ⌘↵ to approve")
        .auto_grow(2, 10)
        .on_edit(|s: &mut State| match s.pr.as_mut() {
            Some(p) => &mut p.review_body,
            None => &mut s.scratch_review,
        })
        .on_submit(|s: &mut State, _| approve_now(s))
        .build(k)
        .key("approve-area");
    row().w_full().px(16.0).pb(8.0).key("approve-box").child(
        card(k)
            .w_full()
            .on_key_preview(esc_closes)
            .child(label(if p.drafts.is_empty() { "Approve this pull request".into() } else { format!("Approve and publish all {} drafts", p.drafts.len()) }, k.ty.small_medium, c.text_muted))
            .child(area)
            .child(
                row()
                    .gap(8.0)
                    .child(spacer())
                    .child(Button::new("Cancel").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(toggle_approve).build(k))
                    .child(Button::new("Approve").variant(ButtonVariant::Submit).control_size(ControlSize::Small).on_press(approve_now).build(k)),
            ),
    )
}

fn header(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let p = pr(s);
    let core = p.core.ready();
    let status = p.extras.ready().map(|x| &x.status);
    let meta = p.detail.ready().and_then(|d| d.metadata.get());
    let title = meta.map(|m| m.title.clone()).or_else(|| status.map(|st| st.title.clone())).filter(|t| !t.is_empty()).unwrap_or_else(|| {
        if p.core.is_loading() { "Loading…".into() } else { p.url.clone() }
    });
    let state = meta.map(|m| m.state.to_uppercase()).or_else(|| status.map(|st| st.state.to_uppercase())).unwrap_or_default();
    let draft = p.draft();
    let (state_label, variant) = match state.as_str() {
        "MERGED" => ("Merged", BadgeVariant::Accent),
        "CLOSED" => ("Closed", BadgeVariant::Danger),
        _ if draft => ("Draft", BadgeVariant::Subtle),
        "OPEN" => ("Open", BadgeVariant::Success),
        _ => ("", BadgeVariant::Neutral),
    };
    let mut line1 = row().w_full().gap(10.0).items_center();
    if !state_label.is_empty() {
        line1 = line1.child(Badge::new(state_label).variant(variant).build(k).key("state"));
    }
    line1 = line1.child(label(title, k.ty.body_medium, c.text_strong).truncate().grow(1.0).key("title"));
    if let Some((true, msg)) = &p.notice {
        line1 = line1.child(label(format!("✓ {msg}"), k.ty.small, c.success.icon).key("pr-flash"));
    }
    let url = p.url.clone();
    line1 = line1
        .child(Button::new("GitHub").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(move |_: &mut State| open_external(&url)).build(k))
        // "Refreshing…" while cached data is on screen and its refetch is out.
        .child(Button::new(if p.stale != 0 { "Refreshing…" } else { "Refresh" }).variant(ButtonVariant::Ghost).control_size(ControlSize::Small).shortcut("⌘R").on_press(|s: &mut State| s.refresh_pr()).build(k));
    if !p.drafts.is_empty() {
        let title = if p.sending_review { "Sending review…".to_owned() } else { format!("Review drafts ({})", p.drafts.len()) };
        line1 = line1.child(Button::new(title).variant(ButtonVariant::Neutral).control_size(ControlSize::Small)
            .on_press(|s: &mut State| if let Some(p) = &mut s.pr {
                p.tab = PrTab::Overview;
                p.approve_open = false;
            }).build(k));
    }
    let approved = if p.optimistic_approved {
        Some("APPROVED".to_owned())
    } else {
        p.detail.ready().and_then(|d| d.merge_capabilities.get()).and_then(|m| m.review_decision.clone()).or_else(|| status.and_then(|st| st.review_decision.clone()))
    };
    let mine = meta.and_then(|m| m.viewer_did_author) == Some(true);
    let approve = if approved.as_deref() == Some("APPROVED") {
        // Green once approved; still opens the box to approve again with a comment.
        row()
            .key("approved")
            .px(10.0)
            .h(26.0)
            .items_center()
            .radius(k.radius.sm)
            .role("button")
            .label("Approved")
            .fill(c.success.bg)
            .border(1.0, c.success.border)
            .child(label("Approved ✓", k.ty.small_medium, c.success.fg))
            .on_press(move |s: &mut State| {
                if !mine {
                    toggle_approve(s)
                }
            })
    } else {
        Button::new("Approve").variant(ButtonVariant::Submit).control_size(ControlSize::Small).on_press(toggle_approve).build(k)
    };
    let can_stage = p.detail.ready().and_then(|d| d.stage_capabilities.get()).is_some_and(|c| c.can_set_draft);
    // Only the author marks their own PR ready (a maintainer could, but it isn't a reviewer's call).
    if mine && draft && state == "OPEN" && can_stage {
        line1 = line1.child(Button::new("Ready for review").variant(ButtonVariant::Submit).control_size(ControlSize::Small).on_press(|s: &mut State| s.set_draft(false)).build(k).key("ready"));
    }
    // GitHub doesn't let authors approve their own pull requests; they still see "Approved".
    if !mine || approved.as_deref() == Some("APPROVED") {
        line1 = line1.child(approve);
    }

    let mut line2 = row().w_full().gap(10.0).items_center();
    if let Some(m) = meta {
        line2 = line2.child(label(format!("{} wants to merge {} into {}", m.author.clone().unwrap_or_default(), m.head.name, m.base.name), k.ty.small, c.text_muted).truncate());
    } else if let Some(st) = status {
        line2 = line2.child(label(format!("{} · {}", st.author, st.head_ref), k.ty.small, c.text_muted));
    }
    if let Some(core) = core {
        let (a, d) = p.diff.files().iter().fold((0, 0), |(a, d), f| (a + f.additions(), d + f.deletions()));
        line2 = line2
            .child(label(format!("{} {}", p.file_count, if p.file_count == 1 { "file" } else { "files" }), k.ty.small, c.text_faint))
            .child(label(format!("+{a}"), k.ty.small, c.success.icon))
            .child(label(format!("−{d}"), k.ty.small, c.danger.icon))
            .child(label(format!("{} commits", core.commits.len()), k.ty.small, c.text_faint));
    }
    if p.pending_writes > 0 {
        line2 = line2.child(row().gap(6.0).items_center().child(Spinner::new().size(12.0).build(k)).child(label(format!("Syncing {} to GitHub", p.pending_writes), k.ty.small, c.text_muted)));
    }
    let checks = check_summary(p);
    if let Some((passed, total, state)) = checks {
        line2 = line2.child(row().gap(5.0).items_center().child(dot(ci_color(k, state), 7.0)).child(label(format!("Checks {passed}/{total}"), k.ty.small, c.text_muted)));
    }
    let tabs = SegmentedControl::new(&["Overview".to_string(), format!("Changes ({})", p.file_count)], Some(if p.tab == PrTab::Overview { 0 } else { 1 }))
        .as_tabs()
        .fit()
        .on_pick(|s: &mut State, i, _| {
            if let Some(p) = s.pr.as_mut() {
                p.tab = if i == 0 { PrTab::Overview } else { PrTab::Changes };
            }
        })
        .build(k);
    let count = p.outbox.snapshot.operations.iter().filter(|op| op.active()).count();
    let title = if p.outbox.unavailable { "GitHub outbox unavailable".into() } else { format!("GitHub outbox ({count})") };
    let outbox = Button::new(title).variant(ButtonVariant::Ghost).control_size(ControlSize::Small)
        .on_press(|s: &mut State| {
            if let Some(p) = s.pr.as_mut() {
                p.outbox.open = !p.outbox.open;
                p.outbox.confirm_all = false;
                if p.outbox.open { s.refresh_outbox(); }
            }
        }).build(k);
    let navigation = row().w_full().items_center().child(tabs).child(spacer()).child(outbox);
    col().w_full().px(16.0).pt(8.0).pb(8.0).gap(6.0).child(line1).child(line2).child(navigation)
}

fn check_summary(p: &PrView) -> Option<(usize, usize, &'static str)> {
    let checks: Vec<(String, Option<String>)> = match p.detail.ready().and_then(|d| d.checks.get()) {
        Some(cs) => cs.iter().map(|c| (c.status.to_lowercase(), c.conclusion.clone().map(|x| x.to_lowercase()))).collect(),
        None => p.extras.ready()?.status.checks.iter().map(|c| (c.status.to_lowercase(), c.conclusion.clone())).collect(),
    };
    if checks.is_empty() {
        return None;
    }
    let passed = checks.iter().filter(|(_, c)| matches!(c.as_deref(), Some("success" | "neutral" | "skipped"))).count();
    let failed = checks.iter().any(|(_, c)| matches!(c.as_deref(), Some("failure" | "timed_out" | "cancelled" | "action_required" | "error")));
    let pending = checks.iter().any(|(st, c)| c.is_none() || st != "completed");
    Some((passed, checks.len(), if failed { "FAILURE" } else if pending { "PENDING" } else { "SUCCESS" }))
}

// ---------------------------------------------------------------------------------------------
// Changes
// ---------------------------------------------------------------------------------------------

fn diff_of(s: &State) -> &rune_kit::diff::DiffState {
    match s.pr.as_ref() {
        Some(p) => &p.diff,
        None => &s.fallback_diff,
    }
}

fn diff_of_mut(s: &mut State) -> &mut rune_kit::diff::DiffState {
    if s.pr.is_some() { &mut s.pr.as_mut().unwrap().diff } else { &mut s.fallback_diff }
}

fn changes(s: &State, k: &'static Kit, layer: &mut Vec<El>) -> El {
    let c = &k.c;
    let p = pr(s);
    match &p.core {
        Load::Loading | Load::Idle => return centered(k, "Loading diff…", true),
        Load::Failed(e) => return col().padding(16.0).child(Callout::danger().title("Could not load the pull request").description(e.clone()).build(k)),
        Load::Ready(_) => {}
    }
    let toolbar = changes_toolbar(s, k, layer);
    let mut content = col().grow(1.0).min_h(0.0).h_full().min_w(0.0);
    if p.mode == ViewMode::Reading {
        match &p.reading {
            Load::Loading | Load::Idle => return col().w_full().grow(1.0).child(toolbar).child(centered(k, "Building the reading view — the AI is analysing the diff. This can take a minute.", true)),
            Load::Failed(e) => {
                return col().w_full().grow(1.0).child(toolbar).child(
                    col().padding(16.0).gap(8.0).child(Callout::danger().title("Reading view failed").description(e.clone()).build(k)).child(
                        Button::new("Try again").on_press(|s: &mut State| s.load_reading(true)).build(k),
                    ),
                );
            }
            Load::Ready(r) => content = content.child(reading_report(s, k, r)),
        }
    }
    if p.scope_loading {
        content = content.child(row().px(16.0).py(6.0).gap(8.0).child(Spinner::new().size(12.0).build(k)).child(label("Loading commit…", k.ty.small, c.text_muted)));
    }
    let diff = DiffView::new(diff_of, diff_of_mut)
        .code_font(k.ty.mono)
        .syntax_theme(crate::ui::syntax(k))
        .key("diff")
        .fold_row(FoldRow::LineInfo)
        .header_actions(move |s: &State, i| super::review::header(pr(s), k, i))
        .scroll_bar(true)
        .annotation(move |s: &State, a: &Annotation| annotation(s, k, a))
        // Collapse and expand a file at once, both ways: the virtualized rows faded out in
        // place and the files below jumped afterwards.
        .on_file_toggle(|_: &mut State, _, _, tx: &mut Tx| tx.instant())
        .on_comment(|s: &mut State, range: LineRange, tx: &mut Tx| open_composer(s, range, String::new(), tx))
        .on_select(|s: &mut State, sel, tx| {
            if (tx.mods().cmd || tx.mods().ctrl) && let Some(range) = sel {
                super::source::open_line(s, range);
            }
            if let Some(p) = s.pr.as_mut() {
                p.selection = sel;
                p.sync_annotations();
            }
        })
        .on_visible_file(|s: &mut State, i| {
            if let Some(p) = s.pr.as_mut() {
                if let Some(path) = p.diff.files().get(i).map(|f| f.path().to_owned()) {
                    p.files.select(&path);
                }
            }
        })
        .build(s, k);
    if p.find.is_some() && p.mode == ViewMode::Original {
        content = content.child(find_bar(s, k));
    }
    if p.tracking() {
        content = content.child(super::review::filters(p, k));
    }
    content = if p.tracking() && p.file_count == 0 {
        content.child(centered(k, match p.progress.filter {
            crate::progress::Filter::Remaining => "All changes reviewed",
            crate::progress::Filter::Reviewed => "Mark a file or select a line to review a hunk",
            crate::progress::Filter::All => "No changed files",
        }, false))
    } else { content.child(diff.grow(1.0).min_h(0.0)) };
    let mut body = row().w_full().grow(1.0).min_h(0.0);
    if p.show_tree {
        body = body.child(if p.tracking() && p.progress.comments { super::review::comments(p, k) } else { file_tree(s, k) });
    }
    if s.inspector.is_open() && !s.desktop.chat_popped {
        content = content.pr(8.0);
    }
    body = body.child(content);
    col().w_full().grow(1.0).min_h(0.0).child(toolbar.key("changes-toolbar")).child(body.key("changes-body"))
}

fn centered(k: &Kit, msg: &str, spin: bool) -> El {
    let mut r = row().gap(10.0).items_center();
    if spin {
        r = r.child(Spinner::new().build(k));
    }
    col().w_full().grow(1.0).center().padding(24.0).child(r.child(label(msg, k.ty.ui, k.c.text_muted).wrap().max_w(520.0)))
}

fn changes_toolbar(s: &State, k: &'static Kit, layer: &mut Vec<El>) -> El {
    let c = &k.c;
    let p = pr(s);
    let commits = p.core.ready().map(|c| c.commits.clone()).unwrap_or_default();
    let mut options = vec![SelectOption::new("full", format!("Full PR ({} commits)", commits.len()))];
    for cm in commits.iter().rev() {
        let first = cm.message.lines().next().unwrap_or("").chars().take(60).collect::<String>();
        options.push(SelectOption::new(cm.sha.clone(), format!("{} {first}", &cm.sha[..7.min(cm.sha.len())])).detail(cm.author.login.clone()));
    }
    let current = p.scope.clone().unwrap_or_else(|| "full".into());
    let scope = Select::options("scope", options)
        .label("Diff scope")
        .current(Some(&current))
        .open(p.open_select == Some("scope"))
        .width(300.0)
        .menu_width(440.0)
        .on_toggle(|s: &mut State| {
            if let Some(p) = s.pr.as_mut() {
                p.open_select = if p.open_select == Some("scope") { None } else { Some("scope") };
            }
        })
        .on_close(|s: &mut State| {
            if let Some(p) = s.pr.as_mut() {
                p.open_select = None;
            }
        })
        .on_choose(|s: &mut State, id: &str, _| {
            if let Some(p) = s.pr.as_mut() {
                p.open_select = None;
            }
            s.set_scope(if id == "full" { None } else { Some(id.to_owned()) });
        })
        .build(k, layer);
    let mode = SegmentedControl::new(&["Original", "Reading"], Some(if p.mode == ViewMode::Reading { 1 } else { 0 }))
        .fit()
        .help(1, "AI reading view: noise removed, with design, blast-radius and review-focus notes")
        .on_pick(|s: &mut State, i, _| s.set_mode(if i == 1 { ViewMode::Reading } else { ViewMode::Original }))
        .build(k);
    let split = p.diff.mode() == DiffMode::Split;
    let layout = SegmentedControl::new(&["Unified", "Split"], Some(split as usize))
        .fit()
        .on_pick(|s: &mut State, i, tx: &mut Tx| {
            tx.motion(rune::tok::motion::SNAPPY);
            if let Some(p) = s.pr.as_mut() {
                p.diff.set_mode(if i == 1 { DiffMode::Split } else { DiffMode::Unified });
            }
            // Remembered for the next PR (also in Settings).
            s.settings.diff_layout = Some(if i == 1 { "split" } else { "unified" }.into());
            s.settings.save();
        })
        .build(k);
    let tree = Button::new(if p.show_tree { "Hide files" } else { "Files" })
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .shortcut("⇧⌘E")
        .on_press(|s: &mut State| {
            if let Some(p) = s.pr.as_mut() {
                p.show_tree = !p.show_tree;
            }
        })
        .build(k);
    let comments = Button::new(if p.show_comments { "Hide comments" } else { "Comments" })
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .shortcut("⇧⌘C")
        .on_press(toggle_comments)
        .build(k);
    let controls = row().key("changes-bar").w_full().flex_wrap().px(12.0).py(6.0).gap(8.0).items_center().border_sides([0.0, 0.0, 1.0, 0.0], c.border_weak).child(tree).child(scope).child(mode).child(layout).child(comments);
    let threads = p.threads().iter().filter(|thread| thread.line.is_some() && thread.is_resolved != Some(true)).count();
    let ai = p.ai_annotations().len();
    if threads + ai == 0 {
        return controls;
    }
    let mut bar = row().w_full().flex_wrap().px(12.0).py(4.0).gap(6.0).items_center().border_sides([0.0, 0.0, 1.0, 0.0], c.border_weak);
    let mut counts = Vec::new();
    if threads > 0 {
        let hidden = if p.show_comments { "" } else { " (hidden)" };
        counts.push(format!("{threads} open thread{}{hidden}", if threads == 1 { "" } else { "s" }));
    }
    if ai > 0 {
        counts.push(format!("{ai} AI finding{}", if ai == 1 { "" } else { "s" }));
    }
    bar = bar.child(label(counts.join(" · "), k.ty.small, c.text_muted)).child(spacer());
    if p.scope.is_none() && p.mode == ViewMode::Original && (ai > 0 || p.show_comments) {
        for (title, forward) in [("Previous", false), ("Next", true)] {
            bar = bar.child(Button::new(title).variant(ButtonVariant::Ghost).control_size(ControlSize::Small)
                .help("Jump between visible open threads and AI findings")
                .shortcut(if forward { "N" } else { "P" })
                .on_press_tx(move |s: &mut State, tx| step_review(s, forward, tx)).build(k));
        }
    }
    if ai > 0 {
        bar = bar.child(
            Button::new("Copy all findings")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Copy every AI finding with its file and line, to paste to an agent")
                .on_press_tx(|s: &mut State, tx: &mut Tx| {
                    let Some(p) = s.pr.as_mut() else { return };
                    let all = p.ai_annotations();
                    let n = all.len();
                    tx.copy(crate::tokens::findings_for_agent(&p.url, &all));
                    crate::state::flash(p, &format!("Copied {n} finding{}", if n == 1 { "" } else { "s" }));
                })
                .build(k)
                .key("copy-findings"),
        );
    }
    col().w_full().child(controls).child(bar)
}

fn review_stop(mut stops: Vec<(usize, LineRef)>, cursor: Option<(usize, LineRef)>, forward: bool) -> Option<(usize, LineRef)> {
    let key = |&(file, at): &(usize, LineRef)| (file, at.line, at.side == Side::New);
    stops.sort_unstable_by_key(key);
    if !forward {
        stops.reverse();
    }
    stops.iter().find(|stop| cursor.is_none_or(|current| {
        if forward { key(stop) > key(&current) } else { key(stop) < key(&current) }
    })).or_else(|| stops.first()).copied()
}

pub fn step_review(s: &mut State, forward: bool, tx: &mut Tx) {
    let Some(view) = s.pr.as_mut() else { return };
    let stops = view.diff.annotations().iter().filter(|note| {
        if let Some(id) = note.id.strip_prefix("gh:").and_then(|id| id.parse().ok()) {
            view.comment(id).is_some_and(|thread| thread.is_resolved != Some(true))
        } else {
            view.ai_annotation(&note.id).is_some()
        }
    }).map(|note| (note.file, note.at)).collect();
    if let Some((file, at)) = review_stop(stops, view.review_cursor, forward) {
        view.review_cursor = Some((file, at));
        view.diff.scroll_to_line(file, at, tx);
    } else {
        crate::state::flash(view, "No visible threads or findings in this diff");
    }
}

// ---------------------------------------------------------------------------------------------
// Find in the diff (⌘F)
// ---------------------------------------------------------------------------------------------

fn find_bar(s: &State, k: &'static Kit) -> El {
    let Some(f) = pr(s).find.as_ref() else { return rune::el() };
    let total = f.matches.len();
    let mut bar = rune_kit::FindBar::new(&f.edit)
        .appearance(rune_kit::FindBarAppearance::Inline)
        .placeholder("Find in changes")
        .input_key("diff-find-input")
        .option(rune_kit::Switch::new(f.changed_only).label("Changed lines only").on_toggle_tx(|s: &mut State, tx| {
            let Some(view) = s.pr.as_mut() else { return };
            let Some(find) = view.find.as_mut() else { return };
            find.changed_only = !find.changed_only;
            view.refind();
            step_find(s, true, tx);
            tx.focus("diff-find-input", false);
        }).build(k))
        .matches(f.active, total)
        .on_edit(|s: &mut State| &mut s.pr.as_mut().and_then(|p| p.find.as_mut()).expect("find open").edit)
        .on_change(|s: &mut State, tx: &mut Tx| {
            if let Some(p) = s.pr.as_mut() {
                p.refind();
            }
            step_find(s, true, tx);
        })
        .on_step(step_find)
        .on_close(|s: &mut State, _: &mut Tx| close_find(s));
    if total >= crate::find::MOST {
        bar = bar.status_text(format!("{}+ matches", crate::find::MOST));
    }
    bar.build(k).key("diff-find")
}

/// Opens the find bar (or selects its query again when open) on the Changes tab.
pub fn open_find(s: &mut State) {
    let Some(p) = s.pr.as_mut() else { return };
    p.tab = PrTab::Changes;
    if p.mode != ViewMode::Original {
        return;
    }
    let f = p.find.get_or_insert_with(Default::default);
    f.edit.focused = true;
    let len = f.edit.text.len();
    f.edit.set_selection(0, len);
    if f.matches.is_empty() {
        p.refind();
    }
}

pub fn close_find(s: &mut State) {
    let Some(p) = s.pr.as_mut() else { return };
    if p.find.take().is_some() {
        p.diff.set_selection(p.selection);
    }
}

/// Goes to the next (or previous) match, wrapping, and marks its line.
pub fn step_find(s: &mut State, forward: bool, tx: &mut Tx) {
    let Some(p) = s.pr.as_mut() else { return };
    let Some(f) = p.find.as_mut() else { return };
    let n = f.matches.len();
    if n == 0 {
        f.active = None;
        p.diff.set_selection(p.selection);
        return;
    }
    let i = match f.active {
        None if !forward => n - 1,
        None => 0,
        Some(i) if forward => (i + 1) % n,
        Some(i) => (i + n - 1) % n,
    };
    f.active = Some(i);
    let (file, at) = f.matches[i];
    p.diff.scroll_to_line(file, at, tx);
    p.diff.set_selection(Some(LineRange::line(file, at)));
}

pub fn toggle_comments(s: &mut State) {
    let Some(p) = s.pr.as_mut() else { return };
    p.show_comments = !p.show_comments;
    p.sync_annotations();
    s.settings.hide_diff_comments = !p.show_comments;
    s.settings.save();
}

fn reading_report(s: &State, k: &'static Kit, r: &ReadingDiff) -> El {
    let c = &k.c;
    let p = pr(s);
    let st = &r.stats;
    let head = row()
        .w_full()
        .gap(10.0)
        .items_center()
        .child(label("Reading view", k.ty.ui_medium, c.text_strong))
        .child(label(
            format!(
                "{} → {} changed lines ({:.0}% less) · {} → {} files · {}{}",
                st.original_changed_lines, st.reading_changed_lines, st.compression_percent, st.original_files, st.reading_files, r.model, if r.cached { " · cached" } else { "" }
            ),
            k.ty.small,
            c.text_muted,
        ).truncate())
        .child(spacer())
        .child(Button::new("Regenerate").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| s.load_reading(true)).build(k))
        .child(
            Button::new(if p.reading_open { "Hide report" } else { "Show report" })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| {
                    if let Some(p) = s.pr.as_mut() {
                        p.reading_open = !p.reading_open;
                    }
                })
                .build(k),
        );
    let mut panel = col().key("reading-report").w_full().px(16.0).py(10.0).gap(8.0).fill(c.surface_weak).border_sides([0.0, 0.0, 1.0, 0.0], c.border_weak).child(head);
    if p.reading_open {
        let md = if r.report_markdown.trim().is_empty() { r.summary.clone() } else { r.report_markdown.clone() };
        panel = panel.child(col().w_full().max_h(320.0).scroll(ScrollSpec::default()).child(crate::ui::md_pr(md).selectable(true).build(k)));
    }
    panel
}

fn show_file(view: &mut PrView, path: &str, tx: &mut Tx) {
    if let Some(index) = view.diff.file_index(path) {
        view.diff.set_collapsed(index, false);
        view.diff.scroll_to_file(index, tx);
        view.files.select(path);
    }
}

fn file_tree(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let p = pr(s);
    let filter = rune_kit::TextInput::new(&p.file_filter)
        .width(None)
        .placeholder("Filter files  ⌥⌘F")
        .clear_button()
        .clear_button_label("Clear file filter")
        .on_action(|s: &mut State, tx| {
            if let Some(view) = s.pr.as_mut() {
                view.file_filter = TextEdit::default();
                view.filter_files();
                tx.focus("file-filter", false);
            }
        })
        .on_edit(|s: &mut State| &mut s.pr.as_mut().expect("PR open").file_filter)
        .on_change(|s: &mut State, _| {
            if let Some(view) = s.pr.as_mut() {
                view.filter_files();
            }
        })
        .on_key(|s: &mut State, event, tx| {
            if event.key != rune::Key::Escape { return false; }
            if let Some(view) = s.pr.as_mut() {
                view.file_filter = TextEdit::default();
                view.filter_files();
                tx.blur();
            }
            true
        })
        .on_submit(|s: &mut State, tx| {
            let Some(view) = s.pr.as_mut() else { return };
            let first = (0..view.files.visible_len())
                .filter_map(|row| view.files.visible_id(row))
                .find(|path| view.files.get(path).is_some_and(|node| !node.dir))
                .map(str::to_owned);
            if let Some(path) = first {
                show_file(view, &path, tx);
                tx.blur();
            }
        })
        .build(k).key("file-filter");
    let reviewed = p.progress.complete.clone();
    let tracking = p.tracking();
    let tree = Tree::new(
        |s: &State| match s.pr.as_ref() {
            Some(p) => &p.files,
            None => &s.fallback_tree,
        },
        |s: &mut State| {
            if s.pr.is_some() { &mut s.pr.as_mut().unwrap().files } else { &mut s.fallback_tree }
        },
        |n: &FileNode<Change>| n.name.as_str(),
    )
    .name("Changed files")
    .row(move |n, r| {
        let item = TreeItem::file(n, r);
        match n.data {
            Some(ch) => {
                let color = match ch.status {
                    'A' => k.c.success.icon,
                    'D' => k.c.danger.icon,
                    _ => k.c.warning.icon,
                };
                let marker = if !tracking { ch.status } else if reviewed.contains(&n.path) { '✓' } else { '●' };
                let tint = match marker { '✓' => k.c.success.icon, '●' => k.c.warning.icon, _ => color };
                item.changes(ch.added, ch.removed).trailing(label(marker.to_string(), k.ty.text_xsmall_medium, tint).key("status").w(12.0))
            }
            None => item,
        }
    })
    .scroll_bar(true)
    // Expand/collapse at once: the virtualized rows faded out in place and the rows below
    // jumped afterwards, which looked broken.
    .on_toggle(|_: &mut State, _: &str, _: bool, tx: &mut Tx| tx.instant())
    .on_select(|s: &mut State, id: &str, tx: &mut Tx| {
        if let Some(p) = s.pr.as_mut() {
            show_file(p, id, tx);
        }
    })
    .build(s, k)
    .grow(1.0)
    .min_h(0.0);
    let count = if p.files.is_filtering() {
        let matches = p.diff.files().iter().filter(|file| p.files.is_match(file.path())).count();
        if matches == 0 { "No matching files".into() } else { format!("{matches} of {} files", p.file_count) }
    } else if p.file_count == 1 {
        "1 file".into()
    } else {
        format!("{} files", p.file_count)
    };
    col()
        .key("file-tree")
        .w(250.0)
        .h_full()
        .min_h(0.0)
        .py(6.0)
        .border_sides([0.0, 1.0, 0.0, 0.0], c.border_weak)
        .child(col().w_full().px(10.0).pb(6.0).gap(6.0).child(if tracking { super::review::navigation(p, k) } else { rune::el() }).child(filter).child(label(count, k.ty.small_medium, c.text_muted)))
        .child(tree)
}

/// Shows `path` (at `line`, if not 0) in the Changes tab.
pub fn jump_to(s: &mut State, path: &str, line: u32, tx: &mut Tx) {
    let Some(mode) = s.pr.as_ref().map(|p| p.mode) else { return };
    s.page = crate::state::Page::Pr;
    if mode == crate::state::ViewMode::Reading {
        s.set_mode(crate::state::ViewMode::Original);
    }
    let Some(p) = s.pr.as_mut() else { return };
    p.source = None;
    p.tab = crate::state::PrTab::Changes;
    p.review_filter(crate::progress::Filter::All);
    if let Some(fi) = p.diff.file_index(path) {
        p.diff.set_collapsed(fi, false);
        if line > 0 {
            p.diff.scroll_to_line(fi, rune_kit::diff::LineRef::new(rune_kit::diff::Side::New, line), tx);
        } else {
            p.diff.scroll_to_file(fi, tx);
        }
    }
}

pub fn open_composer(s: &mut State, range: LineRange, body: String, tx: &mut Tx) {
    s.keep_tab();
    let Some(p) = s.pr.as_mut() else { return };
    let Some(path) = p.diff.files().get(range.file).map(|f| f.path().to_owned()) else { return };
    if p.incremental() && (range.start.side == Side::Old || range.end.side == Side::Old
        || !p.progress.has_head_line(&path, range.start.line) || !p.progress.has_head_line(&path, range.end.line)) {
        crate::state::flash(p, "This line is outside the current GitHub diff. Choose All to comment on the original change.");
        return;
    }
    if p.composer.as_ref().is_some_and(|c| !c.edit.text.trim().is_empty()) {
        p.notice = Some((false, "Save or cancel the open comment first.".into()));
        return;
    }
    let mut edit = TextEdit::new(body.clone());
    edit.set_caret(body.len());
    edit.focused = true;
    p.composer = Some(Composer { range, path, edit, draft_index: None });
    // The composer opens under lines already on screen: don't move the view.
    p.sync_annotations();
    let _ = tx;
}

// ---------------------------------------------------------------------------------------------
// Inline annotations
// ---------------------------------------------------------------------------------------------

fn annotation(s: &State, k: &'static Kit, a: &Annotation) -> El {
    let p = pr(s);
    let inner = if a.id == "sel-actions" {
        selection_actions(s, k)
    } else if a.id == "inline-ask" {
        inline_ask(s, k)
    } else if a.id == "composer" {
        composer(s, k)
    } else if let Some(i) = a.id.strip_prefix("draft:").and_then(|x| x.parse().ok()) {
        draft_card(p, k, i, Some(a.file))
    } else if let Some(id) = a.id.strip_prefix("gh:").and_then(|x| x.parse::<u64>().ok()) {
        match p.comment(id) {
            Some(root) => thread(s, k, root),
            None => rune::el(),
        }
    } else if let Some(pc) = a.id.strip_prefix("pending:").and_then(|x| x.parse::<u64>().ok()).and_then(|id| p.pending.iter().find(|pc| pc.id == id)) {
        card(k).child(pending_block(k, p, pc))
    } else if let Some(ai) = p.ai_annotation(&a.id) {
        ai_card(k, ai, a.file)
    } else {
        rune::el()
    };
    col().w_full().px(12.0).py(6.0).child(inner)
}

fn lines_label(r: &LineRange) -> String {
    let (a, b) = (r.start.line.min(r.end.line), r.start.line.max(r.end.line));
    if a == b { format!("line {a}") } else { format!("lines {a}–{b}") }
}

/// A slim bar under the selected lines: comment on them or ask the AI, without leaving the code.
fn selection_actions(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let Some(sel) = pr(s).selection else { return rune::el() };
    row()
        .key("sel-actions").flex_wrap()
        .gap(6.0)
        .px(6.0)
        .py(4.0)
        .items_center()
        .radius(k.radius.md)
        .fill(c.surface_raised_base)
        .border(1.0, c.border_weak)
        .child(label(lines_label(&sel), k.ty.small, c.text_faint).px(4.0))
        .child(super::review::hunk(pr(s), k, sel))
        .child(
            Button::new("Comment")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .shortcut("C")
                .show_shortcut()
                .on_press_tx(|s: &mut State, tx: &mut Tx| {
                    if let Some(sel) = s.pr.as_ref().and_then(|p| p.selection) {
                        open_composer(s, sel, String::new(), tx);
                    }
                })
                .build(k)
                .key("sel-comment"),
        )
        .child(
            Button::new("Ask AI")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .shortcut("A")
                .show_shortcut()
                .on_press(|s: &mut State| s.ask_inline())
                .build(k)
                .key("sel-ask"),
        )
        .child(
            Button::new("✕")
                .variant(ButtonVariant::GhostFaint)
                .control_size(ControlSize::Small)
                .help("Clear selection")
                .on_press(|s: &mut State| {
                    if let Some(p) = s.pr.as_mut() {
                        p.selection = None;
                        p.diff.set_selection(None);
                        p.sync_annotations();
                    }
                })
                .build(k),
        )
}

fn ask_edit(s: &mut State) -> &mut TextEdit {
    if s.pr.as_ref().is_some_and(|p| p.inline_ask.is_some()) {
        &mut s.pr.as_mut().unwrap().inline_ask.as_mut().unwrap().edit
    } else {
        &mut s.scratch
    }
}

/// The inline question and its streamed answer, under the lines it is about.
fn inline_ask(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let p = pr(s);
    let Some(a) = p.inline_ask.as_ref() else { return rune::el() };
    let close = Button::new("Close").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| {
        if let Some(p) = s.pr.as_mut() {
            p.inline_ask = None;
            p.sync_annotations();
        }
    });
    let mut card_ = card(k).key("inline-ask").on_key_preview(esc_closes).border(1.0, c.border_focus.alpha(0.6)).child(
        row()
            .gap(8.0)
            .items_center()
            .child(Badge::new("Ask AI").variant(BadgeVariant::Accent).build(k))
            .child(label(format!("{} {}", a.path.rsplit('/').next().unwrap_or(&a.path), lines_label(&a.range)), k.ty.small, c.text_faint).truncate()),
    );
    match &a.question {
        None => {
            card_ = card_
                .child(
                    TextArea::new(&a.edit)
                        .width(None)
                        .placeholder("Ask about these lines… ↵ to send")
                        .auto_grow(1, 8)
                        .on_edit(|s: &mut State| ask_edit(s))
                        .on_submit(|s: &mut State, _| s.send_inline_ask())
                        .build(k)
                        .key("ask-area"),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(spacer())
                        .child(close.build(k))
                        .child(Button::new("Ask").variant(ButtonVariant::Submit).control_size(ControlSize::Small).on_press(|s: &mut State| s.send_inline_ask()).build(k).key("ask-send")),
                );
        }
        Some(q) => {
            card_ = card_.child(label(q.clone(), k.ty.ui_medium, c.text_base).wrap());
            let answer = a.submission_id.as_ref().and_then(|id| {
                p.chat.render.as_ref()?.messages.iter().filter(|m| !m.user && m.submission_id.as_deref() == Some(id.as_str())).last()
            });
            let text_md: String = answer
                .map(|m| m.parts.iter().filter_map(|part| if let crate::state::ChatPart::Markdown(md) = part { Some(md.as_str()) } else { None }).collect::<Vec<_>>().join("\n\n"))
                .unwrap_or_default();
            let tools = answer.map(|m| m.parts.iter().filter(|p| matches!(p, crate::state::ChatPart::Tool { .. })).count()).unwrap_or(0);
            if text_md.trim().is_empty() {
                let status = if tools > 0 { format!("Looking at the code… ({tools} tool calls)") } else { "Thinking…".into() };
                card_ = card_.child(row().gap(8.0).items_center().child(Spinner::new().size(12.0).build(k)).child(label(status, k.ty.small, c.text_muted)));
            } else {
                card_ = card_.child(super::md_ai(text_md, k).selectable(true).build(k));
            }
            card_ = card_.child(
                row()
                    .gap(8.0)
                    .child(spacer())
                    .child(Button::new("Continue in chat").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| s.inspector.set_open(true)).build(k))
                    .child(close.build(k)),
            );
        }
    }
    if let Some(e) = &a.error {
        card_ = card_.child(label(e.clone(), k.ty.small, c.danger.fg).wrap());
    }
    card_
}

fn draft_card(p: &PrView, k: &'static Kit, i: usize, file: Option<usize>) -> El {
    let Some(d) = p.drafts.get(i) else { return rune::el() };
    let stale = p.head_sha().is_some_and(|head| d.head != head);
    let status = if stale { "Older revision" } else { "Draft" };
    let side = if d.left { "old" } else { "new" };
    let title = format!("{status} · {} · {side} {}", d.path, lines_label(&d.range(0)));
    let body = d.body.clone();
    let mut actions = row().gap(6.0).items_center()
        .child(label(title, k.ty.small_medium, k.c.text_muted).truncate().grow(1.0))
        .child(Button::new("Copy").variant(ButtonVariant::Ghost).control_size(ControlSize::Small)
            .on_press_tx(move |_: &mut State, tx: &mut Tx| tx.copy(body.clone())).build(k));
    if !p.sending_review && !p.composer.as_ref().is_some_and(|c| c.draft_index.is_some()) {
        let visible = p.tracking() && !stale && !(p.incremental() && d.left);
        if visible && let Some(file) = file.or_else(|| p.diff.file_index(&d.path)) && p.composer.is_none() {
            let range = d.range(file);
            let text = d.body.clone();
            actions = actions.child(Button::new("Edit").variant(ButtonVariant::Neutral).control_size(ControlSize::Small)
                .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                    if let Some(p) = &mut s.pr && p.tab == PrTab::Overview {
                        p.tab = PrTab::Changes;
                        p.diff.set_collapsed(file, false);
                        p.diff.scroll_to_line(file, range.end, tx);
                    }
                    open_composer(s, range, text.clone(), tx);
                    if let Some(c) = s.pr.as_mut().and_then(|p| p.composer.as_mut()) { c.draft_index = Some(i) }
                }).build(k));
        }
        actions = actions.child(Button::new("Discard").variant(ButtonVariant::Ghost).control_size(ControlSize::Small)
            .on_press(move |s: &mut State| s.discard_draft(i)).build(k));
    }
    card(k).key(format!("review-draft-{i}")).child(actions)
        .child(crate::ui::md_pr(d.body.clone()).selectable(true).build(k))
}

fn composer(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let p = pr(s);
    let Some(comp) = p.composer.as_ref() else { return rune::el() };
    let (a, b) = (comp.range.start.line.min(comp.range.end.line), comp.range.start.line.max(comp.range.end.line));
    let lines = if a == b { format!("line {a}") } else { format!("lines {a}–{b}") };
    let area = TextArea::new(&comp.edit).width(None)
        .placeholder(if comp.draft_index.is_some() { "Edit draft. ⌘↵ to save" } else { "Leave a comment (Markdown). ⌘↵ to post now" })
        .auto_grow(3, 14)
        .on_edit(|s: &mut State| composer_edit(s))
        .on_submit(|s: &mut State, _| s.submit_composer())
        .build(k)
        .key("composer-area");
    let mut actions = row().gap(8.0).flex_wrap();
    let full = p.tracking() && !(p.incremental() && comp.range.end.side == Side::Old);
    if full && comp.range.start.side == Side::New && comp.range.end.side == Side::New {
        actions = actions.child(Button::new("Suggest change").variant(ButtonVariant::Ghost).control_size(ControlSize::Small)
            .on_press(|s: &mut State| {
                let Some(p) = &mut s.pr else { return };
                let Some(c) = &mut p.composer else { return };
                let Some(block) = p.diff.files().get(c.range.file).and_then(|f| crate::drafts::suggestion(f, c.range)) else {
                    p.notice = Some((false, "Select contiguous lines in the new code.".into()));
                    return;
                };
                c.edit.set_caret(c.edit.text.len());
                if !c.edit.text.is_empty() { c.edit.insert("\n\n") }
                c.edit.insert(&block);
                c.edit.set_caret(c.edit.text.rfind('\n').unwrap_or(c.edit.text.len()));
                c.edit.focused = true;
            }).build(k));
    }
    actions = actions.child(spacer()).child(Button::new("Cancel").variant(ButtonVariant::Ghost).control_size(ControlSize::Small)
        .on_press(|s: &mut State| if let Some(p) = &mut s.pr {
            p.composer = None;
            p.sync_annotations();
        }).build(k));
    if full && !p.sending_review {
        actions = actions.child(Button::new("Save draft").variant(ButtonVariant::Neutral).control_size(ControlSize::Small)
            .on_press(State::save_draft).build(k));
    }
    if comp.draft_index.is_none() {
        actions = actions.child(Button::new("Post now").variant(ButtonVariant::Submit).control_size(ControlSize::Small)
            .on_press(State::submit_composer).build(k));
    }
    card(k).key("composer").on_key_preview(esc_closes)
        .child(label(format!("Comment on {} {lines}", comp.path), k.ty.small_medium, c.text_muted))
        .child(area).child(actions)
}

/// A single Esc closes the inline box it's typed in (the text field would otherwise only blur).
fn esc_closes(s: &mut State, ev: &rune::KeyEvent, _: &mut Tx) -> bool {
    ev.key == rune::Key::Escape && crate::ui::close_inline(s)
}

fn composer_edit(s: &mut State) -> &mut TextEdit {
    if s.pr.as_ref().is_some_and(|p| p.composer.is_some()) {
        &mut s.pr.as_mut().unwrap().composer.as_mut().unwrap().edit
    } else {
        &mut s.scratch
    }
}

fn reply_edit(s: &mut State) -> &mut TextEdit {
    if s.pr.as_ref().is_some_and(|p| p.reply.is_some()) {
        &mut s.pr.as_mut().unwrap().reply.as_mut().unwrap().1
    } else {
        &mut s.scratch
    }
}

pub fn card(k: &Kit) -> El {
    col().w_full().max_w(860.0).padding(12.0).gap(8.0).radius(k.radius.md).fill(k.c.surface_raised_base).border(1.0, k.c.border_weak)
}

fn comment_block(k: &Kit, author: &str, when: &str, body: &str) -> El {
    let c = &k.c;
    col()
        .w_full()
        .gap(4.0)
        .child(row().gap(8.0).items_center().child(label(author.to_owned(), k.ty.ui_medium, c.text_strong)).child(label(crate::util::ago(when), k.ty.small, c.text_faint)))
        .child(crate::ui::md_pr(crate::util::github_assets(body, "")).selectable(true).build(k))
}

/// A comment you posted that GitHub hasn't returned yet: dimmed while sending; on failure, the
/// error with Retry, Edit and Discard.
fn pending_block(k: &'static Kit, p: &PrView, pc: &crate::state::PendingComment) -> El {
    let c = &k.c;
    let id = pc.id;
    let operation = p.outbox.snapshot.find(&pc.op);
    let status = match (&pc.error, pc.sent_at) {
        (Some(_), _) if operation.is_some_and(|op| matches!(op.status.as_str(), "queued" | "inflight" | "uncertain")) =>
            label("Delivery unconfirmed", k.ty.small, c.text_muted),
        (Some(_), _) => label("Not sent", k.ty.small, c.danger.icon),
        (None, None) => row().gap(6.0).items_center().child(Spinner::new().size(10.0).build(k)).child(label("Sending…", k.ty.small, c.text_faint)),
        (None, Some(_)) => label("just now", k.ty.small, c.text_faint),
    };
    let mut block = col()
        .key(format!("pending-{id}"))
        .w_full()
        .gap(4.0)
        .child(row().gap(8.0).items_center().child(label(pc.author.clone(), k.ty.ui_medium, c.text_strong)).child(status))
        .child(crate::ui::md_pr(pc.body.clone()).selectable(true).build(k));
    if let Some(e) = &pc.error {
        block = block.child(label(e.clone(), k.ty.small, c.danger.icon).wrap());
        if operation.is_some_and(|op| !op.can_retry()) {
            return block;
        }
        block = block.child(
            row()
                .gap(6.0)
                .child(Button::new("Retry").variant(ButtonVariant::Neutral).control_size(ControlSize::Small).on_press(move |s: &mut State| s.send_pending(id)).build(k))
                .child(Button::new("Edit").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(move |s: &mut State| s.edit_pending(id)).build(k))
                .child(Button::new("Discard").variant(ButtonVariant::GhostFaint).control_size(ControlSize::Small).on_press(move |s: &mut State| s.discard_pending(id)).build(k)),
        );
    } else if pc.sent_at.is_none() {
        block = block.opacity(0.6);
    }
    block
}

fn thread(s: &State, k: &'static Kit, root: &PrComment) -> El {
    let c = &k.c;
    let p = pr(s);
    let resolved = root.is_resolved == Some(true);
    let mut cardel = card(k).key(format!("thread-{}", root.id));
    if resolved {
        cardel = cardel.child(row().child(Badge::new("Resolved").variant(BadgeVariant::Subtle).build(k)));
    }
    cardel = cardel.child(comment_block(k, &root.user.login, &root.created_at, &root.body));
    for r in p.replies(root.id) {
        cardel = cardel.child(rune_kit::Divider::horizontal().build(k)).child(comment_block(k, &r.user.login, &r.created_at, &r.body));
    }
    for pc in p.pending_for(|t| matches!(t, crate::state::PendingTarget::Reply(r) if *r == root.id)) {
        cardel = cardel.child(rune_kit::Divider::horizontal().build(k)).child(pending_block(k, p, pc));
    }
    let id = root.id;
    let replying = p.reply.as_ref().is_some_and(|(r, _)| *r == id);
    if replying {
        let edit = &p.reply.as_ref().unwrap().1;
        cardel = cardel
            .child(
                TextArea::new(edit).width(None)
                    .placeholder("Reply… ⌘↵ to send")
                    .auto_grow(2, 12)
                    .on_edit(|s: &mut State| reply_edit(s))
                    .on_submit(|s: &mut State, _| s.submit_reply())
                    .build(k)
                    .key("reply-area"),
            )
            .child(
                row()
                    .gap(8.0)
                    .child(spacer())
                    .child(Button::new("Cancel").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| {
                        if let Some(p) = s.pr.as_mut() {
                            p.reply = None;
                        }
                    }).build(k))
                    .child(Button::new("Reply").variant(ButtonVariant::Submit).control_size(ControlSize::Small).on_press(|s: &mut State| s.submit_reply()).build(k)),
            );
    } else {
        let url = root.html_url.clone();
        let thread_id = root.thread_id.clone();
        let mut actions = row().gap(6.0).child(
            Button::new("Reply")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut State| {
                    if let Some(p) = s.pr.as_mut() {
                        let mut e = TextEdit::new("");
                        e.focused = true;
                        p.reply = Some((id, e));
                    }
                })
                .build(k),
        );
        if let Some(tid) = thread_id {
                let root_id = root.id;
            actions = actions.child(
                Button::new(if resolved { "Unresolve" } else { "Resolve" })
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |s: &mut State| {
                        s.set_resolved(root_id, tid.clone(), !resolved);
                    })
                    .build(k),
            );
        }
        actions = actions.child(spacer()).child(
            Button::new("Open on GitHub").variant(ButtonVariant::GhostFaint).control_size(ControlSize::Small).on_press(move |_: &mut State| open_external(&url)).build(k),
        );
        cardel = cardel.child(actions);
    }
    let _ = c;
    cardel
}

fn ai_card(k: &'static Kit, ai: &crate::tokens::AiAnnotation, file: usize) -> El {
    let c = &k.c;
    let (tone, variant) = match ai.severity {
        Severity::Info => (c.info, BadgeVariant::Accent),
        Severity::Warning => (c.warning, BadgeVariant::Warning),
        Severity::Critical => (c.danger, BadgeVariant::Danger),
    };
    let id = ai.id.clone();
    let draft_body = format!("`{}:{}`\n\n{}", ai.file, ai.line, ai.message.trim());
    let draft_id = ai.id.clone();
    let line = ai.line;
    // The posted comment says where it points, so it still reads right once the code moves.
    let msg = draft_body.clone();
    let for_agent = ai.for_agent();
    card(k)
        .key(format!("ai-{}", ai.id))
        .padding(14.0)
        .gap(12.0)
        .fill(tone.bg)
        .border(1.0, tone.border)
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(Badge::new(format!("AI · {}", ai.severity.label())).variant(variant).build(k))
                .child(label(format!("{}:{}", ai.file, ai.line), k.ty.small, c.text_faint).truncate()),
        )
        .child(crate::ui::md_pr(ai.message.clone()).selectable(true).build(k))
        .child(
            row()
                .w_full().gap(6.0).flex_wrap().justify_end()
                .child(Button::new("Dismiss").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(move |s: &mut State| {
                    if let Some(p) = s.pr.as_mut() {
                        p.hidden_ai.push(id.clone());
                        p.sync_annotations();
                    }
                }).build(k))
                .child(Button::new("Copy").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).help("Copy the finding with its file and line, to paste to an agent").on_press_tx(move |s: &mut State, tx: &mut Tx| {
                    tx.copy(for_agent.clone());
                    if let Some(p) = s.pr.as_mut() {
                        crate::state::flash(p, "Copied the finding");
                    }
                }).build(k))
                .child(
                    Button::new("Add to review").variant(ButtonVariant::Neutral).control_size(ControlSize::Small)
                        .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                            let Some(p) = s.pr.as_mut() else { return };
                            if !p.tracking() {
                                p.notice = Some((false, "Switch to the full original diff to add a finding.".into()));
                                return;
                            }
                            if p.composer.is_some() || p.sending_review {
                                p.notice = Some((false, "Finish the open comment or review first.".into()));
                                return;
                            }
                            let at = rune_kit::diff::LineRef::new(Side::New, line);
                            let count = p.drafts.len();
                            open_composer(s, LineRange::line(file, at), draft_body.clone(), tx);
                            s.save_draft();
                            if let Some(p) = &mut s.pr && p.drafts.len() > count {
                                p.hidden_ai.push(draft_id.clone());
                                p.sync_annotations();
                            }
                        }).build(k),
                )
                .child(
                    Button::new("Post as comment")
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Small)
                        .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                            let at = rune_kit::diff::LineRef::new(Side::New, line);
                            open_composer(s, LineRange::line(file, at), msg.clone(), tx);
                        })
                        .build(k),
                ),
        )
}

// ---------------------------------------------------------------------------------------------
// Overview
// ---------------------------------------------------------------------------------------------

fn section(k: &Kit, title: &str) -> El {
    col().w_full().gap(8.0).child(label(title.to_owned(), k.ty.ui_medium, k.c.text_strong))
}

fn overview(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let p = pr(s);
    let mut page = col().key("overview").w_full().max_w(980.0).gap(22.0).padding(20.0);

    // Description
    let body = p.detail.ready().and_then(|d| d.metadata.get()).map(|m| m.body.clone()).or_else(|| p.extras.ready().map(|x| x.status.body.clone()));
    let mut desc = section(k, "Description");
    match body {
        Some(b) if !b.trim().is_empty() => desc = desc.child(card(k).max_w(980.0).child(crate::ui::md_pr(crate::util::github_assets(&b, s.api_base())).selectable(true).build(k))),
        Some(_) => desc = desc.child(label("No description provided.", k.ty.ui, c.text_faint)),
        None => desc = desc.child(Spinner::new().build(k)),
    }
    if let Some(labels) = p.detail.ready().and_then(|d| d.labels.get()).filter(|l| !l.is_empty()) {
        let mut r = row().gap(6.0).flex_wrap();
        for l in labels {
            r = r.child(Badge::new(l.name.clone()).variant(BadgeVariant::Subtle).build(k));
        }
        desc = desc.child(r);
    }
    page = page.child(desc);

    if !p.drafts.is_empty() {
        let mut drafts = section(k, "Local drafts · all will be published with your review");
        for i in 0..p.drafts.len() {
            drafts = drafts.child(draft_card(p, k, i, None));
        }
        page = page.child(drafts);
    }

    // Review / approve
    let review = TextArea::new(&p.review_body).width(None)
        .placeholder(if p.drafts.is_empty() { "Review summary (optional for approval)" } else { "Summary required only for requesting changes" })
        .auto_grow(3, 12)
        .on_edit(|s: &mut State| match s.pr.as_mut() {
            Some(p) => &mut p.review_body,
            None => &mut s.scratch_review,
        })
        .build(k);
    page = page.child(
        section(k, "Submit review").child(review).child(
            row()
                .gap(8.0)
                .child(spacer())
                .child(Button::new("Comment").variant(ButtonVariant::Neutral).on_press(|s: &mut State| s.submit_review("review-comment")).build(k))
                .child(Button::new("Request changes").variant(ButtonVariant::Danger).on_press(|s: &mut State| s.submit_review("request-changes")).build(k))
                .child(Button::new("Approve").variant(ButtonVariant::Submit).on_press(|s: &mut State| s.submit_review("approve")).build(k)),
        ),
    );

    // Merge
    if let Some(m) = p.detail.ready().and_then(|d| d.merge_capabilities.get()) {
        let mut merge = section(k, "Merge");
        let status = [m.merge_state_status.clone(), m.mergeable.clone(), m.review_decision.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        if !status.is_empty() {
            merge = merge.child(label(status.to_lowercase().replace('_', " "), k.ty.small, c.text_muted));
        }
        let mut buttons = row().gap(8.0).flex_wrap();
        for a in &m.actions {
            let name = match (a.action.kind.as_str(), a.action.method.as_deref()) {
                ("merge", Some(m)) => method_label(m).to_owned(),
                ("enqueue", _) => "Add to merge queue".into(),
                ("admin-merge", Some(m)) => format!("{} (admin)", method_label(m)),
                (k, _) => k.to_owned(),
            };
            let action = a.action.clone();
            let mut b = Button::new(name).variant(if a.action.kind == "admin-merge" { ButtonVariant::Warning } else { ButtonVariant::Neutral });
            if a.enabled && !p.merge_busy {
                b = b.on_press(move |s: &mut State| s.merge(action.clone()));
            } else {
                b = b.state(KitState::Disabled);
            }
            let mut cell = col().gap(2.0).max_w(300.0).child(b.build(k));
            if let Some(reason) = a.reason.as_ref().filter(|_| !a.enabled) {
                cell = cell.child(label(reason.clone(), k.ty.small, c.text_faint).wrap().max_w(260.0));
            }
            buttons = buttons.child(cell);
        }
        page = page.child(merge.child(buttons));
    }

    // Checks
    let checks: Vec<(String, String, Option<String>, Option<String>)> = match p.detail.ready().and_then(|d| d.checks.get()) {
        Some(cs) => cs.iter().map(|c| (c.name.clone(), c.status.to_lowercase(), c.conclusion.clone().map(|x| x.to_lowercase()), c.url.clone())).collect(),
        None => p.extras.ready().map(|x| x.status.checks.iter().map(|c| (c.name.clone(), c.status.clone(), c.conclusion.clone(), None)).collect()).unwrap_or_default(),
    };
    if !checks.is_empty() {
        let mut list = col().w_full().gap(2.0);
        for (name, status, conclusion, url) in checks {
            let state = conclusion.clone().unwrap_or(status.clone());
            let mut r = row()
                .w_full()
                .gap(8.0)
                .py(4.0)
                .px(8.0)
                .radius(k.radius.sm)
                .items_center()
                .hover_fill(c.surface_hover)
                .child(dot(ci_color(k, &state), 8.0))
                .child(label(name, k.ty.ui, c.text_base).truncate().grow(1.0))
                .child(label(state, k.ty.small, c.text_faint));
            if let Some(u) = url {
                r = r.role("link").on_press(move |_: &mut State| open_external(&u));
            }
            list = list.child(r);
        }
        page = page.child(section(k, "Checks").child(list));
    }

    // Reviews
    if let Some(reviews) = p.detail.ready().and_then(|d| d.reviews.get()).filter(|r| !r.is_empty()) {
        let mut list = col().w_full().gap(8.0);
        for r in reviews {
            let variant = match r.state.as_str() {
                "APPROVED" => BadgeVariant::Success,
                "CHANGES_REQUESTED" => BadgeVariant::Danger,
                _ => BadgeVariant::Subtle,
            };
            let mut cardel = card(k).child(
                row()
                    .gap(8.0)
                    .items_center()
                    .child(label(r.author.clone().unwrap_or_default(), k.ty.ui_medium, c.text_strong))
                    .child(Badge::new(r.state.to_lowercase().replace('_', " ")).variant(variant).build(k))
                    .child(label(crate::util::ago(r.submitted_at.as_deref().unwrap_or("")), k.ty.small, c.text_faint)),
            );
            if !r.body.trim().is_empty() {
                cardel = cardel.child(crate::ui::md_pr(crate::util::github_assets(&r.body, "")).selectable(true).build(k));
            }
            list = list.child(cardel);
        }
        page = page.child(section(k, "Reviews").child(list));
    }

    // Comments that can't be placed in the diff (outdated)
    let outdated: Vec<&PrComment> = p.threads().into_iter().filter(|t| t.line.is_none()).collect();
    if !outdated.is_empty() {
        let mut list = col().w_full().gap(8.0);
        for t in outdated {
            list = list.child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(label(format!("{} (outdated)", t.path), k.ty.small, c.text_faint))
                    .child(thread(s, k, t)),
            );
        }
        page = page.child(section(k, "Outdated threads").child(list));
    }

    // Conversation
    let mut conv = section(k, "Conversation");
    match &p.extras {
        Load::Ready(x) => {
            if x.issue_comments.is_empty() && !p.pending.iter().any(|pc| matches!(pc.target, crate::state::PendingTarget::Issue)) {
                conv = conv.child(label("No conversation yet.", k.ty.ui, c.text_faint));
            }
            for ic in &x.issue_comments {
                conv = conv.child(card(k).child(comment_block(k, &ic.user.login, &ic.created_at, &crate::util::github_assets(&ic.body, s.api_base()))));
            }
            for pc in p.pending_for(|t| matches!(t, crate::state::PendingTarget::Issue)) {
                conv = conv.child(card(k).child(pending_block(k, p, pc)));
            }
        }
        Load::Failed(e) => conv = conv.child(Callout::danger().title("Could not load comments").description(e.clone()).build(k)),
        _ => conv = conv.child(Spinner::new().build(k)),
    }
    conv = conv
        .child(
            TextArea::new(&p.conversation).width(None)
                .placeholder("Add a comment to the conversation")
                .auto_grow(2, 12)
                .on_edit(|s: &mut State| match s.pr.as_mut() {
                    Some(p) => &mut p.conversation,
                    None => &mut s.scratch,
                })
                .on_submit(|s: &mut State, _| s.submit_conversation())
                .build(k),
        )
        .child(row().child(spacer()).child(Button::new("Comment").variant(ButtonVariant::Neutral).on_press(|s: &mut State| s.submit_conversation()).build(k)));
    page = page.child(conv);

    // Commits
    if let Some(core) = p.core.ready() {
        let mut list = col().w_full().gap(2.0);
        for cm in core.commits.iter().rev() {
            let sha = cm.sha.clone();
            list = list.child(
                row()
                    .w_full()
                    .gap(10.0)
                    .py(5.0)
                    .px(8.0)
                    .radius(k.radius.sm)
                    .items_center()
                    .role("button")
                    .hover_fill(c.surface_hover)
                    .child(label(cm.sha.chars().take(7).collect::<String>(), k.ty.mono, c.text_faint))
                    .child(label(cm.message.lines().next().unwrap_or("").to_owned(), k.ty.ui, c.text_base).truncate().grow(1.0))
                    .child(label(cm.author.login.clone(), k.ty.small, c.text_faint))
                    .on_press(move |s: &mut State| {
                        if let Some(p) = s.pr.as_mut() {
                            p.tab = PrTab::Changes;
                        }
                        s.set_scope(Some(sha.clone()));
                    }),
            );
        }
        page = page.child(section(k, "Commits").child(list));
    }

    col()
        .key("overview-scroll")
        .w_full()
        .scroll(ScrollSpec::default())
        .child(row().w_full().justify_center().child(page))
        .scroll_bar(k)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
}

fn method_label(m: &str) -> &str {
    match m {
        "squash" => "Squash and merge",
        "rebase" => "Rebase and merge",
        "merge" => "Create merge commit",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_navigation_wraps_and_skips_duplicate_or_removed_stops() {
        let first = (0, LineRef::new(Side::Old, 8));
        let second = (0, LineRef::new(Side::New, 8));
        let last = (1, LineRef::new(Side::New, 1));
        let stops = vec![last, first, first, second];
        assert_eq!(review_stop(stops.clone(), None, false), Some(last));
        assert_eq!(review_stop(stops.clone(), Some(first), true), Some(second));
        assert_eq!(review_stop(stops.clone(), Some(last), true), Some(first));
        assert_eq!(review_stop(stops, Some(first), false), Some(last));
        assert_eq!(review_stop(vec![last, first], Some(second), true), Some(last));
        assert_eq!(review_stop(vec![], None, true), None);
    }
}
