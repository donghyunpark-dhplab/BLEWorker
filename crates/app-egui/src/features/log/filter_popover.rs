//! Filter popover of the log dock: role / direction / operation
//! checkboxes. A group with nothing checked does not restrict.

use eframe::egui::{self, RichText, Ui, vec2};

use ble_core::types::LogOrigin;

use crate::i18n::t;
use crate::model::log::LogModel;
use crate::model::log::filter::{LOG_DIRS, LOG_ROLES, count_parts, has, log_ops, toggle};
use crate::theme::Palette;
use crate::widgets::icons::{self, ButtonKind, Icon};

use super::{dir_key, dir_name_key, role_key};

/// The popup's content width, and the room of the role name at the left of an operations line.
const POPUP_W: f32 = 420.0;
const OPS_LABEL_W: f32 = 72.0;

/// The operations of each role, in lines that fit the popup's width.
fn ops_group(ui: &mut Ui, p: &Palette, filter: &mut ble_core::types::LogFilter) {
    for r in LOG_ROLES {
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(OPS_LABEL_W, 18.0), egui::Sense::hover());
            ui.painter().text(
                rect.left_center(),
                egui::Align2::LEFT_CENTER,
                t(role_key(r)),
                egui::TextStyle::Body.resolve(ui.style()),
                p.fg_faint,
            );
            let room = (POPUP_W - OPS_LABEL_W - ui.spacing().item_spacing.x).max(120.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let items: Vec<_> = log_ops(r)
                    .iter()
                    .map(|op| (*op, RichText::new(op.as_str()).monospace()))
                    .collect();
                let ops = filter.ops.clone();
                crate::widgets::check_flow(
                    ui,
                    room,
                    12.0,
                    &items,
                    |op| has(&ops, &op),
                    |op, on| toggle(&mut filter.ops, op, on),
                );
            });
        });
    }
}

/// The "Filter (n)" button and its popover.
pub fn show(ui: &mut Ui, p: &Palette, model: &mut LogModel) {
    let active = count_parts(model.filter());
    let label = if active > 0 {
        format!("{} ({active})", t("log.filter"))
    } else {
        t("log.filter").into_owned()
    };
    let kind = if active > 0 {
        ButtonKind::Primary
    } else {
        ButtonKind::Default
    };
    let resp = icons::button(ui, kind, Some(Icon::Filter), &label, true)
        .on_hover_text(t("log.filterTitle"));
    egui::Popup::from_toggle_button_response(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(POPUP_W)
        .show(|ui| {
            ui.set_width(POPUP_W);
            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
            let legend = |ui: &mut Ui, key: &str| {
                ui.label(RichText::new(t(key)).strong().color(p.fg_muted));
            };
            let mut filter = model.filter().clone();

            legend(ui, "log.filterRole");
            let items: Vec<_> = LOG_ROLES
                .iter()
                .map(|r| (*r, RichText::new(t(role_key(*r)))))
                .collect();
            let on = filter.roles.clone();
            crate::widgets::check_flow(
                ui,
                POPUP_W,
                16.0,
                &items,
                |r| has(&on, &r),
                |r, v| toggle(&mut filter.roles, r, v),
            );
            ui.add_space(6.0);
            legend(ui, "log.filterOrigin");
            let items = [
                (LogOrigin::User, RichText::new(t("log.originUser"))),
                (LogOrigin::Macro, RichText::new(t("log.originMacro"))),
            ];
            let on = filter.origins.clone();
            crate::widgets::check_flow(
                ui,
                POPUP_W,
                16.0,
                &items,
                |o| has(&on, &o),
                |o, v| toggle(&mut filter.origins, o, v),
            );
            ui.add_space(6.0);
            legend(ui, "log.filterDir");
            let items: Vec<_> = LOG_DIRS
                .iter()
                .map(|d| {
                    let text = format!("{} · {}", t(dir_key(*d)), t(dir_name_key(*d)));
                    (*d, RichText::new(text))
                })
                .collect();
            let on = filter.dirs.clone();
            crate::widgets::check_flow(
                ui,
                POPUP_W,
                16.0,
                &items,
                |d| has(&on, &d),
                |d, v| toggle(&mut filter.dirs, d, v),
            );
            ui.add_space(6.0);
            legend(ui, "log.filterOp");
            ops_group(ui, p, &mut filter);
            ui.add_space(4.0);
            ui.separator();
            let mut reset = false;
            // The reset button is placed first, at the right; the hint takes what is left of
            // the line and wraps, so neither is pushed out of the popup.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                reset = icons::button(
                    ui,
                    ButtonKind::Ghost,
                    Some(Icon::RotateCcw),
                    &t("log.resetFilter"),
                    active > 0,
                )
                .clicked();
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(t("log.filterHint")).color(p.fg_faint))
                            .wrap(),
                    );
                });
            });
            if reset {
                // Like resetFilter: text and address are cleared too.
                model.reset_filter();
            } else {
                model.set_filter(filter);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_util::test_ctx;
    use worker_ui::test_support::run_frame;

    /// The operation check boxes wrap inside the popup (no text broken letter by letter, nothing
    /// pushed past its width): the group is no wider than the popup, in the language of the run.
    #[test]
    fn the_operations_wrap_inside_the_popup_width() {
        {
            let ctx = test_ctx();
            let p = crate::theme::current(&ctx);
            let mut used = 0.0;
            let mut lines = 0.0;
            run_frame(&ctx, |ui| {
                ui.set_width(POPUP_W);
                let mut filter = ble_core::types::LogFilter::default();
                let before = ui.min_rect().height();
                ops_group(ui, &p, &mut filter);
                used = ui.min_rect().width();
                lines = ui.min_rect().height() - before;
            });
            assert!(used <= POPUP_W + 0.5, "{used}");
            // 13 central operations do not fit one line, and no check box is a column of letters.
            assert!(lines > 60.0 && lines < 400.0, "{lines}");
        }
    }
}
