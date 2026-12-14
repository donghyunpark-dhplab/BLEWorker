//! Radar tab (ARCHITECTURE §6). Distance from RSSI only; the
//! bearing is a stable per-address placement. Filters are shared with the scanner, the
//! selection through `Model::ui.selected_address`. Finder mode replaces the canvas while
//! `Model::radar.finder_target` is set.
//!
//! Repaint rule (docs/ARCHITECTURE.md §10): the sweep animates with `request_repaint_after` only while
//! this tab is drawn, a scan runs and the radar is not paused (a stopped scan keeps the sweep
//! still so an idle radar costs ≈ 0 CPU). The finder
//! ticks every 500 ms only while it is drawn.

mod audio;
mod canvas;
mod finder;

use std::time::Duration;

use ble_core::types::ConnectionState;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, Layout, Pos2, Rect, RichText, Sense,
    Stroke, TextStyle, Ui, pos2, vec2,
};
/// The radar's least width and height (the circle is about 40 px smaller): see `show`.
const RADAR_MIN_SIZE: f32 = 300.0;

use worker_ui::icons::ICON_SMALL;
use worker_ui::panel::{PanelTexts, SidePanel};
use worker_ui::toolbar::{Block, toolbar};

use crate::bridge::Bridge;
use crate::features::scan::{self, CONTROL_GROUPS, ScanPage};
use crate::i18n::{fmt_count, t, t_with};
use crate::model::Model;
use crate::model::fmt::now_ms;
use crate::model::radar::blips::{AngleCache, Blip, BlipOptions, RadarClass, build_blips};
use crate::model::radar::math::RADAR_RANGES;
use crate::model::radar::prefs::{
    FADE_MAX_S, FADE_MIN_S, RADAR_DETAIL_MAX_WIDTH, RADAR_DETAIL_MIN_WIDTH, REF_POWER_MAX,
    REF_POWER_MIN, REMOVE_MAX_S, REMOVE_MIN_S,
};
use crate::model::scan::device::DeviceFilter;
use crate::model::scan::distance::{
    PATH_LOSS_MAX, PATH_LOSS_MIN, RefPowerSource, estimate_distance, format_distance,
};
use crate::model::toast::ToastKind;
use crate::repaint;
use crate::theme::{self, Palette};
use crate::widgets;
use crate::widgets::icons::{self, ButtonKind, Icon};
use crate::widgets::number_field::number_field;

/// Frame interval of the sweep animation (≈ 30 fps).
const FRAME: Duration = Duration::from_millis(33);
/// Vertical room above and below the rows of the tool bar.
const BAR_MARGIN: i8 = 7;

#[derive(Default)]
pub struct RadarPage {
    paused: bool,
    /// Blips and time of the frame shown while paused.
    frozen: Option<(f64, Vec<Blip>)>,
    renderer: canvas::Renderer,
    angles: AngleCache,
    finder: finder::FinderView,
}

impl RadarPage {
    /// Called on frames where another tab is shown: no sound, no animation.
    pub fn hidden(&mut self) {
        self.finder.stop();
    }

    pub fn show(&mut self, ui: &mut Ui, bridge: &Bridge, model: &mut Model, scan: &mut ScanPage) {
        let p = theme::current(ui.ctx());
        let finder_target = model.radar.finder_target.clone();

        self.toolbar(ui, &p, bridge, model, scan, finder_target.is_some());
        if finder_target.is_none() {
            scan::filter_bar(ui, &p, &mut model.scan);
        }

        // While finding, the detail panel follows the finder target rather than the selection.
        let detail_address = finder_target
            .clone()
            .or_else(|| model.ui.selected_address.clone());
        // PNL-1: the panel folds in a narrow window and has its show and hide buttons.
        let title = t("scan.detail.title");
        let hide = t("scan.detail.panelHide");
        let show = t("scan.detail.panelShow");
        let panel = SidePanel {
            min_width: RADAR_DETAIL_MIN_WIDTH,
            max_width: RADAR_DETAIL_MAX_WIDTH,
            default_width: model.radar.prefs.detail_width,
            ..SidePanel::default()
        };
        let texts = PanelTexts {
            title: &title,
            hide: &hide,
            show: &show,
        };
        let detail = panel.show_right(ui, "radar_detail", &texts, |ui| {
            scan.show_radar_detail(ui, &p, bridge, model, detail_address);
        });
        let w = detail.rect.width().round();
        if detail.inner.is_some()
            && (RADAR_DETAIL_MIN_WIDTH..=RADAR_DETAIL_MAX_WIDTH).contains(&w)
            && (w - model.radar.prefs.detail_width).abs() >= 2.0
        {
            model.radar.prefs.detail_width = w;
        }

        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(p.bg))
            .show(ui, |ui| match &finder_target {
                Some(address) => self.finder.show(ui, &p, bridge, model, scan, address),
                None => {
                    self.finder.stop();
                    // The radar is never smaller than RADAR_MIN_SIZE: where the page leaves
                    // less (a 760 x 720 window with the log open and the filters on two lines)
                    // the page scrolls instead of the circle shrinking to a dot.
                    let room = ui.available_size();
                    let size = vec2(room.x, room.y.max(RADAR_MIN_SIZE));
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.radar(ui, &p, model, scan, bridge, size));
                }
            });
    }

    // ───────────────────────────── toolbar ─────────────────────────────

    fn toolbar(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        scan: &mut ScanPage,
        finding: bool,
    ) {
        crate::widgets::opaque_frame(
            ui,
            p.surface_2,
            egui::Margin::symmetric(10, BAR_MARGIN),
            |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing = vec2(10.0, 6.0);
                if finding {
                    finder::toolbar(ui, p, bridge, model, scan);
                } else {
                    self.radar_toolbar(ui, p, bridge, model, scan);
                }
            },
        );
        let r = ui.min_rect();
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
    }

    /// The radar's tool bar: the scan controls, pause and finder, range and path loss on the
    /// left; the labels and settings buttons on the right. The groups wrap in a narrow window
    /// (SPC-1).
    fn radar_toolbar(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        scan: &mut ScanPage,
    ) {
        // Groups 0..CONTROL_GROUPS are the scan controls; then pause, finder, range, path loss.
        let mut left = vec![false; CONTROL_GROUPS];
        left.extend([true, false, true, false]);
        let first = CONTROL_GROUPS;
        toolbar(
            ui,
            "radar_toolbar",
            &left,
            &[false, false],
            |ui, block, i| {
                match (block, i) {
                    (Block::Left, i) if i < first => scan.control_group(ui, p, bridge, model, i),
                    (Block::Left, i) if i == first => {
                        let (label, kind, icon) = if self.paused {
                            (t("radar.resume"), ButtonKind::Primary, Icon::Play)
                        } else {
                            (t("radar.pause"), ButtonKind::Default, Icon::Pause)
                        };
                        if icons::button(ui, kind, Some(icon), &label, true).clicked() {
                            self.paused = !self.paused;
                        }
                    }
                    (Block::Left, i) if i == first + 1 => {
                        let selected = model.ui.selected_address.clone();
                        let find = icons::button(
                            ui,
                            ButtonKind::Default,
                            Some(Icon::ScanSearch),
                            &t("radar.finder.open"),
                            selected.is_some(),
                        )
                        .on_hover_text(t("radar.finder.openHint"))
                        .on_disabled_hover_text(t("radar.finder.openHint"));
                        if find.clicked()
                            && let Some(a) = &selected
                        {
                            model.radar.open_finder(a);
                        }
                    }
                    (Block::Left, i) if i == first + 2 => {
                        let prefs = &mut model.radar.prefs;
                        ui.label(RichText::new(t("radar.range")).color(p.fg_muted));
                        egui::ComboBox::from_id_salt("radar_range")
                            .width(64.0)
                            .selected_text(format!("{} m", prefs.range))
                            .show_ui(ui, |ui| {
                                worker_ui::widgets::menu_items(ui);
                                for r in RADAR_RANGES {
                                    if ui
                                        .selectable_label(r == prefs.range, format!("{r} m"))
                                        .clicked()
                                    {
                                        prefs.set_range(r);
                                    }
                                }
                            });
                    }
                    (Block::Left, _) => {
                        let prefs = &mut model.radar.prefs;
                        ui.label(RichText::new(t("radar.pathLoss")).color(p.fg_muted))
                            .on_hover_text(t("radar.pathLossHint"));
                        let mut n = prefs.path_loss;
                        ui.spacing_mut().slider_width = 96.0;
                        let slider = ui
                            .add(
                                egui::Slider::new(&mut n, PATH_LOSS_MIN..=PATH_LOSS_MAX)
                                    .step_by(0.1)
                                    .show_value(false),
                            )
                            .on_hover_text(t("radar.pathLossHint"));
                        if slider.changed() {
                            prefs.set_path_loss(n);
                        }
                        ui.label(
                            RichText::new(format!("{:.1}", prefs.path_loss))
                                .monospace()
                                .color(p.fg),
                        );
                    }
                    (Block::Right, 0) => {
                        // Medium icon button, pressed while the labels are shown.
                        let prefs = &mut model.radar.prefs;
                        if icons::icon_button_md(
                            ui,
                            Icon::Tags,
                            &t("radar.labels"),
                            prefs.show_labels,
                        )
                        .clicked()
                        {
                            prefs.show_labels = !prefs.show_labels;
                        }
                    }
                    (Block::Right, _) => {
                        // Pressed while the popover is open.
                        let open =
                            egui::Popup::is_id_open(ui.ctx(), ui.next_auto_id().with("popup"));
                        let resp = icons::icon_button_md(
                            ui,
                            Icon::SlidersHorizontal,
                            &t("radar.settings"),
                            open,
                        );
                        settings_popover(&resp, p, &mut model.radar.prefs);
                    }
                }
            },
        );
    }

    // ───────────────────────────── canvas ─────────────────────────────

    fn radar(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        model: &mut Model,
        scan: &mut ScanPage,
        bridge: &Bridge,
        size: egui::Vec2,
    ) {
        let rect = Rect::from_min_size(ui.max_rect().min, size);
        let resp = ui.allocate_rect(rect, Sense::click());
        let now = now_ms();

        let (at, blips) = match (&self.frozen, self.paused) {
            (Some((at, b)), true) => (*at, b.clone()),
            _ => {
                let prefs = &model.radar.prefs;
                let conns = &model.conn.connections;
                let is_connected = |a: &str| {
                    conns
                        .get(a)
                        .is_some_and(|c| c.state == ConnectionState::Connected)
                };
                let blips = build_blips(
                    model.scan.devices(),
                    &BlipOptions {
                        now,
                        path_loss: prefs.path_loss,
                        default_ref_power: f64::from(prefs.ref_power),
                        fade_after_ms: f64::from(prefs.fade_after_sec) * 1000.0,
                        remove_after_ms: f64::from(prefs.remove_after_sec) * 1000.0,
                        pinned: &prefs.pinned,
                        is_connected: &is_connected,
                        raw_advertising: model.scan.raw_advertising,
                        filter: &model.scan.filter,
                    },
                    &mut self.angles,
                );
                self.frozen = self.paused.then(|| (now, blips.clone()));
                (now, blips)
            }
        };

        let pointer = resp.hover_pos();
        let hovered = pointer
            .and_then(|pos| self.renderer.hit_test(pos))
            .map(str::to_owned);
        let painter = ui.painter_at(rect);
        let me = t("radar.me");
        let animating = self.renderer.draw(
            &painter,
            rect,
            p,
            &canvas::Frame {
                now: at,
                blips: &blips,
                range: f64::from(model.radar.prefs.range),
                show_labels: model.radar.prefs.show_labels,
                selected: model.ui.selected_address.as_deref(),
                hovered: hovered.as_deref(),
                paused: self.paused,
                sweeping: model.scan.running,
                me_label: &me,
            },
        );
        let shown = {
            let m = DeviceFilter::new(&model.scan.filter);
            model.scan.devices().iter().filter(|d| m.matches(d)).count()
        };
        overlays(
            &painter,
            rect,
            p,
            shown,
            self.paused,
            model.scan.raw_advertising,
        );

        // Interaction: click = select, double-click = connect, right-click = pin.
        if let (Some(a), Some(pos)) = (&hovered, pointer) {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            tooltip(ui, p, model, a, pos, rect);
        }
        let now_s = ui.input(|i| i.time);
        if resp.clicked() {
            model.ui.selected_address = hovered.clone();
        }
        if resp.double_clicked()
            && let Some(a) = &hovered
        {
            if model
                .scan
                .device(a)
                .is_some_and(|d| !scan::bits::may_connect(d, model.scan.raw_advertising))
            {
                model.toasts.push(
                    ToastKind::Warn,
                    t("scan.detail.notConnectable").into_owned(),
                    None,
                    now_s,
                );
            } else {
                scan.connect(bridge, model, a);
            }
        }
        if resp.secondary_clicked()
            && let Some(a) = &hovered
        {
            model.radar.prefs.toggle_pin(a);
        }

        // Sweep only while scanning (no adverts → nothing to sweep for; idle CPU ≈ 0). Without
        // a scan, blips still ease / flash out, and fade by age once per second.
        if !self.paused && (model.scan.running || animating) {
            repaint::tick(ui.ctx(), FRAME);
        } else if !self.paused && !blips.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
    }
}

/// "Radar settings" popover (`SettingsPopover`): reference power, fade / remove timing, reset.
fn settings_popover(
    resp: &egui::Response,
    p: &Palette,
    prefs: &mut crate::model::radar::RadarPrefs,
) {
    egui::Popup::from_toggle_button_response(resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(256.0)
        .show(|ui| {
            ui.set_width(256.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(RichText::new(t("radar.settings")).strong().color(p.fg));
            if let Some(v) = number_field(
                ui,
                "radar_ref_power",
                &t("radar.refPower"),
                f64::from(prefs.ref_power),
                f64::from(REF_POWER_MIN),
                f64::from(REF_POWER_MAX),
                "dBm",
                64.0,
            ) {
                prefs.set_ref_power(v);
            }
            ui.add(
                egui::Label::new(
                    RichText::new(t("radar.refPowerHint"))
                        .small()
                        .color(p.fg_faint),
                )
                .wrap(),
            );
            let sec = t("radar.sec");
            if let Some(v) = number_field(
                ui,
                "radar_fade",
                &t("radar.fadeAfter"),
                f64::from(prefs.fade_after_sec),
                f64::from(FADE_MIN_S),
                f64::from(FADE_MAX_S),
                &sec,
                64.0,
            ) {
                prefs.set_timing(v, f64::from(prefs.remove_after_sec));
            }
            if let Some(v) = number_field(
                ui,
                "radar_remove",
                &t("radar.removeAfter"),
                f64::from(prefs.remove_after_sec),
                f64::from(REMOVE_MIN_S),
                f64::from(REMOVE_MAX_S),
                &sec,
                64.0,
            ) {
                prefs.set_timing(f64::from(prefs.fade_after_sec), v);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icons::button(ui, ButtonKind::Ghost, None, &t("radar.resetSettings"), true)
                    .clicked()
                {
                    prefs.reset();
                }
            });
        });
}

/// Small translucent box with text (`bg-surface/85` overlays).
#[allow(clippy::too_many_arguments, reason = "plain drawing parameters")]
fn overlay_box(
    painter: &egui::Painter,
    p: &Palette,
    galley: std::sync::Arc<egui::Galley>,
    anchor: Pos2,
    align: Align2,
    border: Option<Color32>,
    pad: egui::Vec2,
    lead: f32,
) -> Rect {
    let size = galley.size() + pad * 2.0 + vec2(lead, 0.0);
    let r = align.anchor_size(anchor, size);
    painter.rect(
        r,
        CornerRadius::same(2),
        p.surface.gamma_multiply(0.85),
        border.map_or(Stroke::NONE, |c| Stroke::new(1.0, c)),
        egui::StrokeKind::Inside,
    );
    let color = galley
        .job
        .sections
        .first()
        .map_or(p.fg_muted, |s| s.format.color);
    painter.galley(r.min + pad + vec2(lead, 0.0), galley, color);
    r
}

/// Bearing note, device count / paused badge, legend and the mouse hint (`Overlays`).
fn overlays(
    painter: &egui::Painter,
    rect: Rect,
    p: &Palette,
    shown: usize,
    paused: bool,
    raw: bool,
) {
    let font = TextStyle::Small.resolve(&painter.ctx().global_style());
    let pad = vec2(8.0, 6.0);
    // top-left: the bearing is not a direction
    let note = painter.layout(
        t("radar.bearingNote").into_owned(),
        font.clone(),
        p.fg_muted,
        (340.0 - 2.0 * pad.x - 18.0).min(rect.width() * 0.5),
    );
    let r = overlay_box(
        painter,
        p,
        note,
        rect.left_top() + vec2(8.0, 8.0),
        Align2::LEFT_TOP,
        Some(p.line),
        pad,
        18.0,
    );
    let ir = Rect::from_min_size(r.min + vec2(7.0, 7.0), vec2(ICON_SMALL, ICON_SMALL));
    icons::paint(painter, ir, Icon::Info, p.info);

    // top-right: count + paused
    let count = painter.layout_no_wrap(
        t_with("radar.shown", &[("count", &fmt_count(shown as u64))]),
        font.clone(),
        p.fg_muted,
    );
    let r = overlay_box(
        painter,
        p,
        count,
        rect.right_top() + vec2(-8.0, 8.0),
        Align2::RIGHT_TOP,
        None,
        vec2(6.0, 2.0),
        0.0,
    );
    if paused {
        // The app's one badge, right edge under the count.
        let text = t("radar.paused");
        let w = widgets::badge_width_in(painter, &text);
        widgets::paint_badge(
            painter,
            pos2(
                r.right() - w,
                r.bottom() + 4.0 + widgets::BADGE_HEIGHT / 2.0,
            ),
            &text,
            p.warn,
        );
    }

    // bottom-left: legend
    let row_h = 16.0;
    let mut w: f32 = 0.0;
    let labels: Vec<_> = RadarClass::legend(raw)
        .iter()
        .map(|c| {
            let g = painter.layout_no_wrap(t(c.label_key()).into_owned(), font.clone(), p.fg_muted);
            w = w.max(g.size().x);
            (*c, g)
        })
        .collect();
    let size = vec2(
        w + 14.0 + 2.0 * pad.x,
        row_h * labels.len() as f32 + 2.0 * pad.y,
    );
    let lr = Align2::LEFT_BOTTOM.anchor_size(rect.left_bottom() + vec2(8.0, -8.0), size);
    painter.rect(
        lr,
        CornerRadius::same(2),
        p.surface.gamma_multiply(0.85),
        Stroke::new(1.0, p.line),
        egui::StrokeKind::Inside,
    );
    for (i, (c, g)) in labels.into_iter().enumerate() {
        let y = lr.top() + pad.y + row_h * i as f32 + row_h / 2.0;
        let dot = pos2(lr.left() + pad.x + 4.0, y);
        let color = canvas::class_color(p, c);
        if c == RadarClass::Pinned {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    dot + vec2(0.0, -3.5),
                    dot + vec2(3.5, 0.0),
                    dot + vec2(0.0, 3.5),
                    dot + vec2(-3.5, 0.0),
                ],
                color,
                Stroke::NONE,
            ));
        } else {
            painter.circle_filled(dot, 3.5, color);
        }
        painter.galley(pos2(dot.x + 10.0, y - g.size().y / 2.0), g, p.fg_muted);
    }

    // bottom-right: hint
    let hint = painter.layout_no_wrap(t("radar.hint").into_owned(), font, p.fg_faint);
    overlay_box(
        painter,
        p,
        hint,
        rect.right_bottom() + vec2(-8.0, -8.0),
        Align2::RIGHT_BOTTOM,
        None,
        vec2(6.0, 2.0),
        0.0,
    );
}

/// Hover card (`Tooltip`): name, class, address, RSSI, estimated distance, manufacturer and —
/// for an inferred vendor — where it was inferred from (UUID with its alias, like the scanner).
fn tooltip(ui: &Ui, p: &Palette, model: &Model, address: &str, pos: Pos2, area: Rect) {
    let Some(d) = model.scan.device(address) else {
        return;
    };
    let prefs = &model.radar.prefs;
    let p_ref = if d.ref_power.source == RefPowerSource::Default {
        f64::from(prefs.ref_power)
    } else {
        d.ref_power.dbm
    };
    let dist = estimate_distance(d.rssi_smooth, p_ref, prefs.path_loss);
    let connected = model
        .conn
        .connections
        .get(address)
        .is_some_and(|c| c.state == ConnectionState::Connected);
    // Without raw advertising data connectability is unknown: "–" like the scanner.
    let class = if connected {
        t(RadarClass::Connected.label_key())
    } else if !model.scan.raw_advertising {
        "–".into()
    } else if d.connectable {
        t(RadarClass::Connectable.label_key())
    } else {
        t(RadarClass::Other.label_key())
    };
    let mut rows: Vec<(String, String)> = vec![
        (t("radar.tip.address").into_owned(), d.address.clone()),
        (
            t("radar.tip.rssi").into_owned(),
            format!("{:.0} dBm ({})", d.rssi_smooth, d.rssi),
        ),
        (
            t("radar.tip.distance").into_owned(),
            format!("≈ {}", format_distance(dist)),
        ),
    ];
    if let (Some(m), Some(src)) = (&d.manufacturer, d.manufacturer_source) {
        rows.push((t("radar.tip.manufacturer").into_owned(), m.clone()));
        if src.is_inferred() {
            rows.push((
                t("radar.tip.mfgSource").into_owned(),
                t_with("radar.tip.mfgInferred", &[("uuid", &src.detail())]),
            ));
        }
    }
    const W: f32 = 230.0;
    let x = if pos.x + 14.0 + W > area.right() {
        pos.x - 14.0 - W
    } else {
        pos.x + 14.0
    };
    let y = (pos.y - 10.0).max(area.top() + 4.0);
    egui::Area::new(egui::Id::unique("radar_tooltip"))
        .order(egui::Order::Tooltip)
        .fixed_pos(pos2(x, y))
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(p.surface_3)
                .stroke(Stroke::new(1.0, p.line_strong))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(W - 16.0);
                    ui.spacing_mut().item_spacing.y = 1.0;
                    let name = d
                        .name
                        .clone()
                        .unwrap_or_else(|| t("scan.unnamed").into_owned());
                    ui.add(egui::Label::new(RichText::new(name).strong().color(p.fg)).truncate());
                    ui.label(RichText::new(class).small().color(p.fg_muted));
                    ui.add_space(3.0);
                    for (k, v) in rows {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.allocate_ui_with_layout(
                                vec2(64.0, 15.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.set_width(64.0);
                                    ui.add(
                                        egui::Label::new(RichText::new(k).color(p.fg_faint))
                                            .truncate(),
                                    );
                                },
                            );
                            ui.add(
                                egui::Label::new(RichText::new(v).monospace().color(p.fg))
                                    .truncate(),
                            );
                        });
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::{Backend, Bridge};
    use crate::i18n::{Locale, t_in};
    use crate::model::scan::adv;
    use crate::widgets::test_util::{assert_text_sizes, for_each_text, icon_sizes, test_ctx};

    struct Fixture {
        ctx: egui::Context,
        bridge: Bridge,
        page: RadarPage,
        scan: ScanPage,
        model: Model,
    }

    fn fixture(tag: &str) -> Fixture {
        let ctx = test_ctx();
        let dir =
            std::env::temp_dir().join(format!("app-egui-radar-page-{tag}-{}", std::process::id()));
        let bridge = Bridge::start(dir, ctx.clone(), Backend::Null).expect("bridge");
        let mut model = Model::default();
        let mut a = adv("AA:00:00:00:00:01");
        a.local_name = Some("Thermometer".to_owned());
        model.scan.apply_batch(vec![a]);
        model.ui.selected_address = Some("AA:00:00:00:00:01".to_owned());
        Fixture {
            ctx,
            bridge,
            page: RadarPage::default(),
            scan: ScanPage::default(),
            model,
        }
    }

    impl Fixture {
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
                        self.page
                            .show(ui, &self.bridge, &mut self.model, &mut self.scan);
                    });
                });
                o.textures_delta.clear();
                out = Some(o);
            }
            out.unwrap()
        }
    }

    fn drawn_right(out: &egui::FullOutput, key: &str) -> Option<f32> {
        let names = [Locale::En, Locale::Ko].map(|l| t_in(l, key).into_owned());
        let mut right = None;
        for_each_text(out, &mut |t| {
            if names.iter().any(|n| n == t.galley.text()) {
                right = Some(t.galley.rect.translate(t.pos.to_vec2()).right());
            }
        });
        right
    }

    /// SPC-1, TXT-1, ICN-1: the radar tool bar wraps in the narrowest window (its last group is
    /// in the window), the page's texts are the crate's sizes and its icons the four.
    #[test]
    fn the_radar_page_wraps_its_tool_bar_and_uses_the_crate_sizes() {
        let mut f = fixture("radar");
        for width in [760.0, 1100.0] {
            let out = f.draw(width);
            let right = drawn_right(&out, "radar.pathLoss").expect("the path loss label");
            assert!(right <= width, "path loss ends at {right} in {width}");
            assert_text_sizes(&out, "radar page", &[]);
            for size in icon_sizes(&out) {
                assert!(worker_ui::icons::ICON_SIZES.contains(&size), "{size}");
            }
        }
    }

    /// The finder keeps the display sizes of U-28 (and the sizes the owner has not decided yet:
    /// 20, 24 and 28), every other text is the crate's; its tool bar wraps too.
    #[test]
    fn the_finder_uses_the_crate_sizes_besides_its_display_sizes() {
        let mut f = fixture("finder");
        f.model.radar.open_finder("AA:00:00:00:00:01");
        for width in [760.0, 1100.0] {
            let out = f.draw(width);
            let right = drawn_right(&out, "radar.finder.volume").expect("the volume label");
            assert!(right <= width, "volume ends at {right} in {width}");
            assert_text_sizes(
                &out,
                "finder",
                &[theme::TEXT_DISPLAY, theme::TEXT_DISPLAY_SECONDARY],
            );
            for size in icon_sizes(&out) {
                assert!(worker_ui::icons::ICON_SIZES.contains(&size), "{size}");
            }
        }
    }
}
