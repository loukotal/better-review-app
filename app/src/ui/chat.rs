//! The AI review inspector: model/reasoning pickers, quick review actions, the streamed
//! transcript, and the composer.

use rune_kit::ScrollBar as _;
use rune::{El, ScrollSpec, col, row};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, Callout, ControlSize, Kit, Menu, MenuItem, Select, SelectOption, Spinner, State as KitState, Switch, TextArea};

use super::{label, spacer};
use crate::prompts;
use crate::state::{ChatPart, State};

pub fn version(s: &State) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let Some(p) = s.pr.as_ref() else { return 0 };
    let c = &p.chat;
    (s.images_version, p.diff.files().len(), p.ai_stale()).hash(&mut h);
    (c.actions_open, c.pulling, &c.notice, p.scope.is_some()).hash(&mut h);
    (p.epoch, c.version, &c.session_id, &c.status, &c.error, &c.checkout, c.starting, c.render.is_some(), p.hidden_ai.len(), s.desktop.chat_popped, &s.settings.code_theme, s.settings.theme().id).hash(&mut h);
    (s.model.as_ref().map(|m| (&m.provider_id, &m.model_id, &m.variant)), &s.thinking, s.ste100, s.model_picker, s.model_busy, &s.model_error, s.model_seq, s.models.len()).hash(&mut h);
    for m in &s.models {
        (&m.provider_id, &m.model_id).hash(&mut h);
    }
    super::edit_hash(&s.model_query, &mut h);
    super::edit_hash(&c.input, &mut h);
    h.finish()
}

pub fn view(s: &State, k: &'static Kit, layer: &mut Vec<El>) -> El {
    let c = &k.c;
    let Some(p) = s.pr.as_ref() else { return rune::el() };
    let chat = &p.chat;

    // Header: status + model pickers.
    let status = if chat.starting {
        "Starting session…".to_string()
    } else if let Some(st) = &chat.status {
        st.clone()
    } else if !chat.checkout.is_empty() && chat.checkout != "ready" {
        format!("Checkout: {}", chat.checkout)
    } else if chat.render.is_some() {
        "Connected".into()
    } else {
        "Connecting…".into()
    };
    // Model trigger: the model ID (and variant), as the web picker labels it.
    let model_label = match (&s.model, &s.model_error) {
        (_, Some(_)) => "Model unavailable".to_string(),
        (Some(m), _) => match &m.variant {
            Some(v) => format!("{}:{v}", m.model_id),
            None => m.model_id.clone(),
        },
        (None, _) => "Loading…".into(),
    };
    let trigger = Button::new(model_label)
        .variant(if s.model_picker { ButtonVariant::Neutral } else { ButtonVariant::Ghost })
        .control_size(ControlSize::Small)
        .trailing(rune::icon(k.glyph.chevron_down, 12.0))
        .help("Choose model")
        .on_press(|s: &mut State| s.toggle_model_picker())
        .build(k)
        .key("model-trigger");
    let mut header = row().w_full().gap(8.0).items_center().child(trigger);
    let levels: Vec<String> = s.model.as_ref().filter(|m| m.reasoning).map(|m| if m.thinking_levels.is_empty() { vec!["off".into()] } else { m.thinking_levels.clone() }).unwrap_or_default();
    if !levels.is_empty() {
        let labels: Vec<String> = levels.iter().map(|l| effort_label(l).to_owned()).collect();
        let options: Vec<SelectOption> = levels.iter().zip(&labels).map(|(id, l)| SelectOption::new(id.clone(), l.clone())).collect();
        let thinking = Select::options("thinking", options)
            .label("Reasoning effort")
            .current(Some(&s.thinking))
            .open(s.open_select == Some("thinking"))
            .width(120.0)
            .on_toggle(|s: &mut State| s.open_select = if s.open_select == Some("thinking") { None } else { Some("thinking") })
            .on_close(|s: &mut State| s.open_select = None)
            .on_choose(|s: &mut State, id: &str, _| {
                s.open_select = None;
                s.choose_thinking(id.to_owned());
            })
            .build(k, layer);
        header = header.child(thinking);
    }
    if s.model_busy {
        header = header.child(Spinner::new().size(12.0).build(k));
    }
    header = header.child(spacer());
    if chat.session_id.is_some() {
        header = header.child(actions_menu(s, k, layer));
    }
    header = header.child(
        Button::new("New chat").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| s.new_session()).build(k),
    );
    if !s.desktop.chat_popped {
        header = header.child(
            Button::new("↗")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .help("Pop out into its own window")
                .on_press_tx(|s: &mut State, tx: &mut rune::Tx| crate::desktop::pop_out_chat(s, tx))
                .build(k)
                .key("pop-out-chat"),
        );
    }
    let picker = if s.model_picker { model_picker(s, k, layer) } else { rune::el() };

    let running = chat.running();
    let has_messages = chat.sending.is_some() || chat.render.as_ref().is_some_and(|r| !r.messages.is_empty());
    let ready = chat.session_id.is_some();
    let quick = |name: &str, prompt: &'static str| {
        let mut b = Button::new(name.to_owned()).variant(ButtonVariant::Neutral).control_size(ControlSize::Small);
        if ready && !running {
            b = b.on_press(move |s: &mut State| s.start_review(prompt));
        } else {
            b = b.state(KitState::Disabled);
        }
        b.build(k)
    };
    let actions = if p.ai_stale() {
        let mut button = Button::new(if chat.pulling { "Updating…" } else { "Review changes" })
            .variant(ButtonVariant::Contrast).control_size(ControlSize::Small)
            .help("Continue this AI review on the latest revision and recheck earlier findings");
        if running || chat.pulling { button = button.state(KitState::Disabled); }
        else { button = button.on_press(|s: &mut State| s.pull_latest()); }
        row().items_center().gap(8.0).flex_wrap()
            .child(label("AI review is on an older commit", k.ty.small, c.warning.icon))
            .child(button.build(k))
    } else { row()
        .w_full()
        .gap(6.0)
        .items_center()
        .flex_wrap()
        .child(
            Button::new("Start review")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| s.start_review(prompts::STRUCTURED_REVIEW_PROMPT))
                .build(k)
                .key("start-review"),
        )
        .child(quick("Order files", prompts::ORDER_FILES_PROMPT))
        .child(quick("Adversarial", prompts::ADVERSARIAL_REVIEW_PROMPT))
        .child(spacer())
        .child(Switch::new(s.ste100).label("Simple English").on_toggle(|s: &mut State| s.ste100 = !s.ste100).build(k)) };

    // Transcript.
    let mut transcript = col().key("transcript").w_full().gap(20.0).padding(20.0);
    match &chat.render {
        None if chat.error.is_none() => {
            transcript = transcript.child(row().gap(8.0).child(Spinner::new().build(k)).child(label("Loading conversation…", k.ty.ui, c.text_muted)));
        }
        None => {}
        Some(r) => {
            if r.messages.is_empty() && chat.sending.is_none() {
                transcript = transcript.child(
                    col()
                        .gap(6.0)
                        .child(label("Ask about this PR, or start a structured review.", k.ty.ui, c.text_muted))
                        .child(label("Findings appear inline in the diff. Select lines in the diff to ask about them.", k.ty.small, c.text_faint).wrap()),
                );
            }
            for m in &r.messages {
                transcript = transcript.child(message(k, m));
            }
            if let Some((text, _)) = &chat.sending {
                let m = crate::state::ChatMessage { id: "sending".into(), submission_id: None, user: true, parts: vec![ChatPart::Markdown(text.clone())] };
                transcript = transcript.child(message(k, &m).opacity(0.6));
            }
            let findings = p.ai_annotations();
            if !findings.is_empty() {
                let mut list = col().w_full().gap(4.0)
                    .child(label(format!("{} findings in the diff", findings.len()), k.ty.small_medium, c.text_muted).pb(4.0));
                for (i, f) in findings.iter().enumerate() {
                    let (file, line) = (f.file.clone(), f.line);
                    let tone = match f.severity {
                        crate::tokens::Severity::Info => c.info.icon,
                        crate::tokens::Severity::Warning => c.warning.icon,
                        crate::tokens::Severity::Critical => c.danger.icon,
                    };
                    list = list.child(
                        row()
                            .key(format!("finding-{i}"))
                            .w_full()
                            .gap(8.0)
                            .px(8.0)
                            .py(6.0)
                            .radius(k.radius.sm)
                            .items_center()
                            .role("button")
                            .hover_fill(c.surface_hover)
                            .child(super::dot(tone, 7.0))
                            .child(label(format!("{}:{}", f.file.rsplit('/').next().unwrap_or(&f.file), f.line), k.ty.small, c.text_base))
                            .child(label(f.message.lines().next().unwrap_or("").to_owned(), k.ty.small, c.text_faint).truncate().grow(1.0))
                            .on_press_tx(move |s: &mut State, tx: &mut rune::Tx| super::pr::jump_to(s, &file, line, tx)),
                    );
                }
                transcript = transcript.child(list);
            }
            if let Some(order) = &r.order {
                let order = order.clone();
                transcript = transcript.child(
                    Callout::info()
                        .title(format!("Suggested review order ({} files)", order.len()))
                        .trailing(
                            Button::new("Apply order")
                                .variant(ButtonVariant::Contrast)
                                .control_size(ControlSize::Small)
                                .on_press(move |s: &mut State| {
                                    if let Some(p) = s.pr.as_mut() {
                                        p.apply_order(&order);
                                    }
                                })
                                .build(k),
                        )
                        .build(k),
                );
            }
            if let Some(n) = &chat.notice {
                transcript = transcript.child(label(n.clone(), k.ty.small, c.text_muted).wrap());
            }
            if r.running || chat.sending.is_some() {
                transcript = transcript.child(row().gap(8.0).items_center().child(Spinner::new().size(14.0).build(k)).child(label(if r.compacting { "Compacting…" } else { "Thinking…" }, k.ty.small, c.text_muted)));
            }
            if let Some(f) = &r.failure {
                transcript = transcript.child(Callout::danger().title("Review failed").description(f.clone()).build(k));
            }
        }
    }
    if let Some(e) = &chat.error {
        transcript = transcript.child(Callout::danger().title(e.clone()).build(k));
    }
    let scroll = col()
        .key("transcript-scroll")
        .w_full()
        .scroll(ScrollSpec { stick_bottom: true })
        .child(transcript)
        .scroll_bar(k)
        // `scroll_bar` wraps the viewport: size the wrapper, not the inner element.
        .w_full()
        .grow(1.0)
        .min_h(0.0);

    // Composer.
    let area = TextArea::new(&chat.input).width(None)
        .placeholder("Ask about this PR… (⌘↵ to send)")
        .auto_grow(2, 14)
        .on_edit(|s: &mut State| match s.pr.as_mut() {
            Some(p) => &mut p.chat.input,
            None => &mut s.scratch,
        })
        .on_submit(|s: &mut State, _| {
            let body = s.pr.as_ref().map(|p| p.chat.input.text.clone()).unwrap_or_default();
            s.send_chat(body);
        })
        .build(k)
        .key("chat-input");
    let send = if running {
        Button::new("Stop").variant(ButtonVariant::Danger).control_size(ControlSize::Small).on_press(|s: &mut State| s.abort_chat()).build(k)
    } else {
        let mut b = Button::new("Send").variant(ButtonVariant::Submit).control_size(ControlSize::Small);
        if ready {
            b = b.on_press(|s: &mut State| {
                let body = s.pr.as_ref().map(|p| p.chat.input.text.clone()).unwrap_or_default();
                s.send_chat(body);
            });
        } else {
            b = b.state(KitState::Disabled);
        }
        b.build(k).key("chat-send")
    };
    let cost = chat.render.as_ref().map(|r| r.cost).unwrap_or(0.0);
    let footer = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(label(status, k.ty.small, c.text_faint).truncate())
        .child(spacer())
        .child(label(if cost > 0.0 { format!("${cost:.3}") } else { String::new() }, k.ty.small, c.text_faint))
        .child(Button::new("Compact").variant(ButtonVariant::GhostFaint).control_size(ControlSize::Small).on_press(|s: &mut State| s.compact_chat()).build(k))
        .child(send);

    col()
        .key("chat")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(col().w_full().gap(8.0).px(16.0).py(12.0).border_sides([0.0, 0.0, 1.0, 0.0], c.border_weak).child(header).child(picker.key("model-picker")).child(if has_messages && !p.ai_stale() { rune::el() } else { actions }))
        .child(scroll)
        .child(col().w_full().gap(8.0).px(16.0).py(12.0).border_sides([1.0, 0.0, 0.0, 0.0], c.border_weak).child(area).child(footer))
}

/// The web's "Actions" popover: review prompts, pull latest, compact, copy feedback.
fn actions_menu(s: &State, k: &'static Kit, layer: &mut Vec<El>) -> El {
    let Some(p) = s.pr.as_ref() else { return rune::el() };
    let chat = &p.chat;
    let busy = chat.running() || chat.pulling || chat.starting;
    let prompt = |key: &str, name: &str, desc: &str, prompt: &'static str| {
        MenuItem::new(name.to_owned()).key(key.to_owned()).description(desc.to_owned()).disabled(busy).on_select(move |s: &mut State| {
            close_actions(s);
            s.start_review(prompt);
        })
    };
    let mut menu = Menu::new("chat-actions")
        .label("Review actions")
        .trigger(
            Button::new(if chat.pulling { "Pulling…" } else { "Actions" })
                .variant(if chat.actions_open { ButtonVariant::Neutral } else { ButtonVariant::Ghost })
                .control_size(ControlSize::Small)
                .trailing(rune::icon(k.glyph.chevron_down, 12.0))
                .on_press(|s: &mut State| {
                    if let Some(p) = s.pr.as_mut() {
                        p.chat.actions_open = !p.chat.actions_open;
                    }
                })
                .build(k),
        )
        .open(chat.actions_open)
        .on_close(close_actions)
        .min_width(300.0)
        .item(prompt("act-review", "Run review", "Review again in this conversation.", prompts::STRUCTURED_REVIEW_PROMPT))
        .item(prompt("act-order", "Order files", "Suggest a reading order without running a code review.", prompts::ORDER_FILES_PROMPT))
        .item(prompt("act-summary", "Summarize changes", "Explain what changed in this PR.", prompts::SUMMARIZE_PROMPT))
        .item(prompt("act-security", "Run security review", "Check these changes for security concerns.", prompts::SECURITY_PROMPT))
        .item(prompt("act-adversarial", "Adversarial review", "Three hostile reviewers look for what could break.", prompts::ADVERSARIAL_REVIEW_PROMPT));
    if p.scope.is_none() {
        menu = menu.item(
            MenuItem::new("Pull latest & continue")
                .key("act-pull")
                .description("Fetch new commits and recheck findings. Keeps your history and notes.")
                .disabled(busy)
                .on_select(|s: &mut State| {
                    close_actions(s);
                    s.pull_latest();
                }),
        );
    }
    menu = menu.separator().item(
        MenuItem::new("Compact context")
            .key("act-compact")
            .description("Summarize older model context. The full transcript stays visible.")
            .disabled(busy)
            .on_select(|s: &mut State| {
                close_actions(s);
                s.compact_chat();
            }),
    );
    if chat.render.as_ref().is_some_and(|r| r.messages.iter().any(|m| !m.user)) {
        menu = menu.item(MenuItem::new("Copy feedback").key("act-copy").description("Copy the review feedback to your clipboard.").on_select_tx(|s: &mut State, tx: &mut rune::Tx| {
            close_actions(s);
            let text = s.feedback_text();
            if text.is_empty() {
                return;
            }
            tx.copy(text);
            if let Some(p) = s.pr.as_mut() {
                p.chat.notice = Some("Copied the review feedback.".into());
            }
        }));
    }
    menu.build(k, layer)
}

fn close_actions(s: &mut State) {
    if let Some(p) = s.pr.as_mut() {
        p.chat.actions_open = false;
    }
}

fn effort_label(level: &str) -> &str {
    match level {
        "off" => "Off",
        "minimal" => "Minimal",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra high",
        other => other,
    }
}

/// Search box over the server's model catalog, current model details, and variant choice.
fn model_picker(s: &State, k: &'static Kit, layer: &mut Vec<El>) -> El {
    let c = &k.c;
    let search = rune_kit::TextInput::new(&s.model_query)
        .width(None)
        .placeholder("Search models…")
        .on_edit(|s: &mut State| &mut s.model_query)
        .on_change(|s: &mut State, _| s.search_models())
        .build(k)
        .key("model-search");
    let mut panel = col().w_full().gap(6.0).padding(8.0).radius(k.radius.md).fill(c.surface_raised_base).border(1.0, c.border_weak).child(search);
    if let Some(m) = &s.model {
        panel = panel.child(label(format!("{}/{}", m.provider_id, m.model_id), k.ty.small, c.text_faint).truncate());
        if !m.variants.is_empty() {
            let mut options = vec![SelectOption::new("", "Default")];
            options.extend(m.variants.iter().map(|v| SelectOption::new(v.clone(), v.clone())));
            let current = m.variant.clone().unwrap_or_default();
            panel = panel.child(
                row().gap(8.0).items_center().child(label("Variant", k.ty.small, c.text_muted)).child(
                    Select::options("variant", options)
                        .label("Variant")
                        .current(Some(&current))
                        .open(s.open_select == Some("variant"))
                        .width(200.0)
                        .on_toggle(|s: &mut State| s.open_select = if s.open_select == Some("variant") { None } else { Some("variant") })
                        .on_close(|s: &mut State| s.open_select = None)
                        .on_choose(|s: &mut State, id: &str, _| {
                            s.open_select = None;
                            s.choose_variant((!id.is_empty()).then(|| id.to_owned()));
                        })
                        .build(k, layer),
                ),
            );
        }
    }
    if let Some(e) = &s.model_error {
        panel = panel.child(label(format!("{e} Retry or choose a model. Reviews are blocked until resolved."), k.ty.small, c.danger.fg).wrap());
    }
    let mut list = col().w_full().gap(1.0);
    if s.models.is_empty() {
        list = list.child(label(if s.connected_providers == Some(0) { "No providers connected" } else { "No models found" }, k.ty.small, c.text_faint).px(8.0).py(6.0));
    }
    for (i, m) in s.models.iter().enumerate() {
        let selected = s.model.as_ref().is_some_and(|x| x.provider_id == m.provider_id && x.model_id == m.model_id);
        let entry = m.clone();
        list = list.child(
            col()
                .key(format!("model-{i}"))
                .w_full()
                .px(8.0)
                .py(5.0)
                .gap(1.0)
                .radius(k.radius.sm)
                .role("button")
                .fill(if selected { c.surface_hover } else { rune::Color::TRANSPARENT })
                .hover_fill(c.surface_hover)
                .child(label(m.model_id.clone(), k.ty.ui_medium, c.text_base).truncate())
                .child(label(format!("{} · {}", m.provider_id, m.name), k.ty.small, c.text_faint).truncate())
                .on_press(move |s: &mut State| s.choose_model(&entry)),
        );
    }
    panel.child(col().key("model-list").w_full().max_h(280.0).scroll(ScrollSpec::default()).child(list))
}

fn message(k: &Kit, m: &crate::state::ChatMessage) -> El {
    let c = &k.c;
    let mut out = col().key(format!("msg-{}", m.id)).w_full().gap(8.0);
    if m.user {
        out = out.padding(10.0).radius(k.radius.md).fill(c.surface_raised_base).border(1.0, c.border_weak).child(label("You", k.ty.small_medium, c.text_faint));
    }
    for (i, part) in m.parts.iter().enumerate() {
        out = out.child(match part {
            ChatPart::Markdown(md) => {
                let text = if m.user { super::md_pr(md.clone()) } else { super::md_ai(md.clone(), k) };
                text.selectable(true).build(k).key(format!("{}-{i}", m.id))
            }
            ChatPart::Reasoning(t) => {
                let short: String = t.chars().take(600).collect();
                col()
                    .w_full()
                    .pl(10.0)
                    .border_sides([0.0, 0.0, 0.0, 2.0], c.border_weak)
                    .child(label(if t.len() > short.len() { format!("{short}…") } else { short }, k.ty.small, c.text_faint).wrap())
            }
            ChatPart::Tool { name, state, detail } => {
                let (variant, word) = match state.as_str() {
                    "output-available" => (BadgeVariant::Subtle, "done"),
                    "output-error" => (BadgeVariant::Danger, "error"),
                    _ => (BadgeVariant::Accent, "running"),
                };
                row()
                    .w_full()
                    .gap(6.0)
                    .items_center()
                    .child(Badge::new(format!("{name} · {word}")).variant(variant).mono().build(k))
                    .child(label(detail.clone(), k.ty.small, c.text_faint).truncate())
            }
        });
    }
    out
}
