//! Better Review desktop: a native Rune front end over the better-review API server.

mod api;
mod cache;
mod desktop;
mod drafts;
mod expand;
mod find;
mod images;
mod outbox;
mod prompts;
mod progress;
mod settings;
mod sidecar;
mod state;
mod tokens;
mod update;
mod types;
mod ui;
mod util;

use rune::{App, AppSpec, Chrome};

use crate::state::State;

use crate::desktop::APP_ID;

fn main() {
    // `betterreview://open?url=<PR URL>` (e.g. a Raycast quicklink) and `better-review <PR URL>`
    // go to the running instance instead of starting a second app and server.
    rune::url_schemes(["betterreview"]);
    if !rune::single_instance(APP_ID) {
        return;
    }
    #[cfg(target_os = "macos")]
    rune::prewarm_gpu();

    let spec = AppSpec {
        on_key: Some(ui::on_key),
        setup: Some(images::setup),
        fonts: rune_theme_opencode::FONTS,
        // The code font is a user setting (Settings → Code font); leak the launch value once.
        families: (settings::UI_FONT, Box::leak(settings::Settings::load().mono_families().into_boxed_str())),
        min_size: Some((900.0, 560.0)),
        ..AppSpec::new("Better Review", (1440.0, 900.0), || unreachable!(), ui::view)
    };
    let chrome = Chrome { full_size_content: true, traffic_lights: Some((16.0, 20.0)), drag_regions: true };
    let quick_shortcut: &'static str = Box::leak(settings::Settings::load().quick_open_shortcut().to_owned().into_boxed_str());
    let mut app = App::new(spec)
        .chrome(chrome)
        .modifier_keys()
        // Window-wide shortcuts (⌘I, ⌘B, ⌘W, zoom, tabs) even while a text box has focus.
        .on_key_capture(ui::on_key_capture)
        // Closing the window leaves the app in the menu bar; the Dock icon or tray reopens it.
        .keep_running()
        .global_shortcut(quick_shortcut, desktop::show_quick);
    let _ = desktop::QUICK_WINDOW.set(app.shared_window(desktop::quick_window_spec()));
    let handle = app.handle();
    let _ = state::HANDLE.set(handle.clone());
    desktop::install_tray(handle.clone());
    let init_handle = handle.clone();
    app.init(move || State::new(init_handle))
        .on_ready(move |window| {
            let _ = desktop::MAIN_WINDOW.set(window.clone());
            desktop::init_notifications(handle.clone());
            // Apply the saved code font (the launch families alone don't reach every slot).
            handle.update(|s, tx| {
                if s.settings.code_font.is_some() {
                    tx.set_font_families(settings::UI_FONT, s.settings.mono_families());
                }
                tx.set_color_scheme(s.settings.color_scheme());
            });
            State::restore(handle.clone());
            State::boot(handle.clone());
            update::start(handle.clone());
        })
        .on_open_url(|s, link, _| s.open_link(link))
        .on_open_args(|s, launch, _| {
            if let Some(link) = launch.args.iter().filter_map(|a| a.to_str()).find(|a| state::pr_from_link(a).is_some()) {
                s.open_link(link);
            } else {
                s.handle.open();
            }
        })
        .on_quit(|_, _| sidecar::stop())
        .run();
    desktop::drop_tray();
    sidecar::stop();
}
