//! Finder mode of the radar tab (ARCHITECTURE §6.1): helps
//! the user physically locate ONE device by walking around. It shows signal strength over time
//! (smoothed RSSI, peak hold, closer/farther/steady trend, rough distance) and never claims a
//! direction — RSSI carries none.
//!
//! Data is recomputed at most every 200 ms while adverts stream in, plus a 500 ms clock for
//! freshness / signal-lost (`request_repaint_after`, only while the finder is visible).

use std::time::Duration;

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Layout, RichText, Stroke, TextStyle, Ui, pos2, vec2,
};
use egui_plot::{AxisHints, GridInput, GridMark, HLine, Line, LineStyle, Plot, PlotPoints, Points};
use worker_ui::icons::{ICON_LARGE, ICON_MEDIUM, ICON_XLARGE};
use worker_ui::toolbar::{Block, toolbar as bar};

use super::audio::Beeper;
use crate::bridge::Bridge;
use crate::features::scan::CONTROL_GROUPS;
use crate::features::scan::ScanPage;
use crate::features::scan::bits::{badge, manufacturer_source_text, rssi_color};
use crate::i18n::{t, t_with};
use crate::model::Model;
use crate::model::fmt::{format_age, format_seconds, now_ms};
use crate::model::radar::finder::{
    FINDER_CHART_MS, FinderSnapshot, FinderTracker, FinderTrend, FinderVolume, SIGNAL_LOST_MS,
    TrendWindow, bar_fraction, beep_params, format_rate,
};
use crate::model::scan::ScanPending;
use crate::model::scan::device::ManufacturerSource;
use crate::model::scan::distance::{RefPowerSource, estimate_distance, format_distance};
use crate::model::toast::ToastKind;
use crate::theme::Palette;
use crate::widgets::grid_widths;
use crate::widgets::icons::{self, ButtonKind, Icon};

/// Snapshots are recomputed at most this often while adverts stream in (s).
const MIN_UPDATE_S: f64 = 0.2;
/// Clock tick for freshness / signal-lost detection when nothing arrives (s).
const TICK_S: f64 = 0.5;
const CHART_H: f32 = 170.0;
const TICKS: [f64; 8] = [-100.0, -90.0, -80.0, -70.0, -60.0, -50.0, -40.0, -30.0];
const GAP: f32 = 12.0;

#[derive(Default)]
pub struct FinderView {
    tracker: Option<FinderTracker>,
    snap: Option<FinderSnapshot>,
    window: TrendWindow,
    /// UI time (s) and scan version of the last snapshot.
    at: f64,
    version: u64,
    beeper: Option<Beeper>,
}

impl FinderView {
    /// Stops the sound (finder closed or tab hidden).
    pub fn stop(&mut self) {
        self.beeper = None;
    }

    fn refresh(&mut self, model: &Model, address: &str, ui_time: f64) -> &FinderSnapshot {
        let window = model.radar.prefs.finder_window;
        let d = model.scan.device(address);
        if self.tracker.as_ref().is_none_or(|t| t.address != address) {
            self.tracker = Some(FinderTracker::new(address, d));
            self.snap = None;
        }
        let since = ui_time - self.at;
        let changed = model.scan.version() != self.version;
        let due = self.snap.is_none()
            || window != self.window
            || since >= TICK_S
            || (changed && since >= MIN_UPDATE_S);
        let tracker = self
            .tracker
            .get_or_insert_with(|| FinderTracker::new(address, d));
        if due {
            self.snap = Some(tracker.snapshot(d, now_ms(), window.ms()));
            self.at = ui_time;
            self.version = model.scan.version();
            self.window = window;
        }
        self.snap
            .get_or_insert_with(|| tracker.snapshot(d, now_ms(), window.ms()))
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        scan: &mut ScanPage,
        address: &str,
    ) {
        let ui_time = ui.input(|i| i.time);
        let snap = self.refresh(model, address, ui_time).clone();
        // Next clock tick / throttled update.
        let wait = if model.scan.version() != self.version {
            MIN_UPDATE_S - (ui_time - self.at)
        } else {
            TICK_S - (ui_time - self.at)
        };
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f64(wait.clamp(0.02, TICK_S)));
        // The finder is live: events coalesce into its ticks (its own updates are throttled).
        crate::repaint::mark_animating(ui.ctx());

        let prefs = model.radar.prefs.clone();
        let d = model.scan.device(address);
        let rssi = d.map(|d| d.rssi_smooth);

        let mut sound_unavailable = None;
        // ── audio: enabled, armed by a gesture this session, finder visible
        if prefs.finder_audio && model.radar.finder_audio_armed {
            let beeper = self.beeper.get_or_insert_with(Beeper::start);
            beeper.feed(
                beep_params(
                    snap.present.then_some(rssi).flatten(),
                    snap.trend,
                    snap.lost,
                ),
                prefs.finder_volume.gain(),
            );
            sound_unavailable = beeper.take_unavailable();
        } else {
            self.beeper = None;
        }

        let lost = snap.lost;
        let p_ref = d.map_or(f64::from(prefs.ref_power), |d| {
            if d.ref_power.source == RefPowerSource::Default {
                f64::from(prefs.ref_power)
            } else {
                d.ref_power.dbm
            }
        });
        let dist = rssi.map_or(f64::NAN, |r| estimate_distance(r, p_ref, prefs.path_loss));
        let dim = if lost { 0.4 } else { 1.0 };
        let window_s = (prefs.finder_window.ms() / 1000.0).to_string();
        let mut start_scan = false;
        let mut reset_peak = false;

        egui::ScrollArea::vertical()
            .id_salt("radar_finder_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::NONE
                    .inner_margin(egui::Margin::same(16))
                    .show(ui, |ui| {
                        let w = ui.available_width().min(1100.0);
                        let pad = ((ui.available_width() - w) / 2.0).max(0.0);
                        ui.horizontal(|ui| {
                            ui.add_space(pad);
                            ui.vertical(|ui| {
                                ui.set_width(w);
                                ui.spacing_mut().item_spacing.y = GAP;

                                // ── device
                                card(ui, p, None, |ui| {
                                    ui.horizontal_top(|ui| {
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 2.0;
                                            ui.label(
                                                RichText::new(t("radar.finder.title"))
                                                    .strong()
                                                    .color(p.fg_faint),
                                            );
                                            let (name, color) =
                                                match d.and_then(|d| d.name.as_deref()) {
                                                    Some(n) => (n.to_owned(), p.fg),
                                                    None => {
                                                        (t("scan.unnamed").into_owned(), p.fg_faint)
                                                    }
                                                };
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(name)
                                                        .size(worker_ui::theme::TEXT_HEADING)
                                                        .strong()
                                                        .color(color),
                                                )
                                                .truncate(),
                                            );
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(address)
                                                        .monospace()
                                                        .color(p.fg_muted),
                                                )
                                                .selectable(true),
                                            );
                                            if let Some(d) = d {
                                                ui.add_space(6.0);
                                                ui.horizontal_wrapped(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 8.0;
                                                    if !model.scan.raw_advertising {
                                                        // connectability unknown (BlueZ)
                                                        badge(ui, "–", p.fg_faint);
                                                    } else if d.connectable {
                                                        badge(
                                                            ui,
                                                            &t("scan.badge.connectable"),
                                                            p.info,
                                                        );
                                                    } else {
                                                        badge(
                                                            ui,
                                                            &t("scan.badge.nonConnectable"),
                                                            p.fg_faint,
                                                        );
                                                    }
                                                    if let (Some(m), Some(src)) =
                                                        (&d.manufacturer, d.manufacturer_source)
                                                    {
                                                        manufacturer(ui, p, m, src);
                                                    }
                                                });
                                            }
                                        });
                                        if let Some(d) = d {
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Min),
                                                |ui| {
                                                    let age = freshness(d.last_seen, snap.now);
                                                    let text = t_with(
                                                        "radar.finder.lastAdv",
                                                        &[("age", &age)],
                                                    );
                                                    let rt = if lost {
                                                        RichText::new(text).strong().color(p.err)
                                                    } else {
                                                        RichText::new(text).color(p.fg_muted)
                                                    };
                                                    ui.label(rt);
                                                },
                                            );
                                        }
                                    });
                                });

                                // ── state banners
                                if !model.scan.running {
                                    banner(ui, p.warn, |ui| {
                                        ui.horizontal(|ui| {
                                            glyph(ui, Icon::Info, ICON_LARGE, p.warn);
                                            ui.vertical(|ui| {
                                                ui.label(
                                                    RichText::new(t("radar.finder.notScanning"))
                                                        .strong()
                                                        .color(p.warn),
                                                );
                                                ui.label(
                                                    RichText::new(t(
                                                        "radar.finder.notScanningHint",
                                                    ))
                                                    .color(p.fg_muted),
                                                );
                                            });
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    let starting = model.scan.pending
                                                        == Some(ScanPending::Starting);
                                                    let label = if starting {
                                                        t("scan.status.starting")
                                                    } else {
                                                        t("scan.start")
                                                    };
                                                    let icon = if starting {
                                                        Icon::LoaderCircle
                                                    } else {
                                                        Icon::Play
                                                    };
                                                    if icons::button(
                                                        ui,
                                                        ButtonKind::Primary,
                                                        Some(icon),
                                                        &label,
                                                        model.scan.pending.is_none(),
                                                    )
                                                    .clicked()
                                                    {
                                                        start_scan = true;
                                                    }
                                                },
                                            );
                                        });
                                    });
                                }
                                if !snap.present {
                                    egui::Frame::NONE
                                        .fill(p.surface_2)
                                        .stroke(Stroke::new(1.0, p.line_strong))
                                        .corner_radius(CornerRadius::same(4))
                                        .inner_margin(egui::Margin::symmetric(16, 12))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.label(
                                                RichText::new(t("radar.finder.gone"))
                                                    .strong()
                                                    .color(p.fg),
                                            );
                                            ui.label(
                                                RichText::new(t("radar.finder.goneHint"))
                                                    .color(p.fg_muted),
                                            );
                                        });
                                } else if lost {
                                    egui::Frame::NONE
                                        .fill(p.err.gamma_multiply(0.1))
                                        .stroke(Stroke::new(2.0, p.err.gamma_multiply(0.7)))
                                        .corner_radius(CornerRadius::same(4))
                                        .inner_margin(egui::Margin::symmetric(16, 12))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                glyph(ui, Icon::BluetoothOff, ICON_XLARGE, p.err);
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new(t("radar.finder.lost"))
                                                            .size(worker_ui::theme::TEXT_HEADING)
                                                            .strong()
                                                            .color(p.err),
                                                    );
                                                    let sec = (SIGNAL_LOST_MS / 1000.0).to_string();
                                                    ui.label(
                                                        RichText::new(t_with(
                                                            "radar.finder.lostHint",
                                                            &[("sec", &sec)],
                                                        ))
                                                        .color(p.fg_muted),
                                                    );
                                                });
                                            });
                                        });
                                }

                                // ── readings: signal | trend | distance
                                let wide = w >= 720.0;
                                let cols = if wide {
                                    grid_widths(
                                        &[(0.0, 1.15), (0.0, 1.2), (0.0, 1.0)],
                                        w - 2.0 * GAP,
                                    )
                                } else {
                                    [w; 3]
                                };
                                let readings = |ui: &mut Ui, i: usize| match i {
                                    0 => card(ui, p, None, |ui| {
                                        ui.set_min_height(118.0);
                                        ui.label(
                                            RichText::new(t("radar.finder.signal"))
                                                .strong()
                                                .color(p.fg_muted),
                                        );
                                        ui.horizontal(|ui| {
                                            let v = rssi.map_or_else(
                                                || "–".to_owned(),
                                                |r| format!("{}", js_round(r)),
                                            );
                                            ui.label(
                                                RichText::new(v)
                                                    .font(display_mono(crate::theme::TEXT_DISPLAY))
                                                    .color(p.fg.gamma_multiply(dim)),
                                            );
                                            ui.label(
                                                RichText::new("dBm")
                                                    .size(worker_ui::theme::TEXT_HEADING)
                                                    .color(p.fg_muted.gamma_multiply(dim)),
                                            );
                                        });
                                        if let Some(d) = d {
                                            ui.label(
                                                RichText::new(t_with(
                                                    "radar.finder.rawNow",
                                                    &[("rssi", &d.rssi.to_string())],
                                                ))
                                                .monospace()
                                                .color(p.fg_faint.gamma_multiply(dim)),
                                            );
                                        }
                                    }),
                                    1 => {
                                        let (tone, fill) = if lost {
                                            (p.fg_faint, p.surface_2)
                                        } else {
                                            let c = trend_color(p, snap.trend);
                                            (c, c.gamma_multiply(0.1))
                                        };
                                        let border = if lost {
                                            p.line_strong
                                        } else {
                                            tone.gamma_multiply(0.5)
                                        };
                                        card(ui, p, Some((border, fill)), |ui| {
                                            ui.set_min_height(118.0);
                                            ui.label(
                                                RichText::new(t("radar.finder.trend"))
                                                    .strong()
                                                    .color(p.fg_muted),
                                            )
                                            .on_hover_text(t_with(
                                                "radar.finder.trendHint",
                                                &[("sec", &window_s)],
                                            ));
                                            ui.horizontal(|ui| {
                                                let g = if lost {
                                                    Icon::BluetoothOff
                                                } else {
                                                    trend_glyph(snap.trend)
                                                };
                                                glyph(ui, g, ICON_XLARGE, tone);
                                                let label = if lost {
                                                    t("radar.finder.lost")
                                                } else {
                                                    t(snap.trend.label_key())
                                                };
                                                ui.label(
                                                    RichText::new(label)
                                                        .size(crate::theme::TEXT_DISPLAY_SECONDARY)
                                                        .strong()
                                                        .color(tone),
                                                );
                                            });
                                            let rate =
                                                format_rate(if lost { None } else { snap.slope });
                                            ui.label(
                                                RichText::new(t_with(
                                                    "radar.finder.rate",
                                                    &[("rate", &rate)],
                                                ))
                                                .monospace()
                                                .color(tone),
                                            );
                                            let hint =
                                                if snap.trend == FinderTrend::Unknown && !lost {
                                                    t("radar.finder.unknownHint").into_owned()
                                                } else {
                                                    t_with(
                                                        "radar.finder.trendHint",
                                                        &[("sec", &window_s)],
                                                    )
                                                };
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(hint).color(p.fg_muted),
                                                )
                                                .wrap(),
                                            );
                                        })
                                    }
                                    _ => card(ui, p, None, |ui| {
                                        ui.set_min_height(118.0);
                                        ui.label(
                                            RichText::new(t("radar.finder.distance"))
                                                .strong()
                                                .color(p.fg_muted),
                                        );
                                        ui.label(
                                            RichText::new(format!("≈ {}", format_distance(dist)))
                                                .font(display_mono(
                                                    crate::theme::TEXT_DISPLAY_SECONDARY,
                                                ))
                                                .color(p.fg.gamma_multiply(dim)),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(t("radar.finder.distanceNote"))
                                                    .color(p.fg_muted),
                                            )
                                            .wrap(),
                                        );
                                    }),
                                };
                                if wide {
                                    ui.horizontal_top(|ui| {
                                        ui.spacing_mut().item_spacing.x = GAP;
                                        for (i, cw) in cols.iter().enumerate() {
                                            ui.allocate_ui_with_layout(
                                                vec2(*cw, 0.0),
                                                Layout::top_down(Align::Min),
                                                |ui| {
                                                    ui.set_width(*cw);
                                                    readings(ui, i);
                                                },
                                            );
                                        }
                                    });
                                } else {
                                    for i in 0..3 {
                                        readings(ui, i);
                                    }
                                }

                                // ── signal bar with peak hold
                                card(ui, p, None, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(t("radar.finder.signal"))
                                                .strong()
                                                .color(p.fg_muted),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if icons::button(
                                                    ui,
                                                    ButtonKind::Default,
                                                    Some(Icon::RotateCcw),
                                                    &t("radar.finder.resetPeak"),
                                                    true,
                                                )
                                                .on_hover_text(t("radar.finder.peakHint"))
                                                .clicked()
                                                {
                                                    reset_peak = true;
                                                }
                                                if let Some(pk) = snap.peak {
                                                    ui.label(
                                                        RichText::new(t_with(
                                                            "radar.finder.peakValue",
                                                            &[("rssi", &js_round(pk).to_string())],
                                                        ))
                                                        .color(p.fg_muted),
                                                    )
                                                    .on_hover_text(t("radar.finder.peakHint"));
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(4.0);
                                    signal_bar(ui, p, rssi, snap.peak, dim);
                                });

                                // ── chart
                                card(ui, p, None, |ui| {
                                    ui.label(
                                        RichText::new(t("radar.finder.chart"))
                                            .strong()
                                            .color(p.fg_muted),
                                    );
                                    ui.add_space(4.0);
                                    chart(ui, p, &snap, if lost { 0.45 } else { 1.0 });
                                });

                                // ── note
                                egui::Frame::NONE
                                    .fill(p.info.gamma_multiply(0.1))
                                    .stroke(Stroke::new(1.0, p.info.gamma_multiply(0.4)))
                                    .corner_radius(CornerRadius::same(4))
                                    .inner_margin(egui::Margin::symmetric(16, 12))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_top(|ui| {
                                            glyph(ui, Icon::Info, ICON_LARGE, p.info);
                                            ui.vertical(|ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(t("radar.finder.note"))
                                                            .strong()
                                                            .color(p.fg),
                                                    )
                                                    .wrap(),
                                                );
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(t("radar.finder.tips"))
                                                            .color(p.fg_muted),
                                                    )
                                                    .wrap(),
                                                );
                                            });
                                        });
                                    });
                            });
                        });
                    });
            });

        if let Some(reason) = sound_unavailable {
            let now = ui.input(|i| i.time);
            model.toasts.push(
                ToastKind::Warn,
                t("radar.finder.soundUnavailable").into_owned(),
                Some(reason),
                now,
            );
        }
        if start_scan {
            scan.start(bridge, model);
        }
        if reset_peak && let Some(tr) = &mut self.tracker {
            tr.reset_peak(model.scan.device(address));
            self.snap = None; // recompute next frame
            ui.ctx().request_repaint();
        }
    }
}

/// Monospace font of the two display sizes (U-28), the one place the finder takes a size by
/// number.
fn display_mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// Toolbar shown instead of the radar toolbar while the finder is open (`FinderToolbar`): back,
/// the scan controls and the trend window on the left; the sound check box and the volume on the
/// right. The groups wrap in a narrow window (SPC-1).
pub fn toolbar(ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model, scan: &mut ScanPage) {
    // Back, then the scan controls (the first of them after a separator), then the window.
    let mut left = vec![false, true];
    left.extend(vec![false; CONTROL_GROUPS - 1]);
    left.push(true);
    let window = left.len() - 1;
    bar(
        ui,
        "finder_toolbar",
        &left,
        &[false, false],
        |ui, block, i| match (block, i) {
            (Block::Left, 0) => {
                if icons::button(
                    ui,
                    ButtonKind::Default,
                    Some(Icon::ArrowLeft),
                    &t("radar.finder.back"),
                    true,
                )
                .clicked()
                {
                    model.radar.close_finder();
                }
            }
            (Block::Left, i) if i < window => scan.control_group(ui, p, bridge, model, i - 1),
            (Block::Left, _) => {
                ui.label(RichText::new(t("radar.finder.window")).color(p.fg_muted))
                    .on_hover_text(t("radar.finder.windowHint"));
                let cur = model.radar.prefs.finder_window;
                egui::ComboBox::from_id_salt("radar_finder_window")
                    .selected_text(t(cur.label_key()))
                    .show_ui(ui, |ui| {
                        worker_ui::widgets::menu_items(ui);
                        for w in TrendWindow::ALL {
                            if ui.selectable_label(w == cur, t(w.label_key())).clicked() {
                                model.radar.prefs.finder_window = w;
                            }
                        }
                    })
                    .response
                    .on_hover_text(t("radar.finder.windowHint"));
            }
            (Block::Right, 0) => {
                let audio = model.radar.prefs.finder_audio;
                let icon = if audio { Icon::Volume2 } else { Icon::VolumeX };
                icons::show(ui, icon, ICON_MEDIUM, p.fg_muted);
                let mut on = audio;
                if worker_ui::widgets::checkbox(ui, &mut on, t("radar.finder.sound"))
                    .on_hover_text(t("radar.finder.soundHint"))
                    .changed()
                {
                    model.radar.set_finder_audio(on);
                }
            }
            (Block::Right, _) => {
                let audio = model.radar.prefs.finder_audio;
                let vol = model.radar.prefs.finder_volume;
                ui.label(RichText::new(t("radar.finder.volume")).color(p.fg_muted));
                ui.add_enabled_ui(audio, |ui| {
                    egui::ComboBox::from_id_salt("radar_finder_volume")
                        .selected_text(t(vol.label_key()))
                        .show_ui(ui, |ui| {
                            worker_ui::widgets::menu_items(ui);
                            for v in FinderVolume::ALL {
                                if ui.selectable_label(v == vol, t(v.label_key())).clicked() {
                                    model.radar.prefs.finder_volume = v;
                                }
                            }
                        });
                });
            }
        },
    );
}

/// JavaScript `Math.round`.
fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

/// "1.4 s" (Korean: the Korean unit) below a minute, then the compact age.
fn freshness(last_seen: f64, now: f64) -> String {
    let ms = (now - last_seen).max(0.0);
    if ms < 60_000.0 {
        format_seconds(ms / 1000.0, 1)
    } else {
        format_age(last_seen, now)
    }
}

fn trend_color(p: &Palette, trend: FinderTrend) -> Color32 {
    match trend {
        FinderTrend::Closer => p.ok,
        FinderTrend::Farther => p.err,
        FinderTrend::Steady => p.info,
        FinderTrend::Unknown => p.fg_muted,
    }
}

/// Trend card icon.
fn trend_glyph(trend: FinderTrend) -> Icon {
    match trend {
        FinderTrend::Closer => Icon::TrendingUp,
        FinderTrend::Farther => Icon::TrendingDown,
        FinderTrend::Steady => Icon::Equal,
        FinderTrend::Unknown => Icon::Hourglass,
    }
}

/// Free-standing icon (`<Info size={18} />` etc.). The font draws lucide's 2-unit stroke; the
/// trend icon's `strokeWidth={2.2}` is not reproduced.
fn glyph(ui: &mut Ui, icon: Icon, size: f32, color: Color32) {
    icons::show(ui, icon, size, color);
}

/// Bordered card (`Card`): `custom` = (border, fill) for the trend card.
fn card(ui: &mut Ui, p: &Palette, custom: Option<(Color32, Color32)>, body: impl FnOnce(&mut Ui)) {
    let (stroke, fill) = match custom {
        Some((b, f)) => (Stroke::new(2.0, b), f),
        None => (Stroke::new(1.0, p.line), p.surface),
    };
    egui::Frame::NONE
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            body(ui);
        });
}

fn banner(ui: &mut Ui, color: Color32, body: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .fill(color.gamma_multiply(0.1))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.5)))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

/// Manufacturer label (`ManufacturerLabel`): inferred vendors in italics with a marker.
fn manufacturer(ui: &mut Ui, p: &Palette, m: &str, src: ManufacturerSource) {
    let mut text = RichText::new(m).color(p.fg_muted);
    if src.is_inferred() {
        text = text.italics();
    } else if matches!(src, ManufacturerSource::CompanyId { known: false, .. }) {
        text = text.monospace();
    }
    ui.label(text).on_hover_text(manufacturer_source_text(src));
    if src.is_inferred() {
        ui.label(
            RichText::new(t("scan.mfg.inferredShort"))
                .small()
                .color(p.fg_faint),
        );
    }
}

/// −100…−30 dBm bar with tick lines, a peak marker and tick labels (`SignalBar`).
fn signal_bar(ui: &mut Ui, p: &Palette, rssi: Option<f64>, peak: Option<f64>, dim: f32) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 20.0 + 36.0 + 18.0), egui::Sense::hover());
    let painter = ui.painter();
    let bar = egui::Rect::from_min_size(pos2(rect.left(), rect.top() + 20.0), vec2(w, 36.0));
    let x_of = |v: f64| bar.left() + bar.width() * bar_fraction(v) as f32;
    painter.rect(
        bar,
        CornerRadius::same(3),
        p.surface_3.gamma_multiply(dim),
        Stroke::new(1.0, p.line_strong.gamma_multiply(dim)),
        egui::StrokeKind::Inside,
    );
    let f = rssi.map_or(0.0, bar_fraction) as f32;
    let fill_color = rssi.map_or(p.err, |r| rssi_color(p, r));
    if f > 0.0 {
        painter.rect_filled(
            egui::Rect::from_min_size(bar.min, vec2(bar.width() * f, bar.height())),
            CornerRadius::same(3),
            fill_color.gamma_multiply(dim),
        );
    }
    for v in &TICKS[1..TICKS.len() - 1] {
        painter.vline(
            x_of(*v),
            bar.y_range(),
            Stroke::new(1.0, p.bg.gamma_multiply(0.4 * dim)),
        );
    }
    if let Some(pk) = peak {
        let x = x_of(pk);
        let label = painter.layout_no_wrap(
            t("radar.finder.peak").into_owned(),
            TextStyle::Small.resolve(ui.style()),
            p.bg,
        );
        let lw = label.size().x + 8.0;
        let lr = egui::Rect::from_min_size(
            pos2(
                (x - lw / 2.0).clamp(rect.left(), rect.right() - lw),
                rect.top(),
            ),
            vec2(lw, 16.0),
        );
        painter.rect_filled(lr, CornerRadius::same(2), p.fg);
        painter.galley(
            pos2(lr.left() + 4.0, lr.center().y - label.size().y / 2.0),
            label,
            p.bg,
        );
        let marker =
            egui::Rect::from_min_max(pos2(x - 1.5, lr.bottom()), pos2(x + 1.5, bar.bottom()));
        painter.rect_filled(marker.expand(1.0), CornerRadius::ZERO, p.bg);
        painter.rect_filled(marker, CornerRadius::ZERO, p.fg);
    }
    let ty = bar.bottom() + 3.0;
    for (i, v) in TICKS.iter().enumerate() {
        let anchor = if i == 0 {
            egui::Align2::LEFT_TOP
        } else if i == TICKS.len() - 1 {
            egui::Align2::RIGHT_TOP
        } else {
            egui::Align2::CENTER_TOP
        };
        painter.text(
            pos2(x_of(*v), ty),
            anchor,
            format!("{v}"),
            TextStyle::Monospace.resolve(ui.style()),
            p.fg_faint,
        );
    }
}

/// y range like the uPlot scale: at least −100…−30, widened to whole tens.
fn y_range(min: f64, max: f64) -> (f64, f64) {
    let lo = if min.is_finite() {
        (min / 10.0).floor() * 10.0
    } else {
        -100.0
    };
    let hi = if max.is_finite() {
        (max / 10.0).ceil() * 10.0
    } else {
        -30.0
    };
    (lo.min(-100.0), hi.max(-30.0))
}

/// RSSI of the last 60 s: raw points, smoothed line, dashed peak line.
fn chart(ui: &mut Ui, p: &Palette, snap: &FinderSnapshot, opacity: f32) {
    let s = &snap.series;
    let lo = s
        .raw
        .iter()
        .chain(&s.smooth)
        .copied()
        .fold(f64::INFINITY, f64::min);
    let hi = s
        .raw
        .iter()
        .chain(&s.smooth)
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let (y0, y1) = y_range(lo, hi);
    let raw: Vec<[f64; 2]> = s.x.iter().zip(&s.raw).map(|(&x, &y)| [x, y]).collect();
    let smooth: Vec<[f64; 2]> = s.x.iter().zip(&s.smooth).map(|(&x, &y)| [x, y]).collect();
    let font = TextStyle::Small.resolve(ui.style());
    let x_axis = AxisHints::new_x()
        .formatter(|m: GridMark, _r| {
            t_with(
                "radar.finder.chartAxis",
                &[("sec", &(m.value.round() as i64).to_string())],
            )
        })
        .tick_label_font(font.clone())
        .tick_label_color(p.fg_faint);
    let y_axis = AxisHints::new_y()
        .formatter(|m: GridMark, _r| format!("{}", m.value.round()))
        .tick_label_font(font)
        .tick_label_color(p.fg_faint)
        .min_thickness(34.0);
    let span = FINDER_CHART_MS / 1000.0;
    Plot::new("radar_finder_chart")
        .height(CHART_H)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .show_x(false)
        .show_y(false)
        .show_background(false)
        .grid_color(p.line)
        .custom_x_axes(vec![x_axis])
        .custom_y_axes(vec![y_axis])
        .x_grid_spacer(|input: GridInput| {
            let (lo, hi) = input.bounds;
            let mut marks = Vec::new();
            let mut v = (lo / 10.0).ceil() * 10.0;
            while v <= hi + 1e-9 {
                marks.push(GridMark {
                    value: v,
                    step_size: 10.0,
                });
                v += 10.0;
            }
            marks
        })
        .y_grid_spacer(|input: GridInput| {
            let (lo, hi) = input.bounds;
            let first = (lo / 10.0).ceil() as i64;
            let last = (hi / 10.0).floor() as i64;
            (first..=last)
                .map(|k| GridMark {
                    value: (k * 10) as f64,
                    step_size: 10.0,
                })
                .collect()
        })
        .show(ui, |pu| {
            pu.set_plot_bounds_x(-span..=0.0);
            pu.set_plot_bounds_y(y0..=y1);
            pu.points(
                Points::new(t("scan.detail.chartRaw"), PlotPoints::new(raw))
                    .radius(2.0)
                    .color(p.info.gamma_multiply(0.9 * opacity))
                    .allow_hover(false),
            );
            pu.line(
                Line::new(t("scan.detail.chartSmooth"), PlotPoints::new(smooth))
                    .width(2.2)
                    .color(p.accent.gamma_multiply(opacity))
                    .allow_hover(false),
            );
            if let Some(pk) = snap.peak {
                pu.hline(
                    HLine::new(t("radar.finder.peak"), pk)
                        .width(1.2)
                        .color(p.fg.gamma_multiply(0.75 * opacity))
                        .style(LineStyle::Dashed { length: 5.0 })
                        .allow_hover(false),
                );
            }
        });
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), egui::Sense::hover());
        ui.painter().circle_filled(r.center(), 4.0, p.info);
        ui.label(RichText::new(t("scan.detail.chartRaw")).color(p.fg_muted));
        ui.add_space(10.0);
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 8.0), egui::Sense::hover());
        ui.painter()
            .hline(r.x_range(), r.center().y, Stroke::new(2.0, p.accent));
        ui.label(RichText::new(t("scan.detail.chartSmooth")).color(p.fg_muted));
        if let Some(pk) = snap.peak {
            ui.add_space(10.0);
            let (r, _) = ui.allocate_exact_size(vec2(16.0, 8.0), egui::Sense::hover());
            ui.painter().extend(egui::Shape::dashed_line(
                &[r.left_center(), r.right_center()],
                Stroke::new(1.0, p.fg),
                3.0,
                2.0,
            ));
            ui.label(
                RichText::new(t_with(
                    "radar.finder.peakValue",
                    &[("rssi", &js_round(pk).to_string())],
                ))
                .color(p.fg_muted),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freshness_and_rounding() {
        assert_eq!(freshness(1000.0, 2400.0), "1.4 s");
        assert_eq!(freshness(0.0, 120_000.0), "2m");
        assert_eq!(js_round(-70.5), -70);
        assert_eq!(js_round(-70.6), -71);
        assert_eq!(y_range(-71.0, -48.0), (-100.0, -30.0));
    }
}
