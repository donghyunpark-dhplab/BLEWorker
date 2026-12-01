//! Filter popover of the log dock: role / direction / operation
//! checkboxes. A group with nothing checked does not restrict.

use eframe::egui::{self, FontId, RichText, Ui, vec2};

use crate::i18n::t;
use crate::model::log::LogModel;
use crate::model::log::filter::{LOG_DIRS, LOG_ROLES, count_parts, has, log_ops, toggle};
use crate::theme::Palette;
use crate::widgets::icons::{self, ButtonKind, Icon};

use super::{dir_key, dir_name_key, role_key};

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
        .width(420.0)
        .show(|ui| {
            ui.set_width(420.0);
            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
            let legend = |ui: &mut Ui, key: &str| {
                ui.label(RichText::new(t(key)).size(12.0).strong().color(p.fg_muted));
            };
            let mut filter = model.filter().clone();

            legend(ui, "log.filterRole");
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                for r in LOG_ROLES {
                    let mut on = has(&filter.roles, &r);
                    if ui.checkbox(&mut on, t(role_key(r))).changed() {
                        toggle(&mut filter.roles, r, on);
                    }
                }
            });
            ui.add_space(6.0);
            legend(ui, "log.filterDir");
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                for d in LOG_DIRS {
                    let mut on = has(&filter.dirs, &d);
                    let text = format!("{} · {}", t(dir_key(d)), t(dir_name_key(d)));
                    if ui.checkbox(&mut on, text).changed() {
                        toggle(&mut filter.dirs, d, on);
                    }
                }
            });
            ui.add_space(6.0);
            legend(ui, "log.filterOp");
            for r in LOG_ROLES {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(72.0, 18.0), egui::Sense::hover());
                    ui.painter().text(
                        rect.left_center(),
                        egui::Align2::LEFT_CENTER,
                        t(role_key(r)),
                        FontId::proportional(12.0),
                        p.fg_faint,
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        for op in log_ops(r) {
                            let mut on = has(&filter.ops, op);
                            let text = RichText::new(op.as_str()).font(FontId::monospace(11.5));
                            if ui.checkbox(&mut on, text).changed() {
                                toggle(&mut filter.ops, *op, on);
                            }
                        }
                    });
                });
            }
            ui.add_space(4.0);
            ui.separator();
            let mut reset = false;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t("log.filterHint"))
                        .size(12.0)
                        .color(p.fg_faint),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    reset = icons::button(
                        ui,
                        ButtonKind::Ghost,
                        Some(Icon::RotateCcw),
                        &t("log.resetFilter"),
                        active > 0,
                    )
                    .clicked();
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
