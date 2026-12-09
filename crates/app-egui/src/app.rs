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
/// Room above and below the status line.
const STATUS_MARGIN: i8 = 3;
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
                    StatusPart::Recording => self.model.log.recording_path.clone(),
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

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        self.drain_and_poll(now);
        let p = theme::current(&ctx);

        let status = egui::Panel::bottom("status_bar")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(p.surface)
                    .inner_margin(egui::Margin::symmetric(10, STATUS_MARGIN)),
            )
            .show(ui, |ui| self.status_bar(ui));
        let status_height = status.response.rect.height();
        let line = status.response.rect;
        ui.painter()
            .hline(line.x_range(), line.top() + 0.5, Stroke::new(1.0, p.line));

        let nav_width = self.nav_width(&ctx);
        egui::Panel::left("nav_rail")
            .exact_size(nav_width)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| self.nav_rail(ui, &p));

        let total = ui.available_height();
        egui::Panel::bottom("log_dock")
            .exact_size(self.dock.shown_height(total))
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| self.log_dock(ui, &p, total));

        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(p.bg))
            .show(ui, |ui| self.tab_page(ui));

        toast::show(
            &ctx,
            &mut self.model.toasts,
            &mut self.toast_stack,
            status_height,
        );
        self.log_dock.open_dialogs(&self.bridge, Some(frame));
        self.macros_page.open_dialogs(&self.bridge, Some(frame));
        self.defs_page.open_dialogs(&self.bridge, Some(frame));
        self.persist_settings(&ctx, now);
        self.update_repaint_policy(&ctx);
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

    /// ICN-1: the rail's icons are the crate's large size, the product icon the extra large.
    #[test]
    fn the_nav_rail_uses_the_crate_icon_sizes() {
        assert_eq!(NAV_ICON_SIZE, worker_ui::icons::ICON_XLARGE);
        assert_eq!(widgets::icons::size::NAV, worker_ui::icons::ICON_LARGE);
    }
}
