//! Macros tab: macro list, macro / step editor, target
//! device, run / stop with live progress, JSON import / export.
//!
//! Edits live in a draft ([`Draft`]) until saved; switching macros / creating / deleting while
//! the draft has unsaved changes asks first. Running a macro with unsaved edits saves it first
//! (the backend runs the saved definition by id).

mod editor;
mod import;
mod run_panel;

use std::collections::HashSet;

use ble_core::CoreError;
use ble_core::types::MacroDef;
use eframe::egui::{self, Align, Layout, RichText, Sense, Stroke, Ui, vec2};

use self::editor::EditorState;
use self::import::{ImportChoice, ImportModal};
use self::run_panel::RunAction;
use crate::bridge::{Bridge, Pending, poll_slot};
use crate::i18n::{t, t_with};
use crate::model::Model;
use crate::model::editor::issues::{Issue, error_count, has_errors};
use crate::model::macros::edit::{
    MacroDraft, assign_import_ids, duplicate_macro, new_macro, normalize_macro,
    parse_macros_import, serialize_macros, to_macro_def, validate_macro,
};
use crate::model::toast::ToastKind;
use crate::theme::{self, Palette};
use crate::toast;
use crate::widgets::editor::{self as ed, Confirmed, Draft};
use crate::widgets::files::{FileEvent, FileFlow};
use crate::widgets::icons::{self, ButtonKind, Icon};
use crate::widgets::{self};

const LIST_MIN_WIDTH: f32 = 200.0;
const LIST_MAX_WIDTH: f32 = 460.0;
const LIST_DEFAULT_WIDTH: f32 = 260.0;

/// What a save is for.
enum SaveKind {
    /// The macro being edited: the draft becomes the saved version.
    Edit,
    /// A new macro (created, duplicated): select it once stored.
    Select,
}

struct SaveJob {
    def: MacroDef,
    kind: SaveKind,
    pending: Pending<()>,
    /// Start a run on this address once saved.
    then_run: Option<String>,
}

/// An action waiting for the user to agree to discard unsaved edits.
enum Guarded {
    Select(String),
    Create,
    Duplicate,
}

pub struct MacrosPage {
    draft: Draft<MacroDraft>,
    selected: Option<String>,
    /// `MacroModel` revision the draft was last synced with.
    synced_rev: u64,
    load: Option<Pending<Vec<MacroDef>>>,
    save: Option<SaveJob>,
    delete: Option<(String, Pending<()>)>,
    run: Option<Pending<String>>,
    stop: Option<Pending<()>>,
    guard: Option<Guarded>,
    confirm_delete: bool,
    confirm_revert: bool,
    files: FileFlow,
    /// Macros in the file being exported (for the success toast).
    export_count: usize,
    import_modal: Option<ImportModal>,
    import_apply: Option<Pending<(Vec<MacroDef>, Option<CoreError>)>>,
    /// Target address text and whether the user chose "enter an address".
    pub(self) target: String,
    pub(self) manual_target: bool,
    editor: EditorState,
}

impl MacrosPage {
    /// Selects `draft` for editing (tests).
    #[cfg(test)]
    pub fn select_for_test(&mut self, draft: crate::model::macros::edit::MacroDraft) {
        self.draft.load(Some(draft));
    }
    /// Whether the import dialog or the path prompt (cards) is open: the window behind a card is
    /// disabled (SRF-2).
    pub fn card_open(&self) -> bool {
        self.import_modal.is_some() || self.files.prompt_open()
    }

    /// Starts loading the saved macros (progress events are collected from now on).
    pub fn new(bridge: &Bridge) -> MacrosPage {
        MacrosPage {
            draft: Draft::new(normalize_macro),
            selected: None,
            synced_rev: u64::MAX,
            load: Some(bridge.call(|c| async move { c.macros_list().await })),
            save: None,
            delete: None,
            run: None,
            stop: None,
            guard: None,
            confirm_delete: false,
            confirm_revert: false,
            files: FileFlow::default(),
            export_count: 0,
            import_modal: None,
            import_apply: None,
            target: String::new(),
            manual_target: false,
            editor: EditorState::default(),
        }
    }

    // ───────────────────────────── commands ─────────────────────────────

    /// Collects finished commands. Called every frame, whichever tab is visible.
    pub fn poll(&mut self, bridge: &Bridge, model: &mut Model, now: f64) {
        match poll_slot(&mut self.load) {
            Some(Ok(list)) => model.macros.set_list(list),
            Some(Err(e)) => fail(model, &e, "macros.loadFailed", now),
            None => {}
        }
        self.poll_save(bridge, model, now);
        if let Some((id, pending)) = &mut self.delete
            && let Some(r) = pending.poll()
        {
            let id = std::mem::take(id);
            self.delete = None;
            match r {
                Ok(()) => {
                    model.macros.remove(&id);
                    self.confirm_delete = false;
                    let next = model.macros.macros().first().map(|m| m.id.clone());
                    self.select(model, next);
                }
                Err(e) => fail(model, &e, "macros.deleteFailed", now),
            }
        }
        if let Some(Err(e)) = poll_slot(&mut self.run) {
            fail(model, &e, "macros.run.startFailed", now);
        }
        if let Some(Err(e)) = poll_slot(&mut self.stop) {
            fail(model, &e, "macros.run.stopFailed", now);
        }
        if let Some(r) = poll_slot(&mut self.import_apply) {
            self.finish_import(model, r, now);
        }
        for ev in self.files.poll(bridge) {
            self.on_file_event(ev, model, now);
        }
        self.sync_with_store(model);
    }

    fn poll_save(&mut self, bridge: &Bridge, model: &mut Model, now: f64) {
        let Some(job) = &mut self.save else { return };
        let Some(r) = job.pending.poll() else { return };
        let Some(job) = self.save.take() else { return };
        match r {
            Ok(()) => {
                model.macros.upsert(job.def.clone());
                match job.kind {
                    SaveKind::Edit => self.draft.commit(MacroDraft::from(&job.def)),
                    SaveKind::Select => self.select(model, Some(job.def.id.clone())),
                }
                if let Some(address) = job.then_run {
                    self.start_run(bridge, &job.def.id, address);
                }
            }
            Err(e) => fail(model, &e, "macros.saveFailed", now),
        }
    }

    /// While there are no unsaved edits the draft follows the store (initial load, import,
    /// external change).
    fn sync_with_store(&mut self, model: &mut Model) {
        if !model.macros.loaded()
            || self.draft.dirty()
            || self.synced_rev == model.macros.revision()
        {
            return;
        }
        self.synced_rev = model.macros.revision();
        let current = self
            .selected
            .as_deref()
            .and_then(|id| model.macros.get(id))
            .cloned();
        match current {
            Some(def) => self.draft.load(Some(MacroDraft::from(&def))),
            None => {
                let first = model.macros.macros().first().map(|m| m.id.clone());
                if first.is_some() || self.selected.is_some() {
                    self.select(model, first);
                }
            }
        }
    }

    fn select(&mut self, model: &Model, id: Option<String>) {
        let def = id.as_deref().and_then(|i| model.macros.get(i));
        self.draft.load(def.map(MacroDraft::from));
        self.selected = id.filter(|_| self.draft.draft().is_some());
        self.synced_rev = model.macros.revision();
    }

    /// Runs `action` now, or after the user agreed to discard the unsaved edits.
    fn guarded(&mut self, bridge: &Bridge, model: &mut Model, action: Guarded, now: f64) {
        if self.draft.dirty() {
            self.guard = Some(action);
        } else {
            self.perform(bridge, model, action, now);
        }
    }

    fn perform(&mut self, bridge: &Bridge, model: &mut Model, action: Guarded, now: f64) {
        match action {
            Guarded::Select(id) => self.select(model, Some(id)),
            Guarded::Create => {
                let n = (model.macros.macros().len() + 1).to_string();
                let m = new_macro(&t_with("macros.newName", &[("n", &n)]));
                self.store_new(bridge, model, &m, now);
            }
            Guarded::Duplicate => {
                let Some(d) = self.draft.draft() else { return };
                let copy = duplicate_macro(
                    &normalize_macro(d),
                    &t_with("macros.copyName", &[("name", &d.name)]),
                );
                self.store_new(bridge, model, &copy, now);
            }
        }
    }

    /// Saves a new macro and selects it once stored.
    fn store_new(&mut self, bridge: &Bridge, model: &mut Model, m: &MacroDraft, now: f64) {
        if self.save.is_some() {
            return;
        }
        match to_macro_def(m) {
            Ok(def) => self.start_save(bridge, def, SaveKind::Select, None),
            Err(e) => internal_error(model, &e, "macros.saveFailed", now),
        }
    }

    fn start_save(
        &mut self,
        bridge: &Bridge,
        def: MacroDef,
        kind: SaveKind,
        then_run: Option<String>,
    ) {
        let d = def.clone();
        self.save = Some(SaveJob {
            def,
            kind,
            pending: bridge.call(move |c| async move { c.macros_save(d).await }),
            then_run,
        });
    }

    /// Saves the draft. `false` when it has errors (nothing is sent) or a save is running.
    fn save_draft(
        &mut self,
        bridge: &Bridge,
        model: &mut Model,
        then_run: Option<String>,
        now: f64,
    ) -> bool {
        let Some(d) = self.draft.draft() else {
            return false;
        };
        let normalized = normalize_macro(d);
        if has_errors(&validate_macro(&normalized)) || self.save.is_some() {
            return false;
        }
        match to_macro_def(&normalized) {
            Ok(def) => {
                self.start_save(bridge, def, SaveKind::Edit, then_run);
                true
            }
            Err(e) => {
                internal_error(model, &e, "macros.saveFailed", now);
                false
            }
        }
    }

    fn start_run(&mut self, bridge: &Bridge, id: &str, address: String) {
        if self.run.is_some() {
            return;
        }
        let id = id.to_owned();
        self.run = Some(bridge.call(move |c| async move { c.macro_run(id, address).await }));
    }

    fn on_run_action(&mut self, bridge: &Bridge, model: &mut Model, action: RunAction, now: f64) {
        match action {
            RunAction::Stop(run_id) => {
                if self.stop.is_none() {
                    self.stop =
                        Some(bridge.call(move |c| async move { c.macro_stop(run_id).await }));
                }
            }
            RunAction::Run(address) => {
                let Some(d) = self.draft.draft() else { return };
                if has_errors(&validate_macro(&normalize_macro(d))) {
                    warn(model, t("macros.fixErrors").into_owned(), now);
                    return;
                }
                let id = d.id.clone();
                if self.draft.dirty() {
                    self.save_draft(bridge, model, Some(address), now);
                } else {
                    self.start_run(bridge, &id, address);
                }
            }
        }
    }

    fn export_macros(&mut self, model: &mut Model, list: &[MacroDef], file_name: String, now: f64) {
        match serialize_macros(list) {
            Ok(content) => {
                self.export_count = list.len();
                self.files.request_export(file_name, content);
            }
            Err(e) => internal_error(model, &e, "macros.exportFailed", now),
        }
    }

    fn on_file_event(&mut self, ev: FileEvent, model: &mut Model, now: f64) {
        match ev {
            FileEvent::Imported { path, text } => match parse_macros_import(&text) {
                Err(e) => {
                    let detail = t_with(
                        &format!("macros.import.fatal.{}", e.code()),
                        &[("version", &e.version().to_string())],
                    );
                    model.toasts.push(
                        ToastKind::Error,
                        t("macros.import.failed").into_owned(),
                        Some(detail),
                        now,
                    );
                }
                Ok(r) => {
                    self.import_modal = Some(ImportModal {
                        file_name: path,
                        accepted: r.accepted,
                        rejected: r.rejected,
                        overwrite: false,
                    });
                }
            },
            FileEvent::Exported { path } => {
                let title = t_with(
                    "macros.exported",
                    &[("count", &self.export_count.to_string()), ("path", &path)],
                );
                model.toasts.push(ToastKind::Success, title, None, now);
            }
            FileEvent::ReadFailed(e) => fail(model, &e, "macros.import.failed", now),
            FileEvent::WriteFailed(e) => fail(model, &e, "macros.exportFailed", now),
        }
    }

    fn apply_import(&mut self, bridge: &Bridge, model: &mut Model, overwrite: bool, now: f64) {
        if self.import_apply.is_some() {
            return;
        }
        let Some(m) = &self.import_modal else { return };
        let existing: HashSet<String> =
            model.macros.macros().iter().map(|m| m.id.clone()).collect();
        let to_save = assign_import_ids(m.accepted.clone(), &existing, overwrite);
        // Overwriting the macro that is being edited would silently drop its draft: ask first.
        if self.draft.dirty()
            && let Some(d) = self.draft.draft()
            && to_save.iter().any(|m| m.id == d.id)
        {
            warn(model, t("macros.import.draftConflict").into_owned(), now);
            return;
        }
        self.import_apply = Some(bridge.call(move |c| async move {
            let mut saved = Vec::new();
            for def in to_save {
                match c.macros_save(def.clone()).await {
                    Ok(()) => saved.push(def),
                    Err(e) => return Ok((saved, Some(e))),
                }
            }
            Ok((saved, None))
        }));
    }

    fn finish_import(
        &mut self,
        model: &mut Model,
        result: ble_core::CoreResult<(Vec<MacroDef>, Option<CoreError>)>,
        now: f64,
    ) {
        self.import_modal = None;
        let Ok((saved, error)) = result else { return };
        if let Some(e) = error {
            fail(model, &e, "macros.import.failed", now);
        }
        let first = saved.first().map(|m| m.id.clone());
        let count = saved.len();
        for def in saved {
            model.macros.upsert(def);
        }
        if count > 0 {
            model.toasts.push(
                ToastKind::Success,
                t_with("macros.import.done", &[("count", &count.to_string())]),
                None,
                now,
            );
            if !self.draft.dirty() {
                self.select(model, first);
            }
        }
    }

    /// Opens a requested file dialog (needs the window as parent).
    pub fn open_dialogs(&mut self, bridge: &Bridge, frame: Option<&eframe::Frame>) {
        self.files.open_dialogs(bridge, frame);
    }

    // ───────────────────────────── drawing ─────────────────────────────

    pub fn show(&mut self, ui: &mut Ui, bridge: &Bridge, model: &mut Model) {
        let p = theme::current(ui.ctx());
        let now = ui.input(|i| i.time);
        let loaded = model.macros.loaded();
        let any = !model.macros.macros().is_empty();
        let mut want_import = false;
        let mut want_export_all = false;
        widgets::section_header(ui, &t("macros.title"), |ui| {
            if icons::button(
                ui,
                ButtonKind::Default,
                Some(Icon::Download),
                &t("macros.exportAll"),
                any && !self.files.busy(),
            )
            .clicked()
            {
                want_export_all = true;
            }
            if icons::button(
                ui,
                ButtonKind::Default,
                Some(Icon::Upload),
                &t("common.import"),
                !self.files.busy(),
            )
            .clicked()
            {
                want_import = true;
            }
        });
        if want_import {
            self.files.request_import();
        }
        if want_export_all {
            let list = model.macros.macros().to_vec();
            self.export_macros(model, &list, "bleworker-macros.json".to_owned(), now);
        }

        if loaded {
            self.body(ui, &p, bridge, model, now);
        } else {
            widgets::empty_state_icon(ui, Icon::Workflow, &t("macros.notLoaded"), None);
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
                    self.load = Some(bridge.call(|c| async move { c.macros_list().await }));
                }
            });
        }

        self.dialogs(ui.ctx(), &p, bridge, model, now);
    }

    fn body(&mut self, ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model, now: f64) {
        egui::Panel::left("macro_list")
            .resizable(true)
            .default_size(LIST_DEFAULT_WIDTH)
            .size_range(LIST_MIN_WIDTH..=LIST_MAX_WIDTH)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(p.surface))
            .show(ui, |ui| {
                let r = ui.max_rect();
                ui.painter()
                    .vline(r.right() - 0.5, r.y_range(), Stroke::new(1.0, p.line));
                self.list(ui, p, bridge, model, now);
            });
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(p.bg))
            .show(ui, |ui| self.editor_pane(ui, p, bridge, model, now));
    }

    fn list(&mut self, ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model, now: f64) {
        let mut create = false;
        let mut picked: Option<String> = None;
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(t("macros.list"))
                            .small()
                            .strong()
                            .color(p.fg_muted),
                    );
                    ed::faint(ui, &model.macros.macros().len().to_string());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icons::button(
                            ui,
                            ButtonKind::Default,
                            Some(Icon::Plus),
                            &t("macros.new"),
                            self.save.is_none(),
                        )
                        .clicked()
                        {
                            create = true;
                        }
                    });
                });
            });
        let r = ui.min_rect();
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));

        if model.macros.macros().is_empty() {
            widgets::empty_state_icon(
                ui,
                Icon::Workflow,
                &t("macros.empty"),
                Some(&t("macros.emptyHint")),
            );
        } else {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for def in model.macros.macros() {
                        let selected = self.selected.as_deref() == Some(def.id.as_str());
                        let (name, dirty) = match (selected, self.draft.draft()) {
                            (true, Some(d)) => (d.name.clone(), self.draft.dirty()),
                            _ => (def.name.clone(), false),
                        };
                        if list_row(ui, p, def, &name, selected, dirty, model).clicked()
                            && !selected
                        {
                            picked = Some(def.id.clone());
                        }
                    }
                });
        }
        if create {
            self.guarded(bridge, model, Guarded::Create, now);
        }
        if let Some(id) = picked {
            self.guarded(bridge, model, Guarded::Select(id), now);
        }
    }

    fn editor_pane(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        now: f64,
    ) {
        let Some(snapshot) = self.draft.draft().cloned() else {
            widgets::empty_state_icon(
                ui,
                Icon::Workflow,
                &t("macros.selectHint"),
                Some(&t("macros.selectHintBody")),
            );
            return;
        };
        let dirty = self.draft.dirty();
        let issues: Vec<Issue> = validate_macro(&normalize_macro(&snapshot));
        let errors = error_count(&issues);
        let latest = model.macros.latest_run(&snapshot.id).cloned();
        let saving = self.save.is_some();

        // Header bar.
        let mut duplicate = false;
        let mut export_one = false;
        let mut delete = false;
        let mut revert = false;
        let mut save = false;
        crate::widgets::opaque_frame(ui, p.surface_2, egui::Margin::symmetric(12, 0), |ui| {
            ui.set_height(36.0);
            ui.set_width(ui.available_width());
            ui.horizontal_centered(|ui| {
                let name = if snapshot.name.is_empty() {
                    t("macros.unnamed").into_owned()
                } else {
                    snapshot.name.clone()
                };
                ui.add(egui::Label::new(RichText::new(name).strong().color(p.fg)).truncate());
                if dirty {
                    ed::badge(ui, &t("macros.unsaved"), p.warn);
                }
                if errors > 0 {
                    ed::badge(
                        ui,
                        &t_with("macros.errorCount", &[("count", &errors.to_string())]),
                        p.err,
                    );
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // BTN-2: [Run] is this page's one primary button; [Save] is secondary.
                    let save_btn = icons::button(
                        ui,
                        ButtonKind::Default,
                        Some(if saving {
                            Icon::LoaderCircle
                        } else {
                            Icon::Save
                        }),
                        &t("common.save"),
                        dirty && errors == 0 && !saving,
                    );
                    let save_btn = widgets::why_disabled(
                        save_btn,
                        widgets::save_blocked(dirty, errors, saving).as_deref(),
                    );
                    save = save_btn.clicked();
                    let revert_btn = icons::button(
                        ui,
                        ButtonKind::Default,
                        Some(Icon::RotateCcw),
                        &t("macros.revert"),
                        dirty,
                    );
                    revert = widgets::why_disabled(
                        revert_btn,
                        widgets::revert_blocked(dirty).as_deref(),
                    )
                    .clicked();
                    // Medium icon button.
                    delete = icons::icon_button_md(ui, Icon::Trash2, &t("common.delete"), false)
                        .clicked();
                    export_one =
                        icons::icon_button_md(ui, Icon::Download, &t("macros.exportThis"), false)
                            .clicked();
                    duplicate =
                        icons::icon_button_md(ui, Icon::Copy, &t("macros.duplicate"), false)
                            .clicked();
                });
            });
        });
        let r = ui.min_rect();
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));

        let busy = self.run.is_some() || self.save.as_ref().is_some_and(|j| j.then_run.is_some());
        let action = self.run_panel(ui, p, model, &snapshot, latest.as_ref(), busy);
        if let Some(a) = action {
            self.on_run_action(bridge, model, a, now);
        }
        if let Some(d) = self.draft.draft_mut() {
            editor::show(ui, p, &mut self.editor, d, &issues, latest.as_ref());
        }

        if save {
            self.save_draft(bridge, model, None, now);
        }
        if revert {
            self.confirm_revert = true;
        }
        if delete {
            self.confirm_delete = true;
        }
        if duplicate {
            self.guarded(bridge, model, Guarded::Duplicate, now);
        }
        if export_one {
            if errors > 0 {
                warn(model, t("macros.fixErrors").into_owned(), now);
            } else if let Ok(def) = to_macro_def(&normalize_macro(&snapshot)) {
                let file = format!(
                    "{}.json",
                    widgets::files::safe_file_name(&def.name, "macro")
                );
                self.export_macros(model, std::slice::from_ref(&def), file, now);
            }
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
        self.files.show_prompt(
            ctx,
            bridge,
            "macros.import.pathTitle",
            "macros.import.pathHint",
        );
        if let Some(modal) = &mut self.import_modal {
            let existing: HashSet<&str> = model
                .macros
                .macros()
                .iter()
                .map(|m| m.id.as_str())
                .collect();
            let collisions = modal
                .accepted
                .iter()
                .filter(|m| existing.contains(m.id.as_str()))
                .count();
            match import::show(ctx, p, modal, collisions, self.import_apply.is_some()) {
                Some(ImportChoice::Apply(overwrite)) => {
                    self.apply_import(bridge, model, overwrite, now);
                }
                Some(ImportChoice::Close) => self.import_modal = None,
                None => {}
            }
        }
        if self.guard.is_some() {
            match ed::confirm_dialog(
                ctx,
                "macros_discard",
                &t("macros.discardTitle"),
                &t("macros.discardBody"),
                &t("macros.discard"),
                true,
            ) {
                Some(Confirmed::Yes) => {
                    if let Some(action) = self.guard.take() {
                        self.perform(bridge, model, action, now);
                    }
                }
                Some(Confirmed::No) => self.guard = None,
                None => {}
            }
        }
        if self.confirm_delete {
            let name = self
                .draft
                .draft()
                .map(|d| d.name.clone())
                .unwrap_or_default();
            match ed::confirm_dialog(
                ctx,
                "macros_delete",
                &t("macros.deleteTitle"),
                &t_with("macros.deleteBody", &[("name", &name)]),
                &t("common.delete"),
                true,
            ) {
                Some(Confirmed::Yes) => {
                    if self.delete.is_none()
                        && let Some(d) = self.draft.draft()
                    {
                        let id = d.id.clone();
                        let call_id = id.clone();
                        self.delete = Some((
                            id,
                            bridge.call(move |c| async move { c.macros_delete(call_id).await }),
                        ));
                    }
                }
                Some(Confirmed::No) => self.confirm_delete = false,
                None => {}
            }
        }
        if self.confirm_revert {
            match ed::confirm_dialog(
                ctx,
                "macros_revert",
                &t("macros.revertTitle"),
                &t("macros.revertBody"),
                &t("macros.revert"),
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

/// One macro of the list: name, step count · repeat · description, run state dot.
fn list_row(
    ui: &mut Ui,
    p: &Palette,
    def: &MacroDef,
    name: &str,
    selected: bool,
    dirty: bool,
    model: &Model,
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
    // Run state dot.
    if let Some(run) = model.macros.latest_run(&def.id) {
        let color = if run.finished {
            run_panel::state_color(p, run.state, run.failed_iterations)
        } else {
            worker_ui::theme::STATE_GREEN
        };
        painter.circle_filled(egui::pos2(right - 4.0, rect.top() + 14.0), 4.0, color);
        right -= 14.0;
    }
    if dirty {
        painter.circle_filled(egui::pos2(right - 3.0, rect.top() + 14.0), 3.0, p.warn);
        right -= 12.0;
    }
    let name = if name.is_empty() {
        t("macros.unnamed").into_owned()
    } else {
        name.to_owned()
    };
    let max_w = (right - rect.left() - 10.0).max(20.0);
    let g = ed::elided(
        painter,
        &name,
        egui::TextStyle::Body.resolve(ui.style()),
        p.fg,
        max_w,
    );
    painter.galley(egui::pos2(rect.left() + 10.0, rect.top() + 6.0), g, p.fg);
    let steps = def.steps.len().to_string();
    let mut sub = format!(
        "{} · ×{}",
        t_with("macros.stepCount", &[("count", &steps)]),
        def.repeat
    );
    if !def.description.is_empty() {
        sub.push_str(" · ");
        sub.push_str(&def.description);
    }
    let g = ed::elided(
        painter,
        &sub,
        egui::TextStyle::Small.resolve(ui.style()),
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

fn fail(model: &mut Model, e: &CoreError, title_key: &str, now: f64) {
    toast::push_error(&mut model.toasts, e, Some(t(title_key).into_owned()), now);
}

/// A failure that is not a core error (conversion of an already validated draft).
fn internal_error(model: &mut Model, detail: &str, title_key: &str, now: f64) {
    tracing::warn!("{title_key}: {detail}");
    model.toasts.push(
        ToastKind::Error,
        t(title_key).into_owned(),
        Some(detail.to_owned()),
        now,
    );
}

fn warn(model: &mut Model, title: String, now: f64) {
    model.toasts.push(ToastKind::Warn, title, None, now);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::{Backend, Bridge};
    use crate::model::macros::edit::{StepType, new_macro, new_step};
    use crate::widgets::test_util::{for_each_shape, test_ctx};
    use ble_core::types::{MacroProgress, MacroRunState};

    fn progress(id: &str, state: MacroRunState, step: Option<u32>, passed: u32) -> MacroProgress {
        MacroProgress {
            run_id: "r1".into(),
            macro_id: id.into(),
            address: "00:00:5E:00:53:01".into(),
            state,
            iteration: 0,
            step_index: step,
            message: None,
            elapsed_ms: 91.8,
            passed_iterations: passed,
            failed_iterations: 0,
        }
    }

    /// The same in both languages and with every kind of step (the check of all pages).
    #[test]
    fn the_macro_page_fits_760_in_both_languages() {
        for t in [
            StepType::Connect,
            StepType::Write,
            StepType::Read,
            StepType::Subscribe,
            StepType::WaitNotify,
            StepType::Delay,
            StepType::Comment,
            StepType::Disconnect,
        ] {
            fits_with_step(t);
        }
    }

    fn fits_with_step(t: StepType) {
        use crate::fit_tests::{PAGE_H, PAGE_W, bridge};
        crate::widgets::test_util::assert_fits(
            &format!("macros, {t:?} step"),
            PAGE_W,
            PAGE_H,
            None,
            |ctx| {
                let bridge = bridge(ctx);
                let mut model = Model::default();
                let mut page = MacrosPage::new(&bridge);
                let mut draft = new_macro("UART");
                draft.description = "A description long enough to fill a line of the form".into();
                for t in [StepType::Connect, t] {
                    // A short UUID: the text of a field longer than the field is clipped on purpose.
                    draft.steps.push(new_step(t, "2A00"));
                }
                let id = draft.id.clone();
                let def = crate::model::macros::edit::to_macro_def(&draft).expect("a valid macro");
                model.macros.set_list(vec![def]);
                page.draft.load(Some(draft));
                for p in [
                    progress(&id, MacroRunState::Running, Some(0), 0),
                    progress(&id, MacroRunState::StepFail, Some(1), 0),
                    progress(&id, MacroRunState::Failed, None, 0),
                ] {
                    model.macros.apply_progress(&p, 1000.0);
                }
                move |ui: &mut Ui| page.show(ui, &bridge, &mut model)
            },
        );
    }

    /// At 760 px the page's right column is about 420 wide: everything in it (the run bar, its
    /// status row and progress bar, the form's inputs, the steps) stays inside it, nothing is cut
    /// at the window's right edge. The text is also tried 15 % and 30 % larger, as Linux's
    /// Noto Sans CJK is wider than Windows' Malgun Gothic.
    #[test]
    fn the_macro_page_fits_the_window_at_760() {
        for (grow, width) in [1.0_f32, 1.15, 1.3]
            .into_iter()
            .flat_map(|g| [(g, 1100.0 - 77.0), (g, 760.0 - 77.0)])
        {
            let ctx = test_ctx();
            ctx.all_styles_mut(|s| {
                for f in s.text_styles.values_mut() {
                    f.size *= grow;
                }
            });
            let dir = std::env::temp_dir()
                .join(format!("app-egui-macros-760-{grow}-{}", std::process::id()));
            let bridge = Bridge::start(dir, ctx.clone(), Backend::Null).expect("bridge");
            let mut model = Model::default();
            let mut page = MacrosPage::new(&bridge);
            let mut draft = new_macro("UART");
            draft.description = "A description long enough to fill a line of the form".into();
            for t in [
                StepType::Connect,
                StepType::Write,
                StepType::Read,
                StepType::Disconnect,
            ] {
                draft
                    .steps
                    .push(new_step(t, "00002a00-0000-1000-8000-00805f9b34fb"));
            }
            let id = draft.id.clone();
            // The page shows its editor only once the list is loaded.
            let def = crate::model::macros::edit::to_macro_def(&draft).expect("a valid macro");
            model.macros.set_list(vec![def]);
            page.draft.load(Some(draft));
            for p in [
                progress(&id, MacroRunState::Running, Some(0), 0),
                progress(&id, MacroRunState::StepOk, Some(0), 0),
                progress(&id, MacroRunState::IterationDone, None, 1),
                progress(&id, MacroRunState::Done, None, 1),
            ] {
                model.macros.apply_progress(&p, 1000.0);
            }
            // The window is 1100 or 760 wide; the navigation rail takes 77 of it.
            let mut cut: Vec<(String, f32)> = Vec::new();
            let mut dots: Vec<egui::epaint::CircleShape> = Vec::new();
            let mut words: Vec<(String, egui::Rect)> = Vec::new();
            for _ in 0..6 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 600.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| page.show(ui, &bridge, &mut model));
                out.textures_delta.clear();
                cut.clear();
                dots.clear();
                words.clear();
                crate::widgets::test_util::for_each_text(&out, &mut |t| {
                    words.push((
                        t.galley.text().to_owned(),
                        t.galley.rect.translate(t.pos.to_vec2()),
                    ));
                });
                for_each_shape(&out, &mut |s| {
                    // The passed / failed dots of the status row (the run panel is above y 300).
                    if let egui::Shape::Circle(c) = s
                        && c.center.y < 300.0
                        && c.center.x > 260.0
                    {
                        dots.push(*c);
                    }
                    let r = s.visual_bounding_rect();
                    // (A shape as wide as the window is a background.)
                    if r.is_finite() && r.width() < width - 1.0 && r.right() > width + 0.5 {
                        let what: String = format!("{s:?}").chars().take(60).collect();
                        cut.push((what, r.right()));
                    }
                });
            }
            // Two dots, drawn as circles of the old size (a glyph in the text was larger).
            assert_eq!(
                dots.iter().map(|d| d.radius).collect::<Vec<_>>(),
                [3.5, 3.5],
                "text x{grow}, {width}: the status dots"
            );
            // Each dot is at the left of its own word, at the middle of the word's height (also
            // when the row wraps and the group is on a second line).
            for (dot, key) in dots.iter().zip(["macros.run.passed", "macros.run.failed"]) {
                let word = crate::i18n::t(key);
                let (_, rect) = words
                    .iter()
                    .find(|(text, r)| text.starts_with(word.as_ref()) && r.center().y < 300.0)
                    .unwrap_or_else(|| panic!("the word {word:?} was drawn"));
                assert!(
                    dot.center.y >= rect.top() && dot.center.y <= rect.bottom(),
                    "text x{grow}, {width}: dot y {} outside the word's rows {rect:?}",
                    dot.center.y
                );
                assert!(
                    dot.center.x + dot.radius <= rect.left(),
                    "text x{grow}, {width}: the dot ({}) is not left of the word ({rect:?})",
                    dot.center.x + dot.radius
                );
            }
            assert!(
                cut.is_empty(),
                "text x{grow}: cut at the right edge ({width}): {cut:#?}"
            );
        }
    }
}
