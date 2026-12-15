use super::label;
use crate::{
    progress::Filter,
    state::{PrView, State},
};
use rune::{El, ScrollSpec, Tx, col, row};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Kit, SegmentedControl,
    diff::{LineRange, LineRef, Side},
};

pub fn filters(p: &PrView, k: &'static Kit) -> El {
    let n = p.progress.complete.len();
    let total = p.progress.total;
    let active = match p.progress.filter {
        Filter::Remaining => 0,
        Filter::Reviewed => 1,
        Filter::All => 2,
    };
    let controls = SegmentedControl::new(&["Unreviewed", "Reviewed", "All"], Some(active))
        .fit()
        .on_pick(|s: &mut State, i, tx| {
            tx.instant();
            if let Some(p) = s.pr.as_mut() {
                p.review_filter([Filter::Remaining, Filter::Reviewed, Filter::All][i])
            }
            s.fill_heads();
        })
        .build(k);
    row()
        .w_full()
        .items_center()
        .flex_wrap()
        .gap(8.)
        .px(10.)
        .py(4.)
        .border_sides([0., 0., 1., 0.], k.c.border_weak)
        .child(controls)
        .child(label(
            format!("{n}/{total} files reviewed"),
            k.ty.small_medium,
            k.c.text_muted,
        ))
        .help("Unreviewed compares against the hunks you marked. All shows the GitHub diff.")
}

pub fn header(p: &PrView, k: &'static Kit, i: usize) -> El {
    if !p.tracking() {
        return rune::el();
    }
    let Some(f) = p.diff.files().get(i) else {
        return rune::el();
    };
    let done = p.progress.complete.contains(f.path());
    Button::new(if done {
        "✓ Reviewed"
    } else if p.progress.filter == Filter::Reviewed {
        "Show entire file"
    } else {
        "Mark reviewed"
    })
    .control_size(ControlSize::Small)
    .variant(ButtonVariant::Ghost)
    .help("Toggle review for this file · ⇧R for the current file")
    .on_press_tx(move |s: &mut State, tx| {
        if let Some(p) = s.pr.as_mut() {
            p.mark_reviewed(i, None, tx)
        }
    })
    .build(k)
}

pub fn hunk(p: &PrView, k: &'static Kit, sel: LineRange) -> El {
    if !p.tracking() || p.progress.filter != Filter::All {
        return rune::el();
    }
    let Some(f) = p.diff.files().get(sel.file) else {
        return rune::el();
    };
    let Some(i) = f.hunks.iter().position(|h| {
        h.lines
            .iter()
            .any(|l| l.number(sel.start.side) == Some(sel.start.line))
    }) else {
        return rune::el();
    };
    let done = p.progress.accepted(f.path(), i);
    Button::new(if done {
        "Unmark hunk"
    } else {
        "Mark hunk reviewed"
    })
    .control_size(ControlSize::Small)
    .variant(ButtonVariant::Ghost)
    .on_press_tx(move |s: &mut State, tx| {
        if let Some(p) = s.pr.as_mut() {
            p.mark_reviewed(sel.file, Some(i), tx)
        }
    })
    .build(k)
}

pub fn navigation(p: &PrView, k: &'static Kit) -> El {
    SegmentedControl::new(&["Files", "Comments"], Some(p.progress.comments as usize))
        .fit()
        .on_pick(|s: &mut State, i, _| {
            if let Some(p) = s.pr.as_mut() {
                p.progress.comments = i == 1
            }
        })
        .build(k)
}

pub fn comments(p: &PrView, k: &'static Kit) -> El {
    let list = col()
        .w_full()
        .grow(1.)
        .min_h(0.)
        .gap(4.)
        .scroll(ScrollSpec::default());
    let mut cards = Vec::new();
    let mut add = |path: &str, at: LineRef, title: &str, body: &str| {
        let path = path.to_owned();
        let name = path.rsplit('/').next().unwrap_or(&path);
        let card = col()
            .w_full()
            .gap(3.)
            .padding(8.)
            .radius(k.radius.md)
            .fill(k.c.surface_raised_base)
            .child(
                label(
                    format!("{name}:{}", at.line),
                    k.ty.small_medium,
                    k.c.text_strong,
                )
                .truncate(),
            )
            .child(label(title.to_owned(), k.ty.text_xsmall_medium, k.c.text_muted).truncate())
            .child(
                label(
                    body.lines().next().unwrap_or_default().to_owned(),
                    k.ty.small,
                    k.c.text_base,
                )
                .truncate(),
            )
            .role("button")
            .hover_fill(k.c.surface_hover)
            .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                let Some(p) = s.pr.as_mut() else { return };
                p.review_filter(Filter::All);
                if p.progress.filter != Filter::All {
                    return;
                }
                p.show_comments = true;
                p.sync_annotations();
                if let Some(i) = p.diff.file_index(&path) {
                    p.diff.scroll_to_line(i, at, tx)
                }
            });
        cards.push(card);
    };
    for c in p.threads() {
        if let Some(line) = c.line {
            let at = LineRef::new(
                if c.side == "LEFT" {
                    Side::Old
                } else {
                    Side::New
                },
                line,
            );
            add(
                &c.path,
                at,
                &format!(
                    "@{}{}",
                    c.user.login,
                    if c.is_resolved == Some(true) {
                        " · Resolved"
                    } else {
                        ""
                    }
                ),
                &c.body,
            );
        }
    }
    for a in p.ai_annotations() {
        add(
            &a.file,
            LineRef::new(Side::New, a.line),
            "AI finding",
            &a.message,
        )
    }
    for d in &p.drafts {
        if Some(&d.head) == p.head_sha().as_ref() {
            add(&d.path, d.range(0).end, "Draft", &d.body)
        }
    }
    if cards.is_empty() {
        cards.push(label("No inline comments", k.ty.small, k.c.text_muted).padding(10.));
    }
    let list = cards.into_iter().fold(list, |list, card| list.child(card));
    col()
        .w(250.)
        .h_full()
        .min_h(0.)
        .padding(8.)
        .gap(8.)
        .border_sides([0., 1., 0., 0.], k.c.border_weak)
        .child(navigation(p, k))
        .child(list)
}
