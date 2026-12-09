//! Decoded advertisement, beacon payloads and raw AD structure list for the detail panel.

use ble_core::types::AdvSection;
use eframe::egui::{self, Align, Layout, RichText, Ui, vec2};

use super::bits::{faint, hex_text, icon_button, mono_label};
use crate::i18n::{t, t_with};
use crate::model::defs::uuid_display_name;
use crate::model::fmt::{format_duration, format_hex_grouped};
use crate::model::scan::adv::{DecodedAd, DecodedSection, encode_ad_payload};
use crate::model::scan::beacon::Beacon;
use crate::names::{
    GattNameKind, ad_type_hex, ad_type_name, appearance_category_name, appearance_subcategory_name,
    company_id_hex, company_name, short_uuid, uuid_secondary_vendor,
};
use crate::theme::Palette;
use crate::widgets::icons::{self, Icon};
use worker_ui::icons::ICON_SMALL;

const LABEL_W: f32 = 124.0;

/// Label / value row (`KV`).
fn kv(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    label_hover: Option<&str>,
    badge: Option<(&str, &str)>,
    value: impl FnOnce(&mut Ui),
) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(10, 3))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.allocate_ui_with_layout(
                    vec2(LABEL_W, 0.0),
                    Layout::left_to_right(Align::Min).with_main_wrap(true),
                    |ui| {
                        ui.set_width(LABEL_W);
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let r =
                            ui.add(egui::Label::new(RichText::new(label).color(p.fg_muted)).wrap());
                        if let Some(h) = label_hover {
                            r.on_hover_text(h);
                        }
                        if let Some((b, hover)) = badge {
                            super::bits::badge(ui, b, p.fg_faint).on_hover_text(hover);
                        }
                    },
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    value(ui);
                });
            });
        });
    let r = ui.min_rect();
    ui.painter().hline(
        r.x_range(),
        ui.cursor().top(),
        egui::Stroke::new(1.0, p.line.gamma_multiply(0.5)),
    );
}

/// UUID, its display name and — as secondary text — the owning company / vendor.
fn uuid_line(ui: &mut Ui, p: &Palette, uuid: &str) {
    let name = uuid_display_name(uuid, Some(GattNameKind::Service));
    let vendor = uuid_secondary_vendor(uuid, name.as_deref());
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.add(
            egui::Label::new(RichText::new(short_uuid(uuid)).monospace().color(p.fg))
                .selectable(true),
        );
        if let Some(n) = name {
            ui.label(RichText::new(n).color(p.fg_muted));
        }
        if let Some(v) = vendor {
            ui.label(RichText::new(v).small().color(p.fg_faint));
        }
    });
}

fn decoded_value(ui: &mut Ui, p: &Palette, d: &DecodedAd, data: &str) {
    match d {
        DecodedAd::Flags { value, bits } => {
            mono_label(ui, p, format!("0x{value:02X}"));
            if !bits.is_empty() {
                let text = bits
                    .iter()
                    .map(|b| t(b.label_key()).into_owned())
                    .collect::<Vec<_>>()
                    .join(" · ");
                ui.label(RichText::new(text).color(p.fg_muted));
            }
        }
        DecodedAd::Name { complete, name } => {
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::Label::new(RichText::new(name).color(p.fg)).selectable(true));
                let k = if *complete {
                    "scan.ad.complete"
                } else {
                    "scan.ad.shortened"
                };
                ui.label(
                    RichText::new(format!("({})", t(k)))
                        .small()
                        .color(p.fg_faint),
                );
            });
        }
        DecodedAd::BroadcastName { name } => {
            ui.add(egui::Label::new(RichText::new(name).color(p.fg)).selectable(true));
        }
        DecodedAd::Uuids { bits, uuids, .. } | DecodedAd::Solicitation { bits, uuids } => {
            if uuids.is_empty() {
                ui.label(RichText::new(t("common.none")).color(p.fg_faint));
            }
            for u in uuids {
                uuid_line(ui, p, u);
            }
            let mut text = t_with("scan.ad.bits", &[("n", &bits.to_string())]);
            if let DecodedAd::Uuids { complete, .. } = d {
                let k = if *complete {
                    "scan.ad.completeList"
                } else {
                    "scan.ad.incompleteList"
                };
                text.push_str(&format!(" · {}", t(k)));
            }
            faint(ui, p, text);
        }
        DecodedAd::TxPower { dbm } => {
            mono_label(ui, p, format!("{dbm} dBm"));
        }
        DecodedAd::ServiceData { uuid, data } => {
            uuid_line(ui, p, uuid);
            hex_text(ui, p, data, true);
        }
        DecodedAd::Manufacturer { company_id, data } => {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                mono_label(ui, p, company_id_hex(*company_id));
                // N5: a Company ID without a name shows only its number (the public build has
                // no SIG table).
                if let Some(n) = company_name(*company_id) {
                    ui.label(RichText::new(n).color(p.fg_muted));
                }
            });
            hex_text(ui, p, data, true);
        }
        DecodedAd::Appearance { value } => {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                mono_label(ui, p, format!("0x{value:04X}"));
                if let Some(cat) = appearance_category_name(*value) {
                    ui.label(RichText::new(cat).color(p.fg_muted));
                }
                let sub = appearance_subcategory_name(*value)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        t_with("scan.ad.subcategory", &[("n", &(value & 0x3f).to_string())])
                    });
                ui.label(RichText::new(format!("({sub})")).small().color(p.fg_faint));
            });
        }
        DecodedAd::ConnInterval { min_ms, max_ms } => {
            let f = |v: &Option<f64>| match v {
                None => t("scan.ad.noLimit").into_owned(),
                Some(ms) => format!("{ms} ms"),
            };
            mono_label(ui, p, format!("{} – {}", f(min_ms), f(max_ms)));
        }
        DecodedAd::AdvInterval { ms } => {
            mono_label(ui, p, format_duration(*ms));
        }
        DecodedAd::Uri { uri, .. } => {
            ui.add(
                egui::Label::new(RichText::new(uri).color(p.fg))
                    .wrap()
                    .selectable(true),
            );
        }
        DecodedAd::LeRole { role, value } => {
            let text = match role {
                Some(r) => t(r.label_key()).into_owned(),
                None => format!("0x{value:02X}"),
            };
            ui.label(RichText::new(text).color(p.fg));
        }
        DecodedAd::Address { address, random } => {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                mono_label(ui, p, address.clone());
                let k = if *random {
                    "scan.addrType.random"
                } else {
                    "scan.addrType.public"
                };
                ui.label(RichText::new(t(k)).color(p.fg_muted));
            });
        }
        DecodedAd::TargetAddress { addresses, .. } => {
            for a in addresses {
                mono_label(ui, p, a.clone());
            }
        }
        DecodedAd::ClassOfDevice { value } => {
            mono_label(ui, p, format!("0x{value:06X}"));
        }
        DecodedAd::Malformed => {
            icons::label(
                ui,
                Icon::TriangleAlert,
                ICON_SMALL,
                p.warn,
                RichText::new(t("scan.ad.malformed")).color(p.warn),
            );
            hex_text(ui, p, data, true);
        }
        DecodedAd::Other => hex_text(ui, p, data, true),
    }
}

/// Decoded AD structures of the advertisement and the scan response (`DecodedAdvertisement`).
/// `rows`: decoded sections, `true` = from the scan response.
pub fn decoded_advertisement(ui: &mut Ui, p: &Palette, rows: &[(DecodedSection, bool)]) {
    if rows.is_empty() {
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| faint(ui, p, t("scan.detail.noData")));
        return;
    }
    let sr = t("scan.detail.srBadge");
    let sr_hover = t("scan.detail.scanResponse");
    for (r, from_rsp) in rows {
        let label = match r.decoded.label_key() {
            Some(k) => t(k).into_owned(),
            None => ad_type_name(r.ad_type)
                .map(str::to_owned)
                .unwrap_or_else(|| ad_type_hex(r.ad_type)),
        };
        let hover = format!(
            "{} {}",
            ad_type_hex(r.ad_type),
            ad_type_name(r.ad_type).unwrap_or("")
        );
        kv(
            ui,
            p,
            &label,
            Some(&hover),
            from_rsp.then_some((sr.as_ref(), sr_hover.as_ref())),
            |ui| decoded_value(ui, p, &r.decoded, &r.data),
        );
    }
}

fn fmt_temp(c: Option<f64>) -> String {
    match c {
        None => t("scan.beacon.notSupported").into_owned(),
        Some(v) => format!("{v:.2} °C"),
    }
}

/// Beacon payload decoding.
pub fn beacon_view(ui: &mut Ui, p: &Palette, beacons: &[Beacon]) {
    for b in beacons {
        egui::Frame::NONE
            .fill(p.surface_2.gamma_multiply(0.5))
            .inner_margin(egui::Margin::symmetric(10, 3))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(b.kind().label()).strong().color(p.warn));
            });
        let mono_row = |ui: &mut Ui, k: &str, v: String| {
            kv(ui, p, k, None, None, |ui| {
                mono_label(ui, p, v);
            })
        };
        match b {
            Beacon::IBeacon {
                uuid,
                major,
                minor,
                measured_power,
            } => {
                mono_row(ui, &t("scan.beacon.uuid"), uuid.clone());
                mono_row(ui, &t("scan.beacon.major"), major.to_string());
                mono_row(ui, &t("scan.beacon.minor"), minor.to_string());
                mono_row(
                    ui,
                    &t("scan.beacon.measuredPower"),
                    format!("{measured_power} dBm"),
                );
            }
            Beacon::AltBeacon {
                company_id,
                uuid,
                id2,
                id3,
                ref_rssi,
                ..
            } => {
                let company = company_name(*company_id)
                    .map(str::to_owned)
                    .unwrap_or_else(|| company_id_hex(*company_id));
                kv(ui, p, &t("scan.beacon.company"), None, None, |ui| {
                    ui.label(RichText::new(company).color(p.fg));
                });
                mono_row(ui, &t("scan.beacon.id1"), uuid.clone());
                mono_row(ui, &t("scan.beacon.id23"), format!("{id2} / {id3}"));
                mono_row(ui, &t("scan.beacon.refRssi"), format!("{ref_rssi} dBm"));
            }
            Beacon::EddystoneUid {
                tx_power_0m,
                namespace,
                instance,
            } => {
                mono_row(ui, &t("scan.beacon.namespace"), namespace.clone());
                mono_row(ui, &t("scan.beacon.instance"), instance.clone());
                mono_row(
                    ui,
                    &t("scan.beacon.txPower0m"),
                    format!("{tx_power_0m} dBm"),
                );
            }
            Beacon::EddystoneUrl { tx_power_0m, url } => {
                kv(ui, p, &t("scan.beacon.url"), None, None, |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(url).color(p.fg))
                            .wrap()
                            .selectable(true),
                    );
                });
                mono_row(
                    ui,
                    &t("scan.beacon.txPower0m"),
                    format!("{tx_power_0m} dBm"),
                );
            }
            Beacon::EddystoneTlm {
                version,
                battery_mv,
                temperature_c,
                adv_count,
                uptime_sec,
                encrypted,
            } => {
                if *encrypted {
                    kv(ui, p, &t("scan.beacon.version"), None, None, |ui| {
                        ui.label(
                            RichText::new(format!("{version} ({})", t("scan.beacon.encrypted")))
                                .color(p.fg),
                        );
                    });
                } else {
                    let battery = match battery_mv {
                        None => t("scan.beacon.notSupported").into_owned(),
                        Some(mv) => format!("{mv} mV"),
                    };
                    mono_row(ui, &t("scan.beacon.battery"), battery);
                    mono_row(ui, &t("scan.beacon.temperature"), fmt_temp(*temperature_c));
                    mono_row(
                        ui,
                        &t("scan.beacon.advCount"),
                        adv_count.map_or_else(|| "–".to_owned(), |c| c.to_string()),
                    );
                    mono_row(
                        ui,
                        &t("scan.beacon.uptime"),
                        uptime_sec.map_or_else(|| "–".to_owned(), |s| format_duration(s * 1000.0)),
                    );
                }
            }
            Beacon::EddystoneEid { tx_power_0m, eid } => {
                mono_row(ui, &t("scan.beacon.eid"), eid.clone());
                mono_row(
                    ui,
                    &t("scan.beacon.txPower0m"),
                    format!("{tx_power_0m} dBm"),
                );
            }
        }
    }
}

/// Raw AD structure list (length / type / data) for one packet (`RawAdList`).
/// Returns the payload to copy when its copy button was clicked.
pub fn raw_ad_list(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    sections: &[AdvSection],
) -> Option<String> {
    let payload = encode_ad_payload(sections);
    let mut copy = false;
    egui::Frame::NONE
        .fill(p.surface_2.gamma_multiply(0.5))
        .inner_margin(egui::Margin::symmetric(10, 2))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_height(20.0);
                ui.label(RichText::new(title).strong().color(p.fg_muted));
                ui.label(
                    RichText::new(t_with(
                        "scan.raw.bytes",
                        &[("count", &(payload.len() / 2).to_string())],
                    ))
                    .color(p.fg_faint),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    copy = icon_button(
                        ui,
                        Icon::Copy,
                        &t("scan.raw.copyPayload"),
                        !payload.is_empty(),
                    )
                    .clicked();
                });
            });
        });
    let copy = copy.then(|| payload.clone());
    if sections.is_empty() {
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(10, 3))
            .show(ui, |ui| faint(ui, p, t("scan.detail.noData")));
        return copy;
    }
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(10, 3))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let w = ui.available_width();
            egui::Grid::new(("scan_raw_ad", title))
                .num_columns(3)
                .spacing(vec2(10.0, 3.0))
                .min_col_width(0.0)
                .show(ui, |ui| {
                    ui.label(RichText::new(t("scan.raw.len")).small().color(p.fg_faint));
                    ui.label(RichText::new(t("scan.raw.type")).small().color(p.fg_faint));
                    ui.label(RichText::new(t("scan.raw.data")).small().color(p.fg_faint));
                    ui.end_row();
                    for s in sections {
                        ui.label(
                            RichText::new((s.data.len() / 2 + 1).to_string())
                                .monospace()
                                .color(p.fg_muted),
                        );
                        ui.horizontal(|ui| {
                            ui.set_max_width(w * 0.46);
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                RichText::new(ad_type_hex(s.ad_type))
                                    .monospace()
                                    .color(p.fg),
                            );
                            // N5: an AD type without a name shows only its number.
                            if let Some(name) = ad_type_name(s.ad_type) {
                                ui.add(
                                    egui::Label::new(RichText::new(name).color(p.fg_muted))
                                        .truncate(),
                                );
                            }
                        });
                        ui.add(
                            egui::Label::new(
                                RichText::new(if s.data.is_empty() {
                                    "–".to_owned()
                                } else {
                                    format_hex_grouped(&s.data, true)
                                })
                                .monospace()
                                .color(p.fg),
                            )
                            .wrap()
                            .selectable(true),
                        );
                        ui.end_row();
                    }
                });
        });
    copy
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::scan::adv::decode_sections;
    use crate::model::ui::ResolvedTheme;
    use crate::widgets::test_util::{for_each_text, test_ctx};

    /// N5: a Company ID, an AD type or an appearance without a name (every one of them in the
    /// public build, which has no SIG tables) shows its number and no "unknown" word.
    #[test]
    fn unnamed_sig_numbers_show_no_unknown_word() {
        // Company ID 0xFFFE, appearance category 0x3FF and AD type 0x7F are not assigned.
        let sections = vec![
            AdvSection {
                ad_type: 0xFF,
                data: "FEFF0102".into(),
            },
            AdvSection {
                ad_type: 0x19,
                data: "C0FF".into(),
            },
            AdvSection {
                ad_type: 0x7F,
                data: "01".into(),
            },
        ];
        let rows: Vec<_> = decode_sections(&sections)
            .into_iter()
            .map(|d| (d, false))
            .collect();
        let p = crate::theme::palette(ResolvedTheme::Light);
        let ctx = test_ctx();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            decoded_advertisement(ui, &p, &rows);
            raw_ad_list(ui, &p, "raw", &sections);
        });
        out.textures_delta.clear();
        let mut texts = Vec::new();
        for_each_text(&out, &mut |t| texts.push(t.galley.text().to_owned()));
        let all = texts.join(" | ");
        assert!(all.contains("0xFFFE"), "{all}");
        assert!(all.contains("0x7F"), "{all}");
        for word in ["알 수 없", "Unknown", "unknown"] {
            assert!(!all.contains(word), "{word}: {all}");
        }
    }
}
