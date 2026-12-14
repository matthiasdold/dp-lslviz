//! Light and dark mode (UI.md §3.6).
//!
//! **Rule:** every colour we draw ourselves is a [`Token`], a pair of
//! values for dark and light mode, never a single hard-coded colour. egui's
//! own widgets get their colours from its `Visuals`, which we adjust once at
//! start so both themes match the wireframe.
//!
//! Switching the theme touches no signal data: the next frame simply picks
//! the other half of each pair.

use eframe::egui::{self, Color32, Theme, ThemePreference};

/// One colour in two variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    dark: Color32,
    light: Color32,
}

impl Token {
    /// From two `0xRRGGBB` values. `const fn` so tokens can be constants.
    pub const fn rgb(dark: u32, light: u32) -> Token {
        Token {
            dark: hex(dark),
            light: hex(light),
        }
    }

    /// The variant for the current theme.
    pub fn get(self, dark: bool) -> Color32 {
        if dark { self.dark } else { self.light }
    }
}

/// `0xRRGGBB` → colour. (`as u8` keeps the lowest 8 bits.)
pub const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// Window background behind the tiles.
pub const CANVAS: Token = Token::rgb(0x0B0E14, 0xF3F4F6);
/// Tile background (also the bars).
pub const SURFACE: Token = Token::rgb(0x131822, 0xFFFFFF);
/// Tile borders and splitters.
pub const BORDER: Token = Token::rgb(0x252C38, 0xDDE1E7);
/// Time-grid lines inside a plot.
pub const GRID: Token = Token::rgb(0x1E2430, 0xECEEF2);
/// Brand name, active tab underline, drop-target overlay.
pub const ACCENT: Token = Token::rgb(0x5B8DEF, 0x2F5FD0);
/// Uniform trace colour: ≥ 3:1 contrast against [`SURFACE`].
pub const TRACE: Token = Token::rgb(0x7FA7F5, 0x2F5FD0);
/// The selected channel: the strongest contrast in each theme.
pub const HIGHLIGHT: Token = Token::rgb(0xFFFFFF, 0x000000);
/// "Live", "shown", running playback.
pub const OK: Token = Token::rgb(0x4ADE80, 0x15803D);
/// Waiting, lost, frozen; later also event markers (labels need 4.5:1).
pub const WARN: Token = Token::rgb(0xF2C46D, 0x9A6412);

/// Event markers, one colour per marker stream (in order of discovery; the
/// first is UI.md's amber). Labels need 4.5:1 against [`SURFACE`].
pub const MARKERS: [Token; 4] = [
    Token::rgb(0xF2C46D, 0x9A6412), // amber
    Token::rgb(0xF0A6CA, 0xA3185E), // pink
    Token::rgb(0x7DD3C0, 0x0F6E5C), // teal
    Token::rgb(0xC4B5FD, 0x5B3FC4), // violet
];

/// Theme choice, stored per machine (`settings.yaml`, later) and never in a
/// workspace, so sharing a workspace never changes someone else's theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    FollowOs,
    Dark,
    Light,
}

impl ThemeChoice {
    pub fn apply(self, ctx: &egui::Context) {
        ctx.set_theme(match self {
            ThemeChoice::FollowOs => ThemePreference::System,
            ThemeChoice::Dark => ThemePreference::Dark,
            ThemeChoice::Light => ThemePreference::Light,
        });
    }

    /// The quick toggle: the opposite of what is shown now. Leaves
    /// "follow OS" until it is chosen again in the Display panel.
    pub fn toggled(dark_now: bool) -> ThemeChoice {
        if dark_now {
            ThemeChoice::Light
        } else {
            ThemeChoice::Dark
        }
    }
}

/// Adjusts egui's two built-in themes to our tokens, and the fonts.
/// Called once at start.
pub fn install(ctx: &egui::Context) {
    // egui bundles two text fonts: Ubuntu-Light (proportional) and Hack
    // (monospace); its emoji fonts are a feature we leave off (size). Hack
    // has the symbols we use (● ○ ◌ ◐ ▶ ▾ ≡ ↻ ‖ ■), Ubuntu doesn't, so
    // proportional text falls back to Hack. No extra font data is loaded.
    let mut fonts = egui::FontDefinitions::default();
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .push("Hack".to_owned());
    ctx.set_fonts(fonts);

    for theme in [Theme::Dark, Theme::Light] {
        let dark = theme == Theme::Dark;
        ctx.style_mut_of(theme, |style| {
            let v = &mut style.visuals;
            v.panel_fill = SURFACE.get(dark);
            v.window_fill = SURFACE.get(dark);
            v.extreme_bg_color = CANVAS.get(dark);
            v.window_stroke.color = BORDER.get(dark);
            v.widgets.noninteractive.bg_stroke.color = BORDER.get(dark);
            // No fades or slides: a calm interface, and no extra frames.
            style.animation_time = 0.0;
        });
    }
}
