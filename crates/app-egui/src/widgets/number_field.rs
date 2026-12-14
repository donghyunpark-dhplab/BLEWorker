//! Numeric input with a unit (a row of a `FormGrid`, as in the radar settings): the text is a
//! draft while the field has focus and is committed on Enter or when focus leaves — clamped to `min..=max`;
//! an empty or unparsable draft falls back to the current value.

use std::ops::RangeInclusive;

use eframe::egui::{self, Align, RichText, Ui};
use worker_ui::widgets::{FormGrid, FormRow};

use crate::theme;

/// Parses a committed draft (`Number(draft)` with the empty check), clamped. `None` = reject.
pub fn parse_draft(draft: &str, min: f64, max: f64) -> Option<f64> {
    let s = draft.trim();
    if s.is_empty() {
        return None;
    }
    // Accept the typographic minus too (some keyboards / IMEs produce it).
    let v: f64 = s.replace('−', "-").parse().ok()?;
    v.is_finite().then(|| v.clamp(min, max))
}

/// Label on the left, the field and unit on the right. Returns the committed value. The radar
/// popover (another screen) uses this form; the settings use [`number_row`].
#[allow(clippy::too_many_arguments, reason = "plain form field parameters")]
pub fn number_field(
    ui: &mut Ui,
    id_salt: &str,
    label: &str,
    value: f64,
    min: f64,
    max: f64,
    unit: &str,
    width: f32,
) -> Option<f64> {
    let p = theme::current(ui.ctx());
    let id = ui.make_persistent_id(("number_field", id_salt));
    let mut out = None;
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).color(p.fg_muted));
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            ui.add_sized(
                [32.0, 18.0],
                egui::Label::new(RichText::new(unit).color(p.fg_faint)),
            );
            let mut draft = ui
                .data_mut(|d| d.get_temp::<String>(id))
                .unwrap_or_else(|| format_value(value));
            let field = egui::TextEdit::singleline(&mut draft)
                .font(egui::TextStyle::Monospace)
                .align(egui::Align2::RIGHT_CENTER)
                .desired_width(width);
            let resp = ui.add(worker_ui::widgets::text_edit(ui, field, false));
            if resp.lost_focus() {
                out = parse_draft(&draft, min, max);
                ui.data_mut(|d| d.remove::<String>(id));
            } else if resp.has_focus() {
                ui.data_mut(|d| d.insert_temp(id, draft));
            } else {
                ui.data_mut(|d| d.remove::<String>(id));
            }
        });
    });
    out
}

/// One row of a `FormGrid` (FRM-1): the label in the label column (a term label with its tooltip
/// when `tip` is given, FRM-6), the right-aligned field in the input column and the unit in the
/// unit column. Returns the committed value.
#[allow(clippy::too_many_arguments, reason = "plain form field parameters")]
pub fn number_row(
    ui: &mut Ui,
    grid: &FormGrid,
    id_salt: &str,
    label: &str,
    tip: Option<&str>,
    value: f64,
    range: RangeInclusive<f64>,
    unit: &str,
) -> FormRow<Option<f64>> {
    let id = ui.make_persistent_id(("number_field", id_salt));
    let (min, max) = range.into_inner();
    grid.row(ui, label, tip, Some(unit).filter(|u| !u.is_empty()), |ui| {
        let mut out = None;
        let mut draft = ui
            .data_mut(|d| d.get_temp::<String>(id))
            .unwrap_or_else(|| format_value(value));
        let field = egui::TextEdit::singleline(&mut draft)
            .font(egui::TextStyle::Monospace)
            .align(egui::Align2::RIGHT_CENTER)
            .desired_width(ui.available_width());
        let resp = ui.add(worker_ui::widgets::text_edit(ui, field, false));
        if resp.lost_focus() {
            out = parse_draft(&draft, min, max);
            ui.data_mut(|d| d.remove::<String>(id));
        } else if resp.has_focus() {
            ui.data_mut(|d| d.insert_temp(id, draft));
        } else {
            ui.data_mut(|d| d.remove::<String>(id));
        }
        out
    })
}

/// `String(value)`: integers without a fraction, others as they are.
fn format_value(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_commit_clamped_or_are_rejected() {
        assert_eq!(parse_draft(" -65 ", -100.0, -20.0), Some(-65.0));
        assert_eq!(parse_draft("−70", -100.0, -20.0), Some(-70.0));
        assert_eq!(parse_draft("5", -100.0, -20.0), Some(-20.0));
        assert_eq!(parse_draft("", -100.0, -20.0), None);
        assert_eq!(parse_draft("abc", -100.0, -20.0), None);
        assert_eq!(parse_draft("inf", 0.0, 1.0), None);
        assert_eq!(format_value(-59.0), "-59");
        assert_eq!(format_value(2.5), "2.5");
    }
}
