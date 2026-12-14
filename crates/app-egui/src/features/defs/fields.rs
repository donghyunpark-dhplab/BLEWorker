//! Parser field table and the enum editor dialog.

use std::collections::BTreeMap;

use ble_core::types::{Endian, FieldType};
use eframe::egui::{self, Color32, RichText, Stroke, Ui, vec2};

use crate::i18n::t;
use crate::model::defs::edit::{
    FIELD_TYPES, FieldDraft, field_type_name, fixed_field_size, is_decimal_int, is_integer_type,
    new_field,
};
use crate::model::editor::issues::{Issue, issues_at, worst_severity};
use crate::model::macros::edit::move_item;
use crate::theme::Palette;
use crate::widgets::editor::{self, FieldStyle, NumOptions};
use crate::widgets::icons::{self, ButtonKind, Icon};
use crate::widgets::{grid_min_width, grid_widths};

/// Track list of the table (`COLS`): `(min width, fr)`; `fr = 0` is a fixed column.
const COLS: [(f32, f32); 13] = [
    (28.0, 0.0),
    (120.0, 1.4),
    (74.0, 0.0),
    (64.0, 0.0),
    (64.0, 0.0),
    (92.0, 0.0),
    (92.0, 0.0),
    (64.0, 0.0),
    (72.0, 0.0),
    (72.0, 0.0),
    (80.0, 0.0),
    (96.0, 0.7),
    (112.0, 0.0),
];
const GAP: f32 = 4.0;
const PAD: f32 = 8.0;

fn describe(i: &Issue) -> String {
    i.describe("defs.issue")
}

/// Which optional columns make sense for a field type (the others are disabled).
struct Applicable {
    length: bool,
    endian: bool,
    bits: bool,
    scale: bool,
    enumeration: bool,
    unit: bool,
}

fn applicability(t: FieldType) -> Applicable {
    let integer = is_integer_type(t);
    let fixed = fixed_field_size(t);
    Applicable {
        length: matches!(t, FieldType::Utf8 | FieldType::Hex | FieldType::Skip),
        endian: fixed.is_some_and(|n| n > 1) && t != FieldType::Bool,
        bits: integer,
        scale: integer || matches!(t, FieldType::F32 | FieldType::F64),
        enumeration: integer,
        unit: t != FieldType::Skip,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndianChoice {
    Default,
    Le,
    Be,
}

/// State kept between frames: the enum dialog.
#[derive(Default)]
pub struct FieldsState {
    enum_dialog: Option<EnumDialog>,
}

struct EnumDialog {
    field: usize,
    name: String,
    rows: Vec<(String, String)>,
}

enum RowAction {
    Move(isize),
    Duplicate,
    Remove,
}

/// `path` is the parser's issue prefix (`"parsers.0"`).
pub fn show(
    ui: &mut Ui,
    p: &Palette,
    state: &mut FieldsState,
    parser_id: &str,
    path: &str,
    fields: &mut Vec<FieldDraft>,
    issues: &[Issue],
) {
    let scroll = egui::ScrollArea::horizontal()
        .id_salt(("fields_scroll", parser_id))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let min_w = grid_min_width(&COLS) + GAP * (COLS.len() as f32 - 1.0) + 2.0 * PAD;
            let total = ui.available_width().max(min_w);
            ui.set_min_width(total);
            let widths = grid_widths(&COLS, total - 2.0 * PAD - GAP * (COLS.len() as f32 - 1.0));
            header(ui, p, &widths);
            if fields.is_empty() {
                ui.add_space(8.0);
                ui.vertical_centered(|ui| editor::faint(ui, &t("defs.parsers.noFields")));
                ui.add_space(8.0);
            }
            let mut action: Option<(usize, RowAction)> = None;
            let count = fields.len();
            for (i, field) in fields.iter_mut().enumerate() {
                if let Some(a) = row(
                    ui, p, state, parser_id, path, i, count, field, issues, &widths,
                ) {
                    action = Some((i, a));
                }
            }
            if let Some((i, a)) = action {
                match a {
                    RowAction::Move(d) => *fields = move_item(fields, i, i as isize + d),
                    RowAction::Duplicate => {
                        let copy = fields[i].clone();
                        fields.insert(i + 1, copy);
                    }
                    RowAction::Remove => {
                        fields.remove(i);
                    }
                }
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                if icons::button(
                    ui,
                    ButtonKind::Default,
                    Some(Icon::Plus),
                    &t("defs.parsers.addField"),
                    true,
                )
                .clicked()
                {
                    fields.push(new_field(""));
                }
            });
            ui.add_space(4.0);
        });
    // The table is wider than a narrow pane and scrolls sideways (this is meant).
    crate::widgets::note_sideways_viewport(ui.ctx(), scroll.inner_rect);
}

impl FieldsState {
    /// The enum dialog (a card) is open.
    pub fn enum_open(&self) -> bool {
        self.enum_dialog.is_some()
    }
}

/// The enum dialog; call once per frame after the table.
pub fn dialogs(
    ctx: &egui::Context,
    p: &Palette,
    state: &mut FieldsState,
    fields: &mut [FieldDraft],
) {
    let Some(d) = &mut state.enum_dialog else {
        return;
    };
    let mut result: Option<Option<BTreeMap<String, String>>> = None;
    let mut cancel = false;

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for (k, _) in &d.rows {
        *counts.entry(k.trim().to_owned()).or_default() += 1;
    }
    let row_error = |k: &str| -> Option<String> {
        let k = k.trim();
        if !is_decimal_int(k) {
            Some(t("defs.parsers.enumKeyInvalid").into_owned())
        } else if counts.get(k).copied().unwrap_or(0) > 1 {
            Some(t("defs.parsers.enumKeyDuplicate").into_owned())
        } else {
            None
        }
    };
    let invalid = d.rows.iter().any(|(k, _)| row_error(k).is_some());
    let title = crate::i18n::t_with("defs.parsers.enumTitle", &[("name", &d.name)]);
    let apply = t("common.apply");
    let blocked = invalid.then(|| t("defs.parsers.enumKeyInvalid"));
    let (_, answer) = editor::card(
        ctx,
        "defs_enum_dialog",
        460.0,
        &title,
        &apply,
        blocked.as_deref(),
        |ui| {
            ui.add(
                egui::Label::new(RichText::new(t("defs.parsers.enumHint")).color(p.fg_muted))
                    .wrap(),
            );
            ui.add_space(4.0);
            let mut remove = None;
            for (i, (key, label)) in d.rows.iter_mut().enumerate() {
                let err = row_error(key);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    editor::text_field(
                        ui,
                        key,
                        FieldStyle::default()
                            .width(96.0)
                            .mono()
                            .hint(&t("defs.parsers.enumKey"))
                            .invalid(err.is_some()),
                    );
                    let w = (ui.available_width() - 32.0).max(80.0);
                    editor::text_field(
                        ui,
                        label,
                        FieldStyle::default()
                            .width(w)
                            .hint(&t("defs.parsers.enumLabel")),
                    );
                    if icons::icon_button(ui, Icon::Trash2, &t("common.remove"), false).clicked() {
                        remove = Some(i);
                    }
                });
                if let Some(e) = err {
                    ui.label(RichText::new(e).small().color(p.err));
                }
            }
            if let Some(i) = remove {
                d.rows.remove(i);
            }
            ui.add_space(4.0);
            if icons::button(
                ui,
                ButtonKind::Default,
                Some(Icon::Plus),
                &t("defs.parsers.enumAdd"),
                true,
            )
            .clicked()
            {
                let used = d
                    .rows
                    .iter()
                    .filter_map(|(k, _)| k.trim().parse::<i64>().ok());
                let next = used.max().map_or(0, |m| m + 1);
                d.rows.push((next.to_string(), String::new()));
            }
        },
    );
    match answer {
        Some(worker_ui::dialog::Answer::Primary) => {
            let mut map = BTreeMap::new();
            for (k, label) in &d.rows {
                if k.trim().is_empty() && label.trim().is_empty() {
                    continue;
                }
                // `String(Number(key))`: "007" and "-0" are normalized.
                let key = k
                    .trim()
                    .parse::<i128>()
                    .map_or_else(|_| k.trim().to_owned(), |n| n.to_string());
                map.insert(key, label.clone());
            }
            result = Some((!map.is_empty()).then_some(map));
        }
        Some(worker_ui::dialog::Answer::Cancel) => cancel = true,
        None => {}
    }
    if let Some(map) = result {
        if let Some(f) = fields.get_mut(d.field) {
            f.enum_map = map;
        }
        state.enum_dialog = None;
    } else if cancel {
        state.enum_dialog = None;
    }
}

fn header(ui: &mut Ui, p: &Palette, widths: &[f32; 13]) {
    let heads = [
        "#".to_owned(),
        t("defs.parsers.colName").into_owned(),
        t("defs.parsers.colType").into_owned(),
        t("defs.parsers.colAt").into_owned(),
        t("defs.parsers.colLength").into_owned(),
        t("defs.parsers.colEndian").into_owned(),
        t("defs.parsers.colMask").into_owned(),
        t("defs.parsers.colShift").into_owned(),
        t("defs.parsers.colScale").into_owned(),
        t("defs.parsers.colOffset").into_owned(),
        t("defs.parsers.colUnit").into_owned(),
        t("defs.parsers.colEnum").into_owned(),
        String::new(),
    ];
    crate::widgets::opaque_frame(
        ui,
        p.surface_2,
        egui::Margin::symmetric(PAD as i8, 3),
        |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                for (i, (h, w)) in heads.iter().zip(widths).enumerate() {
                    ui.allocate_ui(vec2(*w, 16.0), |ui| {
                        ui.set_min_size(vec2(*w, 16.0));
                        let r = ui.add(
                            egui::Label::new(RichText::new(h).small().strong().color(p.fg_muted))
                                .truncate(),
                        );
                        // Offset and length are in bytes; the four steps of the value come in a
                        // fixed order, and "Add" is not the offset (N2).
                        let tip = match i {
                            3 => Some("defs.parsers.tipAt"),
                            4 => Some("defs.parsers.tipLength"),
                            6..=9 => Some("defs.parsers.tipMath"),
                            _ => None,
                        };
                        if let Some(key) = tip {
                            r.on_hover_text(t(key));
                        }
                    });
                }
            });
        },
    );
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
}

#[allow(clippy::too_many_arguments)]
fn row(
    ui: &mut Ui,
    p: &Palette,
    state: &mut FieldsState,
    parser_id: &str,
    path: &str,
    i: usize,
    count: usize,
    f: &mut FieldDraft,
    issues: &[Issue],
    widths: &[f32; 13],
) -> Option<RowAction> {
    let row_path = format!("{path}.fields.{i}");
    let at = |k: &str| issues_at(issues, &format!("{row_path}.{k}"));
    let bad = |k: &str| at(k).iter().any(|x| x.is_error());
    let warn = |k: &str| !at(k).is_empty() && !bad(k);
    let tip = |k: &str| -> Option<String> {
        let list = at(k);
        (!list.is_empty()).then(|| {
            list.iter()
                .map(|x| describe(x))
                .collect::<Vec<_>>()
                .join("\n")
        })
    };
    let own: Vec<&Issue> = issues
        .iter()
        .filter(|x| x.path == row_path || x.path.starts_with(&format!("{row_path}.")))
        .collect();
    let severity = worst_severity(own.iter().copied());
    let ap = applicability(f.field_type);
    let fill = editor::row_tint(
        p,
        severity == Some(crate::model::editor::issues::Severity::Error),
        false,
    )
    .unwrap_or(Color32::TRANSPARENT);
    let mut action = None;

    egui::Frame::NONE
        .fill(fill)
        .inner_margin(egui::Margin::symmetric(PAD as i8, 3))
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                let key = |c: &str| (parser_id, i, c.to_owned());
                let cell = |ui: &mut Ui, col: usize, add: &mut dyn FnMut(&mut Ui, f32)| {
                    let w = widths[col];
                    ui.allocate_ui(vec2(w, 22.0), |ui| {
                        ui.set_min_size(vec2(w, 22.0));
                        add(ui, w);
                    });
                };
                cell(ui, 0, &mut |ui, _| {
                    ui.add_space(4.0);
                    editor::faint(ui, &(i + 1).to_string());
                });
                let name_tip = tip("name");
                cell(ui, 1, &mut |ui, w| {
                    let hint = if f.field_type == FieldType::Skip {
                        t("defs.parsers.skipName")
                    } else {
                        t("defs.parsers.fieldName")
                    };
                    editor::text_field(
                        ui,
                        &mut f.name,
                        FieldStyle::default()
                            .width(w)
                            .hint(&hint)
                            .invalid(bad("name"))
                            .tooltip(name_tip.as_deref()),
                    );
                });
                cell(ui, 2, &mut |ui, w| {
                    let items: Vec<(FieldType, String)> = FIELD_TYPES
                        .iter()
                        .map(|&t| (t, field_type_name(t).to_owned()))
                        .collect();
                    editor::select(ui, key("type"), &mut f.field_type, &items, w - 8.0, true);
                });
                let num = |ui: &mut Ui,
                           col: usize,
                           c: &str,
                           v: &mut Option<f64>,
                           enabled: bool,
                           hint: &str,
                           integer: bool,
                           field: &str| {
                    let w = widths[col];
                    let tip_text = tip(field);
                    ui.allocate_ui(vec2(w, 22.0), |ui| {
                        ui.set_min_size(vec2(w, 22.0));
                        let mut style = FieldStyle::default()
                            .width(w)
                            .hint(hint)
                            .enabled(enabled)
                            .invalid(bad(field))
                            .tooltip(tip_text.as_deref());
                        if warn(field) {
                            style = style.warn(true);
                        }
                        editor::num_field(
                            ui,
                            key(c),
                            v,
                            NumOptions {
                                integer,
                                style,
                                ..NumOptions::default()
                            },
                        );
                    });
                };
                num(
                    ui,
                    3,
                    "at",
                    &mut f.at,
                    true,
                    &t("defs.parsers.auto"),
                    true,
                    "at",
                );
                let length_hint = if ap.length {
                    t("defs.parsers.rest").into_owned()
                } else {
                    String::new()
                };
                num(
                    ui,
                    4,
                    "length",
                    &mut f.length,
                    ap.length,
                    &length_hint,
                    true,
                    "length",
                );
                cell(ui, 5, &mut |ui, w| {
                    let mut choice = match f.endian {
                        None => EndianChoice::Default,
                        Some(Endian::Le) => EndianChoice::Le,
                        Some(Endian::Be) => EndianChoice::Be,
                    };
                    let items = [
                        (
                            EndianChoice::Default,
                            t("defs.parsers.endianDefault").into_owned(),
                        ),
                        (EndianChoice::Le, "LE".to_owned()),
                        (EndianChoice::Be, "BE".to_owned()),
                    ];
                    if editor::select(ui, key("endian"), &mut choice, &items, w - 8.0, ap.endian) {
                        f.endian = match choice {
                            EndianChoice::Default => None,
                            EndianChoice::Le => Some(Endian::Le),
                            EndianChoice::Be => Some(Endian::Be),
                        };
                    }
                });
                // Mask / shift stay editable while invalid (even on a non-integer type) so the
                // error can be fixed.
                let mask_on = ap.bits || bad("mask");
                let mask_hint = if ap.bits { "0xFF" } else { "" };
                num(ui, 6, "mask", &mut f.mask, mask_on, mask_hint, true, "mask");
                let shift_on = ap.bits || bad("shift");
                num(ui, 7, "shift", &mut f.shift, shift_on, "", true, "shift");
                num(
                    ui,
                    8,
                    "scale",
                    &mut f.scale,
                    ap.scale,
                    if ap.scale { "1" } else { "" },
                    false,
                    "scale",
                );
                num(
                    ui,
                    9,
                    "offset",
                    &mut f.offset,
                    ap.scale,
                    if ap.scale { "0" } else { "" },
                    false,
                    "offset",
                );
                cell(ui, 10, &mut |ui, w| {
                    let mut unit = f.unit.clone().unwrap_or_default();
                    if editor::text_field(
                        ui,
                        &mut unit,
                        FieldStyle::default().width(w).enabled(ap.unit),
                    )
                    .changed()
                    {
                        f.unit = (!unit.is_empty()).then_some(unit);
                    }
                });
                cell(ui, 11, &mut |ui, w| {
                    let count = f.enum_map.as_ref().map_or(0, BTreeMap::len);
                    let label = if count > 0 {
                        format!("{count}  {}", t("defs.parsers.enumEdit"))
                    } else {
                        t("defs.parsers.enumEdit").into_owned()
                    };
                    // An invalid map shows a warning icon, not a red button (decision ④-2); the
                    // tooltip says what is wrong.
                    let icon = bad("enumMap").then_some(Icon::TriangleAlert);
                    let resp = icons::button(ui, ButtonKind::Default, icon, &label, ap.enumeration);
                    let resp = match tip("enumMap") {
                        Some(tip) => resp.on_hover_text(tip),
                        None => resp,
                    };
                    let _ = w;
                    if resp.clicked() {
                        let mut rows: Vec<(String, String)> = f
                            .enum_map
                            .iter()
                            .flatten()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        if rows.is_empty() {
                            rows.push(("0".to_owned(), String::new()));
                        }
                        let name = if f.name.is_empty() {
                            format!("#{}", i + 1)
                        } else {
                            f.name.clone()
                        };
                        state.enum_dialog = Some(EnumDialog {
                            field: i,
                            name,
                            rows,
                        });
                    }
                });
                cell(ui, 12, &mut |ui, _| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        if icons::icon_button(ui, Icon::Trash2, &t("common.remove"), false)
                            .clicked()
                        {
                            action = Some(RowAction::Remove);
                        }
                        if icons::icon_button(
                            ui,
                            Icon::Copy,
                            &t("defs.parsers.duplicateField"),
                            false,
                        )
                        .clicked()
                        {
                            action = Some(RowAction::Duplicate);
                        }
                        if i + 1 < count
                            && icons::icon_button(
                                ui,
                                Icon::ArrowDown,
                                &t("defs.parsers.moveDown"),
                                false,
                            )
                            .clicked()
                        {
                            action = Some(RowAction::Move(1));
                        } else if i + 1 == count {
                            ui.add_space(24.0);
                        }
                        if i > 0
                            && icons::icon_button(
                                ui,
                                Icon::ArrowUp,
                                &t("defs.parsers.moveUp"),
                                false,
                            )
                            .clicked()
                        {
                            action = Some(RowAction::Move(-1));
                        }
                    });
                });
            });
        });
    let r = ui.min_rect();
    ui.painter().hline(
        r.x_range(),
        r.bottom(),
        Stroke::new(1.0, p.line.gamma_multiply(0.6)),
    );
    action
}

#[cfg(test)]
mod card_tests {
    use super::*;
    use crate::widgets::test_util::test_ctx;
    use worker_ui::test_support::run_frame;

    /// The enum values dialog is a card, and the page knows from its own state that it is open.
    #[test]
    fn the_enum_dialog_is_a_card() {
        let ctx = test_ctx();
        let p = crate::theme::current(&ctx);
        let mut state = FieldsState {
            enum_dialog: Some(EnumDialog {
                field: 0,
                name: "Mode".into(),
                rows: vec![("0".into(), "Off".into())],
            }),
        };
        assert!(state.enum_open());
        for _ in 0..3 {
            run_frame(&ctx, |ui| dialogs(ui.ctx(), &p, &mut state, &mut []));
        }
        assert!(worker_ui::card::is_open(&ctx));
        assert!(state.enum_open());
    }
}
