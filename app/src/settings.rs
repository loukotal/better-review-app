//! App preferences persisted next to the server log (`settings.json` in the app data dir).

use serde::{Deserialize, Serialize};

/// The bundled code font, always last in the family list so a missing choice falls back to it.
pub const DEFAULT_CODE_FONT: &str = "IBM Plex Mono";
pub const UI_FONT: &str = "Inter";


#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Inbox is the initial sidebar. Keep the classic list when selected.
    pub pull_requests_sidebar: bool,
    /// Family name (or CSS family list) for code; `None` uses the bundled default.
    pub code_font: Option<String>,
    /// Theme id from [`THEMES`]; `None` is the default (OpenCode).
    pub theme: Option<String>,
    /// "system" (default), "light" or "dark"; only themes that have both variants use it.
    pub appearance: Option<String>,
    /// Syntax palette id from [`CODE_THEMES`]; `None` follows the app theme.
    pub code_theme: Option<String>,
    /// Desktop notifications, each on unless turned off.
    pub notify: NotifySettings,
    /// Start an AI review in the background when someone requests your review (off by default:
    /// it spends model tokens without asking).
    pub background_prereview: bool,
    /// Global quick-open shortcut (`alt+shift+r` by default); takes effect on the next launch.
    pub quick_open_shortcut: Option<String>,
    /// Diff layout new PRs open in: "unified" (default) or "split". Picking one in a PR's
    /// toolbar saves it here.
    pub diff_layout: Option<String>,
    /// Hide GitHub review threads inside the diff (they stay on the Overview tab).
    pub hide_diff_comments: bool,
    /// Don't look for new versions on GitHub in the background.
    pub no_update_check: bool,
    /// The AI chat pane is hidden (Hide AI / ⌘I), kept between launches.
    pub hide_ai: bool,
    /// Page zoom for the whole window (⌘= / ⌘- / ⌘0); `None` is 100%.
    pub zoom: Option<f32>,
}

/// The zoom levels ⌘= / ⌘- step through, as a browser's.
pub const ZOOMS: &[f32] = &[0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotifySettings {
    pub review_requests: bool,
    pub ci_failures: bool,
    pub comments: bool,
    pub ai_reviews: bool,
}

impl Default for NotifySettings {
    fn default() -> Self {
        NotifySettings { review_requests: true, ci_failures: true, comments: true, ai_reviews: true }
    }
}

pub const DEFAULT_QUICK_OPEN: &str = "alt+shift+r";

impl Settings {
    pub fn diff_mode(&self) -> rune_kit::diff::DiffMode {
        if self.diff_layout.as_deref() == Some("split") { rune_kit::diff::DiffMode::Split } else { rune_kit::diff::DiffMode::Unified }
    }

    pub fn zoom(&self) -> f32 {
        self.zoom.filter(|z| z.is_finite()).map(|z| z.clamp(ZOOMS[0], ZOOMS[ZOOMS.len() - 1])).unwrap_or(1.0)
    }

    /// Steps the zoom one level in (`dir > 0`) or out, or back to 100% for `dir == 0`, and saves.
    pub fn step_zoom(&mut self, dir: i32) {
        let z = self.zoom();
        let next = match dir {
            0 => 1.0,
            d if d > 0 => ZOOMS.iter().copied().find(|v| *v > z + 0.001).unwrap_or(z),
            _ => ZOOMS.iter().rev().copied().find(|v| *v < z - 0.001).unwrap_or(z),
        };
        self.zoom = ((next - 1.0).abs() > 0.001).then_some(next);
        self.save();
    }

    pub fn quick_open_shortcut(&self) -> &str {
        self.quick_open_shortcut.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(DEFAULT_QUICK_OPEN)
    }
}

/// `alt+shift+r` → `⌥⇧R`, for labels.
pub fn shortcut_label(accel: &str) -> String {
    accel
        .split('+')
        .map(|p| match p.trim().to_lowercase().as_str() {
            "cmd" | "super" | "meta" => "⌘".to_string(),
            "alt" | "option" => "⌥".to_string(),
            "shift" => "⇧".to_string(),
            "ctrl" | "control" => "⌃".to_string(),
            "space" => "Space".to_string(),
            k => k.to_uppercase(),
        })
        .collect()
}

/// A theme: OpenCode and Neutral follow the appearance setting; the rest are fixed palettes
/// derived from three seed colours (`Kit::from_palette`).
pub struct ThemeDef {
    pub id: &'static str,
    pub name: &'static str,
    /// `(bg, fg, accent)` as `0xRRGGBB`; `None` for themes with light and dark variants.
    pub seed: Option<(u32, u32, u32)>,
}

pub const THEMES: &[ThemeDef] = &[
    ThemeDef { id: "opencode", name: "OpenCode", seed: None },
    ThemeDef { id: "neutral", name: "Neutral", seed: None },
    ThemeDef { id: "tokyo-night", name: "Tokyo Night", seed: Some((0x1a1b26, 0xc0caf5, 0x7aa2f7)) },
    ThemeDef { id: "catppuccin-mocha", name: "Catppuccin Mocha", seed: Some((0x1e1e2e, 0xcdd6f4, 0xcba6f7)) },
    ThemeDef { id: "nord", name: "Nord", seed: Some((0x2e3440, 0xeceff4, 0x88c0d0)) },
    ThemeDef { id: "gruvbox-dark", name: "Gruvbox Dark", seed: Some((0x282828, 0xebdbb2, 0xfe8019)) },
    ThemeDef { id: "dracula", name: "Dracula", seed: Some((0x282a36, 0xf8f8f2, 0xbd93f9)) },
    ThemeDef { id: "github-light", name: "GitHub Light", seed: Some((0xffffff, 0x1f2328, 0x0969da)) },
    ThemeDef { id: "solarized-light", name: "Solarized Light", seed: Some((0xfdf6e3, 0x586e75, 0x268bd2)) },
    ThemeDef { id: "rose-pine-dawn", name: "Rosé Pine Dawn", seed: Some((0xfaf4ed, 0x575279, 0x907aa9)) },
];

impl Settings {
    fn path() -> std::path::PathBuf {
        crate::sidecar::data_dir().join("settings.json")
    }

    pub fn load() -> Settings {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(Self::path(), json);
        }
    }

    pub fn theme(&self) -> &'static ThemeDef {
        let id = self.theme.as_deref().unwrap_or("opencode");
        THEMES.iter().find(|t| t.id == id).unwrap_or(&THEMES[0])
    }

    pub fn appearance(&self) -> &str {
        self.appearance.as_deref().unwrap_or("system")
    }

    /// The native colour scheme to request: fixed themes force theirs; others follow the setting.
    pub fn color_scheme(&self) -> rune::ColorScheme {
        match (self.theme().seed, self.appearance()) {
            (Some((bg, fg, _)), _) => {
                if luminance(fg) > luminance(bg) { rune::ColorScheme::Dark } else { rune::ColorScheme::Light }
            }
            (None, "light") => rune::ColorScheme::Light,
            (None, "dark") => rune::ColorScheme::Dark,
            _ => rune::ColorScheme::System,
        }
    }

    pub fn code_font(&self) -> &str {
        self.code_font.as_deref().map(str::trim).filter(|f| !f.is_empty()).unwrap_or(DEFAULT_CODE_FONT)
    }

    /// The CSS family list for Rune's mono slot.
    pub fn mono_families(&self) -> String {
        // Quote names (they contain spaces) as CSS family lists expect.
        let quote = |name: &str| format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""));
        let font = self.code_font();
        if font == DEFAULT_CODE_FONT { quote(font) } else { format!("{}, {}", quote(font), quote(DEFAULT_CODE_FONT)) }
    }
}

fn luminance(rgb: u32) -> f32 {
    let c = |v: u32| ((v & 0xff) as f32) / 255.0;
    0.2126 * c(rgb >> 16) + 0.7152 * c(rgb >> 8) + 0.0722 * c(rgb)
}

fn color(rgb: u32) -> rune::Color {
    rune::color::hex(&format!("#{rgb:06x}")).unwrap_or(rune::Color::BLACK)
}

/// The kit for `theme` at the window's current darkness; built once per (theme, dark) and kept.
pub fn kit(theme: &'static ThemeDef, dark: bool) -> &'static rune_kit::Kit {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static KITS: OnceLock<Mutex<HashMap<(&'static str, bool), &'static rune_kit::Kit>>> = OnceLock::new();
    let key = (theme.id, theme.seed.is_none() && dark);
    let mut map = KITS.get_or_init(Default::default).lock().unwrap();
    *map.entry(key).or_insert_with(|| {
        let mut kit = match theme.seed {
            Some((bg, fg, accent)) => rune_kit::Kit::from_palette(rune_kit::PaletteSeed { bg: color(bg), fg: color(fg), accent: color(accent) }),
            None if theme.id == "opencode" => rune_theme_opencode::kit(dark).clone(),
            None => rune_kit::Kit::neutral(dark),
        };
        // Preserve the theme's font families, weights and tracking at each size.
        let ty = &mut kit.ty;
        for style in [&mut ty.small, &mut ty.small_medium] {
            style.size = 12.0;
            style.line_height = 14.0;
        }
        for style in [&mut ty.ui, &mut ty.ui_medium, &mut ty.body, &mut ty.mono] {
            style.size = 13.0;
            style.line_height = 20.0;
        }
        ty.body_medium.size = 15.0;
        ty.body_medium.line_height = 22.0;
        Box::leak(Box::new(kit))
    })
}

/// A syntax palette: `[keyword, string, number, comment, type, function, property,
/// punctuation, operator, variable, attribute, regex, heading, link]` as `0xRRGGBB`.
pub struct CodeTheme {
    pub id: &'static str,
    pub name: &'static str,
    pub dark: bool,
    pub colors: [u32; 14],
}

/// The app themes' own palettes (same ids as [`THEMES`]) plus a few code-only ones.
pub const CODE_THEMES: &[CodeTheme] = &[
    CodeTheme { id: "tokyo-night", name: "Tokyo Night", dark: true, colors: [0xbb9af7, 0x9ece6a, 0xff9e64, 0x565f89, 0x2ac3de, 0x7aa2f7, 0x73daca, 0x9aa5ce, 0x89ddff, 0xc0caf5, 0xe0af68, 0xb4f9f8, 0x7aa2f7, 0x7dcfff] },
    CodeTheme { id: "catppuccin-mocha", name: "Catppuccin Mocha", dark: true, colors: [0xcba6f7, 0xa6e3a1, 0xfab387, 0x6c7086, 0xf9e2af, 0x89b4fa, 0xb4befe, 0x9399b2, 0x89dceb, 0xcdd6f4, 0xf9e2af, 0xf5c2e7, 0xf38ba8, 0x89dceb] },
    CodeTheme { id: "nord", name: "Nord", dark: true, colors: [0x81a1c1, 0xa3be8c, 0xb48ead, 0x616e88, 0x8fbcbb, 0x88c0d0, 0xd8dee9, 0xeceff4, 0x81a1c1, 0xd8dee9, 0x8fbcbb, 0xebcb8b, 0x88c0d0, 0x88c0d0] },
    CodeTheme { id: "gruvbox-dark", name: "Gruvbox Dark", dark: true, colors: [0xfb4934, 0xb8bb26, 0xd3869b, 0x928374, 0xfabd2f, 0x8ec07c, 0x83a598, 0xa89984, 0xfe8019, 0xebdbb2, 0xfabd2f, 0x8ec07c, 0xfe8019, 0x83a598] },
    CodeTheme { id: "dracula", name: "Dracula", dark: true, colors: [0xff79c6, 0xf1fa8c, 0xbd93f9, 0x6272a4, 0x8be9fd, 0x50fa7b, 0x66d9ef, 0xf8f8f2, 0xff79c6, 0xf8f8f2, 0x50fa7b, 0xff5555, 0xbd93f9, 0x8be9fd] },
    CodeTheme { id: "one-dark", name: "One Dark", dark: true, colors: [0xc678dd, 0x98c379, 0xd19a66, 0x5c6370, 0xe5c07b, 0x61afef, 0xe06c75, 0xabb2bf, 0x56b6c2, 0xe06c75, 0xd19a66, 0x56b6c2, 0xe06c75, 0x61afef] },
    CodeTheme { id: "monokai", name: "Monokai", dark: true, colors: [0xf92672, 0xe6db74, 0xae81ff, 0x75715e, 0x66d9ef, 0xa6e22e, 0xfd971f, 0xf8f8f2, 0xf92672, 0xf8f8f2, 0xa6e22e, 0xe6db74, 0xa6e22e, 0x66d9ef] },
    CodeTheme { id: "github-dark", name: "GitHub Dark", dark: true, colors: [0xff7b72, 0xa5d6ff, 0x79c0ff, 0x8b949e, 0xffa657, 0xd2a8ff, 0x79c0ff, 0xc9d1d9, 0xff7b72, 0xffa657, 0x7ee787, 0xa5d6ff, 0x1f6feb, 0xa5d6ff] },
    CodeTheme { id: "github-light", name: "GitHub Light", dark: false, colors: [0xcf222e, 0x0a3069, 0x0550ae, 0x6e7781, 0x953800, 0x8250df, 0x0550ae, 0x24292f, 0xcf222e, 0x953800, 0x116329, 0x0a3069, 0x0550ae, 0x0a3069] },
    CodeTheme { id: "solarized-light", name: "Solarized Light", dark: false, colors: [0x859900, 0x2aa198, 0xd33682, 0x93a1a1, 0xb58900, 0x268bd2, 0x268bd2, 0x657b83, 0x859900, 0x586e75, 0xb58900, 0xdc322f, 0xcb4b16, 0x6c71c4] },
    CodeTheme { id: "rose-pine-dawn", name: "Rosé Pine Dawn", dark: false, colors: [0x286983, 0xea9d34, 0xd7827e, 0x9893a5, 0x56949f, 0x907aa9, 0x56949f, 0x797593, 0x797593, 0x575279, 0x907aa9, 0xb4637a, 0xd7827e, 0x286983] },
    CodeTheme { id: "ayu-light", name: "Ayu Light", dark: false, colors: [0xfa8d3e, 0x86b300, 0xa37acc, 0xadaeb1, 0x399ee6, 0xf2ae49, 0x55b4d4, 0x5c6166, 0xed9366, 0x5c6166, 0xf2ae49, 0x4cbf99, 0xfa8d3e, 0x399ee6] },
];

impl Settings {
    /// The code palette in use for a kit of darkness `dark`: the chosen one, else the app
    /// theme's own; `None` means the kit's built-in palette.
    pub fn code_theme_for(&self, dark: bool) -> Option<&'static CodeTheme> {
        let id = self.code_theme.as_deref().unwrap_or(self.theme().id);
        CODE_THEMES.iter().find(|t| t.id == id && t.dark == dark)
    }
}

/// The syntax palette for `kit` under these settings.
pub fn syntax_theme(settings: &Settings, kit: &rune_kit::Kit) -> rune_kit::syntax::SyntaxTheme {
    use rune_kit::syntax::{Syntax, SyntaxTheme};
    let base = SyntaxTheme::from_kit(kit);
    let Some(t) = settings.code_theme_for(kit.dark) else { return base };
    let kinds = [
        Syntax::Keyword,
        Syntax::String,
        Syntax::Number,
        Syntax::Comment,
        Syntax::Type,
        Syntax::Function,
        Syntax::Property,
        Syntax::Punctuation,
        Syntax::Operator,
        Syntax::Variable,
        Syntax::Attribute,
        Syntax::Regex,
        Syntax::Heading,
        Syntax::Link,
    ];
    kinds.iter().zip(t.colors).fold(base, |th, (k, c)| th.with(*k, color(c)))
}
