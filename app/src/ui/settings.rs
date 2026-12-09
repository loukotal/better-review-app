//! Settings: the code font used by diffs, code blocks and other monospace text.

use rune::{Color, El, ScrollSpec, Tx, col, row, text};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, Kit, TextInput};

use super::{label, spacer};
use crate::settings::{DEFAULT_CODE_FONT, THEMES, UI_FONT};
use crate::state::State;

const SAMPLE: &str = "fn review(pr: &PullRequest) -> Verdict {\n    let risky = pr.files().filter(|f| f.changed() > 300);\n    if risky.count() == 0 { Verdict::Approve } else { Verdict::Look }  // 0O 1lI {}[]=>\n}";

pub fn apply_code_font(s: &mut State, font: Option<String>, tx: &mut Tx) {
    s.settings.code_font = font.map(|f| f.trim().to_owned()).filter(|f| !f.is_empty() && f != DEFAULT_CODE_FONT);
    s.settings.save();
    tx.set_font_families(UI_FONT, s.settings.mono_families());
}

pub fn apply_theme(s: &mut State, theme: Option<&str>, appearance: Option<&str>, tx: &mut Tx) {
    if let Some(t) = theme {
        s.settings.theme = (t != "opencode").then(|| t.to_owned());
    }
    if let Some(a) = appearance {
        s.settings.appearance = (a != "system").then(|| a.to_owned());
    }
    s.settings.save();
    tx.set_color_scheme(s.settings.color_scheme());
}

fn toggle_row(k: &Kit, title: &str, desc: &str, on: bool, key: &str, f: fn(&mut State)) -> El {
    let c = &k.c;
    row()
        .key(key.to_owned())
        .w_full()
        .gap(12.0)
        .py(6.0)
        .items_center()
        .child(
            col()
                .grow(1.0)
                .gap(2.0)
                .child(label(title.to_owned(), k.ty.ui_medium, c.text_base))
                .child(label(desc.to_owned(), k.ty.small, c.text_faint).wrap()),
        )
        .child(rune_kit::Switch::new(on).on_toggle(move |s: &mut State| {
            f(s);
            s.settings.save();
            crate::desktop::refresh_tray(s);
        }).build(k))
}

fn desktop(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let n = &s.settings.notify;
    let login = rune::login_item::status().is_enabled();
    let shortcut = crate::settings::shortcut_label(s.settings.quick_open_shortcut());
    col()
        .w_full()
        .gap(4.0)
        .child(label("Desktop", k.ty.body_medium, c.text_strong))
        .child(label(format!("Quick open: {shortcut} from anywhere, ⌘K in the app. Closing the window keeps Better Review in the menu bar."), k.ty.small, c.text_muted).wrap())
        .child(toggle_row(k, "Review requests", "Notify when someone requests your review", n.review_requests, "n-req", |s| s.settings.notify.review_requests ^= true))
        .child(toggle_row(k, "CI failures", "Notify when checks fail on your pull requests", n.ci_failures, "n-ci", |s| s.settings.notify.ci_failures ^= true))
        .child(toggle_row(k, "Comments and reviews", "Notify about new comments and reviews on your pull requests", n.comments, "n-comments", |s| s.settings.notify.comments ^= true))
        .child(toggle_row(k, "AI reviews", "Notify when an AI review finishes while you're in another app", n.ai_reviews, "n-ai", |s| s.settings.notify.ai_reviews ^= true))
        .child(toggle_row(
            k,
            "Background AI pre-review",
            "When your review is requested, start an AI review right away so its findings are waiting in the diff. Uses your model's tokens for every request.",
            s.settings.background_prereview,
            "prereview",
            |s| s.settings.background_prereview ^= true,
        ))
        .child(
            row()
                .key("login")
                .w_full()
                .gap(12.0)
                .py(6.0)
                .items_center()
                .child(col().grow(1.0).gap(2.0).child(label("Launch at login", k.ty.ui_medium, c.text_base)).child(label("Start in the menu bar when you log in", k.ty.small, c.text_faint)))
                .child(rune_kit::Switch::new(login).on_toggle(move |_: &mut State| {
                    let _ = rune::login_item::set_enabled(!login);
                }).build(k)),
        )
        .child(row().pt(4.0).child(Button::new("Send a test notification").variant(ButtonVariant::Neutral).on_press(|_: &mut State| {
            crate::desktop::notify("test", "Better Review", "Notifications are working", None);
        }).build(k).key("test-notify")))
}

fn zoom_prefs(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let z = s.settings.zoom();
    let step = |name: &'static str, dir: i32| {
        Button::new(name).variant(ButtonVariant::Neutral).on_press(move |s: &mut State| s.settings.step_zoom(dir)).build(k).key(format!("zoom-{dir}"))
    };
    col()
        .w_full()
        .gap(4.0)
        .child(label("Zoom", k.ty.body_medium, c.text_strong))
        .child(
            row()
                .key("zoom")
                .w_full()
                .gap(8.0)
                .py(6.0)
                .items_center()
                .child(col().grow(1.0).gap(2.0).child(label("Size of everything in the window", k.ty.ui_medium, c.text_base)).child(label("⌘= / ⌘- to zoom in and out, ⌘0 for 100%", k.ty.small, c.text_faint)))
                .child(step("−", -1))
                .child(row().w(52.0).justify_center().child(label(format!("{:.0}%", z * 100.0), k.ty.ui_medium, c.text_base)))
                .child(step("+", 1))
                .child(Button::new("Reset").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.settings.step_zoom(0)).build(k).key("zoom-reset")),
        )
}

fn diff_prefs(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let split = s.settings.diff_layout.as_deref() == Some("split");
    let layout = rune_kit::SegmentedControl::new(&["Unified", "Split"], Some(split as usize))
        .fit()
        .on_pick(|s: &mut State, i, _| {
            s.settings.diff_layout = Some(if i == 1 { "split" } else { "unified" }.into());
            s.settings.save();
        })
        .build(k);
    col()
        .w_full()
        .gap(4.0)
        .child(label("Diff", k.ty.body_medium, c.text_strong))
        .child(
            row()
                .key("diff-layout")
                .w_full()
                .gap(12.0)
                .py(6.0)
                .items_center()
                .child(
                    col()
                        .grow(1.0)
                        .gap(2.0)
                        .child(label("Default layout", k.ty.ui_medium, c.text_base))
                        .child(label("How pull requests open. Switching layout in a pull request also changes this.", k.ty.small, c.text_faint).wrap()),
                )
                .child(layout),
        )
        .child(toggle_row(
            k,
            "GitHub comments in the diff",
            "Show review threads under the lines they're on. ⇧⌘C toggles them in a pull request.",
            !s.settings.hide_diff_comments,
            "diff-comments",
            |s| {
                s.settings.hide_diff_comments ^= true;
                if let Some(p) = s.pr.as_mut() {
                    p.show_comments = !s.settings.hide_diff_comments;
                    p.sync_annotations();
                }
            },
        ))
}

fn updates(s: &State, k: &'static Kit) -> El {
    use crate::update::{Update, VERSION};
    let c = &k.c;
    let status: El = match &s.update {
        Update::Idle => label(format!("Version {VERSION}"), k.ty.small, c.text_muted),
        Update::Checking => row().gap(8.0).items_center().child(rune_kit::Spinner::new().size(12.0).build(k)).child(label("Checking…", k.ty.small, c.text_muted)),
        Update::UpToDate => label(format!("Version {VERSION} is the latest"), k.ty.small, c.text_muted),
        Update::Available(r) | Update::Installing(r) => label(format!("Version {} is available (you have {VERSION})", r.version), k.ty.small_medium, c.text_base),
        Update::Failed(e, _) => label(e.clone(), k.ty.small, c.danger.icon).wrap(),
    };
    let mut actions = row().gap(8.0).items_center();
    match &s.update {
        Update::Available(r) | Update::Failed(_, Some(r)) => {
            let page = r.page.clone();
            let install = if crate::update::can_install() { "Install and restart" } else { "Download" };
            actions = actions
                .child(Button::new(install).variant(ButtonVariant::Contrast).on_press(crate::update::install).build(k).key("update-install"))
                .child(Button::new("Release notes").variant(ButtonVariant::Ghost).on_press(move |_: &mut State| crate::state::open_external(&page)).build(k).key("update-notes"));
        }
        Update::Installing(_) => actions = actions.child(rune_kit::Spinner::new().size(12.0).build(k)).child(label("Downloading and verifying…", k.ty.small, c.text_muted)),
        _ => actions = actions.child(Button::new("Check for updates").variant(ButtonVariant::Neutral).on_press(crate::update::check_now).build(k).key("update-check")),
    }
    col()
        .w_full()
        .gap(6.0)
        .child(label("Updates", k.ty.body_medium, c.text_strong))
        .child(status)
        .child(actions)
        .child(toggle_row(
            k,
            "Check automatically",
            "Look for new releases on GitHub at launch and every few hours. Nothing installs without your click.",
            !s.settings.no_update_check,
            "update-auto",
            |s| s.settings.no_update_check ^= true,
        ))
}

fn swatch(color: Color) -> El {
    rune::el().size(14.0, 14.0).radius(7.0).fill(color).border(1.0, Color::BLACK.alpha(0.15))
}

fn code_themes(s: &State, k: &'static Kit) -> El {
    use crate::settings::CODE_THEMES;
    let c = &k.c;
    let current = s.settings.code_theme.clone();
    let mut grid = row().w_full().gap(8.0).flex_wrap();
    let card = |id: Option<&'static str>, name: &str, colors: Option<[u32; 14]>| {
        let on = current.as_deref() == id;
        let mut sw = row().gap(4.0);
        match colors {
            Some(cs) => {
                for i in [0usize, 1, 2, 4, 5] {
                    sw = sw.child(swatch(rune::color::hex(&format!("#{:06x}", cs[i])).unwrap_or(Color::BLACK)));
                }
            }
            None => sw = sw.child(label("follows the app theme", k.ty.small, c.text_faint)),
        }
        col()
            .key(format!("code-theme-{}", id.unwrap_or("app")))
            .w(170.0)
            .padding(10.0)
            .gap(8.0)
            .radius(k.radius.md)
            .role("button")
            .label(name.to_owned())
            .fill(c.bg_base)
            .border(if on { 2.0 } else { 1.0 }, if on { c.border_focus } else { c.border_weak })
            .child(label(name.to_owned(), k.ty.ui_medium, c.text_strong))
            .child(sw)
            .on_press(move |s: &mut State| {
                s.settings.code_theme = id.map(str::to_owned);
                s.settings.save();
            })
    };
    grid = grid.child(card(None, "Match app theme", None));
    for t in CODE_THEMES.iter().filter(|t| t.dark == k.dark) {
        grid = grid.child(card(Some(t.id), t.name, Some(t.colors)));
    }
    col()
        .w_full()
        .gap(10.0)
        .child(label("Code theme", k.ty.body_medium, c.text_strong))
        .child(label(
            if k.dark { "Syntax colours for diffs and code blocks. Showing dark palettes to match the app." } else { "Syntax colours for diffs and code blocks. Showing light palettes to match the app." },
            k.ty.small,
            c.text_muted,
        ))
        .child(grid)
}

fn themes(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let current = s.settings.theme();
    let modes = ["system", "light", "dark"];
    let fixed = current.seed.is_some();
    let mut appearance = rune_kit::SegmentedControl::new(&["System", "Light", "Dark"], Some(modes.iter().position(|m| *m == s.settings.appearance()).unwrap_or(0))).fit();
    if !fixed {
        appearance = appearance.on_pick(move |s: &mut State, i, tx: &mut Tx| apply_theme(s, None, Some(modes[i]), tx));
    }
    let mut grid = row().w_full().gap(8.0).flex_wrap();
    for t in THEMES {
        let on = t.id == current.id;
        let dark_now = k.dark;
        let tk = crate::settings::kit(t, if t.seed.is_some() { true } else { dark_now });
        let id = t.id;
        grid = grid.child(
            col()
                .key(format!("theme-{id}"))
                .w(170.0)
                .padding(10.0)
                .gap(8.0)
                .radius(k.radius.md)
                .role("button")
                .label(t.name)
                .fill(tk.c.bg_base)
                .border(if on { 2.0 } else { 1.0 }, if on { c.border_focus } else { c.border_weak })
                .child(text(t.name).font(k.ty.ui_medium).color(tk.c.text_strong))
                .child(row().gap(5.0).child(swatch(tk.c.surface_raised_base)).child(swatch(tk.c.text_base)).child(swatch(tk.c.text_accent)).child(swatch(tk.c.success.icon)).child(swatch(tk.c.danger.icon)))
                .on_press_tx(move |s: &mut State, tx: &mut Tx| apply_theme(s, Some(id), None, tx)),
        );
    }
    col()
        .w_full()
        .gap(10.0)
        .child(label("Theme", k.ty.body_medium, c.text_strong))
        .child(row().gap(10.0).items_center().child(label("Appearance", k.ty.ui, c.text_muted)).child(appearance.build(k)).child(label(
            if fixed { "This theme is always light or dark" } else { "" },
            k.ty.small,
            c.text_faint,
        )))
        .child(grid)
}

pub fn view(s: &State, k: &'static Kit) -> El {
    let c = &k.c;
    let current = s.settings.code_font().to_owned();
    let filter = TextInput::new(&s.font_input)
        .width(None)
        .placeholder("Filter installed monospace fonts")
        .on_edit(|s: &mut State| &mut s.font_input)
        .build(k)
        .key("font-input");
    let q = s.font_input.text.trim().to_lowercase();
    let fonts: Vec<&String> = s.mono_fonts.iter().flatten().filter(|f| q.is_empty() || f.to_lowercase().contains(&q)).collect();
    let mut list = col().w_full().gap(1.0);
    if fonts.is_empty() {
        list = list.child(label("No matching installed monospace fonts", k.ty.small, c.text_faint).padding(8.0));
    }
    for (i, f) in fonts.iter().enumerate() {
        let name = (*f).clone();
        let on = **f == current;
        let mut r = row()
            .key(format!("font-{i}"))
            .w_full()
            .px(10.0)
            .py(6.0)
            .gap(10.0)
            .items_center()
            .radius(k.radius.sm)
            .role("button")
            .fill(if on { c.surface_raised_base } else { Color::TRANSPARENT })
            .hover_fill(c.surface_hover)
            .child(label(name.clone(), k.ty.ui, c.text_base).truncate().grow(1.0));
        if name == DEFAULT_CODE_FONT {
            r = r.child(Badge::new("default").variant(BadgeVariant::Subtle).build(k));
        }
        list = list.child(r.on_press_tx(move |s: &mut State, tx: &mut Tx| apply_code_font(s, Some(name.clone()), tx)));
    }
    // Real highlighted code, so the preview shows both the font and the code theme.
    let preview = crate::ui::md_k(format!("```rust\n{SAMPLE}\n```")).build(k).key("code-preview");
    let body = col()
        .w_full()
        .max_w(760.0)
        .gap(12.0)
        .padding(24.0)
        .child(themes(s, k))
        .child(code_themes(s, k))
        .child(rune_kit::Divider::horizontal().build(k))
        .child(zoom_prefs(s, k))
        .child(rune_kit::Divider::horizontal().build(k))
        .child(diff_prefs(s, k))
        .child(rune_kit::Divider::horizontal().build(k))
        .child(updates(s, k))
        .child(rune_kit::Divider::horizontal().build(k))
        .child(desktop(s, k))
        .child(rune_kit::Divider::horizontal().build(k))
        .child(label("Code font", k.ty.body_medium, c.text_strong))
        .child(label("Used for diffs, code blocks and other code. Saved between launches.", k.ty.ui, c.text_muted).wrap())
        .child(row().w_full().child(label(format!("Current: {current}"), k.ty.small_medium, c.text_faint)).child(spacer()).child(
            Button::new("Reset to default").variant(ButtonVariant::Ghost).on_press_tx(|s: &mut State, tx: &mut Tx| apply_code_font(s, None, tx)).build(k),
        ))
        .child(preview)
        .child(filter)
        .child(col().key("font-list").w_full().max_h(320.0).scroll(ScrollSpec::default()).child(list));
    col().key("settings-scroll").w_full().h_full().min_h(0.0).fill(c.bg_base).scroll(ScrollSpec::default()).child(row().w_full().justify_center().child(body))
}
