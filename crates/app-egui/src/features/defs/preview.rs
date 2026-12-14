//! Live decode of a sample HEX value with the parser being edited.

use std::collections::HashMap;

use eframe::egui::{self, RichText, Ui};

use crate::i18n::t;
use crate::model::defs::edit::{ParserDraft, preview_decode};
use crate::model::editor::hex_input::{hex_to_bytes, try_normalize_hex};
use crate::model::fmt::format_hex;
use crate::theme::Palette;
use crate::widgets::editor::{self, FieldStyle};

/// Sample text is remembered per parser while the page is alive.
#[derive(Default)]
pub struct PreviewState {
    samples: HashMap<String, String>,
}

pub fn show(ui: &mut Ui, p: &Palette, state: &mut PreviewState, parser: &ParserDraft) {
    let sample = state.samples.entry(parser.id.clone()).or_default();
    let norm = try_normalize_hex(sample);
    let decoded = match &norm {
        Some(n) if !n.is_empty() => Some(preview_decode(parser, &hex_to_bytes(n))),
        _ => None,
    };
    egui::Frame::NONE
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(120.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t("defs.preview.title"))
                        .small()
                        .strong()
                        .color(p.fg_muted),
                );
                if let Some(n) = &norm
                    && !n.is_empty()
                {
                    editor::faint(
                        ui,
                        &crate::i18n::t_with(
                            "gatt.bytesShort",
                            &[("count", &(n.len() / 2).to_string())],
                        ),
                    );
                }
            });
            let invalid = !sample.is_empty() && norm.is_none();
            editor::text_field(
                ui,
                sample,
                FieldStyle::default()
                    .mono()
                    .hint(&t("defs.preview.placeholder"))
                    .invalid(invalid),
            )
            .on_hover_text(t("defs.preview.sample"));
            if invalid {
                ui.label(
                    RichText::new(t("defs.preview.invalidHex"))
                        .small()
                        .color(p.err),
                );
            }
            ui.add_space(4.0);
            match decoded {
                None => editor::faint(ui, &t("defs.preview.empty")),
                Some(fields) if fields.is_empty() => {
                    editor::faint(ui, &t("defs.preview.noFields"));
                }
                Some(fields) => {
                    egui::Grid::new(("preview_grid", &parser.id))
                        .num_columns(4)
                        .spacing([16.0, 4.0])
                        .show(ui, |ui| {
                            for h in [
                                t("defs.parsers.colName"),
                                t("defs.preview.value"),
                                t("defs.parsers.colUnit"),
                                t("defs.preview.raw"),
                            ] {
                                ui.label(RichText::new(h).small().strong().color(p.fg_muted));
                            }
                            ui.end_row();
                            for f in &fields {
                                if f.name.is_empty() {
                                    ui.label(RichText::new("–").color(p.fg_faint));
                                } else {
                                    ui.label(RichText::new(&f.name));
                                }
                                if let Some(e) = &f.error {
                                    ui.label(RichText::new(e).monospace().color(p.err));
                                } else if f.value.is_empty() {
                                    ui.label(RichText::new("\"\"").monospace().color(p.fg_faint));
                                } else {
                                    ui.add(
                                        egui::Label::new(RichText::new(&f.value).monospace())
                                            .selectable(true),
                                    );
                                }
                                ui.label(
                                    RichText::new(f.unit.as_deref().unwrap_or_default())
                                        .color(p.fg_muted),
                                );
                                ui.label(
                                    RichText::new(format_hex(&f.raw, None))
                                        .monospace()
                                        .color(p.fg_muted),
                                );
                                ui.end_row();
                            }
                        });
                }
            }
        });
}
