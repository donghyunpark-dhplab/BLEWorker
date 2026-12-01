//! Colours and egui styles (docs/ARCHITECTURE.md §13). Tokens are fixed colour values for the dark and
//! light themes. Dark and light styles are both installed;
//! egui picks one from the [`ThemePreference`] (system = follows the OS theme reported by winit,
//! live).

use std::sync::LazyLock;

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle, Theme};

use crate::model::color::{Rgba, parse_color};
use crate::model::ui::{ResolvedTheme, ThemePreference};

/// Dark theme token values (`LIGHT` lists the same tokens in the same order).
const DARK: [(&str, &str); 20] = [
    ("bg", "#0e1116"),
    ("surface", "#151a21"),
    ("surface-2", "#1b2129"),
    ("surface-3", "#232a34"),
    ("line", "#2a323d"),
    ("line-strong", "#3a4452"),
    ("fg", "#d7dde5"),
    ("fg-muted", "#8b96a5"),
    ("fg-faint", "#5d6774"),
    ("accent", "#3fb5a3"),
    ("accent-fg", "#06110f"),
    ("accent-soft", "rgba(63, 181, 163, 0.14)"),
    ("ok", "#4cc38a"),
    ("warn", "#e0b341"),
    ("err", "#ef6461"),
    ("info", "#6aa7e8"),
    ("tx", "#e39b4c"),
    ("rx", "#5fb3e6"),
    ("overlay", "rgba(4, 6, 9, 0.62)"),
    ("focus", "#3fb5a3"),
];

const LIGHT: [(&str, &str); 20] = [
    ("bg", "#eef1f4"),
    ("surface", "#ffffff"),
    ("surface-2", "#f5f7f9"),
    ("surface-3", "#e7ebef"),
    ("line", "#d6dce3"),
    ("line-strong", "#b9c2cc"),
    ("fg", "#1b232c"),
    ("fg-muted", "#5b6673"),
    ("fg-faint", "#8a94a0"),
    ("accent", "#12816f"),
    ("accent-fg", "#ffffff"),
    ("accent-soft", "rgba(18, 129, 111, 0.12)"),
    ("ok", "#1f8f5a"),
    ("warn", "#a77805"),
    ("err", "#c73532"),
    ("info", "#2a6fb8"),
    ("tx", "#b3621a"),
    ("rx", "#1f75ab"),
    ("overlay", "rgba(20, 28, 36, 0.35)"),
    ("focus", "#12816f"),
];

/// Resolved theme colours (the `--c-*` variables).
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
    pub accent: Color32,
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

fn build(tokens: &[(&str, &str); 20]) -> Palette {
    let get = |name: &str| -> Color32 {
        tokens
            .iter()
            .find(|(k, _)| *k == name)
            .and_then(|(_, v)| parse_color(v))
            .map(to_color32)
            // Unreachable with the tables above (unit tested); loud colour if it ever happens.
            .unwrap_or(Color32::from_rgb(255, 0, 255))
    };
    Palette {
        bg: get("bg"),
        surface: get("surface"),
        surface_2: get("surface-2"),
        surface_3: get("surface-3"),
        line: get("line"),
        line_strong: get("line-strong"),
        fg: get("fg"),
        fg_muted: get("fg-muted"),
        fg_faint: get("fg-faint"),
        accent: get("accent"),
        accent_fg: get("accent-fg"),
        accent_soft: get("accent-soft"),
        ok: get("ok"),
        warn: get("warn"),
        err: get("err"),
        info: get("info"),
        tx: get("tx"),
        rx: get("rx"),
        overlay: get("overlay"),
        focus: get("focus"),
    }
}

static DARK_PALETTE: LazyLock<Palette> = LazyLock::new(|| build(&DARK));
static LIGHT_PALETTE: LazyLock<Palette> = LazyLock::new(|| build(&LIGHT));

pub fn palette(theme: ResolvedTheme) -> Palette {
    match theme {
        ResolvedTheme::Dark => *DARK_PALETTE,
        ResolvedTheme::Light => *LIGHT_PALETTE,
    }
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
    Ok,
    Warn,
    Err,
}

impl Palette {
    pub fn tone(&self, tone: Tone) -> Color32 {
        match tone {
            Tone::Neutral => self.fg_faint,
            Tone::Accent => self.accent,
            Tone::Ok => self.ok,
            Tone::Warn => self.warn,
            Tone::Err => self.err,
        }
    }
}

fn visuals(theme: ResolvedTheme) -> egui::Visuals {
    let p = palette(theme);
    let mut v = match theme {
        ResolvedTheme::Dark => egui::Visuals::dark(),
        ResolvedTheme::Light => egui::Visuals::light(),
    };
    let r = CornerRadius::same(3);
    v.override_text_color = None;
    v.hyperlink_color = p.info;
    v.faint_bg_color = p.surface_2;
    v.extreme_bg_color = p.bg;
    v.text_edit_bg_color = Some(p.surface);
    v.code_bg_color = p.surface_2;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.err;
    v.window_fill = p.surface_2;
    v.window_stroke = Stroke::new(1.0, p.line_strong);
    v.window_corner_radius = CornerRadius::same(4);
    v.menu_corner_radius = CornerRadius::same(4);
    v.panel_fill = p.bg;
    v.selection.bg_fill = p.accent_soft;
    v.selection.stroke = Stroke::new(1.0, p.accent);

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.fg);
    w.noninteractive.corner_radius = r;

    w.inactive.bg_fill = p.surface_3;
    w.inactive.weak_bg_fill = p.surface_3;
    w.inactive.bg_stroke = Stroke::new(1.0, p.line_strong);
    w.inactive.fg_stroke = Stroke::new(1.0, p.fg);
    w.inactive.corner_radius = r;

    w.hovered.bg_fill = p.line_strong;
    w.hovered.weak_bg_fill = p.line;
    w.hovered.bg_stroke = Stroke::new(1.0, p.line_strong);
    w.hovered.fg_stroke = Stroke::new(1.0, p.fg);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = p.line_strong;
    w.active.weak_bg_fill = p.line_strong;
    w.active.bg_stroke = Stroke::new(1.0, p.focus);
    w.active.fg_stroke = Stroke::new(1.0, p.fg);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;

    w.open = w.active;
    v
}

/// Installs both styles and the preference. Call once at start-up and on every change.
pub fn apply(ctx: &egui::Context, pref: ThemePreference) {
    ctx.options_mut(|o| o.fallback_theme = Theme::Dark);
    for (theme, resolved) in [
        (Theme::Dark, ResolvedTheme::Dark),
        (Theme::Light, ResolvedTheme::Light),
    ] {
        ctx.style_mut_of(theme, |s| {
            s.visuals = visuals(resolved);
            // Body 13 px; small text 11.5 px (status bar), headings semibold-ish.
            s.text_styles = [
                (
                    TextStyle::Small,
                    FontId::new(11.0, FontFamily::Proportional),
                ),
                (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
                (
                    TextStyle::Button,
                    FontId::new(13.0, FontFamily::Proportional),
                ),
                (
                    TextStyle::Heading,
                    FontId::new(15.0, FontFamily::Proportional),
                ),
                (
                    TextStyle::Monospace,
                    FontId::new(12.5, FontFamily::Monospace),
                ),
            ]
            .into();
            s.spacing.item_spacing = egui::vec2(6.0, 5.0);
            s.spacing.button_padding = egui::vec2(8.0, 3.0);
            s.spacing.interact_size.y = 22.0;
        });
    }
    ctx.set_theme(match pref {
        ThemePreference::System => egui::ThemePreference::System,
        ThemePreference::Dark => egui::ThemePreference::Dark,
        ThemePreference::Light => egui::ThemePreference::Light,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_token_parses_in_both_themes() {
        for table in [&DARK, &LIGHT] {
            for (k, v) in table.iter() {
                assert!(parse_color(v).is_some(), "token {k} = {v}");
            }
        }
        assert_eq!(
            DARK.map(|(k, _)| k),
            LIGHT.map(|(k, _)| k),
            "same token names/order"
        );
        let d = palette(ResolvedTheme::Dark);
        assert_eq!(d.bg, Color32::from_rgb(0x0e, 0x11, 0x16));
        assert_eq!(d.accent_soft.a(), 36); // 0.14 * 255
        let l = palette(ResolvedTheme::Light);
        assert_eq!(l.surface, Color32::WHITE);
        assert_ne!(d, l);
    }

    #[test]
    fn apply_sets_preference() {
        let ctx = egui::Context::default();
        apply(&ctx, ThemePreference::Light);
        assert_eq!(ctx.theme(), Theme::Light);
        assert_eq!(current(&ctx).bg, palette(ResolvedTheme::Light).bg);
        apply(&ctx, ThemePreference::Dark);
        assert_eq!(resolved(&ctx), ResolvedTheme::Dark);
    }
}
