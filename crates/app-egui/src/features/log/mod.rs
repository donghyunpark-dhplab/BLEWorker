//! Packet-log dock and its command side. Drawn below every tab by the shell (`app.rs` owns the splitter /
//! height); this module draws the header row (title, count, search, address, filter, auto-scroll,
//! note, record, export, clear, collapse), the virtualized table and the detail pane, and runs
//! the log commands (`log_query`, `log_clear`, `log_note`, `log_set_recording`, `log_export`,
//! `log_set_capacity`). Failures become toasts (ARCHITECTURE §9.1).

pub mod detail;
mod files;
mod filter_popover;
#[cfg(feature = "sim")]
mod sim_demo;
pub mod table;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use ble_core::CoreError;
use ble_core::types::LogFilter;
use ble_core::types::{LogDir, LogEntry, LogExportFormat, LogRole};
use eframe::egui::{self, Align, Layout, Rect, RichText, Sense, Stroke, Ui, UiBuilder, pos2, vec2};

use crate::bridge::{Bridge, Pending, poll_slot};
use crate::i18n::{fmt_count, t, t_with};
use crate::model::Model;
use crate::model::log::filter::normalize;
use crate::model::log::format::base_name;
use crate::model::log::{BACKEND_LOG_DEFAULT_CAPACITY, ui_capacity};
use crate::model::toast::ToastKind;
use crate::model::ui::{DockModel, LOG_DOCK_HEADER_HEIGHT};
use crate::theme::Palette;
use crate::toast;
use crate::widgets::editor;
use crate::widgets::icons::{self, ButtonKind, Icon};
use worker_ui::dialog::{Answer, Dialog, DialogButtons};
use worker_ui::icons::ICON_SMALL;

const EXPORT_FORMATS: [LogExportFormat; 3] = [
    LogExportFormat::Csv,
    LogExportFormat::Jsonl,
    LogExportFormat::Txt,
];
/// Search box debounce.
const SEARCH_DEBOUNCE: f64 = 0.15;
const DETAIL_MIN: f32 = 280.0;
const DETAIL_MAX: f32 = 720.0;
const DETAIL_DEFAULT: f32 = 400.0;
/// Width of the grab strip between table and detail.
const DETAIL_SPLITTER: f32 = 4.0;

pub fn role_key(r: LogRole) -> &'static str {
    match r {
        LogRole::Central => "log.role.central",
        LogRole::Peripheral => "log.role.peripheral",
        LogRole::System => "log.role.system",
    }
}

pub fn dir_key(d: LogDir) -> &'static str {
    match d {
        LogDir::Tx => "log.dir.tx",
        LogDir::Rx => "log.dir.rx",
        LogDir::Info => "log.dir.info",
        LogDir::Error => "log.dir.error",
    }
}

pub fn dir_name_key(d: LogDir) -> &'static str {
    match d {
        LogDir::Tx => "log.dirName.tx",
        LogDir::Rx => "log.dirName.rx",
        LogDir::Info => "log.dirName.info",
        LogDir::Error => "log.dirName.error",
    }
}

fn export_label_key(f: LogExportFormat) -> &'static str {
    match f {
        LogExportFormat::Csv => "log.exportAs.csv",
        LogExportFormat::Jsonl => "log.exportAs.jsonl",
        LogExportFormat::Txt => "log.exportAs.txt",
    }
}

/// Result of the start-up load: the capacity command's error (if any) and the newest entries.
type InitialLoad = (Option<CoreError>, Vec<LogEntry>);

/// What a save dialog is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveTarget {
    Export(LogExportFormat),
    Recording,
}

/// In-app "save to" prompt, used when no system file dialog is available.
struct PathPrompt {
    target: SaveTarget,
    text: String,
    /// Focus the text field on the frame after opening.
    focus: bool,
}

#[derive(Default)]
struct NoteDialog {
    open: bool,
    text: String,
    /// Focus the text field on the frame after opening.
    focus: bool,
}

/// Below this header width the dock header packs tighter (icon buttons, shorter search).
const NARROW_HEAD: f32 = 900.0;
/// The width of the search field, and its least.
const SEARCH_W: f32 = 192.0;
const SEARCH_MIN: f32 = 80.0;
/// What follows the search field: the address filter (150), the filter button and the gaps.
const FILTERS_W: f32 = 290.0;

pub struct LogDock {
    initial: Option<Pending<InitialLoad>>,
    clear: Option<Pending<()>>,
    /// "Clear log" asked; the confirmation is open (WIN-3, N10).
    confirm_clear: bool,
    note: Option<Pending<()>>,
    /// `log_set_recording` in flight: `Some(path)` = starting, `None` = stopping.
    record: Option<(Option<String>, Pending<()>)>,
    export: Option<(String, Pending<u64>)>,
    capacity: Option<(u32, Pending<()>)>,
    /// A save dialog the user asked for; opened by [`Self::open_dialogs`] (needs the window).
    dialog_request: Option<SaveTarget>,
    dialog: Option<(SaveTarget, Pending<files::SavePick>)>,
    path_prompt: Option<PathPrompt>,
    #[cfg(feature = "sim")]
    demo: Option<Pending<()>>,
    /// Filter at the time the export was chosen (the export runs after the dialog).
    export_filter: LogFilter,

    search_draft: String,
    /// Time of the last search edit not yet applied.
    search_edited: Option<f64>,
    note_dialog: NoteDialog,
    detail_width: f32,
    detail_drag_start: f32,
    dump_width: usize,
    table: table::TableState,
}

impl LogDock {
    /// Issues the start-up load: re-applies the stored backend capacity (when not the default)
    /// and loads the newest entries with `log_query`.
    pub fn new(bridge: &Bridge, model: &mut Model) -> LogDock {
        let capacity = model.log.capacity();
        let limit = u32::try_from(ui_capacity(capacity)).unwrap_or(u32::MAX);
        model.log.begin_initial_load();
        let initial = bridge.call(move |c| async move {
            let cap_err = if capacity == BACKEND_LOG_DEFAULT_CAPACITY {
                None
            } else {
                c.log_set_capacity(capacity).await.err()
            };
            let entries = c.log_query(None, limit, None).await?;
            Ok((cap_err, entries))
        });
        LogDock {
            initial: Some(initial),
            clear: None,
            confirm_clear: false,
            note: None,
            record: None,
            export: None,
            capacity: None,
            dialog_request: None,
            dialog: None,
            path_prompt: None,
            #[cfg(feature = "sim")]
            demo: sim_demo::start(bridge),
            export_filter: LogFilter::default(),
            search_draft: String::new(),
            search_edited: None,
            note_dialog: NoteDialog::default(),
            detail_width: DETAIL_DEFAULT,
            detail_drag_start: DETAIL_DEFAULT,
            dump_width: 8,
            table: table::TableState::default(),
        }
    }

    /// Collects finished commands. Called every frame (dock expanded or not).
    pub fn poll(&mut self, bridge: &Bridge, model: &mut Model, now: f64) {
        match poll_slot(&mut self.initial) {
            Some(Ok((cap_err, entries))) => {
                if let Some(e) = cap_err {
                    toast::push_error(
                        &mut model.toasts,
                        &e,
                        Some(t("settings.logBufferFailed").into_owned()),
                        now,
                    );
                }
                model.log.finish_initial_load(Some(entries));
            }
            Some(Err(e)) => {
                toast::push_error(&mut model.toasts, &e, None, now);
                model.log.finish_initial_load(None);
            }
            None => {}
        }
        match poll_slot(&mut self.clear) {
            Some(Ok(())) => model.log.clear(),
            Some(Err(e)) => fail(model, &e, "log.clearFailed", now),
            None => {}
        }
        match poll_slot(&mut self.note) {
            Some(Ok(())) => {
                self.note_dialog.text.clear();
                self.note_dialog.open = false;
            }
            Some(Err(e)) => fail(model, &e, "log.noteFailed", now),
            None => {}
        }
        if let Some((target, pending)) = &mut self.record
            && let Some(r) = pending.poll()
        {
            let target = target.take();
            self.record = None;
            match (r, target) {
                (Ok(()), Some(path)) => {
                    model.toasts.push(
                        ToastKind::Info,
                        t("log.recordStarted").into_owned(),
                        Some(path.clone()),
                        now,
                    );
                    model.log.recording_path = Some(path);
                }
                (Ok(()), None) => {
                    let old = model.log.recording_path.take();
                    model.toasts.push(
                        ToastKind::Info,
                        t("log.recordStopped").into_owned(),
                        old,
                        now,
                    );
                }
                (Err(e), _) => fail(model, &e, "log.recordFailed", now),
            }
        }
        if let Some((path, pending)) = &mut self.export
            && let Some(r) = pending.poll()
        {
            let path = std::mem::take(path);
            self.export = None;
            match r {
                Ok(n) => {
                    let count = fmt_count(n);
                    model.toasts.push(
                        ToastKind::Success,
                        t_with("log.exported", &[("count", &count)]),
                        Some(path),
                        now,
                    );
                }
                Err(e) => fail(model, &e, "log.exportFailed", now),
            }
        }
        if let Some((n, pending)) = &mut self.capacity
            && let Some(r) = pending.poll()
        {
            let n = *n;
            self.capacity = None;
            match r {
                Ok(()) => {
                    model.log.set_capacity(n);
                    let count = fmt_count(u64::from(n));
                    model.toasts.push(
                        ToastKind::Success,
                        t_with("settings.logBufferSaved", &[("count", &count)]),
                        None,
                        now,
                    );
                }
                Err(e) => fail(model, &e, "settings.logBufferFailed", now),
            }
        }
        if let Some((target, pending)) = &mut self.dialog
            && let Some(r) = pending.poll()
        {
            let target = *target;
            self.dialog = None;
            match r {
                Ok(files::SavePick::Picked(path)) => self.start_file_command(bridge, target, path),
                Ok(files::SavePick::Cancelled) => {}
                Ok(files::SavePick::AskInApp(path)) => {
                    self.path_prompt = Some(PathPrompt {
                        target,
                        text: path.display().to_string(),
                        focus: true,
                    });
                }
                Err(e) => {
                    let key = match target {
                        SaveTarget::Export(_) => "log.exportFailed",
                        SaveTarget::Recording => "log.recordFailed",
                    };
                    fail(model, &e, key, now);
                }
            }
        }
        #[cfg(feature = "sim")]
        if let Some(Err(e)) = poll_slot(&mut self.demo) {
            toast::push_error(&mut model.toasts, &e, None, now);
        }
    }

    /// Opens the note dialog (tests).
    #[cfg(test)]
    pub fn open_note(&mut self) {
        self.note_dialog.open = true;
        self.note_dialog.focus = true;
    }

    /// Whether one of the dock's own dialogs (note, save path, clear confirmation) is open: the
    /// window behind a card is disabled (SRF-2).
    pub fn card_open(&self) -> bool {
        self.note_dialog.open || self.path_prompt.is_some() || self.confirm_clear
    }

    /// Opens a requested save dialog. Called by the shell after drawing, with the window
    /// (dialog parent); no-op when nothing was requested.
    pub fn open_dialogs(&mut self, bridge: &Bridge, frame: Option<&eframe::Frame>) {
        let Some(target) = self.dialog_request.take() else {
            return;
        };
        if self.dialog.is_some() || self.path_prompt.is_some() {
            return;
        }
        let pending = match target {
            SaveTarget::Export(f) => files::pick_save_path(bridge, frame, "bleworker-log", f),
            SaveTarget::Recording => {
                files::pick_save_path(bridge, frame, "bleworker-recording", LogExportFormat::Jsonl)
            }
        };
        self.dialog = Some((target, pending));
    }

    /// Path picked: run the export (with the current filter) / start the recording.
    fn start_file_command(&mut self, bridge: &Bridge, target: SaveTarget, path: PathBuf) {
        let path = path.display().to_string();
        match target {
            SaveTarget::Export(format) => {
                if self.export.is_none() {
                    let filter = normalize(&self.export_filter);
                    let p = path.clone();
                    let pending =
                        bridge.call(move |c| async move { c.log_export(p, format, filter).await });
                    self.export = Some((path, pending));
                }
            }
            SaveTarget::Recording => self.start_recording(bridge, Some(path)),
        }
    }

    /// `Some(path)` starts recording to `path`, `None` stops.
    fn start_recording(&mut self, bridge: &Bridge, path: Option<String>) {
        if self.record.is_some() {
            return;
        }
        let arg = path.clone();
        let pending = bridge.call(move |c| async move { c.log_set_recording(arg).await });
        self.record = Some((path, pending));
    }

    /// Changes the backend ring-buffer capacity (settings screen); the UI buffer follows and
    /// the value is persisted with the UI settings once the core accepted it.
    pub fn set_capacity(&mut self, bridge: &Bridge, capacity: u32) {
        if self.capacity.is_some() {
            return;
        }
        let pending = bridge.call(move |c| async move { c.log_set_capacity(capacity).await });
        self.capacity = Some((capacity, pending));
    }

    /// A `log_set_capacity` call is in flight (the settings control waits for it).
    pub fn capacity_busy(&self) -> bool {
        self.capacity.is_some()
    }

    fn busy_recording(&self) -> bool {
        self.record.is_some()
            || matches!(self.dialog, Some((SaveTarget::Recording, _)))
            || matches!(&self.path_prompt, Some(p) if p.target == SaveTarget::Recording)
    }

    fn busy_export(&self) -> bool {
        self.export.is_some()
            || matches!(self.dialog, Some((SaveTarget::Export(_), _)))
            || matches!(&self.path_prompt, Some(p) if matches!(p.target, SaveTarget::Export(_)))
    }
}

fn fail(model: &mut Model, e: &CoreError, title_key: &str, now: f64) {
    toast::push_error(&mut model.toasts, e, Some(t(title_key).into_owned()), now);
}

// ───────────────────────────── drawing ─────────────────────────────

impl LogDock {
    /// Draws the dock into `ui` (everything below the shell's splitter).
    pub fn show(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        dock: &mut DockModel,
    ) {
        let now = ui.input(|i| i.time);
        self.apply_search(model, now, ui.ctx());
        let rect = ui.available_rect_before_wrap();
        let head = Rect::from_min_size(rect.min, vec2(rect.width(), LOG_DOCK_HEADER_HEIGHT));
        self.header(ui, p, bridge, model, dock, head);
        self.note_modal(ui.ctx(), p, bridge);
        self.path_modal(ui.ctx(), p, bridge);
        if dock.collapsed {
            // Nothing to compensate while the table is not shown.
            model.log.take_view_trimmed();
            return;
        }
        let body = Rect::from_min_max(pos2(rect.left(), head.bottom()), rect.max);
        if body.height() <= 0.0 {
            return;
        }
        let show_detail = model.log.selected_entry().is_some();
        if model.log.selected().is_some() && !show_detail {
            model.log.select(None);
        }
        let detail_w = if show_detail {
            self.detail_width
                .clamp(DETAIL_MIN, DETAIL_MAX)
                .min((body.width() - 200.0).max(DETAIL_MIN))
        } else {
            0.0
        };
        let table_rect = if show_detail {
            Rect::from_min_max(
                body.min,
                pos2(body.right() - detail_w - DETAIL_SPLITTER, body.bottom()),
            )
        } else {
            body
        };
        ui.scope_builder(UiBuilder::new().max_rect(table_rect), |ui| {
            ui.set_clip_rect(table_rect.intersect(ui.clip_rect()));
            table::show(ui, p, &mut model.log, &model.conn, &mut self.table);
        });
        if !show_detail {
            return;
        }
        // Splitter between table and detail.
        let split = Rect::from_min_max(
            pos2(table_rect.right(), body.top()),
            pos2(table_rect.right() + DETAIL_SPLITTER, body.bottom()),
        );
        let resp = ui
            .interact(
                split,
                ui.scope_id().with("log_detail_splitter"),
                Sense::drag(),
            )
            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        if resp.drag_started() {
            self.detail_drag_start = detail_w;
        }
        if resp.dragged() {
            let total = resp.total_drag_delta().map_or(0.0, |d| d.x);
            self.detail_width = (self.detail_drag_start - total).clamp(DETAIL_MIN, DETAIL_MAX);
        }
        let line = if resp.hovered() || resp.dragged() {
            p.accent
        } else {
            p.line
        };
        ui.painter()
            .vline(split.center().x, split.y_range(), Stroke::new(1.0, line));
        let detail_rect = Rect::from_min_max(pos2(split.right(), body.top()), body.max);
        let action = ui
            .scope_builder(UiBuilder::new().max_rect(detail_rect), |ui| {
                ui.set_clip_rect(detail_rect.intersect(ui.clip_rect()));
                let entry = model.log.selected_entry()?;
                detail::show(ui, p, entry, &mut self.dump_width)
            })
            .inner;
        match action {
            Some(detail::DetailAction::Close) => model.log.select(None),
            Some(detail::DetailAction::Copy(text)) => {
                ui.ctx().copy_text(text);
                model.toasts.push(
                    ToastKind::Success,
                    t("common.copied").into_owned(),
                    None,
                    now,
                );
            }
            None => {}
        }
    }

    /// Applies the debounced search text; keeps the draft in sync when the filter text was
    /// changed elsewhere (reset).
    fn apply_search(&mut self, model: &mut Model, now: f64, ctx: &egui::Context) {
        let current = model.log.filter().text.clone().unwrap_or_default();
        match self.search_edited {
            None => {
                if self.search_draft != current {
                    self.search_draft = current;
                }
            }
            Some(at) if now - at >= SEARCH_DEBOUNCE => {
                self.search_edited = None;
                let text = self.search_draft.clone();
                model
                    .log
                    .update_filter(|f| f.text = (!text.is_empty()).then_some(text));
            }
            Some(at) => {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                    (SEARCH_DEBOUNCE - (now - at)).max(0.0),
                ));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn header(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        dock: &mut DockModel,
        head: Rect,
    ) {
        crate::widgets::face_painter(ui).rect_filled(head, 0.0, p.surface_2);
        ui.painter().hline(
            head.x_range(),
            head.bottom() - 0.5,
            Stroke::new(1.0, p.line),
        );
        // Double-click on the bare header toggles (widgets added later take precedence).
        let bg = ui.interact(head, ui.scope_id().with("log_dock_header"), Sense::click());
        if bg.double_clicked() {
            dock.toggle();
        }
        if self.confirm_clear {
            match editor::confirm_dialog(
                ui.ctx(),
                "log_clear",
                &t("log.clear"),
                &t("log.clearBody"),
                &t("common.clear"),
                true,
            ) {
                Some(editor::Confirmed::Yes) => {
                    self.confirm_clear = false;
                    if self.clear.is_none() {
                        self.clear = Some(bridge.call(|c| async move { c.log_clear().await }));
                    }
                }
                Some(editor::Confirmed::No) => self.confirm_clear = false,
                None => {}
            }
        }
        let now = ui.input(|i| i.time);
        let collapsed = dock.collapsed;

        // Right group first (right-to-left), then the left group gets what remains.
        // SPC-1: in a narrow window (760 px) Export and Record become icon buttons and the search
        // field takes what room is left, so the filter button stays on screen.
        let narrow = head.width() < NARROW_HEAD;
        let right = ui
            .scope_builder(
                UiBuilder::new()
                    .max_rect(head.shrink2(vec2(4.0, 0.0)))
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (icon, key) = if collapsed {
                        (Icon::ChevronUp, "log.expand")
                    } else {
                        (Icon::ChevronDown, "log.collapse")
                    };
                    if icons::icon_button(ui, icon, &t(key), false).clicked() {
                        dock.toggle();
                    }
                    if icons::icon_button(ui, Icon::Trash2, &t("log.clear"), false).clicked()
                        && self.clear.is_none()
                    {
                        self.confirm_clear = true;
                    }
                    self.export_menu(ui, p, model, narrow);
                    self.record_button(ui, bridge, model, narrow);
                    if icons::icon_button(ui, Icon::StickyNote, &t("log.note"), false).clicked() {
                        self.note_dialog.open = true;
                        self.note_dialog.focus = true;
                    }
                    if !collapsed {
                        let on = model.log.autoscroll();
                        if icons::icon_button(ui, Icon::ArrowDownToLine, &t("log.autoScroll"), on)
                            .clicked()
                        {
                            model.log.set_autoscroll(!on);
                            if !on {
                                self.table.jump_to_latest();
                            }
                        }
                    }
                },
            )
            .response
            .rect;

        let left_rect = Rect::from_min_max(
            pos2(head.left() + 10.0, head.top()),
            pos2((right.left() - 8.0).max(head.left() + 10.0), head.bottom()),
        );
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(left_rect)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.set_clip_rect(left_rect.intersect(ui.clip_rect()));
                ui.spacing_mut().item_spacing.x = 6.0;
                let (r, _) = ui.allocate_exact_size(vec2(ICON_SMALL, ICON_SMALL), Sense::hover());
                icons::paint(ui.painter(), r, Icon::ScrollText, p.fg_muted);
                ui.label(RichText::new(t("log.title")).strong().color(p.fg_muted));
                self.count(ui, p, model);
                if !collapsed {
                    ui.add_space(8.0);
                    // Room for the address filter and the filter button after the field.
                    let search_w = (ui.available_width() - FILTERS_W).clamp(SEARCH_MIN, SEARCH_W);
                    let field = egui::TextEdit::singleline(&mut self.search_draft)
                        .hint_text(t("log.search"))
                        .desired_width(search_w)
                        .font(egui::TextStyle::Body);
                    // As high as the buttons and the drop-down beside it, not a field's 34: the
                    // band is only that high, and the field's lower border was cut off. The
                    // frame's vertical margin is what is left of the height around the text.
                    let id = ui.next_auto_id();
                    let field = worker_ui::widgets::text_edit(ui, field, false);
                    let mut frame = worker_ui::widgets::field_frame(ui, id, false);
                    let row_h = ui.text_style_height(&egui::TextStyle::Body);
                    let stroke = frame.stroke.width.ceil();
                    let pad = (((worker_ui::theme::CONTROL_HEIGHT - row_h) / 2.0).floor() - stroke)
                        .max(0.0) as i8;
                    frame.inner_margin.top = pad;
                    frame.inner_margin.bottom = pad;
                    let field = field
                        .frame(frame)
                        .min_size(vec2(0.0, worker_ui::theme::CONTROL_HEIGHT));
                    let resp = ui.add(field);
                    if resp.changed() {
                        self.search_edited = Some(now);
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_secs_f64(
                                SEARCH_DEBOUNCE,
                            ));
                    }
                    address_filter(ui, model);
                    filter_popover::show(ui, p, &mut model.log);
                }
            },
        );
    }

    fn count(&self, ui: &mut Ui, p: &Palette, model: &Model) {
        let shown = model.log.view_len() as u64;
        let total = model.log.total() as u64;
        let text = if shown == total {
            fmt_count(total)
        } else {
            format!("{} / {}", fmt_count(shown), fmt_count(total))
        };
        let title = t_with(
            "log.countTitle",
            &[
                ("shown", &fmt_count(shown)),
                ("total", &fmt_count(total)),
                ("received", &fmt_count(model.log.received)),
            ],
        );
        ui.label(RichText::new(text).monospace().color(p.fg_faint))
            .on_hover_text(title);
    }

    fn record_button(&mut self, ui: &mut Ui, bridge: &Bridge, model: &Model, narrow: bool) {
        let busy = self.busy_recording();
        let resp = if narrow {
            let (icon, tip) = match &model.log.recording_path {
                Some(path) => (Icon::Square, t_with("log.recordingTo", &[("path", path)])),
                None => (Icon::Circle, t("log.record").into_owned()),
            };
            let icon = if busy { Icon::LoaderCircle } else { icon };
            icons::icon_button(ui, icon, &tip, model.log.recording_path.is_some())
        } else {
            match &model.log.recording_path {
                Some(path) => icons::button(
                    ui,
                    ButtonKind::Default,
                    Some(if busy {
                        Icon::LoaderCircle
                    } else {
                        Icon::Square
                    }),
                    base_name(path),
                    !busy,
                )
                .on_hover_text(t_with("log.recordingTo", &[("path", path)])),
                None => icons::button(
                    ui,
                    ButtonKind::Default,
                    Some(if busy {
                        Icon::LoaderCircle
                    } else {
                        Icon::Circle
                    }),
                    &t("log.recordShort"),
                    !busy,
                )
                .on_hover_text(t("log.record")),
            }
        };
        if resp.clicked() && !busy {
            if model.log.recording_path.is_some() {
                self.start_recording(bridge, None);
            } else {
                self.dialog_request = Some(SaveTarget::Recording);
            }
        }
    }

    fn export_menu(&mut self, ui: &mut Ui, p: &Palette, model: &Model, narrow: bool) {
        let busy = self.busy_export();
        let resp = if narrow {
            let icon = if busy {
                Icon::LoaderCircle
            } else {
                Icon::Download
            };
            icons::icon_button(ui, icon, &t("common.export"), false)
        } else {
            icons::button(
                ui,
                ButtonKind::Default,
                Some(if busy {
                    Icon::LoaderCircle
                } else {
                    Icon::Download
                }),
                &t("common.export"),
                !busy,
            )
        };
        egui::Popup::menu(&resp)
            .align(egui::RectAlign::TOP_END)
            .show(|ui| {
                ui.set_min_width(220.0);
                worker_ui::widgets::menu_items(ui);
                for f in EXPORT_FORMATS {
                    if ui.button(t(export_label_key(f))).clicked() {
                        self.export_filter = model.log.filter().clone();
                        self.dialog_request = Some(SaveTarget::Export(f));
                    }
                }
                ui.separator();
                ui.label(RichText::new(t("log.exportHint")).small().color(p.fg_faint));
            });
    }

    fn note_modal(&mut self, ctx: &egui::Context, p: &Palette, bridge: &Bridge) {
        if !self.note_dialog.open {
            return;
        }
        let busy = self.note.is_some();
        let mut submit = false;
        let mut cancel = false;
        let can = !busy && !self.note_dialog.text.trim().is_empty();
        let title = t("log.noteTitle");
        let primary = t("common.add");
        let cancel_label = t("common.cancel");
        let why = (!can).then(|| {
            if busy {
                t("common.loading")
            } else {
                t("log.notePlaceholder")
            }
        });
        let buttons = DialogButtons::new(&primary, &cancel_label).blocked(why.as_deref());
        let mut open = true;
        let shown =
            Dialog::new("log_note_dialog", &title, 420.0).show(ctx, &mut open, &buttons, |ui| {
                let field = egui::TextEdit::multiline(&mut self.note_dialog.text)
                    .hint_text(t("log.notePlaceholder"))
                    .desired_rows(3)
                    .desired_width(f32::INFINITY);
                let edit = ui.add(worker_ui::widgets::text_edit(ui, field, false));
                if self.note_dialog.focus {
                    edit.request_focus();
                    self.note_dialog.focus = false;
                }
                if edit.has_focus()
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter))
                {
                    submit = true;
                }
                ui.label(RichText::new(t("log.noteHint")).small().color(p.fg_faint));
            });
        match shown.and_then(|s| s.answer) {
            Some(Answer::Primary) => submit = true,
            Some(Answer::Cancel) => cancel = true,
            None => {}
        }
        let text = self.note_dialog.text.trim().to_owned();
        if submit && !busy && !text.is_empty() {
            self.note = Some(bridge.call(move |c| async move { c.log_note(text).await }));
        } else if cancel {
            self.note_dialog.open = false;
        }
    }
}

impl LogDock {
    /// "Save to" prompt when no system file dialog exists (Linux without a desktop portal).
    fn path_modal(&mut self, ctx: &egui::Context, p: &Palette, bridge: &Bridge) {
        let Some(prompt) = &mut self.path_prompt else {
            return;
        };
        let mut submit = false;
        let mut cancel = false;
        let can = !prompt.text.trim().is_empty();
        let title = t("log.savePathTitle");
        let primary = t("common.save");
        let cancel_label = t("common.cancel");
        let why = (!can).then(|| t("log.savePathHint"));
        let buttons = DialogButtons::new(&primary, &cancel_label).blocked(why.as_deref());
        let mut open = true;
        let shown = Dialog::new("log_save_path_dialog", &title, 520.0).show(
            ctx,
            &mut open,
            &buttons,
            |ui| {
                ui.add(
                    egui::Label::new(RichText::new(t("log.savePathHint")).color(p.fg_muted)).wrap(),
                );
                let field = egui::TextEdit::singleline(&mut prompt.text)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY);
                let edit = ui.add(worker_ui::widgets::text_edit(ui, field, false));
                if prompt.focus {
                    edit.request_focus();
                    prompt.focus = false;
                }
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
            },
        );
        match shown.and_then(|s| s.answer) {
            Some(Answer::Primary) => submit = true,
            Some(Answer::Cancel) => cancel = true,
            None => {}
        }
        let path = prompt.text.trim().to_owned();
        let target = prompt.target;
        if submit && !path.is_empty() {
            self.path_prompt = None;
            self.start_file_command(bridge, target, PathBuf::from(path));
        } else if cancel {
            self.path_prompt = None;
        }
    }
}

/// Address select: all addresses seen + the current value.
fn address_filter(ui: &mut Ui, model: &mut Model) {
    let current = model.log.filter().address.clone();
    let all = t("log.allAddresses");
    let mut picked: Option<Option<String>> = None;
    egui::ComboBox::from_id_salt("log_address_filter")
        .width(150.0)
        .selected_text(RichText::new(current.as_deref().unwrap_or(&all)).monospace())
        .show_ui(ui, |ui| {
            worker_ui::widgets::menu_items(ui);
            if ui
                .selectable_label(current.is_none(), all.as_ref())
                .clicked()
            {
                picked = Some(None);
            }
            let mut listed = false;
            for a in model.log.addresses() {
                listed |= current.as_deref() == Some(a);
                let label = RichText::new(a).monospace();
                if ui
                    .selectable_label(current.as_deref() == Some(a), label)
                    .clicked()
                {
                    picked = Some(Some(a.to_owned()));
                }
            }
            if let (Some(c), false) = (&current, listed) {
                let _ = ui.selectable_label(true, RichText::new(c).monospace());
            }
        })
        .response
        .on_hover_text(t("log.col.address"));
    if let Some(a) = picked {
        model.log.update_filter(|f| f.address = a);
    }
}
