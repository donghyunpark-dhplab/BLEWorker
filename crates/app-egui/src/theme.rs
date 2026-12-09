//! Colours and egui styles (docs/ARCHITECTURE.md §13).
//!
//! The colours common to the Worker series, the four text sizes and the widget shape are in
//! `worker_ui::theme`; [`apply`] installs them with BLEWorker's accent, blue ([`BLE_ACCENT`], RULES
//! COL-1, decision U-23: proposed in 0.2.0, the owner confirms it on screen). The accent is for
//! what is chosen, on or selected only; green is for state only.
//!
//! [`Palette`] keeps the colour names the screens used before 0.2.0 so they keep compiling while
//! they move to the crate's parts (GEN-1). Its values now come from egui's own visuals and the
//! crate: backgrounds, lines and the three text levels from egui, the accent and the warning and
//! error text from `worker_ui::theme::palette`. Only the colours the crate has no value for (ok
//! text, information, TX/RX, the dialog overlay) are BLEWorker's own ([`OWN_DARK`], [`OWN_LIGHT`]).
//! New screen code takes colours from the crate's parts or `worker_ui::theme::palette_of`, not
//! from here.

use eframe::egui::{self, Color32, Theme, Visuals};
use worker_ui::theme::{Accent, ThemeColor};

use crate::model::color::{Rgba, parse_color};
use crate::model::ui::{ResolvedTheme, ThemePreference};

/// Accent fill (chosen tab, chosen segment, toggle on, primary button, `selection.bg_fill`), light.
pub const ACCENT_FILL_LIGHT: Color32 = Color32::from_rgb(0xDB, 0xEA, 0xFE);
/// Accent text and border on [`ACCENT_FILL_LIGHT`], and the focused input border, light.
pub const ACCENT_TEXT_LIGHT: Color32 = Color32::from_rgb(0x1D, 0x4E, 0xD8);
/// Accent fill under the mouse, light.
pub const ACCENT_HOVER_LIGHT: Color32 = Color32::from_rgb(0xBF, 0xDB, 0xFE);
/// Faint accent tint (selected table row, information band), light.
pub const ACCENT_SOFT_LIGHT: Color32 = Color32::from_rgb(0xEF, 0xF6, 0xFF);
/// Accent fill, dark.
pub const ACCENT_FILL_DARK: Color32 = Color32::from_rgb(0x1E, 0x3A, 0x8A);
/// Accent text and border, dark.
pub const ACCENT_TEXT_DARK: Color32 = Color32::from_rgb(0x93, 0xC5, 0xFD);
/// Accent fill under the mouse, dark.
pub const ACCENT_HOVER_DARK: Color32 = Color32::from_rgb(0x1E, 0x40, 0xAF);
/// Faint accent tint, dark.
pub const ACCENT_SOFT_DARK: Color32 = Color32::from_rgb(0x17, 0x25, 0x54);

/// BLEWorker's accent, for `worker_ui::theme::apply`.
pub const BLE_ACCENT: Accent = Accent {
    fill: ThemeColor::new(ACCENT_FILL_LIGHT, ACCENT_FILL_DARK),
    text: ThemeColor::new(ACCENT_TEXT_LIGHT, ACCENT_TEXT_DARK),
    hover: ThemeColor::new(ACCENT_HOVER_LIGHT, ACCENT_HOVER_DARK),
    soft: ThemeColor::new(ACCENT_SOFT_LIGHT, ACCENT_SOFT_DARK),
};

/// The two display text sizes of WorkerUI 0.3.1 (U-28), for the finder only: the key number
/// and the state word beside it.
pub use worker_ui::theme::{TEXT_DISPLAY, TEXT_DISPLAY_SECONDARY};

/// BLEWorker's own colours, dark theme (`OWN_LIGHT` lists the same names in the same order).
const OWN_DARK: [(&str, &str); 5] = [
    ("ok", "#4cc38a"),
    ("info", "#6aa7e8"),
    ("tx", "#e39b4c"),
    ("rx", "#5fb3e6"),
    ("overlay", "rgba(4, 6, 9, 0.62)"),
];

const OWN_LIGHT: [(&str, &str); 5] = [
    ("ok", "#1f8f5a"),
    ("info", "#2a6fb8"),
    ("tx", "#b3621a"),
    ("rx", "#1f75ab"),
    ("overlay", "rgba(20, 28, 36, 0.35)"),
];

/// Resolved theme colours, by their pre-0.2.0 names (see the module comment).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub bg: Color32,
    pub surface: Color32,
    pub surface_2: Color32,
    pub surface_3: Color32,
    pub line: Color32,
    pub line_strong: Color32,
    pub fg: Color32,
    pub fg_muted: Color32,
    pub fg_faint: Color32,
    /// Accent as text, border or mark (the crate's accent text).
    pub accent: Color32,
    /// Text on an [`Palette::accent`] fill. The pair keeps the contrast of the crate's accent
    /// text on its accent fill.
    pub accent_fg: Color32,
    pub accent_soft: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub err: Color32,
    pub info: Color32,
    pub tx: Color32,
    pub rx: Color32,
    pub overlay: Color32,
    pub focus: Color32,
}

pub fn to_color32(c: Rgba) -> Color32 {
    let [r, g, b, a] = c.to_u8();
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

fn own(tokens: &[(&str, &str); 5], name: &str) -> Color32 {
    tokens
        .iter()
        .find(|(k, _)| *k == name)
        .and_then(|(_, v)| parse_color(v))
        .map(to_color32)
        // Unreachable with the tables above (unit tested); loud colour if it ever happens.
        .unwrap_or(Color32::from_rgb(255, 0, 255))
}

/// How far the secondary text colour is mixed from the panel towards the text colour.
const SECONDARY_TEXT_MIX: f32 = 0.8;

/// The palette of egui's own `visuals` of one theme with BLEWorker's accent.
fn build(theme: ResolvedTheme) -> Palette {
    let (v, own_tokens) = match theme {
        ResolvedTheme::Dark => (Visuals::dark(), &OWN_DARK),
        ResolvedTheme::Light => (Visuals::light(), &OWN_LIGHT),
    };
    let crate_p = worker_ui::theme::palette(&v, BLE_ACCENT);
    Palette {
        // Opaque fills only: egui's `faint_bg_color` is an additive, see-through colour, and
        // a see-through fill shows the clear colour behind it.
        bg: v.panel_fill,
        surface: v.window_fill,
        surface_2: v.panel_fill.lerp_to_gamma(v.text_color(), 0.04),
        surface_3: v.widgets.inactive.weak_bg_fill,
        line: v.widgets.noninteractive.bg_stroke.color,
        line_strong: crate_p.input_border,
        // The text of egui's widgets: egui's dark label grey is too faint on the button fill.
        fg: v.widgets.inactive.fg_stroke.color,
        // egui's weak text is see-through too: mix it opaque, readable on every fill (A11Y-1).
        fg_muted: v
            .panel_fill
            .lerp_to_gamma(v.widgets.inactive.fg_stroke.color, SECONDARY_TEXT_MIX),
        fg_faint: v
            .panel_fill
            .lerp_to_gamma(v.widgets.inactive.fg_stroke.color, SECONDARY_TEXT_MIX),
        accent: crate_p.accent_text,
        accent_fg: crate_p.accent_fill,
        accent_soft: crate_p.accent_soft,
        ok: own(own_tokens, "ok"),
        warn: crate_p.warn_text,
        err: crate_p.error_text,
        info: own(own_tokens, "info"),
        tx: own(own_tokens, "tx"),
        rx: own(own_tokens, "rx"),
        overlay: own(own_tokens, "overlay"),
        focus: crate_p.accent_text,
    }
}

pub fn palette(theme: ResolvedTheme) -> Palette {
    build(theme)
}

/// Palette for what egui is drawing right now.
pub fn current(ctx: &egui::Context) -> Palette {
    palette(resolved(ctx))
}

pub fn resolved(ctx: &egui::Context) -> ResolvedTheme {
    match ctx.theme() {
        Theme::Dark => ResolvedTheme::Dark,
        Theme::Light => ResolvedTheme::Light,
    }
}

/// Semantic tones (`Tone`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Accent,
    Warn,
    Err,
}

impl Palette {
    pub fn tone(&self, tone: Tone) -> Color32 {
        match tone {
            Tone::Neutral => self.fg_faint,
            Tone::Accent => self.accent,
            Tone::Warn => self.warn,
            Tone::Err => self.err,
        }
    }
}

/// The egui preference for a setting.
pub fn preference(pref: ThemePreference) -> egui::ThemePreference {
    match pref {
        ThemePreference::System => egui::ThemePreference::System,
        ThemePreference::Dark => egui::ThemePreference::Dark,
        ThemePreference::Light => egui::ThemePreference::Light,
    }
}

/// Installs the crate's styles for both themes with BLEWorker's accent, and the preference. Call
/// once at start-up and on every change.
pub fn apply(ctx: &egui::Context, pref: ThemePreference) {
    ctx.options_mut(|o| o.fallback_theme = Theme::Dark);
    worker_ui::theme::apply(ctx, preference(pref), BLE_ACCENT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_tokens_parse_in_both_themes() {
        for table in [&OWN_DARK, &OWN_LIGHT] {
            for (k, v) in table.iter() {
                assert!(parse_color(v).is_some(), "token {k} = {v}");
            }
        }
        assert_eq!(
            OWN_DARK.map(|(k, _)| k),
            OWN_LIGHT.map(|(k, _)| k),
            "same token names/order"
        );
        assert_ne!(palette(ResolvedTheme::Dark), palette(ResolvedTheme::Light));
    }

    /// Every fill is opaque and the text levels stay readable on every fill, in both themes.
    #[test]
    fn fills_are_opaque_and_text_reads_on_them() {
        use worker_ui::test_support::contrast_ratio;
        for theme in [ResolvedTheme::Dark, ResolvedTheme::Light] {
            let p = palette(theme);
            for (name, fill) in [
                ("bg", p.bg),
                ("surface", p.surface),
                ("surface_2", p.surface_2),
                ("surface_3", p.surface_3),
            ] {
                assert_eq!(fill.a(), 255, "{theme:?} {name} is see-through");
                assert!(contrast_ratio(p.fg, fill) >= 4.5, "{theme:?} fg on {name}");
                assert_eq!(p.fg_muted.a(), 255, "{theme:?} muted is see-through");
                // Secondary text is for the panels; on the button fill 3:1 (large-text level).
                let least = if name == "surface_3" { 3.0 } else { 4.5 };
                assert!(
                    contrast_ratio(p.fg_muted, fill) >= least,
                    "{theme:?} muted on {name}"
                );
            }
        }
    }

    #[test]
    fn apply_sets_preference_and_accent() {
        let ctx = egui::Context::default();
        apply(&ctx, ThemePreference::Light);
        assert_eq!(ctx.theme(), Theme::Light);
        assert_eq!(worker_ui::theme::accent(&ctx), BLE_ACCENT);
        assert_eq!(current(&ctx).accent, ACCENT_TEXT_LIGHT);
        apply(&ctx, ThemePreference::Dark);
        assert_eq!(resolved(&ctx), ResolvedTheme::Dark);
        assert_eq!(current(&ctx).accent, ACCENT_TEXT_DARK);
    }

    /// COL-1: the accent hue sits well away from the state green's (blue ≈ 220°, green ≈ 142°).
    #[test]
    fn accent_hue_is_apart_from_state_green() {
        fn hue(c: Color32) -> f32 {
            let (r, g, b) = (c.r() as f32, c.g() as f32, c.b() as f32);
            let (max, min) = (r.max(g).max(b), r.min(g).min(b));
            let d = max - min;
            let h = if max == r {
                ((g - b) / d).rem_euclid(6.0)
            } else if max == g {
                (b - r) / d + 2.0
            } else {
                (r - g) / d + 4.0
            };
            h * 60.0
        }
        let green = hue(worker_ui::theme::STATE_GREEN);
        for c in [ACCENT_TEXT_LIGHT, ACCENT_TEXT_DARK] {
            let diff = (hue(c) - green).abs();
            assert!(diff.min(360.0 - diff) >= 60.0, "{c:?}: {diff}");
        }
    }
}
