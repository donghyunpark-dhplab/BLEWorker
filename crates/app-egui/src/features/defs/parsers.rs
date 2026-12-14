//! Parser list and editor.

use ble_core::types::Endian;
use eframe::egui::{self, Align, Layout, RichText, Sense, Stroke, Ui, vec2};

use super::fields::{self, FieldsState};
use super::preview::{self, PreviewState};
use crate::i18n::{t, t_with};
use crate::model::defs::edit::{DefsDraft, ParserDraft, VALUE_OPS, duplicate_parser, new_parser};
use crate::model::editor::issues::{Issue, issues_at};
use crate::model::editor::uuid_input::normalize_uuid_input;
use crate::names::{GattNameKind, short_uuid};
use crate::theme::Palette;
use crate::widgets;
use crate::widgets::editor::{self, Confirmed, FieldStyle};
use crate::widgets::icons::{self, ButtonKind, Icon};
use worker_ui::toolbar::{Block, toolbar};

const LIST_MIN_WIDTH: f32 = 180.0;
const LIST_MAX_WIDTH: f32 = 420.0;

fn describe(i: &Issue) -> String {
    i.describe("defs.issue")
}

#[derive(Default)]
pub struct ParsersState {
    /// What the user picked; falls back to the first parser when it no longer exists.
    picked: Option<String>,
    confirm_delete: bool,
    fields: FieldsState,
    preview: PreviewState,
}

impl ParsersState {
    /// The enum dialog (a card) is open.
    pub fn card_open(&self) -> bool {
        self.fields.enum_open()
    }
}

/// `names` resolves a characteristic UUID for the list (the saved definitions' user names).
pub fn show(
    ui: &mut Ui,
    p: &Palette,
    state: &mut ParsersState,
    defs: &mut DefsDraft,
    issues: &[Issue],
) {
    let selected_id: Option<String> = state
        .picked
        .as_ref()
        .filter(|id| defs.parsers.iter().any(|x| &x.id == *id))
        .cloned()
        .or_else(|| defs.parsers.first().map(|x| x.id.clone()));
    let index = selected_id
        .as_ref()
        .and_then(|id| defs.parsers.iter().position(|x| &x.id == id));

    egui::Panel::left("parser_list")
        .resizable(true)
        .default_size(250.0)
        .size_range(LIST_MIN_WIDTH..=LIST_MAX_WIDTH)
        .show_separator_line(false)
        .frame(egui::Frame::NONE.fill(p.surface))
        .show(ui, |ui| {
            let r = ui.max_rect();
            ui.painter()
                .vline(r.right() - 0.5, r.y_range(), Stroke::new(1.0, p.line));
            list(ui, p, state, defs, issues, selected_id.as_deref());
        });
    egui::CentralPanel::no_frame()
        .frame(egui::Frame::NONE.fill(p.bg))
        .show(ui, |ui| match index {
            Some(i) => editor_pane(ui, p, state, defs, issues, i),
            None => widgets::empty_state(
                ui,
                &t("defs.parsers.selectHint"),
                Some(&t("defs.parsers.selectHintBody")),
            ),
        });
}

fn list(
    ui: &mut Ui,
    p: &Palette,
    state: &mut ParsersState,
    defs: &mut DefsDraft,
    issues: &[Issue],
    selected_id: Option<&str>,
) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t("defs.parsers.list"))
                        .small()
                        .strong()
                        .color(p.fg_muted),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icons::button(
                        ui,
                        ButtonKind::Default,
                        Some(Icon::Plus),
                        &t("defs.parsers.add"),
                        true,
                    )
                    .clicked()
                    {
                        let n = (defs.parsers.len() + 1).to_string();
                        let np = new_parser(&t_with("defs.parsers.newName", &[("n", &n)]), "");
                        state.picked = Some(np.id.clone());
                        defs.parsers.push(np);
                    }
                });
            });
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));

    if defs.parsers.is_empty() {
        widgets::empty_state(
            ui,
            &t("defs.parsers.empty"),
            Some(&t("defs.parsers.emptyHint")),
        );
        return;
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (i, parser) in defs.parsers.iter().enumerate() {
                let errors = issues
                    .iter()
                    .filter(|x| x.path.starts_with(&format!("parsers.{i}.")) && x.is_error())
                    .count();
                let canon = normalize_uuid_input(&parser.char_uuid);
                let sub = match &canon {
                    Some(c) => {
                        crate::model::defs::uuid_display_name(c, Some(GattNameKind::Characteristic))
                            .map_or_else(|| short_uuid(c), |n| n.into_owned())
                    }
                    None if parser.char_uuid.is_empty() => "–".to_owned(),
                    None => parser.char_uuid.clone(),
                };
                let selected = selected_id == Some(parser.id.as_str());
                if list_row(ui, p, parser, &sub, errors, selected).clicked() {
                    state.picked = Some(parser.id.clone());
                }
            }
        });
}

fn list_row(
    ui: &mut Ui,
    p: &Palette,
    parser: &ParserDraft,
    sub: &str,
    errors: usize,
    selected: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 0.0, p.accent_soft);
    } else if resp.hovered() {
        painter.rect_filled(rect, 0.0, p.surface_2);
    }
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.line.gamma_multiply(0.6)),
    );
    let mut right = rect.right() - 10.0;
    if errors > 0 {
        let g = painter.layout_no_wrap(
            errors.to_string(),
            egui::TextStyle::Small.resolve(ui.style()),
            p.err,
        );
        let w = g.size().x + 12.0;
        let br = egui::Rect::from_min_size(egui::pos2(right - w, rect.top() + 6.0), vec2(w, 16.0));
        painter.rect(
            br,
            egui::CornerRadius::same(2),
            p.err.gamma_multiply(0.12),
            Stroke::new(1.0, p.err.gamma_multiply(0.5)),
            egui::StrokeKind::Inside,
        );
        painter.galley(
            egui::pos2(br.left() + 6.0, br.center().y - g.size().y / 2.0),
            g,
            p.err,
        );
        right -= w + 6.0;
    }
    let name = if parser.name.is_empty() {
        t("defs.parsers.unnamed").into_owned()
    } else {
        parser.name.clone()
    };
    let g = editor::elided(
        painter,
        &name,
        egui::TextStyle::Body.resolve(ui.style()),
        p.fg,
        right - rect.left() - 10.0,
    );
    painter.galley(egui::pos2(rect.left() + 10.0, rect.top() + 6.0), g, p.fg);
    let g = editor::elided(
        painter,
        sub,
        egui::TextStyle::Monospace.resolve(ui.style()),
        p.fg_muted,
        rect.width() - 20.0,
    );
    painter.galley(
        egui::pos2(rect.left() + 10.0, rect.top() + 25.0),
        g,
        p.fg_muted,
    );
    resp
}

fn editor_pane(
    ui: &mut Ui,
    p: &Palette,
    state: &mut ParsersState,
    defs: &mut DefsDraft,
    issues: &[Issue],
    index: usize,
) {
    let path = format!("parsers.{index}");
    let parser_issues: Vec<&Issue> = issues
        .iter()
        // The UUID's own issue is under its field (once, not here again).
        .filter(|i| i.path.starts_with(&format!("{path}.")) && i.path != format!("{path}.charUuid"))
        .collect();
    let mut duplicate = false;
    let mut delete = false;
    let ctx = ui.ctx().clone();

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let parser = &mut defs.parsers[index];
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            egui::Frame::NONE
                .fill(p.surface)
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let name_issues = issues_at(issues, &format!("{path}.name"));
                    let uuid_issues = issues_at(issues, &format!("{path}.charUuid"));
                    // SPC-1 (N1): name, UUID and endianness wrap by group on a narrow pane, and
                    // the copy and delete buttons keep the right end of a row of their own, so
                    // they never overlap the endianness box.
                    toolbar(
                        ui,
                        ("parser_head", &parser.id),
                        &[false, false, false],
                        &[false],
                        |ui, block, group| match (block, group) {
                            (Block::Left, 0) => crate::widgets::fixed_width(ui, 224.0, |ui| {
                                editor::labeled(ui, &t("defs.parsers.name"), None, |ui| {
                                    editor::text_field(
                                        ui,
                                        &mut parser.name,
                                        FieldStyle::default()
                                            .width(224.0)
                                            .invalid(name_issues.iter().any(|i| i.is_error())),
                                    );
                                    editor::issue_text(ui, name_issues.iter().copied(), describe);
                                });
                            }),
                            (Block::Left, 1) => crate::widgets::fixed_width(ui, 352.0, |ui| {
                                editor::labeled(ui, &t("defs.parsers.charUuid"), None, |ui| {
                                    editor::uuid_field(
                                        ui,
                                        &mut parser.char_uuid,
                                        Some(GattNameKind::Characteristic),
                                        false,
                                        FieldStyle::default()
                                            .width(352.0)
                                            .hint("2A19 / 6e400003-b5a3-f393-e0a9-e50e24dcca9e"),
                                    );
                                    editor::issue_text(ui, uuid_issues.iter().copied(), describe);
                                });
                            }),
                            (Block::Left, _) => {
                                editor::labeled(ui, &t("defs.parsers.endian"), None, |ui| {
                                    let items = [
                                        (Endian::Le, t("defs.parsers.endianLe").into_owned()),
                                        (Endian::Be, t("defs.parsers.endianBe").into_owned()),
                                    ];
                                    editor::select(
                                        ui,
                                        ("parser_endian", &parser.id),
                                        &mut parser.endian,
                                        &items,
                                        160.0,
                                        true,
                                    );
                                });
                            }
                            (Block::Right, _) => {
                                // Level with the fields, under the labels' line.
                                ui.vertical(|ui| {
                                    ui.add_space(
                                        ui.text_style_height(&egui::TextStyle::Small) + 2.0,
                                    );
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        duplicate = icons::icon_button_md(
                                            ui,
                                            Icon::Copy,
                                            &t("defs.parsers.duplicate"),
                                            false,
                                        )
                                        .clicked();
                                        delete = icons::icon_button_md(
                                            ui,
                                            Icon::Trash2,
                                            &t("common.delete"),
                                            false,
                                        )
                                        .clicked();
                                    });
                                });
                            }
                        },
                    );
                    let hint = if parser.ops.is_empty() {
                        t("defs.parsers.opsAll")
                    } else {
                        t("defs.parsers.opsSome")
                    };
                    editor::labeled(ui, &t("defs.parsers.ops"), Some(&hint), |ui| {
                        // Check boxes in lines that break between boxes (see `check_flow`).
                        let items: Vec<_> = VALUE_OPS
                            .iter()
                            .map(|op| (*op, RichText::new(op.as_str())))
                            .collect();
                        let selected = parser.ops.clone();
                        crate::widgets::check_flow(
                            ui,
                            ui.available_width(),
                            12.0,
                            &items,
                            |op| selected.contains(&op),
                            |op, on| {
                                if on {
                                    parser.ops.push(op);
                                } else {
                                    parser.ops.retain(|o| *o != op);
                                }
                            },
                        );
                    });
                });
            let r = ui.min_rect();
            ui.painter().hline(
                ui.max_rect().x_range(),
                r.bottom(),
                Stroke::new(1.0, p.line),
            );

            egui::Frame::NONE.fill(p.surface).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(t("defs.parsers.fields"))
                            .small()
                            .strong()
                            .color(p.fg_muted),
                    );
                });
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    editor::faint(ui, &t("defs.parsers.fieldsHint"));
                });
                ui.add_space(4.0);
                let id = parser.id.clone();
                fields::show(
                    ui,
                    p,
                    &mut state.fields,
                    &id,
                    &path,
                    &mut parser.fields,
                    issues,
                );
            });
            let r = ui.min_rect();
            ui.painter().hline(
                ui.max_rect().x_range(),
                r.bottom(),
                Stroke::new(1.0, p.line),
            );

            if !parser_issues.is_empty() {
                egui::Frame::NONE
                    .fill(p.surface)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        editor::issue_text(ui, parser_issues.iter().copied(), |i| {
                            let text = describe(i);
                            match field_number_of(&i.path) {
                                Some(n) => format!(
                                    "{}: {text}",
                                    t_with("defs.parsers.fieldN", &[("n", &n.to_string())])
                                ),
                                None => text,
                            }
                        });
                    });
                let r = ui.min_rect();
                ui.painter().hline(
                    ui.max_rect().x_range(),
                    r.bottom(),
                    Stroke::new(1.0, p.line),
                );
            }

            preview::show(ui, p, &mut state.preview, parser);
        });
    fields::dialogs(&ctx, p, &mut state.fields, &mut defs.parsers[index].fields);

    if duplicate {
        let src = &defs.parsers[index];
        let copy = duplicate_parser(
            src,
            &t_with("defs.parsers.copyName", &[("name", &src.name)]),
        );
        state.picked = Some(copy.id.clone());
        defs.parsers.insert(index + 1, copy);
    }
    if delete {
        state.confirm_delete = true;
    }
    if state.confirm_delete {
        let name = defs.parsers[index].name.clone();
        match editor::confirm_dialog(
            &ctx,
            "defs_parser_delete",
            &t("defs.parsers.deleteTitle"),
            &t_with("defs.parsers.deleteBody", &[("name", &name)]),
            &t("common.delete"),
            true,
        ) {
            Some(Confirmed::Yes) => {
                defs.parsers.remove(index);
                state.picked = None;
                state.confirm_delete = false;
            }
            Some(Confirmed::No) => state.confirm_delete = false,
            None => {}
        }
    }
}

/// `"parsers.0.fields.2.mask"` → 3 (1-based field number), `None` outside a field.
pub fn field_number_of(path: &str) -> Option<usize> {
    let mut parts = path.split('.');
    while let Some(part) = parts.next() {
        if part == "fields" {
            return parts.next()?.parse::<usize>().ok().map(|n| n + 1);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_numbers_are_one_based() {
        assert_eq!(field_number_of("parsers.0.fields.2.mask"), Some(3));
        assert_eq!(field_number_of("fields.0"), Some(1));
        assert_eq!(field_number_of("parsers.0.name"), None);
        assert_eq!(field_number_of("parsers.0.fields"), None);
    }
}
