//! Lucide icons from the embedded subset font (`lucide.gen.rs`, generated with
//! `scripts/egui/gen-icon-font.mjs` from lucide-static 1.82.0), plus [`icon_button`] /
//! [`button`], the `IconButton` / `Button` widgets.
//!
//! An icon is one glyph of the font family [`crate::fonts::ICON_FAMILY`]; it takes the colour it
//! is painted with. The font's em box is lucide's 24×24 grid, so an icon painted at `size` points
//! covers exactly `size` × `size` points. The stroke is the font's
//! fixed 2/24 of the size (lucide's default stroke width of 2); thinner/thicker strokes
//! (e.g. 1.5) cannot be reproduced with a font.

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Painter, Pos2, Rect, Response, Sense, Stroke,
    Ui, emath::GuiRounding, pos2, vec2,
};

use crate::theme;

#[path = "lucide.gen.rs"]
#[rustfmt::skip]
// Every lucide icon the app may use is in the font; not all of them are used yet.
#[allow(dead_code)]
mod lucide;

pub use lucide::Icon;

/// Icon sizes in points.
pub mod size {
    /// Navigation rail: 18.
    pub const NAV: f32 = 18.0;
    /// Empty state: 28.
    pub const EMPTY_STATE: f32 = 28.0;
    /// Small `Button` / `IconButton` (`size="sm"`): 13.
    pub const SM: f32 = 13.0;
    /// Medium `Button` (`size="md"`): 14.
    pub const BUTTON_MD: f32 = 14.0;
    /// `IconButton`, `size="md"`: 15.
    pub const ICON_BUTTON_MD: f32 = 15.0;
}

/// Font of the icon glyphs at `size` points.
pub fn font_id(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(crate::fonts::ICON_FAMILY.into()))
}

/// The icon as a one-glyph string (for `RichText` / `LayoutJob` with [`font_id`]).
pub fn text(icon: Icon) -> String {
    icon.char().to_string()
}

/// Paints `icon` centred in `rect`, as large as the rect's shorter side.
pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    paint_at(
        painter,
        rect.center(),
        rect.width().min(rect.height()),
        icon,
        color,
    );
}

/// Paints `icon` `size` points large, centred on `center`. The glyph box starts on a whole
/// physical pixel, so edges that sit on lucide's grid stay sharp at any `pixels_per_point`.
pub fn paint_at(painter: &Painter, center: Pos2, size: f32, icon: Icon, color: Color32) {
    paint_rotated(painter, center, size, icon, color, 0.0);
}

/// [`paint_at`], turned clockwise by `angle` radians about `center` (spinner: `LoaderCircle`).
pub fn paint_rotated(
    painter: &Painter,
    center: Pos2,
    size: f32,
    icon: Icon,
    color: Color32,
    angle: f32,
) {
    let galley = painter.layout_no_wrap(text(icon), font_id(size), color);
    let half = galley.size() / 2.0;
    if angle == 0.0 {
        let pos = (center - half).round_to_pixels(painter.pixels_per_point());
        painter.galley(pos, galley, color);
    } else {
        // `TextShape` turns about its top-left corner: place that corner so the centre stays.
        let pos = center - egui::emath::Rot2::from_angle(angle) * half;
        painter.add(egui::epaint::TextShape::new(pos, galley, color).with_angle(angle));
    }
}

/// Allocates a `size`×`size` area and paints `icon` in it (inline icons next to text).
pub fn show(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint(ui.painter(), rect, icon, color);
    }
    resp
}

/// `egui::Button` with an icon, `gap` points of space, then `text` (a `Button` at `md`: the
/// caller picks fill, stroke and size through `style`). The icon is a reserved slot of the
/// button's own layout that this function paints, so a `LoaderCircle` (the `loading` look) spins
/// exactly like in [`button`]; a still icon takes the same path, and frames are requested only
/// while the spinner is drawn.
#[allow(clippy::too_many_arguments)]
pub fn labeled_button<'a>(
    ui: &mut Ui,
    icon: Icon,
    icon_size: f32,
    gap: f32,
    text: &str,
    font: FontId,
    color: Color32,
    enabled: bool,
    style: impl FnOnce(egui::Button<'a>) -> egui::Button<'a>,
) -> Response {
    let slot = egui::IdSalt::new("icon_slot");
    let content = (
        egui::Atom::custom(slot, vec2(icon_size, icon_size)),
        egui::RichText::new(text).font(font).color(color),
    );
    ui.add_enabled_ui(enabled, |ui| {
        let out = style(egui::Button::new(content).gap(gap)).atom_ui(ui);
        if let Some(rect) = out.rect(slot).filter(|r| ui.is_rect_visible(*r)) {
            let angle = if icon == Icon::LoaderCircle {
                spin(ui.ctx())
            } else {
                0.0
            };
            paint_rotated(ui.painter(), rect.center(), icon_size, icon, color, angle);
        }
        out.response
    })
    .inner
}

/// Icon then text, centred vertically with a 4 px gap.
pub fn label(
    ui: &mut Ui,
    icon: Icon,
    size: f32,
    color: Color32,
    text: impl Into<egui::WidgetText>,
) -> Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        show(ui, icon, size, color);
        ui.label(text);
    })
    .response
}

/// Angle of a spinning `LoaderCircle` now (one turn per second), and
/// keeps frames coming at the animation tick (`repaint::ANIMATION_MS`) while it is drawn.
pub fn spin(ctx: &egui::Context) -> f32 {
    crate::repaint::tick(
        ctx,
        std::time::Duration::from_millis(u64::from(crate::repaint::ANIMATION_MS)),
    );
    let time = ctx.input(|i| i.time);
    (time.fract() * std::f64::consts::TAU) as f32
}

/// `IconButton` size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconButtonSize {
    /// `size="sm"`: 13 px icon (box 24×22, the height of the egui toolbars' small controls).
    Sm,
    /// `size="md"` (the default): 28×28 box, 15 px icon.
    Md,
}

/// Small square icon-only button (`IconButton size="sm"`): ghost until hovered, accent when
/// `active`. `label` is the tooltip (and accessible name).
pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, active: bool) -> Response {
    icon_button_sized(ui, icon, label, active, IconButtonSize::Sm)
}

/// [`icon_button`] at `IconButton size="md"`.
pub fn icon_button_md(ui: &mut Ui, icon: Icon, label: &str, active: bool) -> Response {
    icon_button_sized(ui, icon, label, active, IconButtonSize::Md)
}

fn icon_button_sized(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    active: bool,
    sz: IconButtonSize,
) -> Response {
    let p = theme::current(ui.ctx());
    let (box_size, icon_size) = match sz {
        IconButtonSize::Sm => (vec2(24.0, 22.0), size::SM),
        IconButtonSize::Md => (vec2(28.0, 28.0), size::ICON_BUTTON_MD),
    };
    let (rect, resp) = ui.allocate_exact_size(box_size, Sense::click());
    let enabled = ui.is_enabled();
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = enabled && resp.hovered();
        let bg = if active {
            Some(p.accent_soft)
        } else if hovered {
            Some(p.surface_3)
        } else {
            None
        };
        if let Some(bg) = bg {
            painter.rect_filled(rect, CornerRadius::same(3), bg);
        }
        let color = if active {
            p.accent
        } else if hovered {
            p.fg
        } else {
            p.fg_muted
        };
        paint_at(painter, rect.center(), icon_size, icon, color);
    }
    // The label is the only text an icon-only button has: shown when disabled too.
    resp.on_hover_text(label).on_disabled_hover_text(label)
}

/// Button look (`Button` variants).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Default,
    Primary,
    Danger,
    Ghost,
}

/// Small button with an optional leading icon and text (`Button size="sm" icon=…`). Pass
/// `Icon::LoaderCircle` for the `loading` look (it spins).
pub fn button(
    ui: &mut Ui,
    kind: ButtonKind,
    icon: Option<Icon>,
    text: &str,
    enabled: bool,
) -> Response {
    let p = theme::current(ui.ctx());
    let (fill, fg, stroke) = match kind {
        ButtonKind::Default => (p.surface_3, p.fg, Stroke::new(1.0, p.line_strong)),
        ButtonKind::Primary => (p.accent, p.accent_fg, Stroke::NONE),
        ButtonKind::Danger => (p.err, Color32::WHITE, Stroke::NONE),
        ButtonKind::Ghost => (Color32::TRANSPARENT, p.fg_muted, Stroke::NONE),
    };
    let fg = if enabled { fg } else { fg.gamma_multiply(0.45) };
    let font = egui::FontId::proportional(12.0);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    // `Button size="sm"`: 13 px icon, `gap-1` (4 px) before the text.
    let icon_w = if icon.is_some() { size::SM + 4.0 } else { 0.0 };
    let w = 8.0 + icon_w + galley.size().x + 8.0;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 22.0), sense);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = enabled && resp.hovered();
        let fill = match (kind, hovered) {
            (ButtonKind::Ghost, true) | (ButtonKind::Default, true) => p.line_strong,
            (_, true) => fill.gamma_multiply(0.85),
            _ => fill,
        };
        painter.rect(
            rect,
            CornerRadius::same(3),
            fill,
            stroke,
            egui::StrokeKind::Inside,
        );
        let mut x = rect.left() + 8.0;
        if let Some(icon) = icon {
            // `Button loading`: a `LoaderCircle` in the icon's place spins.
            let angle = if icon == Icon::LoaderCircle {
                spin(ui.ctx())
            } else {
                0.0
            };
            paint_rotated(
                painter,
                pos2(x + size::SM / 2.0, rect.center().y),
                size::SM,
                icon,
                fg,
                angle,
            );
            x += icon_w;
        }
        painter.galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, fg);
    }
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx_with_fonts() -> egui::Context {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        // Fonts set with `set_fonts` take effect at the next frame.
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        ctx
    }

    #[test]
    fn every_icon_has_a_glyph_in_the_embedded_font() {
        let ctx = ctx_with_fonts();
        for icon in Icon::ALL {
            let font = font_id(14.0);
            assert!(
                ctx.fonts_mut(|f| f.has_glyph(&font, icon.char())),
                "{icon:?} ({}) missing",
                icon.lucide_name()
            );
        }
    }

    #[test]
    fn an_icon_fills_its_em_box() {
        // lucide's 24-unit grid is the font's em box (ascent = em, no descent), so an icon laid
        // out at `size` points is `size`×`size`: centring the galley centres the icon.
        let ctx = ctx_with_fonts();
        for size in [11.0, 13.0, 18.0, 28.0] {
            let g = ctx.fonts_mut(|f| {
                f.layout_no_wrap(text(Icon::ScanSearch), font_id(size), Color32::WHITE)
            });
            assert!((g.size().x - size).abs() < 0.01, "width {:?}", g.size());
            assert!((g.size().y - size).abs() < 0.51, "height {:?}", g.size());
        }
    }

    #[test]
    fn codepoints_are_private_use_and_distinct() {
        let mut seen = std::collections::HashSet::new();
        for icon in Icon::ALL {
            let c = icon.char() as u32;
            assert!((0xE000..=0xF8FF).contains(&c), "{icon:?} U+{c:04X}");
            assert!(seen.insert(c), "{icon:?} shares U+{c:04X}");
        }
    }
}
