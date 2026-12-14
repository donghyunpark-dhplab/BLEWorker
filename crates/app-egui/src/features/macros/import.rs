//! Import dialog.

use ble_core::types::MacroDef;
use eframe::egui::{self, RichText};

use crate::i18n::{t, t_with};
use crate::model::macros::edit::MacroImportRejected;
use crate::theme::Palette;
use crate::widgets::editor;
use worker_ui::dialog::Answer;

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
    let count = m.accepted.len().to_string();
    let title = t("macros.import.title");
    let apply = t_with("macros.import.apply", &[("count", &count)]);
    let blocked = if busy {
        Some(t("common.loading"))
    } else if m.accepted.is_empty() {
        Some(t("macros.import.nothing"))
    } else {
        None
    };
    let (_, answer) = editor::card(
        ctx,
        "macros_import",
        560.0,
        &title,
        &apply,
        blocked.as_deref(),
        |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(
                RichText::new(&m.file_name)
                    .family(egui::FontFamily::Monospace)
                    .color(p.fg_muted),
            )
            .on_hover_text(&m.file_name);
            ui.label(RichText::new(t_with(
                "macros.import.summary",
                &[("count", &count)],
            )));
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
                                        ui.label(RichText::new(&d.name));
                                        let steps = d.steps.len().to_string();
                                        ui.label(
                                            RichText::new(format!(
                                                "· {}",
                                                t_with("macros.stepCount", &[("count", &steps)])
                                            ))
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
                    .color(p.warn),
                );
                worker_ui::widgets::checkbox(
                    ui,
                    &mut m.overwrite,
                    RichText::new(t("macros.import.overwrite")),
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
                                            .color(p.fg_muted),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                    });
            }
        },
    );
    match answer {
        Some(Answer::Primary) => Some(ImportChoice::Apply(m.overwrite)),
        Some(Answer::Cancel) => Some(ImportChoice::Close),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_util::test_ctx;
    use worker_ui::test_support::run_frame;

    /// The import dialog is a card over a scrim like the others (SRF-2).
    #[test]
    fn the_import_dialog_is_a_card() {
        let ctx = test_ctx();
        let p = crate::theme::current(&ctx);
        let mut m = ImportModal {
            file_name: "macros.json".into(),
            accepted: Vec::new(),
            rejected: Vec::new(),
            overwrite: false,
        };
        for _ in 0..3 {
            run_frame(&ctx, |ui| {
                assert!(show(ui.ctx(), &p, &mut m, 0, false).is_none());
            });
        }
        assert!(worker_ui::card::is_open(&ctx));
    }
}
