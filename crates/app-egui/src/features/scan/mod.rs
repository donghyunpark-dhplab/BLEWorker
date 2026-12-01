//! Scanner tab: scan controls, filter bar, virtualized device
//! table and the device detail panel. The selection is shared with the radar through
//! `Model::ui.selected_address`.

mod adv_views;
// Shared with the radar tab (badges, RSSI colour, manufacturer source text).
pub(crate) mod bits;
mod chart;
mod detail;
mod table;

use std::time::Duration;

use ble_core::types::{ConnectionInfo, ConnectionState};
use eframe::egui::{self, Align, Layout, Response, RichText, Stroke, Ui, vec2};

use crate::bridge::{Bridge, Pending, poll_slot};
use crate::i18n::{fmt_count, t, t_with};
use crate::model::Model;
use crate::model::adapter::AdapterModel;
use crate::model::scan::prefs::{DETAIL_MAX_WIDTH, DETAIL_MIN_WIDTH};
use crate::model::scan::view::VisibleRows;
use crate::model::scan::{ScanModel, ScanPending};
use crate::model::toast::ToastKind;
use crate::model::ui::Tab;
use crate::theme::{self, Palette, Tone};
use crate::widgets::icons::{self, ButtonKind, Icon};
use crate::{toast, widgets};

/// Slider minimum: at this value the RSSI filter is off.
const RSSI_SLIDER_MIN: i32 = -100;
const RSSI_SLIDER_MAX: i32 = -30;
const TOOLBAR_H: f32 = 40.0;
const FILTER_H: f32 = 36.0;

pub struct ScanPage {
    command: Option<Pending<()>>,
    /// What `command` is doing.
    kind: ScanPending,
    /// Start again once the running stop finishes (an option changed while scanning).
    restart: bool,
    /// `central_connect` calls in flight: address, `ConnModel::event_seq` when issued (so the
    /// result is ordered against `central:connection` events), result.
    connects: Vec<(String, u64, Pending<ConnectionInfo>)>,
    /// Last `scan:state` error already shown as a toast.
    toasted_error: Option<String>,
    rows: VisibleRows,
    table: table::TableState,
    detail: detail::DetailState,
}

impl Default for ScanPage {
    fn default() -> Self {
        ScanPage {
            command: None,
            kind: ScanPending::Starting,
            restart: false,
            connects: Vec::new(),
            toasted_error: None,
            rows: VisibleRows::default(),
            table: table::TableState::default(),
            detail: detail::DetailState::default(),
        }
    }
}

/// Connection state of an address: connStore state, or connecting while our request runs.
pub fn connection_state(page: &ScanPage, model: &Model, address: &str) -> Option<ConnectionState> {
    match model.conn.connections.get(address).map(|c| c.state) {
        Some(ConnectionState::Connected) => Some(ConnectionState::Connected),
        Some(ConnectionState::Connecting) => Some(ConnectionState::Connecting),
        _ if page.connects.iter().any(|(a, ..)| a == address) => Some(ConnectionState::Connecting),
        _ => None,
    }
}

impl ScanPage {
    /// Collects finished commands. Called every frame, whichever tab is visible.
    pub fn poll(&mut self, bridge: &Bridge, model: &mut Model, now: f64) {
        if let Some(result) = poll_slot(&mut self.command) {
            model.scan.finish(self.kind, &result);
            match result {
                Err(e) => {
                    self.restart = false;
                    let title = match self.kind {
                        ScanPending::Starting => t("scan.startFailed"),
                        ScanPending::Stopping => t("scan.stopFailed"),
                    };
                    toast::push_error(&mut model.toasts, &e, Some(title.into_owned()), now);
                }
                Ok(()) => {
                    if self.kind == ScanPending::Stopping && std::mem::take(&mut self.restart) {
                        self.request(bridge, model, ScanPending::Starting);
                    }
                }
            }
        }

        // `scan:state` with an error → toast once.
        if model.scan.error != self.toasted_error {
            if let Some(err) = &model.scan.error
                && !model.scan.running
            {
                model.toasts.push(
                    ToastKind::Error,
                    t("scan.stoppedWithError").into_owned(),
                    Some(err.clone()),
                    now,
                );
            }
            self.toasted_error = model.scan.error.clone();
        }

        // On success select the device and open the Connections tab.
        let mut i = 0;
        while i < self.connects.len() {
            match self.connects[i].2.poll() {
                None => i += 1,
                Some(result) => {
                    let (address, seq, _) = self.connects.swap_remove(i);
                    match result {
                        Ok(info) => {
                            // Same ordering rule as the Connections tab: the result is stored
                            // only if no event for this address arrived since the request.
                            model.conn.apply_connect_result(seq, info);
                            model.ui.selected_address = Some(address);
                            model.ui.goto_tab = Some(Tab::Gatt);
                        }
                        Err(e) => toast::push_error(
                            &mut model.toasts,
                            &e,
                            Some(t("scan.connectFailed").into_owned()),
                            now,
                        ),
                    }
                }
            }
        }
    }

    fn request(&mut self, bridge: &Bridge, model: &mut Model, what: ScanPending) {
        if !model.scan.begin(what) {
            return;
        }
        let pending = match what {
            ScanPending::Starting => {
                let supported = model
                    .adapter
                    .info
                    .as_ref()
                    .map(|i| i.extended_advertising_supported);
                let opts = model
                    .scan
                    .start_options(supported, Some(model.adapter.passive_scan_supported()));
                bridge.call(move |c| async move { c.scan_start(opts).await })
            }
            ScanPending::Stopping => bridge.call(|c| async move { c.scan_stop().await }),
        };
        self.kind = what;
        self.command = Some(pending);
    }

    pub fn start(&mut self, bridge: &Bridge, model: &mut Model) {
        self.request(bridge, model, ScanPending::Starting);
    }

    pub fn stop(&mut self, bridge: &Bridge, model: &mut Model) {
        self.request(bridge, model, ScanPending::Stopping);
    }

    /// After an option change: restart the scan if it is running.
    fn restart_if_running(&mut self, bridge: &Bridge, model: &mut Model) {
        if model.scan.running && model.scan.pending.is_none() {
            self.restart = true;
            self.stop(bridge, model);
        }
    }

    /// Connects (or, if already connected, just opens the device in the Connections tab).
    pub fn connect(&mut self, bridge: &Bridge, model: &mut Model, address: &str) {
        if model
            .conn
            .connections
            .get(address)
            .is_some_and(|c| c.state == ConnectionState::Connected)
        {
            model.ui.selected_address = Some(address.to_owned());
            model.ui.goto_tab = Some(Tab::Gatt);
            return;
        }
        if self.connects.iter().any(|(a, ..)| a == address) {
            return;
        }
        let seq = model.conn.event_seq(address);
        let a = address.to_owned();
        let pending = bridge.call(move |c| async move { c.central_connect(a, None).await });
        self.connects.push((address.to_owned(), seq, pending));
    }

    /// The detail panel for `address` (the radar shows the finder target or its selection) with
    /// the radar's pin toggle.
    pub fn show_radar_detail(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        address: Option<String>,
    ) {
        detail::show_for(self, ui, p, bridge, model, address, true);
    }

    pub fn show(&mut self, ui: &mut Ui, bridge: &Bridge, model: &mut Model) {
        let p = theme::current(ui.ctx());
        let now_s = ui.input(|i| i.time);
        self.rows.update(&model.scan, now_s);
        // "Last seen" ages and stale dimming tick once per second while this tab is visible.
        if model.scan.device_count() > 0 {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }

        self.toolbar(ui, &p, bridge, model);
        filter_bar(ui, &p, &mut model.scan);
        platform_notice(ui, &p, &model.adapter);

        // The persisted width seeds the panel; afterwards egui keeps the dragged size and it is
        // copied back into the model (persisted once the drag ends).
        let detail = egui::Panel::right("scan_detail")
            .resizable(true)
            .default_size(model.scan.detail_width)
            .size_range(DETAIL_MIN_WIDTH..=DETAIL_MAX_WIDTH)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(p.surface))
            .show(ui, |ui| {
                let r = ui.max_rect();
                ui.painter()
                    .vline(r.left() + 0.5, r.y_range(), Stroke::new(1.0, p.line));
                detail::show(self, ui, &p, bridge, model);
            });
        // Ignore sub-pixel differences from layout rounding (they would drift the stored value
        // by a pixel per start); a real resize is larger.
        let w = detail.response.rect.width().round();
        if (DETAIL_MIN_WIDTH..=DETAIL_MAX_WIDTH).contains(&w)
            && (w - model.scan.detail_width).abs() >= 2.0
        {
            model.scan.detail_width = w;
        }
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| table::show(self, ui, &p, bridge, model));
    }

    fn toolbar(&mut self, ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model) {
        egui::Frame::NONE
            .fill(p.surface_2)
            .inner_margin(egui::Margin::symmetric(10, 0))
            .show(ui, |ui| {
                ui.set_height(TOOLBAR_H);
                ui.set_width(ui.available_width());
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    self.controls(ui, p, bridge, model);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let clear = icons::button(
                            ui,
                            ButtonKind::Ghost,
                            Some(Icon::Eraser),
                            &t("scan.clear"),
                            true,
                        )
                        .on_hover_text(t("scan.clearHint"));
                        if clear.clicked() {
                            model.scan.clear();
                            model.ui.selected_address = None;
                        }
                        let total = model.scan.device_count();
                        let shown = self.rows.len();
                        let text = if shown == total {
                            t_with("scan.deviceCount", &[("count", &fmt_count(total as u64))])
                        } else {
                            t_with(
                                "scan.deviceCountFiltered",
                                &[
                                    ("shown", &fmt_count(shown as u64)),
                                    ("total", &fmt_count(total as u64)),
                                ],
                            )
                        };
                        ui.label(RichText::new(text).size(12.0).color(p.fg_muted));
                    });
                });
            });
        let r = ui.min_rect();
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
    }

    /// Start/Stop + Active/Passive + Extended. Changing an option while
    /// scanning restarts the scan.
    pub(crate) fn controls(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
    ) {
        let scan = &model.scan;
        let busy = scan.pending.is_some();
        let (label, fill, fg) = match scan.pending {
            Some(ScanPending::Starting) => (t("scan.status.starting"), p.accent, p.accent_fg),
            Some(ScanPending::Stopping) => (t("scan.status.stopping"), p.err, p.bg),
            None if scan.running => (t("scan.stop"), p.err, p.bg),
            None => (t("scan.start"), p.accent, p.accent_fg),
        };
        // `Button` md: 14 px icon, `gap-1.5`; `loading` shows the spinner in its place.
        let icon = if busy {
            Icon::LoaderCircle
        } else if scan.running {
            Icon::Square
        } else {
            Icon::Play
        };
        let btn = icons::labeled_button(
            ui,
            icon,
            icons::size::BUTTON_MD,
            6.0,
            &label,
            egui::FontId::proportional(13.0),
            fg,
            !busy,
            |b| b.fill(fill).stroke(Stroke::NONE).min_size(vec2(0.0, 26.0)),
        );
        if btn.clicked() {
            if model.scan.running {
                self.stop(bridge, model);
            } else {
                self.start(bridge, model);
            }
        }

        // Without Passive scan the toggle is locked on Active (the stored choice is kept).
        let passive_ok = model.adapter.passive_scan_supported();
        let active = model.scan.options.active || !passive_ok;
        let mode = ui.scope(|ui| {
            ui.add_enabled_ui(passive_ok, |ui| {
                widgets::segmented(
                    ui,
                    active,
                    &[
                        (true, t("scan.modeActive").into_owned()),
                        (false, t("scan.modePassive").into_owned()),
                    ],
                )
            })
            .inner
        });
        if passive_ok {
            mode.response.on_hover_text(t("scan.modeHint"));
        } else {
            mode.response
                .on_hover_text(t("scan.modePassiveUnsupported"));
        }
        if let Some(v) = mode.inner {
            model.scan.options.active = v;
            self.restart_if_running(bridge, model);
        }

        let ext_supported = model
            .adapter
            .info
            .as_ref()
            .is_none_or(|i| i.extended_advertising_supported);
        let mut ext = model.scan.options.extended && ext_supported;
        let resp = ui
            .add_enabled(
                ext_supported,
                egui::Checkbox::new(&mut ext, RichText::new(t("scan.extended")).size(12.0)),
            )
            .on_hover_text(t("scan.extendedHint"))
            .on_disabled_hover_text(t("scan.extendedUnsupported"));
        if resp.changed() {
            model.scan.options.extended = ext;
            self.restart_if_running(bridge, model);
        }
    }
}

/// Filter bar shared by the scanner and the radar.
pub(crate) fn filter_bar(ui: &mut Ui, p: &Palette, scan: &mut ScanModel) {
    let raw = scan.raw_advertising;
    let frame = egui::Frame::NONE
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(10, 0))
        .show(ui, |ui| {
            ui.set_height(FILTER_H);
            ui.set_width(ui.available_width());
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let f = &mut scan.filter;
                // Search icon (13 px, faint) inside the field's left padding.
                let search = ui.add(
                    egui::TextEdit::singleline(&mut f.text)
                        .hint_text(t("scan.filter.search"))
                        .margin(egui::Margin {
                            left: 24,
                            right: 4,
                            top: 2,
                            bottom: 2,
                        })
                        .desired_width(240.0),
                );
                icons::paint_at(
                    ui.painter(),
                    egui::pos2(search.rect.left() + 6.0 + 6.5, search.rect.center().y),
                    13.0,
                    Icon::Search,
                    p.fg_faint,
                );
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(
                        RichText::new(t("scan.filter.minRssi"))
                            .size(12.0)
                            .color(p.fg_muted),
                    );
                    let mut v = f.min_rssi.unwrap_or(RSSI_SLIDER_MIN);
                    ui.spacing_mut().slider_width = 112.0;
                    let s = ui.add(
                        egui::Slider::new(&mut v, RSSI_SLIDER_MIN..=RSSI_SLIDER_MAX)
                            .show_value(false),
                    );
                    if s.changed() {
                        f.min_rssi = (v > RSSI_SLIDER_MIN).then_some(v);
                    }
                    let shown = match f.min_rssi {
                        None => t("scan.filter.any").into_owned(),
                        Some(v) => format!("≥ {v} dBm"),
                    };
                    ui.allocate_ui_with_layout(
                        vec2(72.0, 18.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_width(72.0);
                            ui.label(RichText::new(shown).font(bits::mono(12.0)).color(p.fg));
                        },
                    );
                });
                ui.checkbox(
                    &mut f.named_only,
                    RichText::new(t("scan.filter.namedOnly")).size(12.0),
                );
                ui.add_enabled(
                    raw,
                    egui::Checkbox::new(
                        &mut f.connectable_only,
                        RichText::new(t("scan.filter.connectableOnly")).size(12.0),
                    ),
                )
                .on_disabled_hover_text(t("scan.filter.connectableOnlyUnsupported"));
                let reset =
                    bits::icon_button(ui, Icon::FilterX, &t("scan.filter.reset"), f.is_active());
                if reset.clicked() {
                    *f = Default::default();
                }
            });
        });
    frame.response.on_hover_text(t("scan.filter.sharedHint"));
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
}

/// Platform scan limitations (ARCHITECTURE §3.5 style: always visible, they cannot be worked around
/// in software). Shown per capability the backend lacks; nothing on WinRT or the simulator.
fn platform_notice(ui: &mut Ui, p: &Palette, adapter: &AdapterModel) {
    let passive = adapter.passive_scan_supported();
    let raw = adapter.raw_advertising_supported();
    if passive && raw {
        return;
    }
    egui::Frame::NONE
        .fill(p.warn.gamma_multiply(0.10))
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            icons::label(
                ui,
                Icon::Info,
                14.0,
                p.warn,
                RichText::new(t("scan.limits.title"))
                    .size(12.0)
                    .strong()
                    .color(p.warn),
            );
            let mut item = |key: &str| {
                ui.label(
                    RichText::new(format!("•  {}", t(key)))
                        .size(12.0)
                        .color(p.fg_muted),
                );
            };
            if !passive {
                item("scan.limits.activeOnly");
            }
            if !raw {
                item("scan.limits.noRaw");
                item("scan.limits.rssiRate");
            }
        });
    let r = ui.min_rect();
    ui.painter().hline(
        r.x_range(),
        r.bottom(),
        Stroke::new(1.0, p.warn.gamma_multiply(0.4)),
    );
}

/// Status-bar cell: scan state. Click opens the scanner tab.
pub fn status_item(ui: &mut Ui, p: &Palette, scan: &ScanModel) -> Response {
    let state = match scan.pending {
        Some(ScanPending::Starting) => t("scan.status.starting"),
        Some(ScanPending::Stopping) => t("scan.status.stopping"),
        None if scan.running => t("common.on"),
        None => t("common.off"),
    };
    let count = fmt_count(scan.device_count() as u64);
    let value = format!(
        "{state} · {}",
        t_with("scan.status.devices", &[("count", &count)])
    );
    let tone = if scan.running {
        Tone::Accent
    } else if scan.error.is_some() {
        Tone::Err
    } else {
        Tone::Neutral
    };
    let hover = match &scan.error {
        Some(e) => format!("{}: {e}", t("scan.stoppedWithError")),
        None => t("scan.status.hint").into_owned(),
    };
    widgets::status_item(
        ui,
        p,
        &t("status.scan"),
        &value,
        Some(tone),
        Some(&hover),
        true,
    )
}

/// Copies `text` to the clipboard and confirms with a toast.
pub fn copy_text(ui: &Ui, model: &mut Model, text: String) {
    ui.ctx().copy_text(text);
    let now = ui.input(|i| i.time);
    model.toasts.push(
        ToastKind::Success,
        t("common.copied").into_owned(),
        None,
        now,
    );
}
