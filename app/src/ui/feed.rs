//! Comment feed: recent comments and reviews across the PRs you're involved in.

use std::borrow::Cow;

use rune::{Color, El, col, row};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, Callout, ControlSize, Kit, Spinner, Switch};

use super::{dot, label, spacer};
use crate::state::{Load, State};

pub fn view(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let mut head = row()
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_weak)
        .child(label("Comment feed", k.ty.body_medium, c.text_strong));
    if let Some(f) = s.feed.ready() {
        head = head.child(label(format!("{} unread · {} total", f.unread_count, f.total_count), k.ty.small, c.text_muted));
    }
    head = head
        .child(spacer())
        .child(Switch::new(s.feed_unread_only).label("Unread only").on_toggle(|s: &mut State| {
            s.feed_unread_only = !s.feed_unread_only;
            s.load_feed(false);
        }).build(k))
        .child(Button::new("Mark all read").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| s.mark_all_feed_read()).build(k))
        .child(Button::new("Refresh").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| s.load_feed(true)).build(k));
    let body = match &s.feed {
        Load::Ready(f) if f.items.is_empty() => col().padding(24.0).child(label("No comments yet.", k.ty.ui, c.text_faint)),
        Load::Ready(f) => {
            let mut b = col().w_full().grow(1.0).min_h(0.0);
            if let Some(e) = &f.sync_error {
                b = b.child(row().padding(12.0).child(Callout::warning().title("Sync problem").description(e.clone()).build(k)));
            }
            b.child(
                col().key("feed-list").w_full().grow(1.0).min_h(0.0).scroll(rune::ScrollSpec::default()).child(col().key("feed-list-rows").w_full().growth(rune::GrowthSpec::default()).virtual_rows(
                    f.items.len(),
                    132.0,
                    |s: &State, i| Cow::Owned(s.feed.ready().and_then(|f| f.items.get(i)).map(|x| x.id.clone()).unwrap_or_default()),
                    move |s: &State, i| match s.feed.ready().and_then(|f| f.items.get(i)) {
                        Some(item) => feed_row(k, item),
                        None => rune::el(),
                    },
                )),
            )
        }
        Load::Failed(e) => col().padding(16.0).child(Callout::danger().title("Could not load the feed").description(e.clone()).build(k)),
        _ => row().padding(16.0).gap(8.0).child(Spinner::new().build(k)).child(label("Loading", k.ty.ui, c.text_muted)),
    };
    col().w_full().h_full().min_h(0.0).fill(c.bg_base).child(head).child(body)
}

fn feed_row(k: &'static Kit, item: &crate::types::FeedItem) -> El {
    let c = &k.c;
    let unread = item.read_at.is_none();
    let kind = match (item.kind.as_str(), item.review_state.as_deref()) {
        ("review", Some(st)) => st.to_lowercase().replace('_', " "),
        ("review_comment", _) => "inline comment".into(),
        _ => "comment".into(),
    };
    let mut top = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(if unread { dot(c.icon_accent, 7.0) } else { dot(Color::TRANSPARENT, 7.0) })
        .child(label(item.author_login.clone(), k.ty.ui_medium, c.text_strong))
        .child(Badge::new(kind).variant(BadgeVariant::Subtle).build(k));
    if item.is_bot {
        top = top.child(Badge::new("bot").variant(BadgeVariant::Subtle).build(k));
    }
    top = top
        .child(label(format!("{} #{} · {}", item.repository, item.pr_number, item.pr_title), k.ty.small, c.text_muted).truncate().grow(1.0))
        .child(label(crate::util::ago(&item.created_at), k.ty.small, c.text_faint));
    let mut body: String = item.body.chars().take(400).collect();
    if item.body.chars().count() > 400 {
        body.push('…');
    }
    let mut col_ = col().w_full().gap(4.0).child(top);
    if let Some(path) = &item.file_path {
        col_ = col_.child(label(format!("{path}{}", item.line.map(|l| format!(":{l}")).unwrap_or_default()), k.ty.mono, c.text_faint).truncate());
    }
    col_ = col_.child(label(body.replace('\n', " "), k.ty.ui, c.text_base).wrap().max_h(60.0).clip_soft(0.0));
    let url = item.pr_url.clone();
    let hover_url = item.pr_url.clone();
    let id = item.id.clone();
    col()
        .key(format!("feed-{}", item.id))
        .w_full()
        .h(128.0)
        .px(16.0)
        .py(10.0)
        .role("button")
        .hover_fill(c.surface_hover)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_weak)
        .child(col_)
        .on_press(move |s: &mut State| {
            s.mark_feed_read(vec![id.clone()]);
            s.open_pr(url.clone());
        })
        .hover_delays(std::time::Duration::from_millis(60), std::time::Duration::ZERO)
        .on_hover_change(move |s: &mut State, inside, tx| {
            if inside {
                s.prefetch(&hover_url, true);
            }
            tx.live_only();
        })
}

/// The feed has no thread resolution or recipient, so use unread human feedback
/// as a cue. A review decision without a message doesn't call for a reply.
pub(super) fn reply_candidates<'a>(feed: &'a crate::types::FeedList, me: &str) -> std::collections::HashMap<&'a str, &'a crate::types::FeedItem> {
    let mut latest = std::collections::HashMap::new();
    for item in &feed.items {
        if item.read_at.is_some() || item.is_bot || item.author_login.eq_ignore_ascii_case(me) || item.body.trim().is_empty() {
            continue;
        }
        let current = latest.entry(item.pr_url.as_str()).or_insert(item);
        if (&item.created_at, &item.id) > (&current.created_at, &current.id) {
            *current = item;
        }
    }
    latest
}
