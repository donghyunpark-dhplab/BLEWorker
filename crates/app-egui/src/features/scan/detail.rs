//! Right-hand detail panel: summary, connect, RSSI chart, beacon
//! payloads, decoded advertisement, raw AD list.

use ble_core::types::ConnectionState;
use eframe::egui::{self, Align, CursorIcon, Layout, RichText, Sense, Stroke, Ui, vec2};

use super::adv_views::{beacon_view, decoded_advertisement, raw_ad_list};
use super::bits::{
    DisplayClass, address_type_key, adv_type_key, badge, class_badge, faint, format_interval,
    icon_button, manufacturer_source_text, may_connect, mono, rssi_color,
};
use super::{ScanPage, chart, connection_state, copy_text};
use crate::bridge::Bridge;
use crate::i18n::{t, t_with};
use crate::model::Model;
use crate::model::fmt::{format_age, format_time, now_ms};
use crate::model::scan::adv::{DecodedSection, decode_sections};
use crate::model::scan::device::ManufacturerSource;
use crate::model::scan::distance::{RefPowerSource, estimate_distance, format_distance};
use crate::model::ui::Tab;
use crate::theme::Palette;
use crate::widgets;
use crate::widgets::icons::{self, ButtonKind, Icon};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Summary,
    Chart,
    Beacon,
    Decoded,
    Raw,
}

pub struct DetailState {
    /// Open flags per section (raw starts closed).
    open: [bool; 5],
    /// Decoded sections of the shown device, keyed by (address, data_rev).
    cache_key: Option<(String, u64)>,
    decoded: Vec<(DecodedSection, bool)>,
}

impl Default for DetailState {
    fn default() -> Self {
        DetailState {
            open: [true, true, true, true, false],
            cache_key: None,
            decoded: Vec::new(),
        }
    }
}

impl DetailState {
    fn is_open(&self, s: Section) -> bool {
        self.open[s as usize]
    }
}

/// Collapsible section header (`Section`). Returns whether the body is shown.
fn section(ui: &mut Ui, p: &Palette, state: &mut DetailState, s: Section, title: &str) -> bool {
    let open = state.is_open(s);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, p.surface_2);
    painter.hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, p.line));
    let color = if resp.hovered() { p.fg } else { p.fg_muted };
    // `ChevronDown` / `ChevronRight` 13 px, `gap-1`, title.
    let chevron = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    icons::paint_at(
        painter,
        egui::pos2(rect.left() + 8.0 + 6.5, rect.center().y),
        13.0,
        chevron,
        color,
    );
    painter.text(
        egui::pos2(rect.left() + 8.0 + 13.0 + 4.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(12.0),
        color,
    );
    if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        state.open[s as usize] = !open;
    }
    state.is_open(s)
}

/// Label above value (`Stat`).
fn stat(ui: &mut Ui, p: &Palette, label: &str, hover: Option<&str>, value: impl FnOnce(&mut Ui)) {
    let r = ui
        .vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.add(egui::Label::new(RichText::new(label).size(11.0).color(p.fg_faint)).truncate());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                value(ui);
            });
        })
        .response;
    if let Some(h) = hover {
        r.on_hover_text(h);
    }
}

fn mono_text(p: &Palette, s: impl Into<String>) -> RichText {
    RichText::new(s.into()).font(mono(12.0)).color(p.fg)
}

pub fn show(page: &mut ScanPage, ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model) {
    let address = model.ui.selected_address.clone();
    show_for(page, ui, p, bridge, model, address, false);
}

/// The panel for `address`; `radar` adds the radar's pin toggle.
pub fn show_for(
    page: &mut ScanPage,
    ui: &mut Ui,
    p: &Palette,
    bridge: &Bridge,
    model: &mut Model,
    address: Option<String>,
    radar: bool,
) {
    let Some(d) = address.as_deref().and_then(|a| model.scan.device(a)) else {
        let (title, hint) = if address.is_some() {
            (t("scan.detail.gone"), t("scan.detail.goneHint"))
        } else {
            (t("scan.detail.none"), t("scan.detail.noneHint"))
        };
        widgets::empty_state_icon(ui, Icon::MousePointerClick, &title, Some(&hint));
        return;
    };
    let address = d.address.clone();

    // Decoded sections change only with the merged content (`data_rev`).
    let key = (d.address.clone(), d.data_rev);
    if page.detail.cache_key.as_ref() != Some(&key) {
        let adv = d.adv.as_ref().map(|r| r.sections.as_slice()).unwrap_or(&[]);
        let rsp = d
            .scan_response
            .as_ref()
            .map(|r| r.sections.as_slice())
            .unwrap_or(&[]);
        page.detail.decoded = decode_sections(adv)
            .into_iter()
            .map(|s| (s, false))
            .chain(decode_sections(rsp).into_iter().map(|s| (s, true)))
            .collect();
        page.detail.cache_key = Some(key);
    }

    let conn = connection_state(page, model, &address);
    let raw = model.scan.raw_advertising;
    let now = now_ms();
    // Path loss and the default 1 m RSSI are the radar settings (shared with the radar tab).
    let path_loss = model.radar.prefs.path_loss;
    let pinned = model.radar.prefs.is_pinned(&address);
    let finding = model.radar.is_finding(&address);
    let p_ref = if d.ref_power.source == RefPowerSource::Default {
        f64::from(model.radar.prefs.ref_power)
    } else {
        d.ref_power.dbm
    };
    let dist = estimate_distance(d.rssi_smooth, p_ref, path_loss);
    let connected = conn == Some(ConnectionState::Connected);
    let cls = if pinned && !connected {
        DisplayClass::Pinned
    } else {
        DisplayClass::of(d, connected)
    };

    let mut do_copy: Option<String> = None;
    let mut do_connect = false;
    let mut open_gatt = false;
    let mut do_find = false;
    let mut do_pin = false;

    // ── header ──
    egui::Frame::NONE
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (name, color) = match &d.name {
                Some(n) => (n.clone(), p.fg),
                None => (t("scan.unnamed").into_owned(), p.fg_faint),
            };
            ui.add(
                egui::Label::new(RichText::new(name).size(14.0).strong().color(color)).truncate(),
            );
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.add(
                    egui::Label::new(RichText::new(&d.address).font(mono(12.0)).color(p.fg_muted))
                        .selectable(true),
                );
                if icon_button(ui, Icon::Copy, &t("scan.detail.copyAddress"), true).clicked() {
                    do_copy = Some(d.address.clone());
                }
            });
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                class_badge(ui, p, cls);
                for b in d.beacon_labels() {
                    badge(ui, b, p.warn);
                }
                if d.extended {
                    badge(ui, &t("scan.badge.extended"), p.accent);
                }
                badge(ui, &t(address_type_key(d.address_type)), p.fg_faint);
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                match conn {
                    Some(ConnectionState::Connected) => {
                        if icons::button(
                            ui,
                            ButtonKind::Default,
                            Some(Icon::ExternalLink),
                            &t("scan.detail.openGatt"),
                            true,
                        )
                        .on_hover_text(t("scan.detail.connected"))
                        .clicked()
                        {
                            open_gatt = true;
                        }
                    }
                    _ => {
                        let connecting = conn == Some(ConnectionState::Connecting);
                        let label = if connecting {
                            t("scan.detail.connecting")
                        } else {
                            t("scan.detail.connect")
                        };
                        // `Button loading`: the spinner replaces the Link2 icon.
                        let icon = if connecting {
                            Icon::LoaderCircle
                        } else {
                            Icon::Link2
                        };
                        let r = icons::button(
                            ui,
                            ButtonKind::Primary,
                            Some(icon),
                            &label,
                            may_connect(d, raw) && !connecting,
                        )
                        .on_hover_text(t("scan.detail.connectHint"))
                        .on_disabled_hover_text(if connecting {
                            t("scan.detail.connecting")
                        } else {
                            t("scan.detail.notConnectable")
                        });
                        if r.clicked() {
                            do_connect = true;
                        }
                    }
                }
                // "Find" opens the finder on the Radar tab; pressed while finding.
                let find = if finding {
                    t("scan.detail.finding")
                } else {
                    t("scan.detail.find")
                };
                let kind = if finding {
                    ButtonKind::Ghost
                } else {
                    ButtonKind::Default
                };
                if icons::button(ui, kind, Some(Icon::ScanSearch), &find, true)
                    .on_hover_text(t("scan.detail.findHint"))
                    .clicked()
                {
                    do_find = true;
                }
                if radar {
                    let label = if pinned {
                        t("radar.unpin")
                    } else {
                        t("radar.pin")
                    };
                    // Radar detail action: icon button Pin / PinOff, pressed
                    // while pinned.
                    let icon = if pinned { Icon::PinOff } else { Icon::Pin };
                    if icons::icon_button_md(ui, icon, &label, pinned).clicked() {
                        do_pin = true;
                    }
                }
                if raw && !d.connectable {
                    ui.label(
                        RichText::new(t("scan.detail.notConnectable"))
                            .size(12.0)
                            .color(p.fg_faint),
                    );
                }
            });
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), ui.cursor().top(), Stroke::new(1.0, p.line));

    egui::ScrollArea::vertical()
        .id_salt("scan_detail_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if section(
                ui,
                p,
                &mut page.detail,
                Section::Summary,
                &t("scan.detail.summary"),
            ) {
                summary(ui, p, d, raw, p_ref, dist, now);
            }
            if section(
                ui,
                p,
                &mut page.detail,
                Section::Chart,
                &t("scan.detail.chart"),
            ) {
                egui::Frame::NONE
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        chart::show(ui, p, d);
                    });
            }
            if !d.beacons.is_empty()
                && section(
                    ui,
                    p,
                    &mut page.detail,
                    Section::Beacon,
                    &t("scan.detail.beacon"),
                )
            {
                beacon_view(ui, p, &d.beacons);
            }
            if section(
                ui,
                p,
                &mut page.detail,
                Section::Decoded,
                &t("scan.detail.decoded"),
            ) {
                decoded_advertisement(ui, p, &page.detail.decoded);
            }
            let raw_open = section(ui, p, &mut page.detail, Section::Raw, &t("scan.detail.raw"));
            if raw_open {
                if !raw {
                    ui.add_space(2.0);
                    egui::Frame::NONE
                        .inner_margin(egui::Margin::symmetric(10, 2))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(t("scan.raw.rebuilt"))
                                    .size(12.0)
                                    .color(p.fg_faint),
                            );
                        });
                }
                let adv = d.adv.as_ref().map_or(&[][..], |r| r.sections.as_slice());
                let rsp = (d.scan_response.is_some() || d.scan_response_count > 0).then(|| {
                    d.scan_response
                        .as_ref()
                        .map_or(&[][..], |r| r.sections.as_slice())
                });
                if let Some(c) = raw_ad_list(ui, p, &t("scan.detail.advertisement"), adv) {
                    do_copy = Some(c);
                }
                if let Some(rsp) = rsp
                    && let Some(c) = raw_ad_list(ui, p, &t("scan.detail.scanResponse"), rsp)
                {
                    do_copy = Some(c);
                }
            }
        });

    if let Some(text) = do_copy {
        copy_text(ui, model, text);
    }
    if do_connect {
        page.connect(bridge, model, &address);
    }
    if open_gatt {
        model.ui.goto_tab = Some(Tab::Gatt);
    }
    if do_find {
        // Select the device, open the finder and switch to the radar.
        model.ui.selected_address = Some(address.clone());
        model.radar.open_finder(&address);
        model.ui.goto_tab = Some(Tab::Radar);
    }
    if do_pin {
        model.radar.prefs.toggle_pin(&address);
    }
}

fn summary(
    ui: &mut Ui,
    p: &Palette,
    d: &crate::model::scan::ScanDevice,
    raw: bool,
    p_ref: f64,
    dist: f64,
    now: f64,
) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let col_w = ((ui.available_width() - 24.0) / 3.0).max(60.0);
            egui::Grid::new("scan_detail_summary")
                .num_columns(3)
                .spacing(vec2(12.0, 8.0))
                .min_col_width(col_w)
                .max_col_width(col_w)
                .show(ui, |ui| {
                    stat(ui, p, &t("scan.detail.rssi"), None, |ui| {
                        ui.label(
                            RichText::new(format!("{} dBm", d.rssi))
                                .font(mono(12.0))
                                .color(rssi_color(p, f64::from(d.rssi))),
                        );
                    });
                    stat(ui, p, &t("scan.detail.rssiSmooth"), None, |ui| {
                        ui.label(mono_text(p, format!("{:.1} dBm", d.rssi_smooth)));
                    });
                    stat(ui, p, &t("scan.detail.rssiMax"), None, |ui| {
                        ui.label(mono_text(p, format!("{} dBm", d.rssi_max)));
                    });
                    ui.end_row();
                    stat(
                        ui,
                        p,
                        &t("scan.detail.distance"),
                        Some(&t("scan.detail.distanceHint")),
                        |ui| {
                            ui.label(mono_text(p, format!("≈ {}", format_distance(dist))));
                        },
                    );
                    let src = t(d.ref_power.source.label_key());
                    stat(ui, p, &t("scan.detail.refPower"), Some(&src), |ui| {
                        ui.label(mono_text(p, format!("{p_ref} dBm")));
                        faint(ui, p, src.as_ref());
                    });
                    stat(ui, p, &t("scan.detail.txPower"), None, |ui| {
                        let v = d
                            .tx_power
                            .map_or_else(|| "—".to_owned(), |v| format!("{v} dBm"));
                        ui.label(mono_text(p, v));
                    });
                    ui.end_row();
                    stat(ui, p, &t("scan.detail.interval"), None, |ui| {
                        ui.label(mono_text(p, format_interval(d.interval_ms)));
                    });
                    stat(ui, p, &t("scan.detail.packets"), None, |ui| {
                        ui.label(mono_text(p, d.adv_count.to_string()));
                        if d.scan_response_count > 0 {
                            faint(
                                ui,
                                p,
                                t_with(
                                    "scan.detail.inclScanResponses",
                                    &[("n", &d.scan_response_count.to_string())],
                                ),
                            );
                        }
                    });
                    let unknown_hint = t("scan.limits.unknownHint");
                    let hover = (!raw).then_some(unknown_hint.as_ref());
                    stat(ui, p, &t("scan.detail.advType"), hover, |ui| {
                        // No raw PDU: the type is always "unknown" there; show "—" instead.
                        let text = if raw {
                            t(adv_type_key(d.adv_type))
                        } else {
                            "—".into()
                        };
                        ui.add(egui::Label::new(RichText::new(text).size(12.5).color(p.fg)).wrap());
                    });
                    ui.end_row();
                    stat(ui, p, &t("scan.detail.firstSeen"), None, |ui| {
                        ui.label(mono_text(p, format_time(d.first_seen)));
                    });
                    stat(ui, p, &t("scan.detail.lastSeen"), None, |ui| {
                        ui.label(mono_text(p, format_time(d.last_seen)));
                        faint(
                            ui,
                            p,
                            t_with("scan.detail.ago", &[("age", &format_age(d.last_seen, now))]),
                        );
                    });
                    stat(ui, p, &t("scan.detail.connectable"), hover, |ui| {
                        let v = if !raw {
                            "—".into()
                        } else if d.connectable {
                            t("common.yes")
                        } else {
                            t("common.no")
                        };
                        ui.label(RichText::new(v).size(12.5).color(p.fg));
                    });
                    ui.end_row();
                });
            if let (Some(m), Some(src)) = (&d.manufacturer, d.manufacturer_source) {
                ui.add_space(8.0);
                stat(ui, p, &t("scan.detail.manufacturer"), None, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        manufacturer_label(ui, p, m, src);
                        faint(ui, p, manufacturer_source_text(src));
                    });
                });
            }
        });
}

/// Manufacturer label: inferred vendors in italics with an "inferred" marker, unknown company
/// IDs in monospace (`ManufacturerLabel`).
fn manufacturer_label(ui: &mut Ui, p: &Palette, m: &str, src: ManufacturerSource) {
    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let mut text = RichText::new(m).color(p.fg);
        if src.is_inferred() {
            text = text.italics().size(12.5);
        } else if matches!(src, ManufacturerSource::CompanyId { known: false, .. }) {
            text = text.font(mono(12.0));
        } else {
            text = text.size(12.5);
        }
        ui.add(egui::Label::new(text).selectable(true))
            .on_hover_text(manufacturer_source_text(src));
        if src.is_inferred() {
            ui.label(
                RichText::new(t("scan.mfg.inferredShort"))
                    .size(10.5)
                    .color(p.fg_faint),
            );
        }
    });
}
