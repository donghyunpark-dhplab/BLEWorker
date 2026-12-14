//! Application shell (ARCHITECTURE §4.1):
//!
//! ```text
//! ┌ nav rail ┬ work area (tab) ┐
//! │          ├ log dock        │
//! └ status bar ────────────────┘
//! ```
//!
//! Per frame: drain core events into [`Model`], collect finished commands, draw, persist
//! changed UI settings. Nothing here blocks on the core.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ble_core::types::{AdapterInfo, ConnectionInfo};
use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, Rect, Sense, Stroke, TextStyle, Ui, pos2, vec2,
};
use parking_lot::Mutex;
use worker_ui::icons::ICON_XLARGE;
use worker_ui::status_bar::{StatusRight, status_bar, status_line};
use worker_ui::toast::Toasts;
use worker_ui::widgets::{StateColor, text_width};

use crate::bridge::{Bridge, Pending, poll_slot};
use crate::features::defs::DefsPage;
use crate::features::gatt::GattPage;
use crate::features::log::LogDock;
use crate::features::macros::MacrosPage;
use crate::features::peripheral::PeripheralPage;
use crate::features::radar::RadarPage;
use crate::features::scan::ScanPage;
use crate::features::{self, settings::SettingsView};
use crate::i18n::{self, Locale, fmt_count, t, t_with};
use crate::model::Model;
use crate::model::adapter::AdapterStatus;
use crate::model::ui::{DockModel, Tab, ThemePreference};
use crate::repaint;
use crate::settings::{self, UiSettings};
use crate::theme::{self, Palette};
use crate::{toast, widgets};

/// Minimum nav rail width (68 px); widened to fit the longest label.
const NAV_MIN_WIDTH: f32 = 68.0;
/// Space left and right of a nav label.
const NAV_LABEL_PAD: f32 = 6.0;
const NAV_ITEM_HEIGHT: f32 = 52.0;
const NAV_HEADER_HEIGHT: f32 = 40.0;
/// The product icon in the rail header: the extra large icon size (ICN-1); fits the 40 px header
/// with room around.
const NAV_ICON_SIZE: f32 = ICON_XLARGE;
/// Grab area at the top edge of the log dock.
const SPLITTER_GRAB: f32 = 5.0;
/// Settings are written once they stopped changing for this long (typing in the filter field,
/// clicking through options): one write instead of one per keystroke.
const SETTINGS_DEBOUNCE_S: f64 = 0.5;

/// Commands issued at start-up / from the shell.
#[derive(Default)]
struct ShellCommands {
    adapter: Option<Pending<AdapterInfo>>,
    scan_running: Option<Pending<bool>>,
    connections: Option<Pending<Vec<ConnectionInfo>>>,
    /// `defs_get` at start-up (user UUID names + parsers, `model::defs`).
    defs: Option<Pending<ble_core::types::Definitions>>,
    /// Settings → "open data folder".
    open_folder: Option<Pending<()>>,
}

/// Serializes settings writes and drops stale ones (a newer write already happened).
#[derive(Default)]
struct SettingsWriter {
    generation: AtomicU64,
    written: Mutex<u64>,
}

pub struct App {
    bridge: Bridge,
    model: Model,
    sim: bool,

    tab: Tab,
    dock: DockModel,
    dock_drag_dy: f32,
    theme_pref: ThemePreference,
    /// `None` = follow the OS language.
    locale_choice: Option<Locale>,
    detected_locale: Locale,

    data_dir: PathBuf,
    data_dir_text: String,
    saved: UiSettings,
    /// Changed settings waiting for the debounce: the value and when it last changed.
    unsaved: Option<(UiSettings, f64)>,
    writer: Arc<SettingsWriter>,

    /// Rail width fitting the longest tab label of every locale (measured on the first frame).
    nav_width: Option<f32>,
    shell: ShellCommands,
    scan_page: ScanPage,
    radar_page: RadarPage,
    gatt_page: GattPage,
    macros_page: MacrosPage,
    peripheral_page: PeripheralPage,
    defs_page: DefsPage,
    log_dock: LogDock,
    /// The toasts on screen (`worker_ui::toast`); `model.toasts` is the queue that feeds it.
    toast_stack: Toasts,
}

impl App {
    pub fn new(
        ctx: &egui::Context,
        bridge: Bridge,
        sim: bool,
        data_dir: PathBuf,
        settings: UiSettings,
    ) -> App {
        let detected_locale = i18n::detect_locale();
        i18n::set_locale(settings.locale.unwrap_or(detected_locale));
        crate::fonts::install(ctx);
        theme::apply(ctx, settings.theme);
        // Ctrl +/- would scale the whole UI; the app has no zoom feature.
        ctx.options_mut(|o| o.zoom_with_keyboard = false);

        let mut model = Model::default();
        model.adapter.refresh_started();
        model.log.set_capacity(settings.log_capacity);
        model.scan.set_prefs(settings.scan.clone());
        model.radar.prefs = settings.radar.clone();
        model.peripheral.beacon_draft = settings.beacon.clone();
        let log_dock = LogDock::new(&bridge, &mut model);
        let macros_page = MacrosPage::new(&bridge);
        let peripheral_page = PeripheralPage::new(&bridge);
        let shell = ShellCommands {
            adapter: Some(bridge.call(|c| async move { c.adapter_info().await })),
            scan_running: Some(bridge.call(|c| async move { c.scan_is_running().await })),
            connections: Some(bridge.call(|c| async move { c.central_connections().await })),
            defs: Some(bridge.call(|c| async move { c.defs_get().await })),
            open_folder: None,
        };
        let data_dir_text = std::path::absolute(&data_dir)
            .unwrap_or_else(|_| data_dir.clone())
            .display()
            .to_string();
        App {
            bridge,
            model,
            sim,
            tab: settings.tab,
            dock: DockModel::new(settings.log_dock_height, settings.log_dock_collapsed),
            dock_drag_dy: 0.0,
            theme_pref: settings.theme,
            locale_choice: settings.locale,
            detected_locale,
            data_dir,
            data_dir_text,
            saved: settings,
            unsaved: None,
            writer: Arc::new(SettingsWriter::default()),
            nav_width: None,
            shell,
            scan_page: ScanPage::default(),
            radar_page: RadarPage::default(),
            gatt_page: GattPage::new(sim),
            macros_page,
            peripheral_page,
            defs_page: DefsPage::new(),
            log_dock,
            toast_stack: Toasts::new(),
        }
    }

    fn locale(&self) -> Locale {
        self.locale_choice.unwrap_or(self.detected_locale)
    }

    fn current_settings(&self) -> UiSettings {
        UiSettings {
            locale: self.locale_choice,
            theme: self.theme_pref,
            tab: self.tab,
            log_dock_height: self.dock.height,
            log_dock_collapsed: self.dock.saved_choice(),
            log_capacity: self.model.log.capacity(),
            scan: self.model.scan.prefs(),
            radar: self.model.radar.prefs.clone(),
            beacon: self.model.peripheral.beacon_draft.clone(),
        }
    }

    /// Writes `ui-settings.json` off the UI thread when something changed: debounced, and not
    /// while a drag (dock splitter, panel edge, slider) is in progress.
    fn persist_settings(&mut self, ctx: &egui::Context, time: f64) {
        let now = self.current_settings();
        if now == self.saved {
            self.unsaved = None;
            return;
        }
        match &mut self.unsaved {
            Some((pending, since)) if *pending == now => {
                let wait = SETTINGS_DEBOUNCE_S - (time - *since);
                if wait > 0.0 {
                    ctx.request_repaint_after(Duration::from_secs_f64(wait));
                    return;
                }
            }
            _ => {
                self.unsaved = Some((now, time));
                ctx.request_repaint_after(Duration::from_secs_f64(SETTINGS_DEBOUNCE_S));
                return;
            }
        }
        if self.dock.is_dragging() || ctx.input(|i| i.pointer.any_down()) {
            // Checked again when the pointer is released (that is an input event → a frame).
            return;
        }
        self.unsaved = None;
        let json = now.to_json();
        self.saved = now;
        let dir = self.data_dir.clone();
        let writer = self.writer.clone();
        let generation = writer.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.bridge.spawn_blocking(move || {
            let mut written = writer.written.lock();
            if *written > generation {
                return; // a newer state is already on disk
            }
            match settings::save(&dir, &json) {
                Ok(()) => *written = generation,
                Err(e) => tracing::warn!(dir = %dir.display(), "saving ui settings failed: {e}"),
            }
        });
    }

    fn drain_and_poll(&mut self, now: f64) {
        for ev in self.bridge.drain_events() {
            self.model.apply(ev);
        }
        if let Some(r) = poll_slot(&mut self.shell.adapter) {
            self.model.apply_adapter_refresh(r);
        }
        match poll_slot(&mut self.shell.scan_running) {
            Some(Ok(running)) => self.model.scan.set_running(running),
            Some(Err(e)) => toast::push_error(&mut self.model.toasts, &e, None, now),
            None => {}
        }
        match poll_slot(&mut self.shell.connections) {
            Some(Ok(list)) => self.model.conn.replace_all(list),
            Some(Err(e)) => toast::push_error(&mut self.model.toasts, &e, None, now),
            None => {}
        }
        match poll_slot(&mut self.shell.defs) {
            Some(Ok(defs)) => self.model.defs.set(defs),
            Some(Err(e)) => {
                let title = t("defs.loadFailed").into_owned();
                toast::push_error(&mut self.model.toasts, &e, Some(title), now);
            }
            None => {}
        }
        if let Some(Err(e)) = poll_slot(&mut self.shell.open_folder) {
            let title = t("settings.openDataFolderFailed").into_owned();
            toast::push_error(&mut self.model.toasts, &e, Some(title), now);
        }
        self.scan_page.poll(&self.bridge, &mut self.model, now);
        self.gatt_page.poll(&mut self.model, now);
        self.macros_page.poll(&self.bridge, &mut self.model, now);
        self.peripheral_page.poll(&mut self.model, now);
        self.defs_page.poll(&self.bridge, &mut self.model, now);
        if let Some(tab) = self.model.ui.goto_tab.take() {
            self.tab = tab;
        }
        self.log_dock.poll(&self.bridge, &mut self.model, now);
    }

    /// Sets how long core events wait before they repaint the window ([`crate::repaint`]),
    /// from what this frame drew. Events are drained every frame regardless.
    fn update_repaint_policy(&self, ctx: &egui::Context) {
        let state = repaint::FrameState {
            tab: self.tab,
            dock_collapsed: self.dock.collapsed,
            animating: repaint::take_animating(ctx),
        };
        self.bridge.repaint_delays().set(&repaint::policy(&state));
    }

    fn refresh_adapter(&mut self) {
        if self.shell.adapter.is_none() {
            self.model.adapter.refresh_started();
            self.shell.adapter = Some(self.bridge.call(|c| async move { c.adapter_info().await }));
        }
    }

    // ───────────────────────────── nav rail ─────────────────────────────

    /// The rail is as wide as the longest tab label in either language (with the fonts in use),
    /// so switching the language never moves the layout and no label is cut.
    fn nav_width(&mut self, ctx: &egui::Context) -> f32 {
        *self.nav_width.get_or_insert_with(|| {
            let font = TextStyle::Small.resolve(&ctx.global_style());
            let widest = ctx.fonts_mut(|f| {
                Locale::ALL
                    .iter()
                    .flat_map(|&l| {
                        Tab::ALL
                            .iter()
                            .map(move |tab| i18n::t_in(l, tab.label_key()))
                    })
                    .map(|label| {
                        f.layout_no_wrap(label.into_owned(), font.clone(), Color32::WHITE)
                            .size()
                            .x
                    })
                    .fold(0.0_f32, f32::max)
            });
            (widest + 2.0 * NAV_LABEL_PAD).ceil().max(NAV_MIN_WIDTH)
        })
    }

    fn nav_rail(&mut self, ui: &mut Ui, p: &Palette) {
        let nav_width = ui.max_rect().width();
        let rect = ui.max_rect();
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 0.0, p.surface);
        painter.vline(rect.right() - 0.5, rect.y_range(), Stroke::new(1.0, p.line));

        let (head, _) = ui.allocate_exact_size(vec2(nav_width, NAV_HEADER_HEIGHT), Sense::hover());
        crate::app_icon::paint_ui_icon(&painter, head.center(), NAV_ICON_SIZE);
        painter.hline(
            head.x_range(),
            head.bottom() - 0.5,
            Stroke::new(1.0, p.line),
        );
        ui.add_space(4.0);

        for tab in Tab::MAIN {
            self.nav_item(ui, p, tab, nav_width);
        }
        // Settings sits at the bottom, below a separator.
        let settings_top = rect.bottom() - NAV_ITEM_HEIGHT - 8.0;
        let used = ui.cursor().top();
        if settings_top > used {
            ui.add_space(settings_top - used);
        }
        let line_y = ui.cursor().top();
        painter.hline(rect.x_range(), line_y, Stroke::new(1.0, p.line));
        ui.add_space(4.0);
        self.nav_item(ui, p, Tab::Settings, nav_width);
    }

    fn nav_item(&mut self, ui: &mut Ui, p: &Palette, tab: Tab, nav_width: f32) {
        let (rect, resp) = ui.allocate_exact_size(vec2(nav_width, NAV_ITEM_HEIGHT), Sense::click());
        let active = self.tab == tab;
        let painter = ui.painter();
        if active {
            painter.rect_filled(rect, 0.0, p.surface_2);
            painter.rect_filled(
                egui::Rect::from_min_max(
                    pos2(rect.left(), rect.top() + 8.0),
                    pos2(rect.left() + 2.0, rect.bottom() - 8.0),
                ),
                CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: 1,
                    se: 1,
                },
                p.accent,
            );
        } else if resp.hovered() {
            painter.rect_filled(rect, 0.0, p.surface_2.gamma_multiply(0.6));
        }
        let color = if active || resp.hovered() {
            p.fg
        } else {
            p.fg_muted
        };
        let label = t(tab.label_key());
        // One line; the rail is sized to fit it (elided only as a safety net).
        let mut job = egui::text::LayoutJob::simple_singleline(
            label.into_owned(),
            TextStyle::Small.resolve(ui.style()),
            color,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(nav_width - NAV_LABEL_PAD);
        let galley = painter.layout_job(job);
        // Icon above the label, 4 px apart, the pair centred in the item.
        let icon_size = widgets::icons::size::NAV;
        let gap = 4.0;
        let top = rect.center().y - (icon_size + gap + galley.size().y) / 2.0;
        let icon_color = if active { p.accent } else { color };
        widgets::icons::paint_at(
            painter,
            pos2(rect.center().x, top + icon_size / 2.0),
            icon_size,
            features::tab_icon(tab),
            icon_color,
        );
        painter.galley(
            pos2(
                rect.center().x - galley.size().x / 2.0,
                top + icon_size + gap,
            ),
            galley,
            color,
        );
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        if resp.clicked() {
            self.tab = tab;
        }
    }

    // ───────────────────────────── status bar ─────────────────────────────

    /// The status bar (STS-1, STS-2): one `worker_ui::status_bar` line, the state dot of the
    /// adapter and the parts joined with " · ", cut with "…" where the room ends (the whole line
    /// is the tooltip then); in mock mode the mock word sits at the right.
    fn status_bar(&mut self, ui: &mut Ui) {
        let dot = match self.model.adapter.status() {
            AdapterStatus::Loading => StateColor::Gray,
            AdapterStatus::Ready => StateColor::Green,
            AdapterStatus::RadioOff => StateColor::Yellow,
            AdapterStatus::Unavailable | AdapterStatus::Error => StateColor::Red,
        };
        let (parts, kinds) = status_parts(&self.model);
        let mock = self
            .sim
            .then(|| (t("status.mockMode"), t("status.mockModeHint")));
        let right = mock
            .as_ref()
            .map(|(text, tooltip)| StatusRight { text, tooltip });
        let title = self.model.adapter.title();
        let sep_width = text_width(ui, worker_ui::status_bar::STATUS_SEPARATOR, TextStyle::Body);
        let widths: Vec<f32> = parts
            .iter()
            .map(|part| text_width(ui, part, TextStyle::Body))
            .collect();
        let mut clicked = None;
        status_bar(ui, right, |ui| {
            let line = status_line(ui, Some(dot), &parts);
            // The parts stay what they were before the one-line status bar (STS-1): the adapter
            // refreshes, scan opens the scanner, connections the connection list, the log count
            // opens the dock; each with its tooltip. A part cut off by "…" is not a target.
            let mut x = line.rect.left();
            for (i, kind) in kinds.iter().enumerate() {
                let w = widths[i];
                let right = x + w;
                if right > line.rect.right() + 0.5 {
                    break;
                }
                let tip = match kind {
                    StatusPart::Adapter => title.clone(),
                    StatusPart::Recording => Some(
                        self.model
                            .log
                            .recording_path
                            .clone()
                            .unwrap_or_else(|| t("status.recordingOffHint").into_owned()),
                    ),
                    StatusPart::Log => Some(t_with(
                        "log.receivedTitle",
                        &[("received", &fmt_count(self.model.log.received))],
                    )),
                    _ => None,
                };
                let clickable = !matches!(kind, StatusPart::Plain | StatusPart::Recording);
                if clickable || tip.is_some() {
                    let rect = Rect::from_min_max(
                        pos2(x, line.rect.top()),
                        pos2(right, line.rect.bottom()),
                    );
                    let sense = if clickable {
                        Sense::click()
                    } else {
                        Sense::hover()
                    };
                    let mut resp = ui.interact(rect, ui.scope_id().with(("status_part", i)), sense);
                    if clickable {
                        resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    }
                    if let Some(tip) = tip {
                        resp = resp.on_hover_text(tip);
                    }
                    if resp.clicked() {
                        clicked = Some(*kind);
                    }
                }
                x = right + sep_width;
            }
        });
        match clicked {
            Some(StatusPart::Adapter) => self.refresh_adapter(),
            Some(StatusPart::Scan) => self.tab = Tab::Scan,
            Some(StatusPart::Connections) => self.tab = Tab::Gatt,
            Some(StatusPart::Log) => self.dock.open(),
            _ => {}
        }
    }

    // ───────────────────────────── log dock ─────────────────────────────

    fn log_dock(&mut self, ui: &mut Ui, p: &Palette, total: f32) {
        self.dock.settle(total);
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, p.surface);
        self.log_dock
            .show(ui, p, &self.bridge, &mut self.model, &mut self.dock);

        // Splitter along the top edge (registered after the dock so it wins the overlap):
        // drag to resize/collapse, double-click to toggle.
        let grab =
            egui::Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + SPLITTER_GRAB));
        let resp = ui
            .interact(
                grab,
                ui.scope_id().with("log_dock_splitter"),
                Sense::click_and_drag(),
            )
            .on_hover_cursor(CursorIcon::ResizeVertical)
            .on_hover_text(t("log.title"));
        if resp.drag_started() {
            self.dock.drag_begin();
            self.dock_drag_dy = 0.0;
        }
        if resp.dragged() {
            self.dock_drag_dy += resp.drag_delta().y;
            self.dock.drag_to(self.dock_drag_dy, total);
        }
        if resp.drag_stopped() {
            self.dock.drag_end();
        }
        if resp.double_clicked() {
            self.dock.toggle();
        }
        let line = if resp.hovered() || resp.dragged() {
            p.accent
        } else {
            p.line
        };
        ui.painter()
            .hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, line));
    }

    // ───────────────────────────── tabs ─────────────────────────────

    fn tab_page(&mut self, ui: &mut Ui) {
        if self.tab != Tab::Radar {
            // Finder sound stops as soon as the radar tab is not shown.
            self.radar_page.hidden();
        }
        match self.tab {
            Tab::Radar => {
                self.radar_page
                    .show(ui, &self.bridge, &mut self.model, &mut self.scan_page)
            }
            Tab::Scan => self.scan_page.show(ui, &self.bridge, &mut self.model),
            Tab::Gatt => self.gatt_page.show(ui, &self.bridge, &mut self.model),
            Tab::Macros => self.macros_page.show(ui, &self.bridge, &mut self.model),
            Tab::Peripheral => self.peripheral_page.show(ui, &self.bridge, &mut self.model),
            Tab::Defs => self.defs_page.show(ui, &self.bridge, &mut self.model),
            Tab::Settings => {
                let view = SettingsView {
                    locale: self.locale(),
                    theme: self.theme_pref,
                    data_dir: &self.data_dir_text,
                    log_capacity: self.model.log.capacity(),
                    log_capacity_busy: self.log_dock.capacity_busy(),
                    opening_folder: self.shell.open_folder.is_some(),
                    backend: self.model.adapter.backend_label(),
                    radar: &self.model.radar.prefs,
                };
                let change = features::settings::show(ui, &view);
                if let Some(l) = change.locale {
                    self.locale_choice = Some(l);
                    i18n::set_locale(l);
                }
                if let Some(th) = change.theme {
                    self.theme_pref = th;
                    theme::apply(ui.ctx(), th);
                }
                if let Some(n) = change.log_capacity {
                    self.log_dock.set_capacity(&self.bridge, n);
                }
                if let Some(r) = change.radar {
                    self.model.radar.prefs = r;
                }
                if change.copy_data_dir {
                    features::scan::copy_text(ui, &mut self.model, self.data_dir_text.clone());
                }
                if change.open_data_dir && self.shell.open_folder.is_none() {
                    let dir = self.data_dir.clone();
                    self.shell.open_folder = Some(self.bridge.call(move |_core| async move {
                        // The folder may not exist yet on a fresh install.
                        let _ = std::fs::create_dir_all(&dir);
                        crate::desktop::open_folder(&dir)
                            .await
                            .map_err(ble_core::CoreError::internal)
                    }));
                }
            }
        }
    }
}

/// The parts of the status line: adapter, backend, scan (on or off, devices), connections,
/// recording and the log count. Each starts with its name, no colon.
/// What a part of the status line does when clicked (see `App::status_bar`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusPart {
    Adapter,
    Scan,
    Connections,
    Recording,
    Log,
    Plain,
}

fn status_parts(model: &Model) -> (Vec<String>, Vec<StatusPart>) {
    let named = |key: &str, value: &str| format!("{} {value}", t(key));
    let mut parts = vec![named(
        "status.adapter",
        &t(model.adapter.status().label_key()),
    )];
    let mut kinds = vec![StatusPart::Adapter];
    // Backend + version ("BlueZ 5.85"); absent while unknown or without a backend.
    if let Some(backend) = model.adapter.backend_label() {
        parts.push(named("status.backend", &backend));
        kinds.push(StatusPart::Plain);
    }
    for part in features::scan::status_parts(&model.scan) {
        parts.push(part);
        kinds.push(StatusPart::Scan);
    }
    parts.push(named("status.connections", &model.conn.summary()));
    kinds.push(StatusPart::Connections);
    let recording = model
        .log
        .recording_path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| t("common.off").into_owned());
    parts.push(named("status.recording", &recording));
    kinds.push(StatusPart::Recording);
    parts.push(named(
        "status.logCount",
        &fmt_count(model.log.total() as u64),
    ));
    kinds.push(StatusPart::Log);
    (parts, kinds)
}

impl App {
    /// Whether a card (dialog, question, about) is open: the window behind it is disabled
    /// (SRF-2). Each page that owns dialogs knows from its own state that one is open at once;
    /// the others (`worker_ui::card::is_open`) follow a frame late.
    fn any_card_open(&self, ctx: &egui::Context) -> bool {
        features::settings::about_is_open(ctx)
            || worker_ui::card::is_open(ctx)
            || self.gatt_page.card_open()
            || self.log_dock.card_open()
            || self.macros_page.card_open()
            || self.defs_page.card_open()
    }

    /// One frame. `frame` is the window, for the dialogs that need a parent; a test passes none.
    fn draw(&mut self, ui: &mut Ui, frame: Option<&eframe::Frame>) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        self.drain_and_poll(now);
        let p = theme::current(&ctx);

        // While a card (dialog, question, about) is open the window behind it is disabled (SRF-2).
        // Each panel disables its own content as its first line: a root `Ui` disabled before the
        // panels would draw their fills half transparent. The about card is known at once; the
        // others (`worker_ui::card::is_open`) follow a frame late.
        // The pairing, unpairing, note and save-path dialogs are cards too, and the page that owns
        // one knows at once that it is open, so those do not wait a frame either.
        let card_open = self.any_card_open(&ctx);
        let block = |ui: &mut Ui| {
            if card_open {
                ui.disable();
            }
        };

        // The status bar is a band (SRF-1, STS-1).
        let status = egui::Panel::bottom("status_bar")
            .resizable(false)
            .frame(worker_ui::theme::bar_frame(&ctx))
            .show(ui, |ui| {
                block(ui);
                self.status_bar(ui);
            });
        let status_height = status.response.rect.height();

        let nav_width = self.nav_width(&ctx);
        egui::Panel::left("nav_rail")
            .exact_size(nav_width)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                block(ui);
                self.nav_rail(ui, &p);
            });

        let total = ui.available_height();
        egui::Panel::bottom("log_dock")
            .exact_size(self.dock.shown_height(total))
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                block(ui);
                self.log_dock(ui, &p, total);
            });

        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(p.bg))
            .show(ui, |ui| {
                block(ui);
                self.tab_page(ui);
            });

        // The stack sits above the status bar and above the log dock, so it never hides the
        // dock's header (the Record and Export buttons, N2).
        toast::show(
            &ctx,
            &mut self.model.toasts,
            &mut self.toast_stack,
            status_height + self.dock.shown_height(total),
        );
        self.log_dock.open_dialogs(&self.bridge, frame);
        self.macros_page.open_dialogs(&self.bridge, frame);
        self.defs_page.open_dialogs(&self.bridge, frame);
        // A card that opened during this pass (a click in the log header, say) was drawn over a
        // window that was not disabled yet: one more pass draws the window behind it disabled,
        // instead of waiting for the next input event.
        if !card_open && self.any_card_open(&ctx) {
            ctx.request_repaint();
        }
        self.persist_settings(&ctx, now);
        worker_ui::focus::paint_ring(&ctx);
        self.update_repaint_policy(&ctx);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.draw(ui, Some(&*frame));
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        // The theme's own panel colour (dark or light), so nothing see-through shows another.
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.dock.drag_end();
        let now = self.current_settings();
        if now != self.saved
            && let Err(e) = settings::save(&self.data_dir, &now.to_json())
        {
            tracing::warn!("saving ui settings at exit failed: {e}");
        }
        self.bridge.shutdown(Duration::from_secs(2));
        tracing::info!("BLEWorker (egui) exiting");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::Backend;
    use crate::widgets::test_util::{assert_crate_text_sizes, test_ctx};
    use worker_ui::status_bar::{STATUS_SEPARATOR, join_status};

    /// The status line (STS-1, STS-2): its parts are joined with " · " only, with no colon, and
    /// a line longer than its room is cut with "…" (the whole line is then the tooltip) while the
    /// word at the right keeps its room. The text sizes are the crate's.
    #[test]
    fn the_status_line_joins_with_dots_and_is_cut_with_an_ellipsis() {
        let (parts, kinds) = status_parts(&Model::default());
        assert_eq!(parts.len(), kinds.len(), "one action per part");
        let line = join_status(&parts);
        assert!(!line.contains(':'), "{line}");
        assert_eq!(line.matches(STATUS_SEPARATOR).count(), parts.len() - 1);
        let ctx = test_ctx();
        let mut elided = Vec::new();
        for width in [1400.0, 300.0] {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 40.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let right = StatusRight {
                        text: "Simulation mode",
                        tooltip: "Simulated",
                    };
                    status_bar(ui, Some(right), |ui| {
                        status_line(ui, Some(StateColor::Green), &parts);
                    });
                },
            );
            out.textures_delta.clear();
            assert_crate_text_sizes(&out, "status bar");
            let mut cut = false;
            let mut word = false;
            test_util_shapes(&out, &mut |t| {
                cut |= t.galley.elided;
                word |= t.galley.text() == "Simulation mode";
            });
            assert!(word, "the right word is drawn at {width}");
            elided.push(cut);
        }
        assert_eq!(elided, [false, true]);
    }

    fn test_util_shapes(out: &egui::FullOutput, f: &mut dyn FnMut(&egui::epaint::TextShape)) {
        crate::widgets::test_util::for_each_text(out, f);
    }

    /// SRF-2: behind an open card the scrim is the only shade, once. The panels (status bar, rail,
    /// log dock, central page) keep opaque fills while their content is disabled; a root `Ui`
    /// disabled before them drew the fills half transparent, and the window behind the card far
    /// darker.
    #[test]
    fn the_scrim_is_the_only_shade_behind_an_open_card() {
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let ctx = test_ctx();
            let dir = std::env::temp_dir()
                .join(format!("app-egui-scrim-{theme:?}-{}", std::process::id()));
            let bridge = Bridge::start(dir.clone(), ctx.clone(), Backend::Null).expect("bridge");
            let mut app = App::new(&ctx, bridge, true, dir, UiSettings::default());
            ctx.set_theme(theme);
            app.tab = crate::model::ui::Tab::Settings;
            features::settings::open_about(&ctx);
            let mut out = None;
            // Enough passes for the scrim's fade-in to end.
            for _ in 0..60 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 760.0))),
                    ..Default::default()
                };
                let mut o = ctx.run_ui(input, |ui| app.draw(ui, None));
                o.textures_delta.clear();
                out = Some(o);
            }
            let mut large = Vec::new();
            crate::widgets::test_util::for_each_shape(&out.unwrap(), &mut |s| {
                if let egui::Shape::Rect(r) = s
                    && r.rect.width() >= 1000.0
                    && r.rect.height() >= 30.0
                {
                    large.push(r.fill);
                }
            });
            let scrim = worker_ui::card::scrim_color(&ctx);
            assert_eq!(
                large.iter().filter(|c| **c == scrim).count(),
                1,
                "{theme:?}: one scrim: {large:?}"
            );
            // The status bar's band and the central page keep their opaque fills (the content
            // inside them is what fades).
            let p = theme::current(&ctx);
            for (name, fill) in [("status bar", p.surface_2), ("central page", p.surface)] {
                assert_eq!(fill.a(), 255);
                assert!(
                    large.contains(&fill),
                    "{theme:?}: opaque {name} fill {fill:?}: {large:?}"
                );
            }
        }
    }

    /// The window behind the log note dialog is disabled like the one behind an import dialog
    /// (one path: `any_card_open` for every page's card), so a page's buttons are as faded.
    #[test]
    fn the_note_dialog_disables_the_window_behind_it_like_the_others() {
        let strongest_button_border = |open_note: bool| {
            let ctx = test_ctx();
            let dir = std::env::temp_dir().join(format!(
                "app-egui-note-card-{open_note}-{}",
                std::process::id()
            ));
            let bridge = Bridge::start(dir.clone(), ctx.clone(), Backend::Null).expect("bridge");
            let mut app = App::new(&ctx, bridge, true, dir, UiSettings::default());
            app.tab = crate::model::ui::Tab::Defs;
            if open_note {
                app.log_dock.open_note();
                assert!(app.any_card_open(&ctx));
            }
            let mut out = None;
            for _ in 0..6 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 720.0))),
                    ..Default::default()
                };
                let mut o = ctx.run_ui(input, |ui| app.draw(ui, None));
                o.textures_delta.clear();
                out = Some(o);
            }
            let mut best = 0u8;
            crate::widgets::test_util::for_each_shape(&out.unwrap(), &mut |s| {
                if let egui::Shape::Rect(r) = s
                    && r.rect.min.y < 40.0
                    && r.rect.min.x > 600.0
                    && r.rect.width() < 200.0
                    && r.rect.height() > 20.0
                    && r.stroke.width > 0.0
                {
                    best = best.max(r.stroke.color.a());
                }
            });
            best
        };
        let (plain, behind_note) = (
            strongest_button_border(false),
            strongest_button_border(true),
        );
        assert!(plain > 0);
        assert!(behind_note < plain, "{behind_note} vs {plain}");
    }

    /// The filled rectangles of a frame, in paint order: (rectangle, clip, fill).
    struct Faces(Vec<(Rect, Rect, egui::Color32)>);

    impl Faces {
        fn of(out: &egui::FullOutput) -> Faces {
            let mut v = Vec::new();
            for c in &out.shapes {
                crate::widgets::test_util::for_each_shape(
                    &egui::FullOutput {
                        shapes: vec![c.clone()],
                        ..Default::default()
                    },
                    &mut |s| {
                        if let egui::Shape::Rect(r) = s
                            && r.fill.a() > 0
                        {
                            v.push((r.rect, c.clip_rect, r.fill));
                        }
                    },
                );
            }
            Faces(v)
        }

        /// The colour at `pt`: the rectangles that cover it, composited in paint order over
        /// `clear` (premultiplied colours, as egui keeps them).
        fn at(&self, clear: egui::Color32, pt: egui::Pos2) -> [u8; 3] {
            let mut acc = [
                f32::from(clear.r()),
                f32::from(clear.g()),
                f32::from(clear.b()),
            ];
            for (rect, clip, fill) in &self.0 {
                if rect.contains(pt) && clip.contains(pt) {
                    let keep = 1.0 - f32::from(fill.a()) / 255.0;
                    acc[0] = f32::from(fill.r()) + acc[0] * keep;
                    acc[1] = f32::from(fill.g()) + acc[1] * keep;
                    acc[2] = f32::from(fill.b()) + acc[2] * keep;
                }
            }
            acc.map(|v| v.round() as u8)
        }

        /// Whether a control (a rectangle narrower than 300 or lower than 20) that egui faded
        /// (half transparent: a disabled button, field or box) covers `pt`. Such a face looks
        /// as disabled controls do and is not one of the flat faces of the window.
        fn on_a_faded_control(&self, pt: egui::Pos2) -> bool {
            self.0.iter().any(|(rect, _, fill)| {
                rect.contains(pt)
                    && (1..255).contains(&fill.a())
                    && (rect.width() < 300.0 || rect.height() < 20.0)
            })
        }
    }

    fn pixel_at(out: &egui::FullOutput, clear: egui::Color32, pt: egui::Pos2) -> [u8; 3] {
        Faces::of(out).at(clear, pt)
    }

    /// SRF-2: under a card the header band, the status bar and the page body are the surface
    /// colours with the scrim over them once. The header band used to be drawn inside the
    /// disabled page, where its fill came out half transparent (+3 per channel under the scrim).
    #[test]
    fn the_header_band_is_as_dark_as_the_status_bar_under_a_card() {
        use crate::model::ui::Tab;
        // The reference of the crate: the toolbar's band and the page under the scrim.
        let reference = |theme: egui::Theme| match theme {
            egui::Theme::Light => ([0xAE, 0xAE, 0xB0], [0xB5, 0xB5, 0xB5]),
            egui::Theme::Dark => ([0x0E, 0x0E, 0x0E], [0x13, 0x13, 0x15]),
        };
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 2);
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            for tab in [
                Tab::Settings,
                Tab::Defs,
                Tab::Macros,
                Tab::Scan,
                Tab::Radar,
                Tab::Gatt,
            ] {
                let ctx = test_ctx();
                let dir = std::env::temp_dir().join(format!(
                    "app-egui-band-{theme:?}-{tab:?}-{}",
                    std::process::id()
                ));
                let bridge =
                    Bridge::start(dir.clone(), ctx.clone(), Backend::Null).expect("bridge");
                let mut app = App::new(&ctx, bridge, true, dir, UiSettings::default());
                ctx.set_theme(theme);
                app.tab = tab;
                // A card the page knows about at once, whatever the tab.
                app.log_dock.open_note();
                let mut out = None;
                for _ in 0..60 {
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(1100.0, 720.0),
                        )),
                        ..Default::default()
                    };
                    let mut o = ctx.run_ui(input, |ui| app.draw(ui, None));
                    o.textures_delta.clear();
                    out = Some(o);
                }
                let out = out.unwrap();
                let clear = ctx.global_style().visuals.panel_fill;
                let band = pixel_at(&out, clear, egui::pos2(78.0, 2.0));
                let status = pixel_at(&out, clear, egui::pos2(900.0, 710.0));
                let (want_band, _body) = reference(theme);
                assert!(
                    near(status, want_band),
                    "{theme:?} {tab:?}: the status bar is {status:02X?}, not {want_band:02X?}"
                );
                assert!(
                    near(band, status),
                    "{theme:?} {tab:?}: the header band is {band:02X?}, the status bar {status:02X?}"
                );
            }
        }
    }

    /// SRF-2, the whole window: under a card every flat face of the window, the log dock's header
    /// and the tables' headers included, is its colour with the scrim over it once. So the colour
    /// of a point with the card open is a function of its colour without the card: all the
    /// points that are one colour closed are one colour (within 2) open. A face drawn inside the
    /// disabled page with a plain `Frame::fill` comes out half transparent and breaks this.
    ///
    /// A grid of points every 20 px across and 7 px down, light and dark, seven tabs, the log dock open and folded;
    /// points near an edge (text, icons, lines, rounded corners, the card itself) are left out:
    /// only faces whose surroundings, 3 px each way, are one colour in both frames count.
    #[test]
    fn under_a_card_every_face_is_one_function_of_its_colour() {
        use crate::model::ui::Tab;
        use std::collections::BTreeMap;
        let card = Rect::from_min_max(egui::pos2(280.0, 200.0), egui::pos2(820.0, 530.0));
        let mut bad: Vec<String> = Vec::new();
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            for tab in [
                Tab::Settings,
                Tab::Defs,
                Tab::Macros,
                Tab::Scan,
                Tab::Radar,
                Tab::Gatt,
                Tab::Peripheral,
            ] {
                for dock_open in [true, false] {
                    let ctx = test_ctx();
                    let dir = std::env::temp_dir().join(format!(
                        "app-egui-faces-{theme:?}-{tab:?}-{dock_open}-{}",
                        std::process::id()
                    ));
                    let bridge =
                        Bridge::start(dir.clone(), ctx.clone(), Backend::Null).expect("bridge");
                    let mut app = App::new(&ctx, bridge, true, dir, UiSettings::default());
                    ctx.set_theme(theme);
                    app.tab = tab;
                    app.dock.collapsed = !dock_open;
                    app.dock.height = 260.0;
                    // Data, so that the tables, lists and editors of the pages have faces.
                    app.model.scan = crate::fit_tests::scanned().scan;
                    app.model.ui.selected_address = Some("AA:BB:CC:DD:EE:01".into());
                    app.model.conn = crate::fit_tests::connected_model(6).conn;
                    app.model.log.ingest(
                        (1..=6)
                            .map(|seq| ble_core::types::LogEntry {
                                seq,
                                ts_ms: 1000.0 + seq as f64,
                                role: ble_core::types::LogRole::Central,
                                dir: if seq % 3 == 0 {
                                    ble_core::types::LogDir::Error
                                } else {
                                    ble_core::types::LogDir::Rx
                                },
                                op: ble_core::types::LogOp::Notify,
                                address: Some("00:00:5E:00:53:01".into()),
                                service_uuid: None,
                                char_uuid: None,
                                handle: Some(6),
                                value: Some("0102".into()),
                                ok: true,
                                message: None,
                                duration_ms: None,
                                decoded: None,
                                origin: None,
                            })
                            .collect(),
                    );
                    let mut draft = crate::model::macros::edit::new_macro("Demo");
                    for t in [
                        crate::model::macros::edit::StepType::Connect,
                        crate::model::macros::edit::StepType::Write,
                        crate::model::macros::edit::StepType::Read,
                    ] {
                        draft
                            .steps
                            .push(crate::model::macros::edit::new_step(t, "2A00"));
                    }
                    let def = crate::model::macros::edit::to_macro_def(&draft).expect("macro");
                    app.model.macros.set_list(vec![def]);
                    app.macros_page.select_for_test(draft);
                    app.model.defs.set(crate::fit_tests::definitions());
                    let profile = crate::model::peripheral::edit::to_profile(
                        &crate::model::peripheral::edit::new_profile("Demo"),
                    )
                    .expect("profile");
                    app.model
                        .peripheral
                        .set_loaded(vec![profile], ble_core::types::PeripheralState::stopped());
                    let run = |app: &mut App| {
                        let mut out = None;
                        for _ in 0..60 {
                            let input = egui::RawInput {
                                screen_rect: Some(Rect::from_min_size(
                                    egui::Pos2::ZERO,
                                    vec2(1100.0, 720.0),
                                )),
                                ..Default::default()
                            };
                            let mut o = ctx.run_ui(input, |ui| app.draw(ui, None));
                            o.textures_delta.clear();
                            out = Some(o);
                        }
                        out.unwrap()
                    };
                    let closed = run(&mut app);
                    app.log_dock.open_note();
                    let open = run(&mut app);
                    let clear = ctx.global_style().visuals.panel_fill;
                    let (closed_faces, open_faces) = (Faces::of(&closed), Faces::of(&open));
                    let at = |faces: &Faces, x: f32, y: f32| faces.at(clear, egui::pos2(x, y));
                    // closed colour -> the colours it has open (with where they were seen).
                    let mut map: BTreeMap<[u8; 3], Vec<([u8; 3], egui::Pos2)>> = BTreeMap::new();
                    let mut y = 10.0;
                    while y < 720.0 {
                        let mut x = 90.0;
                        while x < 1100.0 {
                            let pt = egui::pos2(x, y);
                            x += 20.0;
                            if card.expand(8.0).contains(pt) || open_faces.on_a_faded_control(pt) {
                                continue;
                            }
                            let c = at(&closed_faces, pt.x, pt.y);
                            let o = at(&open_faces, pt.x, pt.y);
                            let flat = [(3.0, 0.0), (-3.0, 0.0), (0.0, 3.0), (0.0, -3.0)]
                                .iter()
                                .all(|(dx, dy)| {
                                    at(&closed_faces, pt.x + dx, pt.y + dy) == c
                                        && at(&open_faces, pt.x + dx, pt.y + dy) == o
                                });
                            if flat {
                                map.entry(c).or_default().push((o, pt));
                            }
                        }
                        y += 7.0;
                    }
                    for (c, seen) in &map {
                        let spread = |ch: usize| {
                            let lo = seen.iter().map(|(o, _)| o[ch]).min().unwrap();
                            let hi = seen.iter().map(|(o, _)| o[ch]).max().unwrap();
                            (lo, hi)
                        };
                        let ok = (0..3).all(|ch| spread(ch).1 - spread(ch).0 <= 2);
                        if !ok {
                            let lo = seen.iter().min_by_key(|(o, _)| o[0]).unwrap();
                            let hi = seen.iter().max_by_key(|(o, _)| o[0]).unwrap();
                            bad.push(format!(
                                "{theme:?} {tab:?} dock {dock_open}: the colour {c:02X?} closed is \
                                 {:02X?} open at {:?} but {:02X?} at {:?}",
                                lo.0, lo.1, hi.0, hi.1
                            ));
                        }
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{} faces:\n{}", bad.len(), bad.join("\n"));
    }

    /// A control behind an open card cannot be pressed (the window is disabled and the scrim takes
    /// the pointer): the theme choice of the settings page is clicked with and without the log
    /// note dialog open.
    #[test]
    fn a_control_behind_a_card_cannot_be_pressed() {
        let pressed = |card: bool| {
            crate::i18n::with_test_locale(Locale::En, || {
                let ctx = test_ctx();
                let dir = std::env::temp_dir()
                    .join(format!("app-egui-press-{card}-{}", std::process::id()));
                let bridge =
                    Bridge::start(dir.clone(), ctx.clone(), Backend::Null).expect("bridge");
                let mut app = App::new(&ctx, bridge, true, dir, UiSettings::default());
                app.tab = crate::model::ui::Tab::Settings;
                app.theme_pref = ThemePreference::Light;
                if card {
                    app.log_dock.open_note();
                }
                let frame = |app: &mut App, events: Vec<egui::Event>| {
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(1100.0, 720.0),
                        )),
                        events,
                        ..Default::default()
                    };
                    let mut o = ctx.run_ui(input, |ui| app.draw(ui, None));
                    o.textures_delta.clear();
                    o
                };
                let mut out = frame(&mut app, vec![]);
                for _ in 0..30 {
                    out = frame(&mut app, vec![]);
                }
                // Where the word "Dark" of the theme choice is.
                let mut at = None;
                crate::widgets::test_util::for_each_text(&out, &mut |t| {
                    if t.galley.text() == "Dark" {
                        at = Some(t.galley.rect.translate(t.pos.to_vec2()).center());
                    }
                });
                let at = at.expect("the theme choice is drawn");
                let button = |pressed: bool| egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                frame(&mut app, vec![egui::Event::PointerMoved(at)]);
                frame(&mut app, vec![button(true)]);
                frame(&mut app, vec![button(false)]);
                for _ in 0..5 {
                    frame(&mut app, vec![]);
                }
                app.theme_pref
            })
        };
        assert_eq!(pressed(false), ThemePreference::Dark, "the control works");
        assert_eq!(
            pressed(true),
            ThemePreference::Light,
            "behind a card it does not"
        );
    }

    /// ICN-1: the rail's icons are the crate's large size, the product icon the extra large.
    #[test]
    fn the_nav_rail_uses_the_crate_icon_sizes() {
        assert_eq!(NAV_ICON_SIZE, worker_ui::icons::ICON_XLARGE);
        assert_eq!(widgets::icons::size::NAV, worker_ui::icons::ICON_LARGE);
    }
}
