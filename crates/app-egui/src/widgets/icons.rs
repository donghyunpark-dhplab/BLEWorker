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
    self, Color32, CornerRadius, FontFamily, FontId, Painter, Pos2, Rect, Response, Sense, Ui,
    emath::GuiRounding, vec2,
};

use crate::theme;

#[path = "lucide.gen.rs"]
#[rustfmt::skip]
// Every lucide icon the app may use is in the font; not all of them are used yet.
#[allow(dead_code)]
mod lucide;

pub use lucide::Icon;

/// Icon sizes in points: the four sizes of WorkerUI (ICN-1, `worker_ui::icons::ICON_SIZES`).
pub mod size {
    use worker_ui::icons::{ICON_LARGE, ICON_MEDIUM, ICON_SMALL, ICON_XLARGE};

    /// Navigation rail: large.
    pub const NAV: f32 = ICON_LARGE;
    /// Empty state: extra large.
    pub const EMPTY_STATE: f32 = ICON_XLARGE;
    /// Small `Button` / `IconButton` (`size="sm"`): small.
    pub const SM: f32 = ICON_SMALL;
    /// Medium `Button` (`size="md"`): medium.
    pub const BUTTON_MD: f32 = ICON_MEDIUM;
    /// `IconButton`, `size="md"`: medium.
    pub const ICON_BUTTON_MD: f32 = ICON_MEDIUM;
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
    Ghost,
}

/// The extra opacity of a button that is disabled inside a disabled window.
const BEHIND_CARD_DISABLED_OPACITY: f32 = 0.55;

/// A button with an optional leading icon and text, drawn by the crate's parts (GEN-1): the
/// primary kind is `worker_ui::widgets::primary_button`; the others are an egui button with the
/// crate's `icon_label` (as the toolbars of the other products), framed or not. A disabled button
/// is faded by egui. `Icon::LoaderCircle` is drawn still (a spinning icon is a WorkerUI 0.3.x
/// candidate).
pub fn button(
    ui: &mut Ui,
    kind: ButtonKind,
    icon: Option<Icon>,
    text: &str,
    enabled: bool,
) -> Response {
    use worker_ui::icons::{ICON_SMALL, icon_label};
    let label: egui::WidgetText = match icon {
        Some(icon) => icon_label(ui, icon, ICON_SMALL, text).into(),
        None => worker_ui::widgets::button_text(ui, text).into(),
    };
    let draw = |ui: &mut Ui| match kind {
        ButtonKind::Primary => {
            ui.add_enabled_ui(enabled, |ui| {
                worker_ui::widgets::primary_button(ui, None, label)
            })
            .inner
        }
        ButtonKind::Default => ui.add_enabled(enabled, egui::Button::new(label)),
        ButtonKind::Ghost => ui.add_enabled(enabled, egui::Button::new(label).frame(false)),
    };
    // Behind a card the whole window is disabled (SRF-2), and egui fades a disabled widget only
    // once: a button that was disabled before looked like the enabled ones behind the card.
    // It is faded once more, so it still reads as unavailable.
    let resp = if !enabled && !ui.is_enabled() {
        ui.scope(|ui| {
            ui.multiply_opacity(BEHIND_CARD_DISABLED_OPACITY);
            draw(ui)
        })
        .inner
    } else {
        draw(ui)
    };
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

impl worker_ui::icons::IconGlyph for Icon {
    fn glyph(self) -> char {
        self.char()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Behind a card (the window disabled) a button that was disabled looks more faded than one
    /// that was enabled, so the two do not look alike.
    #[test]
    fn a_disabled_button_behind_a_card_is_fainter_than_an_enabled_one() {
        use crate::widgets::test_util::{for_each_shape, test_ctx};
        // The strongest border colour alpha of the shapes the button drew.
        let alpha_of = |enabled: bool| {
            let ctx = test_ctx();
            let mut out = None;
            for _ in 0..2 {
                out = Some(worker_ui::test_support::run_frame(&ctx, |ui| {
                    ui.disable();
                    button(ui, ButtonKind::Default, None, "Revert", enabled);
                }));
            }
            let mut best = 0u8;
            for_each_shape(&out.unwrap(), &mut |s| {
                if let egui::Shape::Rect(r) = s {
                    best = best.max(r.stroke.color.a());
                }
            });
            best
        };
        let (enabled, disabled) = (alpha_of(true), alpha_of(false));
        assert!(enabled > 0);
        assert!(disabled < enabled, "{disabled} vs {enabled}");
    }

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
