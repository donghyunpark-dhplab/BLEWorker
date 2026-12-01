//! Import dialog.

use ble_core::types::MacroDef;
use eframe::egui::{self, RichText};

use crate::i18n::{t, t_with};
use crate::model::macros::edit::MacroImportRejected;
use crate::theme::Palette;
use crate::widgets::editor;
use crate::widgets::icons::{self, ButtonKind};

/// Contents of the import dialog.
pub struct ImportModal {
    pub file_name: String,
    pub accepted: Vec<MacroDef>,
    pub rejected: Vec<MacroImportRejected>,
    pub overwrite: bool,
}

pub enum ImportChoice {
    /// Import, overwriting macros with the same id when `true`.
    Apply(bool),
    Close,
}

/// `collisions`: accepted macros whose id already exists. `busy`: saving is under way.
pub fn show(
    ctx: &egui::Context,
    p: &Palette,
    m: &mut ImportModal,
    collisions: usize,
    busy: bool,
) -> Option<ImportChoice> {
    let (choice, closed) = editor::modal(
        ctx,
        "macros_import",
        560.0,
        &t("macros.import.title"),
        |ui| {
            let mut choice = None;
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(
                RichText::new(&m.file_name)
                    .size(12.0)
                    .family(egui::FontFamily::Monospace)
                    .color(p.fg_muted),
            )
            .on_hover_text(&m.file_name);
            let count = m.accepted.len().to_string();
            ui.label(
                RichText::new(t_with("macros.import.summary", &[("count", &count)])).size(13.0),
            );
            if !m.accepted.is_empty() {
                egui::Frame::NONE
                    .fill(p.surface_2)
                    .stroke(egui::Stroke::new(1.0, p.line))
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .id_salt("macros_import_accepted")
                            .max_height(112.0)
                            .show(ui, |ui| {
                                for d in &m.accepted {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        ui.label(RichText::new(&d.name).size(12.0));
                                        let steps = d.steps.len().to_string();
                                        ui.label(
                                            RichText::new(format!(
                                                "· {}",
                                                t_with("macros.stepCount", &[("count", &steps)])
                                            ))
                                            .size(12.0)
                                            .color(p.fg_faint),
                                        );
                                    });
                                }
                            });
                    });
            }
            if collisions > 0 {
                ui.label(
                    RichText::new(t_with(
                        "macros.import.collisions",
                        &[("count", &collisions.to_string())],
                    ))
                    .size(12.0)
                    .color(p.warn),
                );
                ui.checkbox(
                    &mut m.overwrite,
                    RichText::new(t("macros.import.overwrite")).size(12.0),
                );
            }
            if !m.rejected.is_empty() {
                egui::Frame::NONE
                    .fill(p.warn.gamma_multiply(0.10))
                    .stroke(egui::Stroke::new(1.0, p.warn.gamma_multiply(0.4)))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(t_with(
                                "macros.import.rejected",
                                &[("count", &m.rejected.len().to_string())],
                            ))
                            .size(12.0)
                            .strong()
                            .color(p.warn),
                        );
                        egui::ScrollArea::vertical()
                            .id_salt("macros_import_rejected")
                            .max_height(160.0)
                            .show(ui, |ui| {
                                for r in &m.rejected {
                                    let name = if r.name.is_empty() {
                                        String::new()
                                    } else {
                                        format!(" \"{}\"", r.name)
                                    };
                                    let why: Vec<String> = r
                                        .issues
                                        .iter()
                                        .map(|i| {
                                            let path = if i.path.is_empty() {
                                                String::new()
                                            } else {
                                                format!("{} ", i.path)
                                            };
                                            format!("{path}{}", i.describe("macros.issue"))
                                        })
                                        .collect();
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "#{}{name}: {}",
                                                r.index + 1,
                                                why.join("; ")
                                            ))
                                            .size(12.0)
                                            .color(p.fg_muted),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                    });
            }
            editor::modal_footer(ui, |ui| {
                let label = t_with("macros.import.apply", &[("count", &count)]);
                if icons::button(
                    ui,
                    ButtonKind::Primary,
                    None,
                    &label,
                    !m.accepted.is_empty() && !busy,
                )
                .clicked()
                {
                    choice = Some(ImportChoice::Apply(m.overwrite));
                }
                if icons::button(ui, ButtonKind::Default, None, &t("common.cancel"), true).clicked()
                {
                    choice = Some(ImportChoice::Close);
                }
            });
            choice
        },
    );
    choice.or(closed.then_some(ImportChoice::Close))
}
