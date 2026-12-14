//! UUID names editor.

use ble_core::types::UuidKind;
use eframe::egui::{self, RichText, Stroke, Ui, vec2};

use crate::i18n::{t, t_with};
use crate::model::defs::edit::{DefsDraft, UUID_KINDS, kind_name, new_uuid_name};
use crate::model::editor::issues::{Issue, issues_at};
use crate::model::editor::uuid_input::normalize_uuid_input;
use crate::names::{GattNameKind, builtin_uuid_name};
use crate::theme::Palette;
use crate::widgets;
use crate::widgets::editor::{self, FieldStyle};
use crate::widgets::icons::{self, ButtonKind, Icon};

const COL_KIND: f32 = 150.0;
/// The UUID column: at least this wide, and wide enough for a full 128-bit UUID in the monospace
/// font (a wider font than the one this was sized with would cut the end of it).
const COL_UUID: f32 = 330.0;

fn uuid_col(ui: &Ui) -> f32 {
    let uuid = worker_ui::widgets::text_width(
        ui,
        "00000000-0000-0000-0000-000000000000",
        egui::TextStyle::Monospace,
    );
    COL_UUID.max(uuid + 28.0)
}
const COL_BUILTIN: f32 = 220.0;
const COL_ACTION: f32 = 36.0;
/// The name field is at least this wide.
const NAME_MIN: f32 = 120.0;

/// Whether the "built-in name" column fits beside the others: in a narrow pane (760 px) it is
/// left out, so the name field, the UUID field and the buttons stay inside the pane.
fn builtin_fits(width: f32, col_uuid: f32) -> bool {
    width >= COL_KIND + col_uuid + NAME_MIN + COL_BUILTIN + COL_ACTION + 48.0
}

fn describe(i: &Issue) -> String {
    i.describe("defs.issue")
}

fn gatt_kind(k: UuidKind) -> GattNameKind {
    match k {
        UuidKind::Service => GattNameKind::Service,
        UuidKind::Characteristic => GattNameKind::Characteristic,
        UuidKind::Descriptor => GattNameKind::Descriptor,
    }
}

#[derive(Default)]
pub struct NamesState {
    pub filter: String,
}

pub fn show(
    ui: &mut Ui,
    p: &Palette,
    state: &mut NamesState,
    defs: &mut DefsDraft,
    issues: &[Issue],
) {
    egui::Frame::NONE
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                editor::text_field(
                    ui,
                    &mut state.filter,
                    FieldStyle::default()
                        .width(256.0)
                        .hint(&t("defs.names.filter")),
                );
                let q = state.filter.trim().to_lowercase();
                let shown = defs
                    .uuid_names
                    .iter()
                    .filter(|n| matches(&q, &n.uuid, &n.name))
                    .count();
                editor::faint(
                    ui,
                    &t_with(
                        "defs.names.count",
                        &[
                            ("shown", &shown.to_string()),
                            ("total", &defs.uuid_names.len().to_string()),
                        ],
                    ),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icons::button(
                        ui,
                        ButtonKind::Default,
                        Some(Icon::Plus),
                        &t("defs.names.add"),
                        true,
                    )
                    .clicked()
                    {
                        defs.uuid_names
                            .push(new_uuid_name(UuidKind::Characteristic));
                    }
                });
            });
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));

    if defs.uuid_names.is_empty() {
        widgets::empty_state(ui, &t("defs.names.empty"), Some(&t("defs.names.emptyHint")));
        return;
    }

    let q = state.filter.trim().to_lowercase();
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
            let col_uuid = uuid_col(ui);
            let with_builtin = builtin_fits(ui.available_width(), col_uuid);
            header_row(ui, p, with_builtin, col_uuid);
            let mut remove = None;
            let mut shown = 0;
            for index in 0..defs.uuid_names.len() {
                let n = &mut defs.uuid_names[index];
                if !matches(&q, &n.uuid, &n.name) {
                    continue;
                }
                shown += 1;
                let uuid_issues = issues_at(issues, &format!("uuidNames.{index}.uuid"));
                let name_issues = issues_at(issues, &format!("uuidNames.{index}.name"));
                // What the user's row overrides: curated alias, else SIG name.
                let builtin = normalize_uuid_input(&n.uuid)
                    .and_then(|c| builtin_uuid_name(&c, Some(gatt_kind(n.kind))));
                egui::Frame::NONE
                    .inner_margin(egui::Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let items: Vec<(UuidKind, String)> = UUID_KINDS
                                .iter()
                                .map(|&k| {
                                    (
                                        k,
                                        t(&format!("defs.names.kind.{}", kind_name(k)))
                                            .into_owned(),
                                    )
                                })
                                .collect();
                            editor::select(
                                ui,
                                ("names_kind", index),
                                &mut n.kind,
                                &items,
                                COL_KIND - 10.0,
                                true,
                            );
                            ui.vertical(|ui| {
                                ui.set_width(col_uuid);
                                editor::uuid_field(
                                    ui,
                                    &mut n.uuid,
                                    None,
                                    true,
                                    FieldStyle::default()
                                        .width(col_uuid)
                                        .hint("180F / 6e400001-b5a3-f393-e0a9-e50e24dcca9e")
                                        .invalid(uuid_issues.iter().any(|i| i.is_error())),
                                );
                                editor::issue_text(ui, uuid_issues, describe);
                            });
                            let builtin_w = if with_builtin { COL_BUILTIN + 8.0 } else { 0.0 };
                            let name_w =
                                (ui.available_width() - builtin_w - COL_ACTION - 8.0).max(NAME_MIN);
                            ui.vertical(|ui| {
                                ui.set_width(name_w);
                                editor::text_field(
                                    ui,
                                    &mut n.name,
                                    FieldStyle::default()
                                        .width(name_w)
                                        .invalid(!name_issues.is_empty()),
                                );
                                editor::issue_text(ui, name_issues, describe);
                            });
                            if with_builtin {
                                ui.allocate_ui(vec2(COL_BUILTIN, 22.0), |ui| {
                                    ui.set_min_size(vec2(COL_BUILTIN, 22.0));
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(builtin.unwrap_or_default())
                                                .color(p.fg_muted),
                                        )
                                        .truncate(),
                                    );
                                });
                            }
                            if icons::icon_button(ui, Icon::Trash2, &t("common.remove"), false)
                                .clicked()
                            {
                                remove = Some(index);
                            }
                        });
                    });
                let r = ui.min_rect();
                ui.painter().hline(
                    r.x_range(),
                    r.bottom(),
                    Stroke::new(1.0, p.line.gamma_multiply(0.6)),
                );
            }
            if shown == 0 {
                ui.add_space(12.0);
                ui.vertical_centered(|ui| editor::faint(ui, &t("defs.names.noMatch")));
            }
            if let Some(i) = remove {
                defs.uuid_names.remove(i);
            }
        });
}

fn matches(q: &str, uuid: &str, name: &str) -> bool {
    q.is_empty() || uuid.to_lowercase().contains(q) || name.to_lowercase().contains(q)
}

fn header_row(ui: &mut Ui, p: &Palette, with_builtin: bool, col_uuid: f32) {
    crate::widgets::opaque_frame(ui, p.surface_2, egui::Margin::symmetric(10, 3), |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let head = |ui: &mut Ui, text: String, w: f32| {
                ui.allocate_ui(vec2(w, 18.0), |ui| {
                    ui.set_min_size(vec2(w, 18.0));
                    ui.label(RichText::new(text).small().strong().color(p.fg_muted));
                });
            };
            head(ui, t("defs.names.colKind").into_owned(), COL_KIND - 10.0);
            head(ui, "UUID".to_owned(), col_uuid);
            let builtin_w = if with_builtin { COL_BUILTIN + 8.0 } else { 0.0 };
            let name_w = (ui.available_width() - builtin_w - COL_ACTION - 8.0).max(NAME_MIN);
            head(ui, t("defs.names.colName").into_owned(), name_w);
            if with_builtin {
                head(ui, t("defs.names.colBuiltin").into_owned(), COL_BUILTIN);
            }
        });
    });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
}
