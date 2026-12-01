//! Small drawing helpers of the Connections tab (badges, sections, segmented control with
//! disabled items, empty states with an action).

use eframe::egui::{
    self, Color32, CornerRadius, FontId, Response, RichText, Sense, Stroke, Ui, vec2,
};

use crate::theme::{self, Palette};

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// Small tinted label (`Badge`), 18 px high.
pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(11.0), color);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 12.0, 18.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(2),
            color.gamma_multiply(0.14),
            Stroke::new(1.0, color.gamma_multiply(0.45)),
            egui::StrokeKind::Inside,
        );
        painter.galley(rect.center() - galley.size() / 2.0, galley, color);
    }
    resp
}

/// Neutral badge (`Badge tone="neutral"`).
pub fn neutral_badge(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    badge(ui, text, p.fg_muted)
}

/// A detail-pane section: title row (with optional actions on the right), body, bottom line.
pub fn section(ui: &mut Ui, p: &Palette, title: &str, body: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).size(12.0).strong().color(p.fg_muted));
            ui.add_space(6.0);
            body(ui);
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), ui.cursor().top(), Stroke::new(1.0, p.line));
}

/// Segmented control whose items can be disabled. Returns the newly picked value, if any.
pub fn segmented<T: Copy + PartialEq>(
    ui: &mut Ui,
    value: T,
    items: &[(T, String, bool)],
) -> Option<T> {
    let p = theme::current(ui.ctx());
    let mut picked = None;
    egui::Frame::NONE
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.line_strong))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::same(1))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.horizontal(|ui| {
                for (id, label, enabled) in items {
                    let active = *id == value;
                    let color = if active { p.fg } else { p.fg_muted };
                    let btn =
                        egui::Button::new(RichText::new(label.as_str()).size(12.0).color(color))
                            .fill(if active {
                                p.surface_3
                            } else {
                                Color32::TRANSPARENT
                            })
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(2))
                            .min_size(vec2(0.0, 22.0));
                    if ui.add_enabled(*enabled, btn).clicked() && !active {
                        picked = Some(*id);
                    }
                }
            });
        });
    picked
}

/// Faint one-line text.
pub fn faint(ui: &mut Ui, p: &Palette, text: impl Into<String>, size: f32) -> Response {
    ui.label(RichText::new(text.into()).size(size).color(p.fg_faint))
}
