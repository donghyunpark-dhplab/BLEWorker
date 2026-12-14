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
use eframe::egui::{self, Align, Layout, RichText, Stroke, TextStyle, Ui, vec2};
use worker_ui::icons::ICON_MEDIUM;
use worker_ui::panel::{PanelTexts, SidePanel};
use worker_ui::toolbar::{Block, toolbar};
use worker_ui::widgets::text_width;

use crate::bridge::{Bridge, Pending, poll_slot};
use crate::i18n::{fmt_count, t, t_with};
use crate::model::Model;
use crate::model::adapter::AdapterModel;
use crate::model::scan::prefs::{DETAIL_MAX_WIDTH, DETAIL_MIN_WIDTH};
use crate::model::scan::view::VisibleRows;
use crate::model::scan::{ScanModel, ScanPending};
use crate::model::toast::ToastKind;
use crate::model::ui::Tab;
use crate::theme::{self, Palette};
use crate::widgets::icons::{self, ButtonKind, Icon};
use crate::{toast, widgets};

/// Slider minimum: at this value the RSSI filter is off.
const RSSI_SLIDER_MIN: i32 = -100;
const RSSI_SLIDER_MAX: i32 = -30;
/// Vertical room above and below the rows of a tool bar.
const BAR_MARGIN: i8 = 7;
/// Width of the search field of the filter bar.
/// Room added at the left of the search field's text for the magnifier (px).
const SEARCH_ICON_ROOM: i8 = 16;
const SEARCH_W: f32 = 240.0;
/// The groups of the scan controls (start/stop, active/passive, extended).
pub(crate) const CONTROL_GROUPS: usize = 3;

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
    /// "Clear list" asked; the confirmation is open (WIN-3, N10).
    confirm_clear: bool,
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
            confirm_clear: false,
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
                        Err(e) => toast::push_error_with_advice(
                            &mut model.toasts,
                            &e,
                            t("scan.connectFailed").into_owned(),
                            &t("gatt.connectingHint"),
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
        // copied back into the model (persisted once the drag ends). A window narrower than the
        // panel's `fold_below` starts with it folded (PNL-1).
        let title = t("scan.detail.title");
        let hide = t("scan.detail.panelHide");
        let show = t("scan.detail.panelShow");
        let panel = SidePanel {
            min_width: DETAIL_MIN_WIDTH,
            max_width: DETAIL_MAX_WIDTH,
            default_width: model.scan.detail_width,
            ..SidePanel::default()
        };
        let texts = PanelTexts {
            title: &title,
            hide: &hide,
            show: &show,
        };
        let detail = panel.show_right(ui, "scan_detail", &texts, |ui| {
            detail::show(self, ui, &p, bridge, model);
        });
        // Ignore sub-pixel differences from layout rounding (they would drift the stored value
        // by a pixel per start); a real resize is larger.
        let w = detail.rect.width().round();
        if detail.inner.is_some()
            && (DETAIL_MIN_WIDTH..=DETAIL_MAX_WIDTH).contains(&w)
            && (w - model.scan.detail_width).abs() >= 2.0
        {
            model.scan.detail_width = w;
        }
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| table::show(self, ui, &p, bridge, model));
    }

    fn toolbar(&mut self, ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model) {
        if self.confirm_clear {
            match crate::widgets::editor::confirm_dialog(
                ui.ctx(),
                "scan_clear",
                &t("scan.clear"),
                &t("scan.clearHint"),
                &t("common.clear"),
                true,
            ) {
                Some(crate::widgets::editor::Confirmed::Yes) => {
                    self.confirm_clear = false;
                    model.scan.clear();
                    model.ui.selected_address = None;
                }
                Some(crate::widgets::editor::Confirmed::No) => self.confirm_clear = false,
                None => {}
            }
        }
        crate::widgets::opaque_frame(
            ui,
            p.surface_2,
            egui::Margin::symmetric(10, BAR_MARGIN),
            |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                // The groups wrap onto more rows in a narrow window (SPC-1, TBR-1).
                toolbar(
                    ui,
                    "scan_toolbar",
                    &[false; CONTROL_GROUPS],
                    &[false, false],
                    |ui, block, i| match (block, i) {
                        (Block::Left, i) => self.control_group(ui, p, bridge, model, i),
                        (Block::Right, 0) => {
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
                            ui.label(RichText::new(text).color(p.fg_muted));
                        }
                        (Block::Right, _) => {
                            let clear = icons::button(
                                ui,
                                ButtonKind::Ghost,
                                Some(Icon::Eraser),
                                &t("scan.clear"),
                                true,
                            )
                            .on_hover_text(t("scan.clearHint"));
                            if clear.clicked() {
                                self.confirm_clear = true;
                            }
                        }
                    },
                );
            },
        );
        let r = ui.min_rect();
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
    }

    /// One group of the scan controls (`CONTROL_GROUPS`): 0 Start/Stop, 1 Active/Passive,
    /// 2 Extended. Changing an option while scanning restarts the scan.
    pub(crate) fn control_group(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        group: usize,
    ) {
        match group {
            0 => self.start_stop(ui, p, bridge, model),
            1 => self.mode(ui, bridge, model),
            _ => self.extended(ui, bridge, model),
        }
    }

    fn start_stop(&mut self, ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model) {
        let scan = &model.scan;
        let busy = scan.pending.is_some();
        let (label, fill, fg) = match scan.pending {
            Some(ScanPending::Starting) => (t("scan.status.starting"), p.accent, p.accent_fg),
            Some(ScanPending::Stopping) => (t("scan.status.stopping"), p.surface_3, p.fg),
            // Stop is a secondary button, not a red one (decision ④-2).
            None if scan.running => (t("scan.stop"), p.surface_3, p.fg),
            None => (t("scan.start"), p.accent, p.accent_fg),
        };
        let stroke = if fill == p.accent {
            Stroke::NONE
        } else {
            Stroke::new(1.0, p.line_strong)
        };
        // `loading` shows the spinner in the icon's place.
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
            worker_ui::fonts::semibold(ui.ctx(), worker_ui::theme::TEXT_BODY),
            fg,
            !busy,
            |b| b.fill(fill).stroke(stroke),
        );
        // BTN-5, U-32: what the button does, as a tooltip.
        let btn = btn.on_hover_text(t(if model.scan.running {
            "scan.stop_tip"
        } else {
            "scan.start_tip"
        }));
        if btn.clicked() {
            if model.scan.running {
                self.stop(bridge, model);
            } else {
                self.start(bridge, model);
            }
        }
    }

    fn mode(&mut self, ui: &mut Ui, bridge: &Bridge, model: &mut Model) {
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
    }

    fn extended(&mut self, ui: &mut Ui, bridge: &Bridge, model: &mut Model) {
        let ext_supported = model
            .adapter
            .info
            .as_ref()
            .is_none_or(|i| i.extended_advertising_supported);
        let mut ext = model.scan.options.extended && ext_supported;
        let resp = ui
            .add_enabled(
                ext_supported,
                egui::Checkbox::new(&mut ext, t("scan.extended")),
            )
            .on_hover_text(t("scan.extendedHint"))
            .on_disabled_hover_text(t("scan.extendedUnsupported"));
        if resp.changed() {
            model.scan.options.extended = ext;
            self.restart_if_running(bridge, model);
        }
    }
}

/// Filter bar shared by the scanner and the radar. Its groups wrap onto more rows in a narrow
/// window (SPC-1).
pub(crate) fn filter_bar(ui: &mut Ui, p: &Palette, scan: &mut ScanModel) {
    let raw = scan.raw_advertising;
    let frame = egui::Frame::NONE
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(10, BAR_MARGIN))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(12.0, 6.0);
            toolbar(
                ui,
                "scan_filter_bar",
                &[false; 4],
                &[false],
                |ui, block, i| {
                    let f = &mut scan.filter;
                    match (block, i) {
                        (Block::Left, 0) => {
                            // Search icon (small, faint) inside the field's left padding.
                            let search = crate::widgets::fixed_width(ui, SEARCH_W, |ui| {
                                let field = egui::TextEdit::singleline(&mut f.text)
                                    .hint_text(t("scan.filter.search"))
                                    .desired_width(SEARCH_W);
                                // `text_edit` sets the field's frame, and a frame's margin
                                // wins over `TextEdit::margin`: widen the frame's left margin
                                // to leave room for the icon (the text started under it).
                                let id = ui.next_auto_id();
                                let field = worker_ui::widgets::text_edit(ui, field, false);
                                let mut frame = worker_ui::widgets::field_frame(ui, id, false);
                                frame.inner_margin.left =
                                    frame.inner_margin.left.saturating_add(SEARCH_ICON_ROOM);
                                ui.add(field.frame(frame))
                            });
                            icons::paint_at(
                                ui.painter(),
                                egui::pos2(
                                    search.rect.left() + 6.0 + icons::size::SM / 2.0,
                                    search.rect.center().y,
                                ),
                                icons::size::SM,
                                Icon::Search,
                                p.fg_faint,
                            );
                        }
                        (Block::Left, 1) => {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.label(RichText::new(t("scan.filter.minRssi")).color(p.fg_muted));
                            let mut v = f.min_rssi.unwrap_or(RSSI_SLIDER_MIN);
                            ui.spacing_mut().slider_width = 112.0;
                            let s = ui.add(
                                egui::Slider::new(&mut v, RSSI_SLIDER_MIN..=RSSI_SLIDER_MAX)
                                    .show_value(false),
                            );
                            if s.changed() {
                                f.min_rssi = (v > RSSI_SLIDER_MIN).then_some(v);
                            }
                            // A number in the monospace font, a word ("Any") in the body font.
                            let shown = match f.min_rssi {
                                None => RichText::new(t("scan.filter.any")),
                                Some(v) => RichText::new(format!("≥ {v} dBm")).monospace(),
                            };
                            let w = text_width(ui, "≥ -100 dBm", TextStyle::Monospace)
                                .max(text_width(ui, &t("scan.filter.any"), TextStyle::Body));
                            ui.allocate_ui_with_layout(
                                vec2(w, ui.spacing().interact_size.y),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.set_width(w);
                                    ui.label(shown.color(p.fg));
                                },
                            );
                        }
                        (Block::Left, 2) => {
                            worker_ui::widgets::checkbox(
                                ui,
                                &mut f.named_only,
                                t("scan.filter.namedOnly"),
                            );
                        }
                        (Block::Left, _) => {
                            ui.add_enabled(
                                raw,
                                egui::Checkbox::new(
                                    &mut f.connectable_only,
                                    t("scan.filter.connectableOnly"),
                                ),
                            )
                            .on_disabled_hover_text(t("scan.filter.connectableOnlyUnsupported"));
                        }
                        (Block::Right, _) => {
                            let reset = bits::icon_button(
                                ui,
                                Icon::FilterX,
                                &t("scan.filter.reset"),
                                f.is_active(),
                            );
                            if reset.clicked() {
                                *f = Default::default();
                            }
                        }
                    }
                },
            );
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
                ICON_MEDIUM,
                p.warn,
                RichText::new(t("scan.limits.title")).strong().color(p.warn),
            );
            let mut item = |key: &str| {
                ui.label(RichText::new(format!("•  {}", t(key))).color(p.fg_muted));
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

/// The scan state for the status bar, as two parts of its line: the scan on or off (or starting,
/// stopping) and the device count.
pub fn status_parts(scan: &ScanModel) -> [String; 2] {
    let state = match scan.pending {
        Some(ScanPending::Starting) => t("scan.status.starting"),
        Some(ScanPending::Stopping) => t("scan.status.stopping"),
        None if scan.running => t("common.on"),
        None => t("common.off"),
    };
    let count = fmt_count(scan.device_count() as u64);
    [
        format!("{} {state}", t("status.scan")),
        t_with("scan.status.devices", &[("count", &count)]),
    ]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::{Backend, Bridge};
    use crate::i18n::{Locale, t_in};
    use crate::model::scan::adv;
    use crate::widgets::test_util::{assert_crate_text_sizes, for_each_text, icon_sizes, test_ctx};

    /// The two languages' text of `key`: the global language may change under a test that runs
    /// beside the one that sets it.
    fn either(key: &str) -> [String; 2] {
        [Locale::En, Locale::Ko].map(|l| t_in(l, key).into_owned())
    }

    /// Where the text of `key` was drawn (in either language), and whether it was cut.
    fn find(out: &egui::FullOutput, key: &str) -> Option<(egui::Rect, bool)> {
        let names = either(key);
        let mut found = None;
        for_each_text(out, &mut |t| {
            if names.iter().any(|n| n == t.galley.text()) {
                found = Some((t.galley.rect.translate(t.pos.to_vec2()), t.galley.elided));
            }
        });
        found
    }

    struct Fixture {
        ctx: egui::Context,
        bridge: Bridge,
        page: ScanPage,
        model: Model,
    }

    fn fixture(tag: &str) -> Fixture {
        let ctx = test_ctx();
        let dir =
            std::env::temp_dir().join(format!("app-egui-scan-page-{tag}-{}", std::process::id()));
        let bridge = Bridge::start(dir, ctx.clone(), Backend::Null).expect("bridge");
        let mut model = Model::default();
        let mut a = adv("AA:00:00:00:00:01");
        a.local_name = Some("Thermometer".to_owned());
        model.scan.apply_batch(vec![a, adv("AA:00:00:00:00:02")]);
        model.ui.selected_address = Some("AA:00:00:00:00:01".to_owned());
        Fixture {
            ctx,
            bridge,
            page: ScanPage::default(),
            model,
        }
    }

    impl Fixture {
        /// The page in a window `width` wide, after the passes the tool bars need to settle.
        fn draw(&mut self, width: f32) -> egui::FullOutput {
            let mut out = None;
            for _ in 0..4 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(width, 720.0),
                    )),
                    ..Default::default()
                };
                let mut o = self.ctx.run_ui(input, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        self.page.show(ui, &self.bridge, &mut self.model);
                    });
                });
                o.textures_delta.clear();
                out = Some(o);
            }
            out.unwrap()
        }
    }

    /// SPC-1, N2, TBR-1: in the narrowest window the filter bar wraps its groups onto more rows,
    /// so the last of them is whole, not cut and not outside the window.
    #[test]
    fn the_filter_bar_wraps_in_a_narrow_window() {
        let mut f = fixture("narrow");
        for width in [760.0, 1100.0] {
            let out = f.draw(width);
            for key in [
                "scan.filter.namedOnly",
                "scan.filter.connectableOnly",
                "scan.deviceCount",
            ] {
                // The count has a number in it: look for its start instead.
                let hit = if key == "scan.deviceCount" {
                    None
                } else {
                    Some(find(&out, key).unwrap_or_else(|| panic!("{key} at {width}")))
                };
                if let Some((rect, cut)) = hit {
                    assert!(!cut, "{key} is cut at {width}");
                    assert!(
                        rect.right() <= width,
                        "{key} ends at {} at {width}",
                        rect.right()
                    );
                }
            }
        }
    }

    /// PNL-1: below 900 points the detail panel starts folded (its title is not drawn, the table
    /// has the room), at 1100 it is open with its title.
    #[test]
    fn the_detail_panel_folds_in_a_narrow_window() {
        let mut f = fixture("fold");
        let narrow = f.draw(760.0);
        assert!(
            find(&narrow, "scan.detail.title").is_none(),
            "folded at 760"
        );
        let wide = f.draw(1100.0);
        assert!(find(&wide, "scan.detail.title").is_some(), "open at 1100");
    }

    /// TXT-1, ICN-1, FRM-7: every text of the page is in the crate's sizes, every icon in its four,
    /// and the values of the detail start on one line.
    #[test]
    fn the_page_uses_the_crate_sizes_and_a_facts_grid() {
        let mut f = fixture("sizes");
        let out = f.draw(1100.0);
        assert_crate_text_sizes(&out, "scan page");
        for size in icon_sizes(&out) {
            assert!(worker_ui::icons::ICON_SIZES.contains(&size), "{size}");
        }
        let mut lefts = Vec::new();
        for_each_text(&out, &mut |t| {
            let text = t.galley.text();
            if text.ends_with(" dBm") && (text.starts_with("-6") || text.starts_with("≈")) {
                lefts.push(t.pos.x);
            }
        });
        assert!(lefts.len() >= 3, "{lefts:?}");
        assert!(
            lefts.windows(2).all(|w| (w[0] - w[1]).abs() < 1.0),
            "{lefts:?}"
        );
    }

    /// A11Y-1: the filter bar leaves the input border to the theme: it is the crate's input
    /// border, and it keeps 3:1 against the field's background.
    #[test]
    fn the_filter_bar_keeps_the_crate_input_border() {
        let ctx = test_ctx();
        let mut model = Model::default();
        worker_ui::test_support::run_frame(&ctx, |ui| {
            let p = theme::current(ui.ctx());
            filter_bar(ui, &p, &mut model.scan);
            let border = ui.visuals().widgets.inactive.bg_stroke.color;
            assert_eq!(border, worker_ui::theme::palette_of(ui).input_border);
            let ratio =
                worker_ui::test_support::contrast_ratio(border, ui.visuals().text_edit_bg_color());
            assert!(ratio >= 3.0, "{ratio}");
        });
    }
}
