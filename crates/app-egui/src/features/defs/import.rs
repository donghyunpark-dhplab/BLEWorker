//! Import dialog.

use eframe::egui::{self, RichText};

use crate::i18n::{t, t_with};
use crate::model::defs::edit::{DefsDraft, DefsImportRejected, MergeMode, RejectedKind};
use crate::theme::Palette;
use crate::widgets::editor;
use crate::widgets::icons::{self, ButtonKind};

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
    let (choice, closed) =
        editor::modal(ctx, "defs_import", 560.0, &t("defs.import.title"), |ui| {
            let mut choice = None;
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(
                RichText::new(&m.file_name)
                    .size(12.0)
                    .family(egui::FontFamily::Monospace)
                    .color(p.fg_muted),
            )
            .on_hover_text(&m.file_name);
            ui.label(
                RichText::new(t_with(
                    "defs.import.summary",
                    &[
                        ("names", &m.incoming.uuid_names.len().to_string()),
                        ("parsers", &m.incoming.parsers.len().to_string()),
                    ],
                ))
                .size(13.0),
            );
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
                            .size(12.0)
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
                                                .size(12.0)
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
                    ui.label(
                        RichText::new(t("defs.import.mode"))
                            .size(12.0)
                            .color(p.fg_muted),
                    );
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
            ui.label(
                RichText::new(t("defs.import.draftNote"))
                    .size(12.0)
                    .color(p.fg_faint),
            );
            editor::modal_footer(ui, |ui| {
                if icons::button(
                    ui,
                    ButtonKind::Primary,
                    None,
                    &t("defs.import.apply"),
                    !nothing,
                )
                .clicked()
                {
                    choice = Some(ImportChoice::Apply(m.mode));
                }
                if icons::button(ui, ButtonKind::Default, None, &t("common.cancel"), true).clicked()
                {
                    choice = Some(ImportChoice::Close);
                }
            });
            choice
        });
    choice.or(closed.then_some(ImportChoice::Close))
}
