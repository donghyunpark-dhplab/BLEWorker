//! Small drawing helpers of the Connections tab (badges, sections, segmented control with
//! disabled items, empty states with an action).

use std::fmt::Debug;
use std::hash::Hash;

use eframe::egui::{self, Response, RichText, Stroke, Ui};
use worker_ui::widgets::{Choice, segmented as crate_segmented, text_width};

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

/// What each item of a segmented control adds to its label's width (padding and the divider).
const SEGMENT_PAD: f32 = 32.0;

/// Segmented control whose items can be disabled (`worker_ui::widgets::segmented`, SEG-1..3).
/// Returns the newly picked value, if any.
pub fn segmented<T: Copy + PartialEq + Debug>(
    ui: &mut Ui,
    id_salt: impl Hash + Debug,
    value: T,
    items: &[(T, String, bool)],
) -> Option<T> {
    let mut current = value;
    // The control is as wide as its labels need; a pane narrower than that (760 px) would cut
    // its last item, so it becomes a drop-down of the same choices there.
    // (The cells of a segmented control are all as wide as the widest label.)
    let widest = items
        .iter()
        .map(|(_, label, _)| text_width(ui, label, egui::TextStyle::Body))
        .fold(0.0, f32::max);
    let needed = items.len() as f32 * (widest + SEGMENT_PAD);
    if needed > ui.available_width() {
        let shown = items
            .iter()
            .find(|(id, ..)| *id == value)
            .map(|(_, label, _)| label.clone())
            .unwrap_or_default();
        egui::ComboBox::from_id_salt(("segmented_narrow", &id_salt))
            .selected_text(shown)
            .width(ui.available_width().max(80.0))
            .show_ui(ui, |ui| {
                worker_ui::widgets::menu_items(ui);
                for (id, label, enabled) in items {
                    if ui
                        .add_enabled(
                            *enabled,
                            egui::Button::selectable(*id == value, label.as_str()),
                        )
                        .clicked()
                    {
                        current = *id;
                    }
                }
            });
        return (current != value).then_some(current);
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_util::test_ctx;
    use worker_ui::test_support::run_frame;

    /// A pane too narrow for the three labels gets a drop-down that fits it, so the last item
    /// ("Indicate") is not cut; a roomy pane keeps the segmented control.
    #[test]
    fn a_narrow_segmented_control_becomes_a_drop_down_that_fits() {
        let ctx = test_ctx();
        let items = [
            (0u8, "Not subscribed".to_owned(), true),
            (1, "Notify".to_owned(), true),
            (2, "Indicate".to_owned(), true),
        ];
        let width_used = |avail: f32| {
            let mut used = 0.0;
            run_frame(&ctx, |ui| {
                ui.set_max_width(avail);
                let _ = segmented(ui, "t", 1u8, &items);
                used = ui.min_rect().width();
            });
            used
        };
        assert!(width_used(200.0) <= 200.5, "narrow: fits");
        assert!(width_used(900.0) > 200.0, "roomy: the segmented control");
    }
}
