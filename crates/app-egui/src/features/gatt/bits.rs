//! Small drawing helpers of the Connections tab (badges, sections, segmented control with
//! disabled items, empty states with an action).

use std::fmt::Debug;
use std::hash::Hash;

use eframe::egui::{self, Response, RichText, Stroke, Ui};
use worker_ui::widgets::{Choice, segmented as crate_segmented};

use crate::theme::Palette;

/// Small tinted label: the app's one badge (`widgets::badge`).
pub use crate::widgets::badge;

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
            ui.label(RichText::new(title).strong().color(p.fg_muted));
            ui.add_space(6.0);
            body(ui);
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), ui.cursor().top(), Stroke::new(1.0, p.line));
}

/// Segmented control whose items can be disabled (`worker_ui::widgets::segmented`, SEG-1..3).
/// Returns the newly picked value, if any.
pub fn segmented<T: Copy + PartialEq + Debug>(
    ui: &mut Ui,
    id_salt: impl Hash + Debug,
    value: T,
    items: &[(T, String, bool)],
) -> Option<T> {
    let mut current = value;
    let choices: Vec<Choice<'_, T>> = items
        .iter()
        .map(|(id, label, enabled)| Choice::new(*id, label.as_str()).enabled(*enabled))
        .collect();
    crate_segmented(ui, id_salt, &mut current, &choices);
    (current != value).then_some(current)
}

/// Faint one-line text.
pub fn faint(ui: &mut Ui, p: &Palette, text: impl Into<String>) -> Response {
    ui.label(RichText::new(text.into()).color(p.fg_faint))
}
