//! Detail pane of one characteristic: Read, subscription, latest value (HEX
//! dump + decoded fields), history, Write editor, descriptors.

use ble_core::types::{
    CharProperty, ConnectionInfo, DecodedField, GattCharacteristic, GattDescriptor, GattService,
    LogOp, SubscribeMode,
};
use eframe::egui::{self, Align, CornerRadius, Layout, RichText, Stroke, Ui, vec2};
use worker_ui::value::unbroken_value;
use worker_ui::widgets::FactsGrid;

use crate::features::log::detail::decoded_table;
use crate::i18n::{t, t_with};
use crate::model::Model;
use crate::model::conn::CharRuntime;
use crate::model::conn::value_input::{
    ParseValueOptions, ValueFormat, ValueParseError, format_value_as, parse_value_input,
};
use crate::model::conn::view::{
    DescriptorMeaning, can_read, can_subscribe, can_write, describe_descriptor, has, hex_to_ascii,
    printable_text, prop_key, sorted_properties,
};
use crate::model::fmt::{
    format_age, format_handle, format_hex, format_time, hex_byte_length, hex_dump, now_ms,
};
use crate::model::ui::Tab;
use crate::names::{GattNameKind, short_uuid};
use crate::theme::Palette;
use crate::widgets::icons::{self, ButtonKind, Icon};

use super::bits::{self, badge, faint, neutral_badge, section};
use super::{Action, Draft, GattPage, Req, uuid_name};

/// Bytes per dump row, the widest that fits the pane first.
const DUMP_WIDTHS: [usize; 3] = [16, 8, 4];
/// The gaps of a dump row before the bytes and before the text (`job.append` leading).
const DUMP_GAPS: f32 = 24.0;
/// The frame's inner margin on both sides, and a pixel of slack.
const DUMP_FRAME: f32 = 2.0 * 6.0 + 1.0;

/// Bytes per dump row: the most of [`DUMP_WIDTHS`] whose row (offset, bytes, text) fits
/// `room`, for a monospace character `char_w` wide. A wider row would widen the whole pane
/// (SPC-1: the hint and the link under the dump were cut at 760 px).
fn dump_width(room: f32, char_w: f32, offset_digits: usize) -> usize {
    let row = |n: usize| (offset_digits + 3 * n - 1 + n) as f32 * char_w + DUMP_GAPS + DUMP_FRAME;
    DUMP_WIDTHS
        .into_iter()
        .find(|&n| row(n) <= room)
        .unwrap_or(DUMP_WIDTHS[DUMP_WIDTHS.len() - 1])
}

pub fn input_error_text(e: &ValueParseError) -> String {
    match e {
        ValueParseError::Empty => t("gatt.inputError.empty").into_owned(),
        ValueParseError::HexChar { ch } => t_with("gatt.inputError.hexChar", &[("char", ch)]),
        ValueParseError::HexOdd => t("gatt.inputError.hexOdd").into_owned(),
        ValueParseError::DecToken { token } => {
            t_with("gatt.inputError.decToken", &[("token", token)])
        }
        ValueParseError::DecRange { token } => {
            t_with("gatt.inputError.decRange", &[("token", token)])
        }
        ValueParseError::Escape { seq } => t_with("gatt.inputError.escape", &[("seq", seq)]),
        ValueParseError::TooLong { length, max } => t_with(
            "gatt.inputError.tooLong",
            &[("length", &length.to_string()), ("max", &max.to_string())],
        ),
    }
}

/// Decoded fields of the latest value: with the current definitions once they are loaded (so a
/// parser edited meanwhile applies), else as the core decoded the log entry.
fn decoded(model: &Model, chr: &GattCharacteristic, rt: &CharRuntime) -> Option<Vec<DecodedField>> {
    if !model.defs.loaded() {
        return rt.decoded.clone();
    }
    let bytes = ble_core::hex::decode(rt.value.as_deref()?).ok()?;
    crate::model::defs::decode_value(&chr.uuid, rt.op?, &bytes)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn show(
    ui: &mut Ui,
    p: &Palette,
    page: &mut GattPage,
    model: &Model,
    info: &ConnectionInfo,
    service: &GattService,
    chr: &GattCharacteristic,
    actions: &mut Vec<Action>,
) {
    let address = &info.address;
    let rt = model.conn.runtime(address, chr.handle);
    egui::ScrollArea::vertical()
        .id_salt(("gatt_detail", address, chr.handle))
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            header(ui, p, service, chr, actions);

            if can_read(chr) || can_subscribe(chr) {
                section(ui, p, &t("gatt.latestValue"), |ui| {
                    ui.horizontal(|ui| {
                        if can_read(chr) {
                            let busy =
                                page.busy(address, |r| *r == Req::Read { handle: chr.handle });
                            let label = if busy {
                                t("common.loading")
                            } else {
                                t("gatt.read")
                            };
                            let icon = if busy {
                                Icon::LoaderCircle
                            } else {
                                Icon::BookOpen
                            };
                            if icons::button(ui, ButtonKind::Default, Some(icon), &label, !busy)
                                .clicked()
                            {
                                actions.push(Action::Run(
                                    address.clone(),
                                    Req::Read { handle: chr.handle },
                                ));
                            }
                        }
                        if can_subscribe(chr) {
                            subscribe_control(ui, p, page, model, address, chr, actions);
                        }
                        if let Some(v) = rt.and_then(|r| r.value.as_deref())
                            && icons::icon_button(ui, Icon::Copy, &t("gatt.copyHex"), false)
                                .clicked()
                        {
                            actions.push(Action::Copy(format_hex(v, None)));
                        }
                    });
                    ui.add_space(4.0);
                    value_view(ui, p, model, chr, rt);
                    history(ui, p, page, rt);
                    if let Some(e) = rt.and_then(|r| r.last_error.as_ref()) {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "{} ({}, {}): {}",
                                    t("gatt.lastError"),
                                    e.op.as_str(),
                                    format_time(e.ts_ms),
                                    e.message
                                ))
                                .small()
                                .color(p.err),
                            )
                            .wrap(),
                        );
                    }
                });
            }

            if can_write(chr) {
                section(ui, p, &t("gatt.write"), |ui| {
                    write_editor(ui, p, page, info, chr, rt, actions);
                });
            }

            if !can_read(chr)
                && !can_subscribe(chr)
                && let Some(e) = rt.and_then(|r| r.last_error.as_ref())
            {
                egui::Frame::NONE
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} ({}): {}",
                                t("gatt.lastError"),
                                e.op.as_str(),
                                e.message
                            ))
                            .small()
                            .color(p.err),
                        );
                    });
            }

            section(ui, p, &t("gatt.descriptors"), |ui| {
                if chr.descriptors.is_empty() {
                    faint(ui, p, t("gatt.noDescriptors"));
                }
                for d in &chr.descriptors {
                    descriptor_row(ui, p, page, model, address, chr, d, actions);
                }
            });

            egui::Frame::NONE
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(t("gatt.parserHint"))
                                .small()
                                .color(p.fg_faint),
                        );
                        if ui
                            .add(
                                egui::Label::new(
                                    RichText::new(t("gatt.openDefs")).small().color(p.accent),
                                )
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            actions.push(Action::Goto(Tab::Defs));
                        }
                    });
                });
        });
}

fn header(
    ui: &mut Ui,
    p: &Palette,
    service: &GattService,
    chr: &GattCharacteristic,
    actions: &mut Vec<Action>,
) {
    let name = uuid_name(&chr.uuid, GattNameKind::Characteristic)
        .or_else(|| chr.user_description.clone())
        .unwrap_or_else(|| super::unnamed(&chr.uuid, GattNameKind::Characteristic));
    let service_name = uuid_name(&service.uuid, GattNameKind::Service)
        .unwrap_or_else(|| super::unnamed(&service.uuid, GattNameKind::Service));
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            if name.is_empty() {
                // An unnamed standard UUID (N5): its number is the heading.
                ui.label(
                    RichText::new(short_uuid(&chr.uuid))
                        .heading()
                        .monospace()
                        .color(p.fg),
                );
            } else {
                ui.label(RichText::new(&name).heading().strong().color(p.fg));
            }
            if let Some(d) = chr.user_description.as_deref().filter(|d| *d != name) {
                ui.label(RichText::new(format!("“{d}”")).color(p.fg_muted));
            }
            ui.add_space(4.0);
            // FRM-7: read-only values in one grid, so they all start on one line.
            let names = [
                t("gatt.uuid"),
                t("gatt.handle"),
                t("gatt.service"),
                t("gatt.properties"),
            ];
            let names: Vec<&str> = names.iter().map(|n| n.as_ref()).collect();
            let name_w = FactsGrid::name_width_for(ui, &names);
            let value_w = (ui.available_width() - name_w - ui.spacing().item_spacing.x).floor();
            let grid = FactsGrid::new(name_w, value_w);
            grid.row(ui, names[0], |ui| {
                ui.horizontal(|ui| {
                    let copy_w = ui.spacing().interact_size.x + ui.spacing().item_spacing.x;
                    let room = (ui.available_width() - copy_w).max(40.0);
                    ui.allocate_ui(vec2(room, ui.spacing().interact_size.y), |ui| {
                        unbroken_value(ui, RichText::new(&chr.uuid).monospace().strong());
                    });
                    if icons::icon_button(ui, Icon::Copy, &t("gatt.copyUuid"), false).clicked() {
                        actions.push(Action::Copy(chr.uuid.clone()));
                    }
                });
            });
            grid.row(ui, names[1], |ui| {
                unbroken_value(
                    ui,
                    RichText::new(format_handle(chr.handle))
                        .monospace()
                        .strong(),
                )
            });
            grid.text_row(
                ui,
                names[2],
                &if service_name.is_empty() {
                    short_uuid(&service.uuid)
                } else {
                    format!("{} · {}", service_name, short_uuid(&service.uuid))
                },
            );
            grid.row(ui, names[3], |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for prop in sorted_properties(&chr.properties) {
                        neutral_badge(ui, p, &t(&prop_key(prop)));
                    }
                });
            });
        });
    let y = ui.cursor().top();
    ui.painter()
        .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, p.line));
}

fn subscribe_control(
    ui: &mut Ui,
    p: &Palette,
    page: &GattPage,
    model: &Model,
    address: &str,
    chr: &GattCharacteristic,
    actions: &mut Vec<Action>,
) {
    let busy = page.ops.iter().find_map(|o| match o.req {
        Req::Subscribe { handle, mode } if o.address == address && handle == chr.handle => {
            Some(mode)
        }
        _ => None,
    });
    let mode = model.conn.subscription(address, chr.handle);
    let enabled = busy.is_none();
    let items = [
        (
            SubscribeMode::None,
            t("gatt.subMode.none").into_owned(),
            enabled,
        ),
        (
            SubscribeMode::Notify,
            t("gatt.subMode.notify").into_owned(),
            enabled && has(chr, CharProperty::Notify),
        ),
        (
            SubscribeMode::Indicate,
            t("gatt.subMode.indicate").into_owned(),
            enabled && has(chr, CharProperty::Indicate),
        ),
    ];
    if let Some(m) = bits::segmented(
        ui,
        ("gatt_sub_mode", address, chr.handle),
        busy.unwrap_or(mode),
        &items,
    ) {
        actions.push(Action::Run(
            address.to_owned(),
            Req::Subscribe {
                handle: chr.handle,
                mode: m,
            },
        ));
    }
    if busy.is_some() {
        faint(ui, p, t("common.loading"));
    }
}

fn value_view(
    ui: &mut Ui,
    p: &Palette,
    model: &Model,
    chr: &GattCharacteristic,
    rt: Option<&CharRuntime>,
) {
    let Some((rt, value, ts)) = rt.and_then(|r| Some((r, r.value.as_deref()?, r.ts_ms?))) else {
        faint(ui, p, t("gatt.noValue"));
        return;
    };
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if let Some(op) = rt.op {
            let color = match op {
                LogOp::Read => p.info,
                LogOp::Notify | LogOp::Indicate => p.rx,
                _ => p.fg_muted,
            };
            badge(ui, op.as_str(), color);
        }
        ui.label(RichText::new(format_time(ts)).monospace().color(p.fg_muted));
        // How long ago, in words (N5): the clock time alone does not say if the value is fresh.
        let ago = t_with("scan.detail.ago", &[("age", &format_age(ts, now_ms()))]);
        ui.label(RichText::new(ago).small().color(p.fg_faint));
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(1));
        // TBR-1: the size and the count are one group. A wrapping row cannot know a nested
        // group's width, so measure it and start a new line when it does not fit: the count is
        // never alone on a line, and the group never runs past the pane.
        let bytes = RichText::new(format!(
            "{}  ·",
            t_with(
                "gatt.bytes",
                &[("count", &hex_byte_length(value).to_string())],
            )
        ))
        .monospace()
        .color(p.fg_muted);
        let count = RichText::new(t_with(
            "gatt.valueCount",
            &[("count", &rt.count.to_string())],
        ))
        .small()
        .color(p.fg_muted);
        let width = |text: &RichText| {
            egui::WidgetText::from(text.clone())
                .into_galley(
                    ui,
                    Some(egui::TextWrapMode::Extend),
                    f32::INFINITY,
                    egui::TextStyle::Body,
                )
                .size()
                .x
        };
        // The " · " before the group is drawn only when the group stays on this line, so no
        // line ends with a separator.
        let sep = RichText::new("·").monospace().color(p.fg_muted);
        let group_w = width(&bytes) + 6.0 + width(&count);
        if width(&sep) + 6.0 + group_w > ui.available_size_before_wrap().x {
            ui.end_row();
        } else {
            ui.label(sep);
        }
        ui.label(bytes);
        ui.label(count).on_hover_text(t("gatt.valueCountHint"));
    });

    let char_w = {
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        ui.fonts_mut(|f| f.glyph_width(&font, '0'))
    };
    let digits = hex_byte_length(value).saturating_sub(1);
    let digits = format!("{digits:x}").len().max(4);
    let width = dump_width(ui.available_width(), char_w, digits);
    let rows = hex_dump(value, width);
    egui::Frame::NONE
        .fill(p.surface_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            if rows.is_empty() {
                ui.label(RichText::new("–").monospace().color(p.fg_faint));
            }
            let font = egui::TextStyle::Monospace.resolve(ui.style());
            for r in &rows {
                let mut job = egui::text::LayoutJob::default();
                let fmt = |c| egui::TextFormat::simple(font.clone(), c);
                job.append(&r.offset_text, 0.0, fmt(p.fg_faint));
                job.append(&r.bytes_padded(width), 12.0, fmt(p.fg));
                job.append(&r.ascii, 12.0, fmt(p.fg_muted));
                ui.add(egui::Label::new(job).extend().selectable(true));
            }
            if let Some(text) = printable_text(value).filter(|s| *s != hex_to_ascii(value)) {
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("UTF-8").small().color(p.fg_faint));
                    ui.add(
                        egui::Label::new(RichText::new(text).color(p.fg_muted))
                            .wrap()
                            .selectable(true),
                    );
                });
            }
        });
    match decoded(model, chr, rt).filter(|d| !d.is_empty()) {
        Some(fields) => {
            egui::Frame::NONE
                .stroke(Stroke::new(1.0, p.line))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    decoded_table(ui, p, &fields);
                });
        }
        None => {
            ui.add(
                egui::Label::new(RichText::new(t("gatt.noParser")).small().color(p.fg_faint))
                    .wrap(),
            );
        }
    }
}

fn history(ui: &mut Ui, p: &Palette, page: &mut GattPage, rt: Option<&CharRuntime>) {
    let Some(rt) = rt.filter(|r| r.history.len() >= 2) else {
        return;
    };
    ui.add_space(4.0);
    let arrow = if page.history_open { "▾" } else { "▸" };
    let label = format!(
        "{arrow} {}",
        t_with("gatt.history", &[("count", &rt.history.len().to_string())])
    );
    if ui
        .add(
            egui::Button::new(worker_ui::widgets::button_text(ui, label).color(p.fg_muted))
                .frame(false),
        )
        .on_hover_text(t("gatt.historyHint"))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        page.history_open = !page.history_open;
    }
    if !page.history_open {
        return;
    }
    egui::Frame::NONE
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical()
                .id_salt("gatt_history")
                .max_height(190.0)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    for h in rt.history.iter().rev() {
                        let mut job = egui::text::LayoutJob::default();
                        let font = egui::TextStyle::Monospace.resolve(ui.style());
                        let fmt = |c| egui::TextFormat::simple(font.clone(), c);
                        let op_color = if h.op == LogOp::Read { p.info } else { p.rx };
                        job.append(&format_time(h.ts_ms), 0.0, fmt(p.fg_faint));
                        job.append(&format!("{:<9}", h.op.as_str()), 8.0, fmt(op_color));
                        let v = format_hex(&h.value, Some(32));
                        job.append(if v.is_empty() { "–" } else { &v }, 4.0, fmt(p.fg));
                        ui.add(egui::Label::new(job).truncate());
                    }
                });
        });
}

fn write_editor(
    ui: &mut Ui,
    p: &Palette,
    page: &mut GattPage,
    info: &ConnectionInfo,
    chr: &GattCharacteristic,
    rt: Option<&CharRuntime>,
    actions: &mut Vec<Action>,
) {
    let address = &info.address;
    let has_wr = has(chr, CharProperty::Write);
    let has_wnr = has(chr, CharProperty::WriteWithoutResponse);
    let busy = page.busy(
        address,
        |r| matches!(r, Req::Write { handle, .. } if *handle == chr.handle),
    );
    let draft = page
        .drafts
        .entry((address.clone(), chr.handle))
        .or_insert_with(|| Draft {
            format: ValueFormat::Hex,
            text: String::new(),
            with_response: has_wr,
        });
    let with_response = if has_wr && has_wnr {
        draft.with_response
    } else {
        has_wr
    };
    let parsed = parse_value_input(&draft.text, draft.format, ParseValueOptions::default());
    let latest = rt.and_then(|r| r.value.clone());

    // The format choice, the "with response" check box and the "load latest" button: on one
    // line when they fit the pane, otherwise the format choice has a line of its own (it
    // is a drop-down in a pane too narrow even for that).
    let items: Vec<_> = ValueFormat::ALL
        .iter()
        .map(|&f| (f, t(&format!("gatt.format.{}", f.id())).into_owned(), true))
        .collect();
    // (With both kinds of write the check box says "with response"; with one kind, a faint
    // text names the kind.)
    let mode_key = if with_response || (has_wr && has_wnr) {
        "gatt.withResponse"
    } else {
        "gatt.withoutResponse"
    };
    let one_line = {
        let widest = items
            .iter()
            .map(|(_, l, _)| worker_ui::widgets::text_width(ui, l, egui::TextStyle::Body))
            .fold(0.0, f32::max);
        let seg = items.len() as f32 * (widest + 32.0);
        let mode = worker_ui::widgets::text_width(ui, &t(mode_key), egui::TextStyle::Body) + 40.0;
        seg + 6.0 + mode + 36.0 <= ui.available_width()
    };
    let format_row = |ui: &mut Ui, draft: &mut Draft| {
        if let Some(f) = bits::segmented(
            ui,
            ("gatt_write_format", address, chr.handle),
            draft.format,
            &items,
        ) {
            if let Ok(v) = &parsed {
                draft.text = format_value_as(&v.hex, f);
            }
            draft.format = f;
        }
    };
    let mode_row = |ui: &mut Ui, draft: &mut Draft| {
        if has_wr && has_wnr {
            worker_ui::widgets::checkbox(
                ui,
                &mut draft.with_response,
                RichText::new(t("gatt.withResponse")),
            );
        } else {
            faint(ui, p, t(mode_key));
        }
        if let Some(v) = &latest {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icons::icon_button(ui, Icon::Download, &t("gatt.loadLatest"), false).clicked() {
                    draft.text = format_value_as(v, draft.format);
                }
            });
        }
    };
    if one_line {
        ui.horizontal(|ui| {
            format_row(ui, &mut *draft);
            ui.add_space(6.0);
            mode_row(ui, &mut *draft);
        });
    } else {
        format_row(ui, &mut *draft);
        ui.horizontal(|ui| mode_row(ui, &mut *draft));
    }
    // The parse result after a format switch / "load latest".
    let parsed = parse_value_input(&draft.text, draft.format, ParseValueOptions::default());

    let mut submit = false;
    let invalid = !draft.text.is_empty() && parsed.is_err();
    ui.horizontal(|ui| {
        let label = if busy {
            t("common.loading")
        } else {
            t("gatt.write")
        };
        // The button is placed first, at the right; the field takes what is left.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let icon = if busy { Icon::LoaderCircle } else { Icon::Send };
            let send = icons::button(
                ui,
                ButtonKind::Primary,
                Some(icon),
                &label,
                parsed.is_ok() && !busy,
            );
            let reason = parsed.is_err().then(|| t("gatt.blocked_fixValue"));
            if crate::widgets::why_disabled(send, reason.as_deref()).clicked() {
                submit = true;
            }
            let edit = egui::TextEdit::singleline(&mut draft.text)
                .font(egui::TextStyle::Monospace)
                .hint_text(t(&format!("gatt.writePlaceholder.{}", draft.format.id())))
                .desired_width(ui.available_width());
            let resp = ui.add(worker_ui::widgets::text_edit(ui, edit, invalid));
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
                resp.request_focus();
            }
        });
    });
    if submit
        && !busy
        && let Ok(v) = &parsed
    {
        actions.push(Action::Run(
            address.clone(),
            Req::Write {
                handle: chr.handle,
                value: v.hex.clone(),
                with_response,
            },
        ));
    }

    ui.horizontal_wrapped(|ui| {
        match &parsed {
            Err(e) if !draft.text.is_empty() => {
                ui.label(RichText::new(input_error_text(e)).small().color(p.err));
            }
            Ok(v) => {
                ui.label(
                    RichText::new(format!(
                        "{} · {}",
                        t_with("gatt.bytes", &[("count", &v.length.to_string())]),
                        format_hex(&v.hex, Some(24))
                    ))
                    .monospace()
                    .color(p.fg_faint),
                );
            }
            Err(_) => {
                ui.label(
                    RichText::new(t(&format!("gatt.formatHint.{}", draft.format.id())))
                        .small()
                        .color(p.fg_faint),
                );
            }
        }
        if let (Ok(v), Some(mtu)) = (&parsed, info.mtu)
            && v.length > usize::from(mtu).saturating_sub(3)
        {
            let max = usize::from(mtu).saturating_sub(3).to_string();
            let key = if with_response {
                "gatt.exceedsMtuWithResponse"
            } else {
                "gatt.exceedsMtu"
            };
            ui.label(
                RichText::new(t_with(key, &[("max", &max)]))
                    .small()
                    .color(p.warn),
            );
        }
    });

    if let Some(w) = rt.and_then(|r| r.last_write.as_ref()) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new(t("gatt.lastWrite")).small().color(p.fg_muted));
            ui.label(
                RichText::new(format_time(w.ts_ms))
                    .monospace()
                    .color(p.fg_faint),
            );
            let v = format_hex(&w.value, Some(24));
            ui.label(
                RichText::new(if v.is_empty() { "–".to_owned() } else { v })
                    .monospace()
                    .color(p.tx),
            );
            match w.ok {
                None => neutral_badge(ui, p, &t("gatt.writePending")),
                Some(true) => badge(ui, &t("gatt.writeOk"), p.ok),
                Some(false) => badge(ui, &t("gatt.writeFailedShort"), p.err),
            };
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn descriptor_row(
    ui: &mut Ui,
    p: &Palette,
    page: &mut GattPage,
    model: &Model,
    address: &str,
    chr: &GattCharacteristic,
    d: &GattDescriptor,
    actions: &mut Vec<Action>,
) {
    let key = (address.to_owned(), d.handle);
    let value = model.conn.desc_value(address, d.handle);
    let reading = page.busy(
        address,
        |r| matches!(r, Req::DescRead { desc, .. } if *desc == d.handle),
    );
    let writing = page.busy(
        address,
        |r| matches!(r, Req::DescWrite { desc, .. } if *desc == d.handle),
    );
    let editing = page.desc_edit.contains_key(&key);
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        // The buttons are placed first, at the right; the name takes what is left and is cut
        // with "…" (the whole name in its tooltip), so the buttons keep their place.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // Small icon button, pressed while editing.
            if icons::icon_button(ui, Icon::PenLine, &t("gatt.writeDescriptor"), editing).clicked()
            {
                if editing {
                    page.desc_edit.remove(&key);
                } else {
                    page.desc_edit.insert(key.clone(), String::new());
                }
            }
            let label = if reading {
                t("common.loading")
            } else {
                t("gatt.read")
            };
            let icon = if reading {
                Icon::LoaderCircle
            } else {
                Icon::BookOpen
            };
            if icons::button(ui, ButtonKind::Default, Some(icon), &label, !reading).clicked() {
                actions.push(Action::Run(
                    address.to_owned(),
                    Req::DescRead {
                        char_handle: chr.handle,
                        desc: d.handle,
                    },
                ));
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let name = uuid_name(&d.uuid, GattNameKind::Descriptor)
                        .unwrap_or_else(|| super::unnamed(&d.uuid, GattNameKind::Descriptor));
                    if !name.is_empty() {
                        ui.add(egui::Label::new(RichText::new(&name).color(p.fg)).truncate())
                            .on_hover_text(&name);
                    }
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{} · {}",
                                short_uuid(&d.uuid),
                                format_handle(d.handle)
                            ))
                            .monospace()
                            .color(p.fg_faint),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&d.uuid);
                });
            });
        });
    });
    if let Some(v) = value {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let hex = format_hex(&v.value, None);
            ui.add(
                egui::Label::new(
                    RichText::new(if hex.is_empty() {
                        "–".to_owned()
                    } else {
                        hex
                    })
                    .monospace()
                    .color(p.fg),
                )
                .selectable(true),
            );
            match describe_descriptor(&d.uuid, &v.value) {
                Some(DescriptorMeaning::Cccd { notify, indicate }) => {
                    let on_off = |b: bool| if b { t("common.on") } else { t("common.off") };
                    ui.label(
                        RichText::new(t_with(
                            "gatt.cccdState",
                            &[("notify", &on_off(notify)), ("indicate", &on_off(indicate))],
                        ))
                        .color(p.fg_muted),
                    );
                }
                Some(DescriptorMeaning::Text(s)) => {
                    ui.label(RichText::new(format!("“{s}”")).color(p.fg_muted));
                }
                None => {}
            }
            ui.label(
                RichText::new(format_time(v.ts_ms))
                    .monospace()
                    .color(p.fg_faint),
            );
        });
    }
    if let Some(text) = page.desc_edit.get_mut(&key) {
        let opts = ParseValueOptions {
            allow_empty: true,
            ..Default::default()
        };
        let parsed = parse_value_input(text, ValueFormat::Hex, opts);
        let mut submit = false;
        let invalid = !text.is_empty() && parsed.is_err();
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(text)
                .font(egui::TextStyle::Monospace)
                .hint_text(t("gatt.writePlaceholder.hex"))
                .desired_width((ui.available_width() - 80.0).max(100.0));
            let resp = ui.add(worker_ui::widgets::text_edit(ui, edit, invalid));
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            let label = if writing {
                t("common.loading")
            } else {
                t("gatt.write")
            };
            let icon = if writing {
                Icon::LoaderCircle
            } else {
                Icon::Send
            };
            let send = icons::button(
                ui,
                ButtonKind::Primary,
                Some(icon),
                &label,
                parsed.is_ok() && !writing,
            );
            let reason = parsed.is_err().then(|| t("gatt.blocked_fixValue"));
            if crate::widgets::why_disabled(send, reason.as_deref()).clicked() {
                submit = true;
            }
        });
        match &parsed {
            Err(e) if !text.is_empty() => {
                ui.label(RichText::new(input_error_text(e)).small().color(p.err));
            }
            Ok(v) if submit && !writing => actions.push(Action::Run(
                address.to_owned(),
                Req::DescWrite {
                    char_handle: chr.handle,
                    desc: d.handle,
                    value: v.hex.clone(),
                },
            )),
            _ => {}
        }
    }
    ui.add_space(2.0);
    let y = ui.cursor().top();
    ui.painter().hline(
        ui.max_rect().x_range(),
        y,
        Stroke::new(1.0, p.line.gamma_multiply(0.5)),
    );
    ui.add_space(2.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// TBR-1, SPC-1: in a narrow pane the value header wraps by groups: nothing runs past the
    /// pane, the byte size and the value count stay on one line together, and no line ends with
    /// a separator.
    #[test]
    fn the_value_header_wraps_by_groups_in_a_narrow_pane() {
        let ctx = crate::widgets::test_util::test_ctx();
        let p = crate::theme::palette(crate::model::ui::ResolvedTheme::Light);
        let model = Model::default();
        let chr = GattCharacteristic {
            uuid: "00002a24-0000-1000-8000-00805f9b34fb".into(),
            handle: 0x000c,
            properties: Vec::new(),
            descriptors: Vec::new(),
            user_description: None,
        };
        let rt = CharRuntime {
            value: Some("53494D2D35333031".into()),
            ts_ms: Some(1_765_000_000_000.0),
            op: Some(LogOp::Read),
            count: 1,
            ..CharRuntime::default()
        };
        let counts: Vec<String> = crate::i18n::Locale::ALL
            .iter()
            .map(|l| {
                crate::i18n::interpolate(
                    &crate::i18n::t_in(*l, "gatt.valueCount_one"),
                    &[("count", "1")],
                )
            })
            .collect();
        for width in [150.0, 200.0, 240.0, 280.0, 400.0] {
            let mut pane = egui::Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let r = ui.allocate_ui(vec2(width, 400.0), |ui| {
                    ui.set_width(width);
                    value_view(ui, &p, &model, &chr, Some(&rt));
                });
                pane = egui::Rect::from_min_size(r.response.rect.min, vec2(width, 400.0));
            });
            out.textures_delta.clear();
            let mut bytes_top = None;
            let mut count_top = None;
            let mut sep_top = None;
            crate::widgets::test_util::for_each_text(&out, &mut |t| {
                let r = t.galley.rect.translate(t.pos.to_vec2());
                let text = t.galley.text();
                if text == "·" {
                    sep_top = Some(r.top());
                }
                assert!(
                    !(text.contains(':') && text.ends_with('·')),
                    "the time ends with a separator: {text:?}"
                );
                if text.ends_with("  ·") && !text.contains(':') {
                    bytes_top = Some(r.top());
                }
                if counts.iter().any(|c| c == text) {
                    count_top = Some(r.top());
                    assert!(r.right() <= pane.right() + 0.5, "count at {r:?} in {width}");
                }
            });
            let (b, c) = (bytes_top.expect("size"), count_top.expect("count"));
            assert!((b - c).abs() < 6.0, "size at {b}, count at {c} in {width}");
            // A separator before the group is on the group's line, never at the end of the last.
            if let Some(sep) = sep_top {
                assert!(
                    (sep - b).abs() < 6.0,
                    "separator at {sep}, size at {b} in {width}"
                );
            }
        }
    }

    /// SPC-1: a dump row never needs more room than the pane has (16, 8 or 4 bytes a row); a
    /// row of 4 is the least, even when that does not fit.
    #[test]
    fn dump_rows_fit_the_pane() {
        let row = |n: usize| (4 + 4 * n - 1) as f32 * 7.5 + 24.0 + 13.0;
        assert_eq!(dump_width(row(16), 7.5, 4), 16);
        assert_eq!(dump_width(row(16) - 1.0, 7.5, 4), 8);
        assert_eq!(dump_width(row(8) - 1.0, 7.5, 4), 4);
        assert_eq!(dump_width(10.0, 7.5, 4), 4);
    }
}
