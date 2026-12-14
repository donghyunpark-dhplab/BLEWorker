//! Pairing dialog and the unpair confirmation.
//!
//! Pairing uses one optional PIN field. Empty → Just Works / confirmation
//! (numeric comparison is confirmed by the backend and logged); a PIN is passed for devices that
//! ask for one.

use eframe::egui::{self, RichText};
use worker_ui::dialog::{Answer, Dialog, DialogButtons};

use crate::i18n::{t, t_with};
use crate::theme::Palette;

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

/// The pairing dialog: a card over a scrim like every other dialog (`worker_ui::dialog`).
pub fn pair(
    ctx: &egui::Context,
    p: &Palette,
    d: &mut PairDialog,
    busy: bool,
    sim: bool,
) -> DialogResult {
    let mut result = DialogResult::None;
    let title = t_with("gatt.pairTitle", &[("name", &d.name)]);
    let primary = if busy {
        t("common.loading")
    } else {
        t("gatt.pair")
    };
    let cancel = t("common.cancel");
    let busy_note = t("common.loading");
    let buttons = DialogButtons::new(&primary, &cancel).blocked(busy.then_some(busy_note.as_ref()));
    let mut open = true;
    let shown =
        Dialog::new("gatt_pair_dialog", &title, 420.0).show(ctx, &mut open, &buttons, |ui| {
            ui.label(RichText::new(t("gatt.pinLabel")).color(p.fg_muted));
            let field = egui::TextEdit::singleline(&mut d.pin)
                .font(egui::TextStyle::Monospace)
                .char_limit(PIN_MAX)
                .hint_text("000000")
                .desired_width(f32::INFINITY);
            let edit = ui.add(worker_ui::widgets::text_edit(ui, field, false));
            if d.focus {
                edit.request_focus();
                d.focus = false;
            }
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add(egui::Label::new(RichText::new(t("gatt.pinHint")).color(p.fg_faint)).wrap());
            if sim {
                ui.add(egui::Label::new(RichText::new(t("gatt.pinMockHint")).color(p.warn)).wrap());
            }
            enter
        });
    if let Some(shown) = shown {
        if shown.inner {
            result = DialogResult::Submit;
        }
        match shown.answer {
            Some(Answer::Primary) => result = DialogResult::Submit,
            Some(Answer::Cancel) => result = DialogResult::Cancel,
            None => {}
        }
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
    let title = t("gatt.unpairConfirmTitle");
    let primary = t("gatt.unpair");
    let cancel = t("common.cancel");
    let buttons = DialogButtons::new(&primary, &cancel);
    let mut open = true;
    let shown =
        Dialog::new("gatt_unpair_dialog", &title, 420.0).show(ctx, &mut open, &buttons, |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(t_with(body_key, &[("name", name)])).color(p.fg_muted),
                )
                .wrap(),
            );
        });
    match shown.and_then(|s| s.answer) {
        Some(Answer::Primary) => DialogResult::Submit,
        Some(Answer::Cancel) => DialogResult::Cancel,
        None => DialogResult::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_util::test_ctx;
    use worker_ui::test_support::run_frame;

    /// The pairing dialog and the unpair question are cards like the others (SRF-2): the crate
    /// notes that a card was drawn, with its scrim, and the page knows from its own state.
    #[test]
    fn the_pair_and_unpair_dialogs_are_cards() {
        let ctx = test_ctx();
        let p = crate::theme::current(&ctx);
        let mut d = PairDialog::new("AA:BB:CC:DD:EE:FF".into(), "Sensor".into());
        for _ in 0..3 {
            run_frame(&ctx, |ui| {
                let r = pair(ui.ctx(), &p, &mut d, false, false);
                assert!(matches!(r, DialogResult::None));
            });
        }
        assert!(worker_ui::card::is_open(&ctx));

        let ctx = test_ctx();
        for _ in 0..3 {
            run_frame(&ctx, |ui| {
                let r = confirm_unpair(ui.ctx(), &p, "Sensor", "gatt.unpairConfirmBody");
                assert!(matches!(r, DialogResult::None));
            });
        }
        assert!(worker_ui::card::is_open(&ctx));
    }
}
