//! Detail pane for the selected log entry: metadata, HEX dump with
//! offsets + ASCII (8 or 16 bytes per row), decoded fields, copy menu.

use ble_core::types::{DecodedField, LogDir, LogEntry};
use eframe::egui::{self, Align, CornerRadius, FontId, Layout, RichText, Stroke, Ui, vec2};

use crate::i18n::{t, t_with};
use crate::model::defs::uuid_display_name;
use crate::model::fmt::{
    format_date_time, format_duration, format_handle, format_hex, hex_byte_length, hex_dump,
    hex_dump_text,
};
use crate::names::GattNameKind;
use crate::theme::{Palette, Tone};
use crate::widgets::{self, icons};

use super::{dir_key, role_key};

/// What the pane asks the dock to do.
pub enum DetailAction {
    Close,
    /// Copy this text to the clipboard.
    Copy(String),
}

fn dir_tone(dir: LogDir) -> Tone {
    match dir {
        LogDir::Tx => Tone::Warn,
        LogDir::Rx => Tone::Accent,
        LogDir::Info => Tone::Neutral,
        LogDir::Error => Tone::Err,
    }
}

/// Small coloured label (`Badge`): tinted fill, 18 px high, centred in the row.
fn badge(ui: &mut Ui, text: &str, color: egui::Color32) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(11.0), color);
    let size = vec2(galley.size().x + 10.0, 18.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(2),
        color.gamma_multiply(0.14),
        Stroke::new(1.0, color.gamma_multiply(0.45)),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.center() - galley.size() / 2.0, galley, color);
}

fn dir_color(p: &Palette, dir: LogDir) -> egui::Color32 {
    match dir {
        LogDir::Tx => p.tx,
        LogDir::Rx => p.rx,
        _ => p.tone(dir_tone(dir)),
    }
}

/// `hex` if the value is valid HEX.
fn valid_hex(e: &LogEntry) -> Option<&str> {
    e.value.as_deref().filter(|v| ble_core::hex::is_valid(v))
}

/// Draws the pane. `dump_width` is the bytes-per-row choice (8 / 16), kept by the dock.
pub fn show(
    ui: &mut Ui,
    p: &Palette,
    e: &LogEntry,
    dump_width: &mut usize,
) -> Option<DetailAction> {
    let mut action = None;
    let hex = valid_hex(e);
    let rect = ui.available_rect_before_wrap();
    ui.painter().rect_filled(rect, 0.0, p.surface);

    // Header: #seq, direction badge, op · copy menu, close.
    egui::Frame::NONE
        .fill(p.surface_2)
        .inner_margin(egui::Margin::symmetric(10, 0))
        .show(ui, |ui| {
            ui.set_height(32.0);
            ui.set_width(ui.available_width());
            ui.horizontal_centered(|ui| {
                ui.label(
                    RichText::new(format!("#{}", e.seq))
                        .font(FontId::monospace(12.0))
                        .color(p.fg),
                );
                badge(ui, &t(dir_key(e.dir)), dir_color(p, e.dir));
                ui.label(
                    RichText::new(e.op.as_str())
                        .font(FontId::monospace(12.0))
                        .color(p.fg),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icons::icon_button(ui, icons::Icon::X, &t("log.detail.close"), false)
                        .clicked()
                    {
                        action = Some(DetailAction::Close);
                    }
                    let copy = icons::icon_button(ui, icons::Icon::Copy, &t("common.copy"), false);
                    egui::Popup::menu(&copy)
                        .align(egui::RectAlign::BOTTOM_END)
                        .show(|ui| {
                            ui.set_min_width(160.0);
                            if let Some(h) = hex {
                                if ui.button(t("log.detail.copyHex")).clicked() {
                                    action = Some(DetailAction::Copy(format_hex(h, None)));
                                }
                                if ui.button(t("log.detail.copyDump")).clicked() {
                                    action = Some(DetailAction::Copy(hex_dump_text(h, 16)));
                                }
                            }
                            if ui.button(t("log.detail.copyText")).clicked() {
                                action = Some(DetailAction::Copy(ble_core::export::txt_line(e)));
                            }
                            if ui.button(t("log.detail.copyJson")).clicked() {
                                match ble_core::export::jsonl_line(e) {
                                    Ok(line) => action = Some(DetailAction::Copy(line)),
                                    Err(err) => tracing::warn!("log entry to JSON failed: {err}"),
                                }
                            }
                        });
                });
            });
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));

    egui::ScrollArea::vertical()
        .id_salt("log_detail")
        .auto_shrink(false)
        .show(ui, |ui| {
            egui::Frame::NONE
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| body(ui, p, e, hex, dump_width));
        });
    action
}

fn body(ui: &mut Ui, p: &Palette, e: &LogEntry, hex: Option<&str>, dump_width: &mut usize) {
    let small = 12.0;
    let mono = FontId::monospace(11.5);
    egui::Grid::new("log_detail_meta")
        .num_columns(2)
        .min_col_width(84.0)
        .spacing(vec2(8.0, 4.0))
        .show(ui, |ui| {
            let label = |ui: &mut Ui, key: &str| {
                ui.label(RichText::new(t(key)).size(small).color(p.fg_faint));
            };
            label(ui, "log.detail.time");
            ui.label(
                RichText::new(format_date_time(e.ts_ms))
                    .font(mono.clone())
                    .color(p.fg),
            );
            ui.end_row();
            label(ui, "log.detail.role");
            ui.label(RichText::new(t(role_key(e.role))).size(small).color(p.fg));
            ui.end_row();
            if let Some(a) = &e.address {
                label(ui, "log.detail.address");
                ui.label(RichText::new(a).font(mono.clone()).color(p.fg));
                ui.end_row();
            }
            for (key, uuid, kind) in [
                ("log.detail.service", &e.service_uuid, GattNameKind::Service),
                (
                    "log.detail.char",
                    &e.char_uuid,
                    GattNameKind::Characteristic,
                ),
            ] {
                let Some(uuid) = uuid else { continue };
                label(ui, key);
                ui.vertical(|ui| {
                    if let Some(name) = uuid_display_name(uuid, Some(kind)) {
                        ui.label(RichText::new(name).size(small).color(p.fg));
                    }
                    ui.label(
                        RichText::new(uuid)
                            .font(FontId::monospace(11.0))
                            .color(p.fg_muted),
                    );
                });
                ui.end_row();
            }
            if let Some(h) = e.handle {
                label(ui, "log.detail.handle");
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format_handle(h))
                            .font(mono.clone())
                            .color(p.fg),
                    );
                    ui.label(
                        RichText::new(format!("({h})"))
                            .font(mono.clone())
                            .color(p.fg_faint),
                    );
                });
                ui.end_row();
            }
            label(ui, "log.detail.result");
            ui.horizontal(|ui| {
                if e.ok {
                    badge(ui, &t("log.detail.ok"), p.ok);
                } else {
                    badge(ui, &t("log.detail.failed"), p.err);
                }
            });
            ui.end_row();
            if let Some(d) = e.duration_ms {
                label(ui, "log.detail.duration");
                ui.label(
                    RichText::new(format_duration(d))
                        .font(mono.clone())
                        .color(p.fg),
                );
                ui.end_row();
            }
            if let Some(m) = &e.message {
                label(ui, "log.detail.message");
                let color = if e.ok { p.fg } else { p.err };
                ui.add(egui::Label::new(RichText::new(m).size(small).color(color)).wrap());
                ui.end_row();
            }
        });

    if let Some(value) = &e.value {
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(t("log.detail.value"))
                    .size(small)
                    .strong()
                    .color(p.fg_muted),
            );
            let count = hex.map(hex_byte_length).unwrap_or(0).to_string();
            ui.label(
                RichText::new(t_with("log.detail.length", &[("count", &count)]))
                    .size(small)
                    .color(p.fg_faint),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Right-to-left layout: listed last-first so it reads "8 16".
                let items = [(16usize, "16".to_owned()), (8, "8".to_owned())];
                if let Some(w) = widgets::segmented(ui, *dump_width, &items) {
                    *dump_width = w;
                }
            });
        });
        let rows = hex.map(|h| hex_dump(h, *dump_width)).unwrap_or_default();
        if rows.is_empty() {
            let text = if hex.is_none() {
                value.clone()
            } else {
                t("log.detail.noValue").into_owned()
            };
            ui.label(RichText::new(text).size(small).color(p.fg_faint));
        } else {
            egui::Frame::NONE
                .fill(p.surface_2)
                .stroke(Stroke::new(1.0, p.line))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    egui::ScrollArea::horizontal()
                        .id_salt("log_detail_dump")
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for r in &rows {
                                let mut job = egui::text::LayoutJob::default();
                                let fmt = |c| egui::TextFormat::simple(mono.clone(), c);
                                job.append(&r.offset_text, 0.0, fmt(p.fg_faint));
                                job.append(&r.bytes_padded(*dump_width), 12.0, fmt(p.fg));
                                job.append(&r.ascii, 12.0, fmt(p.fg_muted));
                                ui.add(egui::Label::new(job).extend());
                            }
                        });
                });
        }
    }

    if let Some(fields) = e.decoded.as_deref().filter(|d| !d.is_empty()) {
        ui.add_space(12.0);
        ui.label(
            RichText::new(t("log.detail.decoded"))
                .size(small)
                .strong()
                .color(p.fg_muted),
        );
        decoded_table(ui, p, fields);
    }
}

/// Field / value / raw table.
pub fn decoded_table(ui: &mut Ui, p: &Palette, fields: &[DecodedField]) {
    egui::Grid::new("log_detail_decoded")
        .num_columns(3)
        .striped(false)
        .spacing(vec2(10.0, 4.0))
        .show(ui, |ui| {
            for key in [
                "log.detail.field",
                "log.detail.fieldValue",
                "log.detail.raw",
            ] {
                ui.label(RichText::new(t(key)).size(11.0).strong().color(p.fg_faint));
            }
            ui.end_row();
            for f in fields {
                ui.label(RichText::new(&f.name).size(12.0).color(p.fg_muted));
                match &f.error {
                    Some(err) => {
                        ui.label(RichText::new(err).size(12.0).color(p.err));
                    }
                    None => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&f.value).size(12.0).color(p.fg));
                            if let Some(u) = f.unit.as_deref().filter(|u| !u.is_empty()) {
                                ui.label(RichText::new(u).size(12.0).color(p.fg_muted));
                            }
                        });
                    }
                }
                ui.label(
                    RichText::new(format_hex(&f.raw, None))
                        .font(FontId::monospace(11.0))
                        .color(p.fg_faint),
                );
                ui.end_row();
            }
        });
}
