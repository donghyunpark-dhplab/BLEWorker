//! Pairing dialog and the unpair confirmation.
//!
//! Pairing uses one optional PIN field. Empty → Just Works / confirmation
//! (numeric comparison is confirmed by the backend and logged); a PIN is passed for devices that
//! ask for one.

use eframe::egui::{self, Align, Layout, RichText};

use crate::i18n::{t, t_with};
use crate::theme::Palette;
use crate::widgets::editor;
use crate::widgets::icons::{self, ButtonKind, Icon};

use super::bits::mono;

/// Longest PIN accepted by the field (16 characters).
const PIN_MAX: usize = 16;

pub enum DialogResult {
    None,
    Submit,
    Cancel,
}

pub struct PairDialog {
    pub address: String,
    pub name: String,
    pub pin: String,
    focus: bool,
}

impl PairDialog {
    pub fn new(address: String, name: String) -> PairDialog {
        PairDialog {
            address,
            name,
            pin: String::new(),
            focus: true,
        }
    }
}

pub fn pair(
    ctx: &egui::Context,
    p: &Palette,
    d: &mut PairDialog,
    busy: bool,
    sim: bool,
) -> DialogResult {
    let mut result = DialogResult::None;
    let modal = egui::Modal::new(egui::Id::unique("gatt_pair_dialog"))
        .backdrop_color(p.overlay)
        .show(ctx, |ui| {
            ui.set_width(420.0);
            if editor::modal_title(ui, &t_with("gatt.pairTitle", &[("name", &d.name)])) {
                result = DialogResult::Cancel;
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new(t("gatt.pinLabel"))
                    .size(12.0)
                    .color(p.fg_muted),
            );
            let edit = ui.add(
                egui::TextEdit::singleline(&mut d.pin)
                    .font(mono(13.0))
                    .char_limit(PIN_MAX)
                    .hint_text("000000")
                    .desired_width(f32::INFINITY),
            );
            if d.focus {
                edit.request_focus();
                d.focus = false;
            }
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                result = DialogResult::Submit;
            }
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    RichText::new(t("gatt.pinHint"))
                        .size(12.0)
                        .color(p.fg_faint),
                )
                .wrap(),
            );
            if sim {
                ui.add(
                    egui::Label::new(
                        RichText::new(t("gatt.pinMockHint"))
                            .size(12.0)
                            .color(p.warn),
                    )
                    .wrap(),
                );
            }
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if busy {
                    t("common.loading")
                } else {
                    t("gatt.pair")
                };
                let icon = if busy {
                    Icon::LoaderCircle
                } else {
                    Icon::KeyRound
                };
                if icons::button(ui, ButtonKind::Primary, Some(icon), &label, !busy).clicked() {
                    result = DialogResult::Submit;
                }
                if icons::button(ui, ButtonKind::Default, None, &t("common.cancel"), true).clicked()
                {
                    result = DialogResult::Cancel;
                }
            });
        });
    if modal.should_close() {
        result = DialogResult::Cancel;
    }
    result
}

/// "Remove pairing?".
///
/// `body_key`: the i18n key of the body (it differs per backend).
pub fn confirm_unpair(
    ctx: &egui::Context,
    p: &Palette,
    name: &str,
    body_key: &str,
) -> DialogResult {
    let mut result = DialogResult::None;
    let modal = egui::Modal::new(egui::Id::unique("gatt_unpair_dialog"))
        .backdrop_color(p.overlay)
        .show(ctx, |ui| {
            ui.set_width(420.0);
            if editor::modal_title(ui, &t("gatt.unpairConfirmTitle")) {
                result = DialogResult::Cancel;
            }
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    RichText::new(t_with(body_key, &[("name", name)]))
                        .size(12.0)
                        .color(p.fg_muted),
                )
                .wrap(),
            );
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icons::button(ui, ButtonKind::Danger, None, &t("gatt.unpair"), true).clicked() {
                    result = DialogResult::Submit;
                }
                if icons::button(ui, ButtonKind::Default, None, &t("common.cancel"), true).clicked()
                {
                    result = DialogResult::Cancel;
                }
            });
        });
    if modal.should_close() {
        result = DialogResult::Cancel;
    }
    result
}
