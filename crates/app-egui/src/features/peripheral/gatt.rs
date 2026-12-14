//! GATT editor of a profile: advertising flags, services and their
//! characteristics (UUID, properties, initial value, user description), reordering.

use ble_core::types::{PeripheralCharProperty, PeripheralService};
use eframe::egui::{self, RichText, Stroke, Ui, vec2};

use super::{describe, dice_button};
use crate::i18n::t;
use crate::model::editor::issues::{Issue, issues_at};
use crate::model::editor::uuid_input::random_uuid128;
use crate::model::macros::edit::move_item;
use crate::model::peripheral::edit::{
    PERIPHERAL_PROPERTIES, ProfileDraft, new_characteristic, new_service,
};
use crate::names::GattNameKind;
use crate::theme::Palette;
use crate::widgets::editor::{self as ed, FieldStyle};
use crate::widgets::icons::{self, ButtonKind, Icon};

/// Chip label of a property (technical terms, the same in every language — `PROPERTY_LABEL`).
pub fn property_label(p: PeripheralCharProperty) -> &'static str {
    match p {
        PeripheralCharProperty::Read => "Read",
        PeripheralCharProperty::Write => "Write",
        PeripheralCharProperty::WriteWithoutResponse => "Write w/o Rsp",
        PeripheralCharProperty::Notify => "Notify",
        PeripheralCharProperty::Indicate => "Indicate",
    }
}

enum ListAction {
    Move(usize, isize),
    Remove(usize),
}

/// Renames responder references when a characteristic UUID changes.
fn rename_refs(p: &mut ProfileDraft, old: &str, new: &str) {
    if old == new {
        return;
    }
    for r in &mut p.responders {
        if r.on_write_char == old {
            r.on_write_char = new.to_owned();
        }
        if r.notify_char == old {
            r.notify_char = new.to_owned();
        }
    }
}

pub fn show(ui: &mut Ui, p: &Palette, d: &mut ProfileDraft, issues: &[Issue]) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 24.0;
                ui.scope(|ui| {
                    worker_ui::widgets::checkbox(
                        ui,
                        &mut d.connectable,
                        t("peripheral.gatt.connectable"),
                    );
                })
                .response
                .on_hover_text(t("peripheral.gatt.connectableHint"));
                ui.scope(|ui| {
                    worker_ui::widgets::checkbox(
                        ui,
                        &mut d.discoverable,
                        t("peripheral.gatt.discoverable"),
                    );
                })
                .response
                .on_hover_text(t("peripheral.gatt.discoverableHint"));
                ed::faint(ui, &t("peripheral.gatt.flagsHint"));
            });
            ed::issue_text(ui, issues_at(issues, "services"), describe);

            let count = d.services.len();
            let mut action = None;
            for si in 0..count {
                if let Some(a) = service_panel(ui, p, d, si, count, issues) {
                    action = Some(a);
                }
            }
            match action {
                Some(ListAction::Move(i, to)) => d.services = move_item(&d.services, i, to),
                Some(ListAction::Remove(i)) => {
                    d.services.remove(i);
                }
                None => {}
            }
            if icons::button(
                ui,
                ButtonKind::Default,
                Some(Icon::Plus),
                &t("peripheral.gatt.addService"),
                true,
            )
            .clicked()
            {
                d.services.push(new_service());
            }
        });
}

fn panel_frame(p: &Palette) -> egui::Frame {
    egui::Frame::NONE
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(egui::CornerRadius::same(2))
}

fn service_panel(
    ui: &mut Ui,
    p: &Palette,
    d: &mut ProfileDraft,
    si: usize,
    count: usize,
    issues: &[Issue],
) -> Option<ListAction> {
    let mut action = None;
    panel_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        // Header.
        crate::widgets::opaque_frame(ui, p.surface_2, egui::Margin::symmetric(10, 4), |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{} {}", t("peripheral.gatt.service"), si + 1))
                        .strong()
                        .color(p.fg_muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icons::icon_button(
                        ui,
                        Icon::Trash2,
                        &t("peripheral.gatt.removeService"),
                        false,
                    )
                    .clicked()
                    {
                        action = Some(ListAction::Remove(si));
                    }
                    if si + 1 < count
                        && icons::icon_button(ui, Icon::ArrowDown, &t("peripheral.moveDown"), false)
                            .clicked()
                    {
                        action = Some(ListAction::Move(si, si as isize + 1));
                    }
                    if si > 0
                        && icons::icon_button(ui, Icon::ArrowUp, &t("peripheral.moveUp"), false)
                            .clicked()
                    {
                        action = Some(ListAction::Move(si, si as isize - 1));
                    }
                });
            });
        });
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 6.0;
                let sp = format!("services.{si}");
                let uuid_issues = issues_at(issues, &format!("{sp}.uuid"));
                let bad = uuid_issues.iter().any(|i| i.is_error());
                let Some(service) = d.services.get_mut(si) else {
                    return;
                };
                ed::labeled(ui, "UUID", None, |ui| {
                    ui.horizontal_top(|ui| {
                        ed::uuid_field(
                            ui,
                            &mut service.uuid,
                            Some(GattNameKind::Service),
                            false,
                            FieldStyle::default()
                                .width(380.0)
                                .invalid(bad)
                                .hint("180F / 6e400001-b5a3-f393-e0a9-e50e24dcca9e"),
                        );
                        if dice_button(ui, &t("peripheral.gatt.randomUuid")).clicked() {
                            service.uuid = random_uuid128();
                        }
                    });
                    ed::issue_text(ui, uuid_issues, describe);
                });
                chars_list(ui, p, d, si, issues);
            });
    });
    ui.add_space(2.0);
    action
}

fn chars_list(ui: &mut Ui, p: &Palette, d: &mut ProfileDraft, si: usize, issues: &[Issue]) {
    let sp = format!("services.{si}");
    let count = d.services.get(si).map_or(0, |s| s.characteristics.len());
    let mut action = None;
    let mut rename: Option<(String, String)> = None;
    for ci in 0..count {
        let Some(c) = d
            .services
            .get_mut(si)
            .and_then(|s| s.characteristics.get_mut(ci))
        else {
            continue;
        };
        let cp = format!("{sp}.characteristics.{ci}");
        let uuid_issues = issues_at(issues, &format!("{cp}.uuid"));
        let prop_issues = issues_at(issues, &format!("{cp}.properties"));
        let value_issues = issues_at(issues, &format!("{cp}.initialValue"));
        egui::Frame::NONE
            .fill(p.surface_2)
            .stroke(Stroke::new(1.0, p.line))
            .corner_radius(egui::CornerRadius::same(2))
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
                    let label = format!("{} UUID", t("peripheral.gatt.characteristic"));
                    ed::labeled(ui, &label, None, |ui| {
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let old = c.uuid.clone();
                            let mut changed = ed::uuid_field(
                                ui,
                                &mut c.uuid,
                                Some(GattNameKind::Characteristic),
                                false,
                                FieldStyle::default()
                                    .width(300.0)
                                    .invalid(uuid_issues.iter().any(|i| i.is_error()))
                                    .hint("2A19 / 6e400002-…"),
                            );
                            if dice_button(ui, &t("peripheral.gatt.randomUuid")).clicked() {
                                c.uuid = random_uuid128();
                                changed = true;
                            }
                            if changed {
                                rename = Some((old, c.uuid.clone()));
                            }
                        });
                        ed::issue_text(ui, uuid_issues, describe);
                    });
                    ed::labeled(ui, &t("peripheral.gatt.properties"), None, |ui| {
                        // Check boxes in lines that break between boxes (see `check_flow`).
                        let items: Vec<_> = PERIPHERAL_PROPERTIES
                            .iter()
                            .map(|prop| (*prop, RichText::new(property_label(*prop))))
                            .collect();
                        let had = c.properties.clone();
                        crate::widgets::check_flow(
                            ui,
                            ui.available_width(),
                            12.0,
                            &items,
                            |prop| had.contains(&prop),
                            |prop, on| {
                                let mut next: Vec<PeripheralCharProperty> = PERIPHERAL_PROPERTIES
                                    .into_iter()
                                    .filter(|x| {
                                        if *x == prop {
                                            on
                                        } else {
                                            c.properties.contains(x)
                                        }
                                    })
                                    .collect();
                                std::mem::swap(&mut c.properties, &mut next);
                            },
                        );
                        ed::issue_text(ui, prop_issues, describe);
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            if ci > 0
                                && icons::icon_button(
                                    ui,
                                    Icon::ArrowUp,
                                    &t("peripheral.moveUp"),
                                    false,
                                )
                                .clicked()
                            {
                                action = Some(ListAction::Move(ci, ci as isize - 1));
                            }
                            if ci + 1 < count
                                && icons::icon_button(
                                    ui,
                                    Icon::ArrowDown,
                                    &t("peripheral.moveDown"),
                                    false,
                                )
                                .clicked()
                            {
                                action = Some(ListAction::Move(ci, ci as isize + 1));
                            }
                            if icons::icon_button(
                                ui,
                                Icon::Trash2,
                                &t("peripheral.gatt.removeCharacteristic"),
                                false,
                            )
                            .clicked()
                            {
                                action = Some(ListAction::Remove(ci));
                            }
                        });
                    });
                });
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
                    ed::labeled(ui, &t("peripheral.gatt.initialValue"), None, |ui| {
                        ed::hex_field(
                            ui,
                            &mut c.initial_value,
                            true,
                            FieldStyle::default()
                                .width(200.0)
                                .invalid(value_issues.iter().any(|i| i.is_error()))
                                .hint(&t("peripheral.gatt.emptyValue")),
                        );
                        ed::issue_text(ui, value_issues, describe);
                    });
                    ed::labeled(
                        ui,
                        &t("peripheral.gatt.description"),
                        Some(&t("peripheral.gatt.descriptionHint")),
                        |ui| {
                            let mut text = c.user_description.clone().unwrap_or_default();
                            if ed::text_field(ui, &mut text, FieldStyle::default().width(260.0))
                                .changed()
                            {
                                c.user_description = (!text.is_empty()).then_some(text);
                            }
                        },
                    );
                });
            });
    }
    if let Some((old, new)) = rename {
        rename_refs(d, &old, &new);
    }
    if let Some(service) = d.services.get_mut(si) {
        apply(service, action);
    }
    ed::issue_text(
        ui,
        issues_at(issues, &format!("{sp}.characteristics")),
        describe,
    );
    if icons::button(
        ui,
        ButtonKind::Default,
        Some(Icon::Plus),
        &t("peripheral.gatt.addCharacteristic"),
        true,
    )
    .clicked()
        && let Some(service) = d.services.get_mut(si)
    {
        service.characteristics.push(new_characteristic());
    }
}

fn apply(service: &mut PeripheralService, action: Option<ListAction>) {
    match action {
        Some(ListAction::Move(i, to)) => {
            service.characteristics = move_item(&service.characteristics, i, to);
        }
        Some(ListAction::Remove(i)) if i < service.characteristics.len() => {
            service.characteristics.remove(i);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::peripheral::edit::{ResponderDraft, new_profile};
    use ble_core::types::ResponderResponse;

    #[test]
    fn renaming_a_characteristic_follows_into_responders() {
        let mut d = new_profile("p");
        d.responders.push(ResponderDraft {
            on_write_char: "a".into(),
            r#match: None,
            notify_char: "a".into(),
            response: ResponderResponse::Echo,
            delay_ms: 0.0,
        });
        rename_refs(&mut d, "a", "b");
        assert_eq!(d.responders[0].on_write_char, "b");
        assert_eq!(d.responders[0].notify_char, "b");
        rename_refs(&mut d, "x", "y");
        assert_eq!(d.responders[0].on_write_char, "b");
    }
}
