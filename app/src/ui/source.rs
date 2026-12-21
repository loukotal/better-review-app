//! Per-tab source browser pinned to the revision that was opened.
mod git;

use super::label;
use crate::state::{Load, State, ViewMode, open_external};
use git::{Commit, Hit, Revision};
use rune::{El, ScrollSpec, TextEdit, Tx, col, row};
use rune_kit::diff::{LineRange, Side};
use rune_kit::{Button, ControlSize, Kit, ScrollBar as _, TextInput};
use std::sync::Arc;

pub(crate) struct Browser {
    rev: Revision,
    query: TextEdit,
    hits: Load<Vec<Hit>>,
    file: Option<(String, usize)>,
    lines: Load<Vec<String>>,
    mode: Mode,
    commits: Load<Vec<Commit>>,
    request: Arc<()>,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Code,
    Blame,
    History,
}

impl Browser {
    fn new(rev: Revision) -> Self {
        Self {
            rev,
            query: TextEdit::default(),
            hits: Load::Idle,
            file: None,
            lines: Load::Idle,
            mode: Mode::Code,
            commits: Load::Idle,
            request: Arc::new(()),
        }
    }
}

fn current(s: &mut State) -> Option<&mut Browser> {
    s.pr.as_mut()?.source.as_mut()
}

fn run<T: Send + 'static>(
    s: &mut State,
    work: impl FnOnce(&Revision) -> Result<T, String> + Send + 'static,
    done: impl FnOnce(&mut Browser, Result<T, String>, &mut Tx) + Send + 'static,
) {
    let Some(b) = current(s) else { return };
    let rev = b.rev.clone();
    b.request = Arc::new(());
    let request = b.request.clone();
    s.bg_pr(
        "source",
        move |_| work(&rev),
        move |p, r, tx| {
            let Some(b) = p
                .source
                .as_mut()
                .filter(|b| Arc::ptr_eq(&request, &b.request))
            else {
                return false;
            };
            done(b, r, tx);
            true
        },
    );
}

pub(super) fn open_search(s: &mut State, tx: &mut Tx) {
    let Some(p) = s.pr.as_mut() else { return };
    let Some(core) = p.core.ready() else { return };
    let rev = match Revision::new(
        core,
        p.scope.clone().unwrap_or_else(|| core.head_sha.clone()),
    ) {
        Ok(r) => r,
        Err(e) => {
            p.notice = Some((false, e));
            return;
        }
    };
    if p.source.as_ref().is_none_or(|b| b.rev != rev) {
        p.source = Some(Browser::new(rev))
    }
    let b = p.source.as_mut().unwrap();
    b.file = None;
    b.query.set_selection(0, b.query.text.len());
    tx.focus_when_shown("repo-query", false);
}

pub(super) fn open_line(s: &mut State, range: LineRange) {
    let Some(p) = s.pr.as_mut() else { return };
    if p.mode != ViewMode::Original || p.scope_loading {
        return;
    }
    let Some(core) = p.core.ready() else { return };
    let Some(file) = p.diff.files().get(range.file) else {
        return;
    };
    if range.end.side == Side::Old && p.incremental() {
        p.notice = Some((
            false,
            "Switch to All to open the original file. Unreviewed can include previously reviewed edits.".into(),
        ));
        return;
    }
    let head = (range.end.side == Side::Old && p.scope.is_none()).then(|| core.head_sha.clone());
    let (sha, path) = git::target(core, p.scope.as_deref(), file, range.end.side);
    match Revision::new(core, sha) {
        Ok(rev) => p.source = Some(Browser::new(rev)),
        Err(e) => {
            p.notice = Some((false, e));
            return;
        }
    }
    open_file(s, path, range.end.line as usize, head);
}

fn open_file(s: &mut State, path: String, line: usize, head: Option<String>) {
    let Some(b) = current(s) else { return };
    b.file = Some((path.clone(), line));
    b.mode = Mode::Code;
    b.lines = Load::Loading;
    b.commits = Load::Idle;
    run(
        s,
        move |r| {
            let mut resolved = r.clone();
            resolved.sha = r.resolve(head.as_deref())?;
            Ok((resolved.sha.clone(), resolved.lines(&path)?))
        },
        move |b, data, tx| {
            b.lines = match data {
                Ok((sha, lines)) => {
                    b.rev.sha = sha;
                    Load::Ready(lines)
                }
                Err(e) => Load::Failed(e),
            };
            tx.scroll_center_in_instant("source-scroll", format!("line-{line}"));
        },
    );
}

fn submit(s: &mut State, _: &mut Tx) {
    let Some(b) = current(s) else { return };
    let query = b.query.text.clone();
    if query.is_empty() {
        return;
    }
    b.hits = Load::Loading;
    run(
        s,
        move |r| r.search(&query),
        |b, data, _| b.hits = data.map_or_else(Load::Failed, Load::Ready),
    );
}

fn mode(s: &mut State, mode: Mode, tx: &mut Tx) {
    let Some(b) = current(s) else { return };
    let Some((path, line)) = b.file.clone() else {
        return;
    };
    b.mode = mode;
    if mode == Mode::Code {
        b.request = Arc::new(());
        tx.scroll_center_in_instant("source-scroll", format!("line-{line}"));
        return;
    }
    b.commits = Load::Loading;
    run(
        s,
        move |r| {
            if mode == Mode::History {
                r.history(&path)
            } else {
                r.blame(&path)
            }
        },
        move |b, data, tx| {
            b.commits = data.map_or_else(Load::Failed, Load::Ready);
            if mode == Mode::Blame {
                tx.scroll_center_in_instant("source-scroll", format!("line-{line}"))
            }
        },
    );
}

pub(super) fn back(s: &mut State, tx: &mut Tx) {
    let Some(p) = s.pr.as_mut() else { return };
    let Some(b) = p.source.as_mut() else { return };
    if b.file.is_some() && b.mode != Mode::Code {
        mode(s, Mode::Code, tx);
    } else if b.file.is_some() && b.hits.ready().is_some() {
        b.file = None;
        tx.focus_when_shown("repo-query", false);
    } else {
        p.source = None;
        tx.blur();
    }
}

fn button(k: &Kit, name: &str, f: impl Fn(&mut State, &mut Tx) + 'static) -> El {
    Button::new(name.to_owned())
        .control_size(ControlSize::Small)
        .on_press_tx(f)
        .build(k)
}

pub(super) fn view(b: &Browser, k: &'static Kit) -> El {
    let mut bar = row()
        .w_full()
        .items_center()
        .gap(8.)
        .padding(10.)
        .child(button(k, "← Back", back))
        .child(
            label(
                format!(
                    "{} @ {}",
                    b.rev.github.trim_start_matches("https://github.com/"),
                    b.rev.sha.chars().take(9).collect::<String>()
                ),
                k.ty.small,
                k.c.text_muted,
            )
            .help(b.rev.sha.clone()),
        );
    let body = if let Some((path, line)) = &b.file {
        bar = bar.child(
            label(format!("{path}:{line}"), k.ty.mono, k.c.text_base)
                .truncate()
                .grow(1.)
                .help(path.clone()),
        );
        for (m, name) in [
            (Mode::Code, "Code"),
            (Mode::Blame, "Blame"),
            (Mode::History, "History"),
        ] {
            if b.mode != m && b.lines.ready().is_some() {
                bar = bar.child(button(k, name, move |s, tx| mode(s, m, tx)))
            }
        }
        file_view(b, k)
    } else {
        bar = bar
            .child(
                TextInput::new(&b.query)
                    .width(None)
                    .placeholder("Search repository · press Enter")
                    .on_edit(|s: &mut State| &mut current(s).unwrap().query)
                    .on_change(|s: &mut State, _| {
                        if let Some(b) = current(s) {
                            b.request = Arc::new(());
                            b.hits = Load::Idle
                        }
                    })
                    .on_submit(submit)
                    .build(k)
                    .key("repo-query")
                    .grow(1.),
            )
            .child(button(k, "Search", submit));
        search_view(b, k)
    };
    col()
        .w_full()
        .h_full()
        .min_h(0.)
        .fill(k.c.bg_base)
        .child(bar)
        .child(body)
}

fn message(k: &Kit, text: &str) -> El {
    label(text, k.ty.ui, k.c.text_muted).padding(16.)
}

fn scroll(k: &Kit, key: &str, body: El) -> El {
    col()
        .key(key.to_owned())
        .w_full()
        .scroll(ScrollSpec::default())
        .child(body)
        .scroll_bar(k)
        .grow(1.)
        .min_h(0.)
        .w_full()
}

fn search_view(b: &Browser, k: &'static Kit) -> El {
    let hits = match &b.hits {
        Load::Idle => {
            return message(
                k,
                "Search all tracked text files at this revision. Matching ignores case.",
            );
        }
        Load::Loading => return message(k, "Searching…"),
        Load::Failed(e) => return message(k, e),
        Load::Ready(h) => h,
    };
    let count = if hits.len() == git::LIMIT {
        format!("First {} matching lines", git::LIMIT)
    } else {
        format!("{} matching lines", hits.len())
    };
    let mut list = col().w_full().child(message(k, &count));
    for hit in hits {
        let (path, line) = (hit.path.clone(), hit.line);
        list = list.child(
            col()
                .w_full()
                .px(16.)
                .py(6.)
                .hover_fill(k.c.surface_hover)
                .role("button")
                .child(label(format!("{path}:{line}"), k.ty.small, k.c.text_accent).truncate())
                .child(label(&hit.snippet, k.ty.mono, k.c.text_base).truncate())
                .on_press(move |s: &mut State| open_file(s, path.clone(), line, None)),
        );
    }
    scroll(k, "source-results", list)
}

fn commit_link(b: &Browser, c: &Commit, k: &Kit) -> El {
    let url = format!("{}/commit/{}", b.rev.github, c.sha);
    label(
        format!(
            "{}  {}",
            c.sha.chars().take(8).collect::<String>(),
            c.author
        ),
        k.ty.small,
        k.c.text_accent,
    )
    .truncate()
    .help(c.title.clone())
    .role("button")
    .hover_fill(k.c.surface_hover)
    .on_press(move |_: &mut State| open_external(&url))
}

fn file_view(b: &Browser, k: &'static Kit) -> El {
    if b.mode != Mode::Code {
        match &b.commits {
            Load::Failed(e) => return message(k, e),
            Load::Ready(commits) if b.mode == Mode::History => {
                let mut list = col()
                    .w_full()
                    .child(message(k, "File history · latest 50 commits"));
                for c in commits {
                    list = list.child(
                        col()
                            .w_full()
                            .px(16.)
                            .py(6.)
                            .child(commit_link(b, c, k))
                            .child(label(&c.title, k.ty.ui, k.c.text_base).truncate()),
                    );
                }
                return scroll(k, "source-history", list);
            }
            Load::Ready(_) => {}
            _ => return message(k, "Loading commits…"),
        }
    }
    let lines = match &b.lines {
        Load::Ready(l) if l.is_empty() => return message(k, "Empty file"),
        Load::Ready(l) => l,
        Load::Failed(e) => return message(k, e),
        _ => return message(k, "Loading source…"),
    };
    let theme = super::syntax(k);
    let list = col()
        .key("source-lines")
        .w_full()
        .growth(rune::GrowthSpec::default())
        .selection_group(true)
        .virtual_rows(
            lines.len(),
            k.ty.mono.line_height,
            |_: &State, i| format!("line-{}", i + 1).into(),
            move |s: &State, i| {
                let Some(b) = s.pr.as_ref().and_then(|p| p.source.as_ref()) else {
                    return rune::el();
                };
                let Some((path, line)) = &b.file else {
                    return rune::el();
                };
                let Some(src) = b.lines.ready().and_then(|l| l.get(i)) else {
                    return rune::el();
                };
                let mut r = row().w_full().min_h(k.ty.mono.line_height).px(8.).gap(10.);
                if *line == i + 1 {
                    r = r.fill(k.c.surface_hover)
                }
                if b.mode == Mode::Blame
                    && let Some(commit) = b.commits.ready().and_then(|cs| cs.get(i))
                {
                    r = r.child(commit_link(b, commit, k).w(180.))
                }
                let text = src.replace('\t', "    ");
                let spans = theme.spans(
                    &rune_kit::syntax::highlight(rune_kit::syntax::lang_for_path(path), &text),
                    0,
                );
                r.child(label((i + 1).to_string(), k.ty.mono, k.c.text_faint).w(56.))
                    .child(
                        rune::rich(text, spans)
                            .font(k.ty.mono)
                            .color(k.c.text_base)
                            .selectable(true)
                            .grow(1.)
                            .min_w(0.),
                    )
            },
        );
    scroll(k, "source-scroll", list)
}
