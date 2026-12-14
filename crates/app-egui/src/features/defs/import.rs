//! Import dialog.

use eframe::egui::{self, RichText};

use crate::i18n::{t, t_with};
use crate::model::defs::edit::{DefsDraft, DefsImportRejected, MergeMode, RejectedKind};
use crate::theme::Palette;
use crate::widgets::editor;
use worker_ui::dialog::Answer;

pub struct ImportModal {
    pub file_name: String,
    pub incoming: DefsDraft,
    pub rejected: Vec<DefsImportRejected>,
    pub mode: MergeMode,
}

pub enum ImportChoice {
    Apply(MergeMode),
    Close,
}

pub fn show(ctx: &egui::Context, p: &Palette, m: &mut ImportModal) -> Option<ImportChoice> {
    let nothing = m.incoming.is_empty();
    let title = t("defs.import.title");
    let apply = t("defs.import.apply");
    let blocked = nothing.then(|| t("defs.import.nothing"));
    let (_, answer) = editor::card(
        ctx,
        "defs_import",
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
                "defs.import.summary",
                &[
                    ("names", &m.incoming.uuid_names.len().to_string()),
                    ("parsers", &m.incoming.parsers.len().to_string()),
                ],
            )));
            if !m.rejected.is_empty() {
                egui::Frame::NONE
                    .fill(p.warn.gamma_multiply(0.10))
                    .stroke(egui::Stroke::new(1.0, p.warn.gamma_multiply(0.4)))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(t_with(
                                "defs.import.rejected",
                                &[("count", &m.rejected.len().to_string())],
                            ))
                            .strong()
                            .color(p.warn),
                        );
                        egui::ScrollArea::vertical()
                            .id_salt("defs_import_rejected")
                            .max_height(160.0)
                            .show(ui, |ui| {
                                for r in &m.rejected {
                                    let key = match r.kind {
                                        RejectedKind::Parser => "defs.import.itemParser",
                                        RejectedKind::UuidName => "defs.import.itemName",
                                    };
                                    let mut head =
                                        t_with(key, &[("n", &(r.index + 1).to_string())]);
                                    if !r.name.is_empty() {
                                        head.push_str(&format!(" \"{}\"", r.name));
                                    }
                                    let why: Vec<String> =
                                        r.issues.iter().map(|i| i.describe("defs.issue")).collect();
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("{head}: {}", why.join("; ")))
                                                .color(p.fg_muted),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                    });
            }
            if !nothing {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("defs.import.mode")).color(p.fg_muted));
                    let items = [
                        (MergeMode::Merge, t("defs.import.modeMerge").into_owned()),
                        (
                            MergeMode::Replace,
                            t("defs.import.modeReplace").into_owned(),
                        ),
                    ];
                    editor::select(ui, "defs_import_mode", &mut m.mode, &items, 260.0, true);
                });
            }
            ui.label(RichText::new(t("defs.import.draftNote")).color(p.fg_faint));
        },
    );
    match answer {
        Some(Answer::Primary) => Some(ImportChoice::Apply(m.mode)),
        Some(Answer::Cancel) => Some(ImportChoice::Close),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_util::test_ctx;
    use worker_ui::test_support::run_frame;

    /// The import dialog is a card over a scrim like the others (SRF-2), and with nothing to
    /// import it answers nothing by itself.
    #[test]
    fn the_import_dialog_is_a_card() {
        let ctx = test_ctx();
        let p = crate::theme::current(&ctx);
        let mut m = ImportModal {
            file_name: "defs.json".into(),
            incoming: DefsDraft::default(),
            rejected: Vec::new(),
            mode: MergeMode::Merge,
        };
        for _ in 0..3 {
            run_frame(&ctx, |ui| {
                assert!(show(ui.ctx(), &p, &mut m).is_none());
            });
        }
        assert!(worker_ui::card::is_open(&ctx));
    }
}
