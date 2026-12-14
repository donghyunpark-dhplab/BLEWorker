//! Definitions tab: user UUID names and value parsers.
//!
//! All edits go to one draft [`DefsDraft`] that is validated live and written with `defs_set`
//! on Save. The page keeps its state while hidden, so unsaved edits survive tab switches;
//! Revert / Save are explicit.

mod fields;
mod import;
mod names;
mod parsers;
mod preview;

use std::sync::Arc;

use ble_core::CoreError;
use ble_core::types::Definitions;
use eframe::egui::{self, Ui};

use self::import::{ImportChoice, ImportModal};
use crate::bridge::{Bridge, Pending};
use crate::i18n::{t, t_with};
use crate::model::Model;
use crate::model::defs::edit::{
    DefsDraft, MergeMode, merge_defs, normalize_defs, parse_defs_import, serialize_defs,
    to_definitions, validate_defs,
};
use crate::model::editor::issues::{Issue, error_count, has_errors};
use crate::model::toast::ToastKind;
use crate::theme::{self, Palette};
use crate::toast;
use crate::widgets;
use crate::widgets::editor::{self as ed, Confirmed, Draft};
use crate::widgets::files::{FileEvent, FileFlow};
use crate::widgets::icons::{self, ButtonKind, Icon};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubTab {
    Names,
    Parsers,
}

struct SaveJob {
    /// What was sent (becomes the saved version).
    sent: Definitions,
    draft: DefsDraft,
    pending: Pending<()>,
}

pub struct DefsPage {
    draft: Draft<DefsDraft>,
    /// The store contents the draft was last synced with.
    synced: Option<Arc<Definitions>>,
    tab: SubTab,
    load: Option<Pending<Definitions>>,
    save: Option<SaveJob>,
    files: FileFlow,
    import_modal: Option<ImportModal>,
    confirm_revert: bool,
    names: names::NamesState,
    parsers: parsers::ParsersState,
}

impl DefsPage {
    /// Whether one of the page's dialogs (import, path prompt, enum values) is open: the window
    /// behind a card is disabled (SRF-2).
    pub fn card_open(&self) -> bool {
        self.import_modal.is_some() || self.files.prompt_open() || self.parsers.card_open()
    }

    pub fn new() -> DefsPage {
        DefsPage {
            draft: Draft::new(normalize_defs),
            synced: None,
            tab: SubTab::Parsers,
            // The shell loads the definitions at start-up; this is only for the retry button.
            load: None,
            save: None,
            files: FileFlow::default(),
            import_modal: None,
            confirm_revert: false,
            names: names::NamesState::default(),
            parsers: parsers::ParsersState::default(),
        }
    }

    /// Collects finished commands. Called every frame, whichever tab is visible.
    pub fn poll(&mut self, bridge: &Bridge, model: &mut Model, now: f64) {
        match crate::bridge::poll_slot(&mut self.load) {
            Some(Ok(defs)) => model.defs.set(defs),
            Some(Err(e)) => fail(model, &e, "defs.loadFailed", now),
            None => {}
        }
        if let Some(job) = &mut self.save
            && let Some(r) = job.pending.poll()
        {
            let Some(job) = self.save.take() else { return };
            match r {
                Ok(()) => {
                    model.defs.set(job.sent);
                    self.synced = Some(model.defs.shared());
                    self.draft.commit(job.draft);
                    model
                        .toasts
                        .push(ToastKind::Success, t("defs.saved").into_owned(), None, now);
                }
                Err(e) => fail(model, &e, "defs.saveFailed", now),
            }
        }
        for ev in self.files.poll(bridge) {
            self.on_file_event(ev, model, now);
        }
        // Follow the store while there are no unsaved edits (initial load, external change).
        if model.defs.loaded() && !self.draft.dirty() {
            let current = model.defs.shared();
            if !self
                .synced
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &current))
            {
                self.draft.load(Some(DefsDraft::from(&*current)));
                self.synced = Some(current);
            }
        }
    }

    fn on_file_event(&mut self, ev: FileEvent, model: &mut Model, now: f64) {
        match ev {
            FileEvent::Imported { path, text } => match parse_defs_import(&text) {
                Err(e) => {
                    let detail = t_with(
                        &format!("defs.import.fatal.{}", e.code()),
                        &[("version", &e.version().to_string())],
                    );
                    model.toasts.push(
                        ToastKind::Error,
                        t("defs.import.failed").into_owned(),
                        Some(detail),
                        now,
                    );
                }
                Ok(r) => {
                    self.import_modal = Some(ImportModal {
                        file_name: path,
                        incoming: r.defs,
                        rejected: r.rejected,
                        mode: MergeMode::Merge,
                    });
                }
            },
            FileEvent::Exported { path } => {
                model.toasts.push(
                    ToastKind::Success,
                    t_with("defs.exported", &[("path", &path)]),
                    None,
                    now,
                );
            }
            FileEvent::ReadFailed(e) => fail(model, &e, "defs.import.failed", now),
            FileEvent::WriteFailed(e) => fail(model, &e, "defs.exportFailed", now),
        }
    }

    fn save_draft(&mut self, bridge: &Bridge, model: &mut Model, now: f64) {
        let Some(d) = self.draft.draft() else { return };
        if self.save.is_some() || has_errors(&validate_defs(d)) {
            return;
        }
        let normalized = normalize_defs(d);
        match to_definitions(&normalized) {
            Ok(defs) => {
                let sent = defs.clone();
                self.save = Some(SaveJob {
                    sent,
                    draft: normalized,
                    pending: bridge.call(move |c| async move { c.defs_set(defs).await }),
                });
            }
            Err(e) => {
                tracing::warn!("defs.saveFailed: {e}");
                model.toasts.push(
                    ToastKind::Error,
                    t("defs.saveFailed").into_owned(),
                    Some(e),
                    now,
                );
            }
        }
    }

    /// Opens a requested file dialog (needs the window as parent).
    pub fn open_dialogs(&mut self, bridge: &Bridge, frame: Option<&eframe::Frame>) {
        self.files.open_dialogs(bridge, frame);
    }

    pub fn show(&mut self, ui: &mut Ui, bridge: &Bridge, model: &mut Model) {
        let p = theme::current(ui.ctx());
        let now = ui.input(|i| i.time);
        let has_draft = self.draft.draft().is_some();
        let dirty = self.draft.dirty();
        let issues: Vec<Issue> = self.draft.draft().map(validate_defs).unwrap_or_default();
        let errors = error_count(&issues);

        let mut import = false;
        let mut export = false;
        let mut revert = false;
        let mut save = false;
        ed::page_header(
            ui,
            |ui| {
                ui.label(
                    egui::RichText::new(t("defs.title"))
                        .strong()
                        .color(p.fg_muted),
                );
                if dirty {
                    ed::badge(ui, &t("defs.unsaved"), p.warn);
                }
                if errors > 0 {
                    ed::badge(
                        ui,
                        &t_with("defs.errorCount", &[("count", &errors.to_string())]),
                        p.err,
                    );
                }
            },
            |ui| {
                let icon = if self.save.is_some() {
                    Icon::LoaderCircle
                } else {
                    Icon::Save
                };
                let btn = icons::button(
                    ui,
                    ButtonKind::Primary,
                    Some(icon),
                    &t("common.save"),
                    dirty && errors == 0 && self.save.is_none(),
                );
                let btn = widgets::why_disabled(
                    btn,
                    widgets::save_blocked(dirty, errors, self.save.is_some()).as_deref(),
                );
                save = btn.clicked();
                let revert_btn = icons::button(
                    ui,
                    ButtonKind::Default,
                    Some(Icon::RotateCcw),
                    &t("defs.revert"),
                    dirty,
                );
                revert =
                    widgets::why_disabled(revert_btn, widgets::revert_blocked(dirty).as_deref())
                        .clicked();
                export = icons::button(
                    ui,
                    ButtonKind::Default,
                    Some(Icon::Download),
                    &t("common.export"),
                    has_draft && !self.files.busy(),
                )
                .clicked();
                import = icons::button(
                    ui,
                    ButtonKind::Default,
                    Some(Icon::Upload),
                    &t("common.import"),
                    has_draft && !self.files.busy(),
                )
                .clicked();
            },
        );

        if save {
            self.save_draft(bridge, model, now);
        }
        if revert {
            self.confirm_revert = true;
        }
        if import {
            self.files.request_import();
        }
        if export && let Some(d) = self.draft.draft() {
            if errors > 0 {
                model.toasts.push(
                    ToastKind::Warn,
                    t("defs.exportBlocked").into_owned(),
                    None,
                    now,
                );
            } else {
                self.files
                    .request_export("bleworker-definitions.json".to_owned(), serialize_defs(d));
            }
        }

        if self.draft.is_empty() {
            let title = if model.defs.loaded() {
                t("common.loading")
            } else {
                t("defs.notLoaded")
            };
            widgets::empty_state_icon(ui, Icon::BookOpen, &title, None);
            if !model.defs.loaded() {
                ui.vertical_centered(|ui| {
                    if icons::button(
                        ui,
                        ButtonKind::Default,
                        None,
                        &t("common.retry"),
                        self.load.is_none(),
                    )
                    .clicked()
                    {
                        self.load = Some(bridge.call(|c| async move { c.defs_get().await }));
                    }
                });
            }
        } else {
            self.tabs_and_body(ui, &p, &issues);
        }
        self.dialogs(ui.ctx(), &p, bridge, model, now);
    }

    fn tabs_and_body(&mut self, ui: &mut Ui, p: &Palette, issues: &[Issue]) {
        let Some(d) = self.draft.draft_mut() else {
            return;
        };
        let items = [
            (
                SubTab::Names,
                t("defs.tabNames").into_owned(),
                Some(d.uuid_names.len().to_string()),
            ),
            (
                SubTab::Parsers,
                t("defs.tabParsers").into_owned(),
                Some(d.parsers.len().to_string()),
            ),
        ];
        if let Some(tab) = ed::tab_bar(ui, "defs_view", self.tab, &items) {
            self.tab = tab;
        }
        match self.tab {
            SubTab::Names => names::show(ui, p, &mut self.names, d, issues),
            SubTab::Parsers => parsers::show(ui, p, &mut self.parsers, d, issues),
        }
    }

    fn dialogs(
        &mut self,
        ctx: &egui::Context,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        now: f64,
    ) {
        self.files
            .show_prompt(ctx, bridge, "defs.import.pathTitle", "defs.import.pathHint");
        if let Some(modal) = &mut self.import_modal {
            match import::show(ctx, p, modal) {
                Some(ImportChoice::Apply(mode)) => {
                    let incoming = std::mem::take(&mut modal.incoming);
                    self.import_modal = None;
                    if let Some(d) = self.draft.draft_mut() {
                        let merged = merge_defs(d, &incoming, mode);
                        *d = merged;
                        model.toasts.push(
                            ToastKind::Info,
                            t("defs.import.applied").into_owned(),
                            None,
                            now,
                        );
                    }
                }
                Some(ImportChoice::Close) => self.import_modal = None,
                None => {}
            }
        }
        if self.confirm_revert {
            match ed::confirm_dialog(
                ctx,
                "defs_revert",
                &t("defs.revertTitle"),
                &t("defs.revertBody"),
                &t("defs.revert"),
                true,
            ) {
                Some(Confirmed::Yes) => {
                    self.draft.revert();
                    self.confirm_revert = false;
                }
                Some(Confirmed::No) => self.confirm_revert = false,
                None => {}
            }
        }
    }
}

impl Default for DefsPage {
    fn default() -> Self {
        DefsPage::new()
    }
}

fn fail(model: &mut Model, e: &CoreError, title_key: &str, now: f64) {
    toast::push_error(&mut model.toasts, e, Some(t(title_key).into_owned()), now);
}

#[cfg(test)]
mod fit_tests {
    use super::*;
    use crate::fit_tests::{PAGE_H, PAGE_W, bridge};
    use crate::widgets::test_util::assert_fits;

    fn fits(what: &str, tab: SubTab) {
        assert_fits(what, PAGE_W, PAGE_H, None, move |ctx| {
            let bridge = bridge(ctx);
            let mut model = Model::default();
            model.defs.set(crate::fit_tests::definitions());
            let mut page = DefsPage::new();
            page.tab = tab;
            move |ui: &mut Ui| {
                page.poll(&bridge, &mut model, 0.0);
                page.show(ui, &bridge, &mut model)
            }
        });
    }

    #[test]
    fn the_uuid_names_fit_760() {
        fits("definitions, UUID names", SubTab::Names);
    }

    /// The parser's field table scrolls sideways on purpose; the check looks at what it draws
    /// outside the scroll area's viewport.
    #[test]
    fn the_parser_editor_fits_760() {
        fits("definitions, parsers", SubTab::Parsers);
    }
}
