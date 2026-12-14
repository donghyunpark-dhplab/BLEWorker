//! Manufacturer-data beacon, independent of the GATT server: company ID +
//! data form, start / stop / apply changes, and the iBeacon payload helper.
//! The contract's `BeaconConfig` carries manufacturer data only, so there is no Eddystone
//! (service data) builder.

use ble_core::types::BeaconConfig;
use eframe::egui::{self, RichText, Stroke, Ui};

use super::{describe, dice_button};
use crate::bridge::{Bridge, Pending};
use crate::i18n::t;
use crate::model::Model;
use crate::model::editor::issues::{has_errors, issues_at};
use crate::model::editor::uuid_input::random_uuid128;
use crate::model::peripheral::edit::{
    APPLE_COMPANY_ID, IBeaconError, IBeaconInput, build_ibeacon_data, format_company_id,
    parse_company_id, to_beacon_config, validate_beacon,
};
use crate::names::{company_id_hex, company_name};
use crate::theme::Palette;
use crate::widgets::editor::{self as ed, FieldStyle, NumOptions};
use crate::widgets::icons::{self, ButtonKind, Icon};

enum Job {
    Start(BeaconConfig, Pending<()>),
    Stop(Pending<()>),
}

/// The iBeacon helper fits one line from this width up (UUID field, Major, Minor, the power with
/// its unit and the button).
const IBEACON_ONE_LINE_W: f32 = 900.0;

/// The data field of the beacon form is at least this wide beside the company ID.
const DATA_MIN_W: f32 = 240.0;

/// iBeacon helper fields (local: they only fill the form) and the running command.
pub struct BeaconState {
    ib: IBeaconInput,
    job: Option<Job>,
}

impl Default for BeaconState {
    fn default() -> Self {
        BeaconState {
            ib: IBeaconInput {
                uuid: "E2C56DB5-DFFB-48D2-B060-D0F5A71096E0".into(),
                major: Some(1.0),
                minor: Some(1.0),
                measured_power: Some(-59.0),
            },
            job: None,
        }
    }
}

impl BeaconState {
    pub fn poll(&mut self, model: &mut Model, now: f64) {
        let done = match &mut self.job {
            Some(Job::Start(_, p)) | Some(Job::Stop(p)) => p.poll(),
            None => None,
        };
        let Some(r) = done else { return };
        let Some(job) = self.job.take() else { return };
        match (job, r) {
            (Job::Start(config, _), Ok(())) => model.peripheral.beacon_started(config),
            (Job::Stop(_), Ok(())) => model.peripheral.beacon_stopped(),
            (Job::Start(..), Err(e)) => {
                // As on Windows, a failed start leaves no beacon running.
                model.peripheral.beacon_stopped();
                crate::toast::push_error(
                    &mut model.toasts,
                    &e,
                    Some(t("peripheral.beacon.startFailed").into_owned()),
                    now,
                );
            }
            (Job::Stop(_), Err(e)) => crate::toast::push_error(
                &mut model.toasts,
                &e,
                Some(t("peripheral.beacon.stopFailed").into_owned()),
                now,
            ),
        }
    }

    fn start(&mut self, bridge: &Bridge, config: BeaconConfig) {
        if self.job.is_some() {
            return;
        }
        let c = config.clone();
        self.job = Some(Job::Start(
            config,
            bridge.call(move |core| async move { core.beacon_start(c).await }),
        ));
    }

    fn stop(&mut self, bridge: &Bridge) {
        if self.job.is_none() {
            self.job = Some(Job::Stop(
                bridge.call(|core| async move { core.beacon_stop().await }),
            ));
        }
    }

    pub fn show(&mut self, ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::NONE
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 10.0;
                        ui.add(
                            egui::Label::new(
                                RichText::new(t("peripheral.beacon.intro")).color(p.fg_muted),
                            )
                            .wrap(),
                        );
                        self.form(ui, p, bridge, model);
                        self.ibeacon(ui, p, model);
                    });
            });
    }

    fn form(&mut self, ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model) {
        let busy = self.job.is_some();
        let running = model.peripheral.beacon_running;
        let active = model.peripheral.beacon_config.clone();
        let draft = &mut model.peripheral.beacon_draft;
        let issues = validate_beacon(&draft.company_id, &draft.data);
        let has_error = has_errors(&issues);
        let company = parse_company_id(&draft.company_id).and_then(company_name);
        let draft_config = to_beacon_config(&draft.company_id, &draft.data);
        let changed = running
            && draft_config
                .as_ref()
                .is_some_and(|c| active.as_ref() != Some(c));
        let mut toggle = false;
        let mut restart = false;
        section(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t("peripheral.beacon.title"))
                        .strong()
                        .color(p.fg_muted),
                );
                if running {
                    let mut text = format!("● {}", t("peripheral.beacon.running"));
                    if let Some(a) = &active {
                        text.push_str(&format!(
                            " · {} · {}",
                            company_id_hex(a.company_id),
                            crate::i18n::t_with(
                                "gatt.bytesShort",
                                &[("count", &(a.data.len() / 2).to_string())]
                            )
                        ));
                    }
                    ed::badge(ui, &text, p.ok);
                } else {
                    ed::badge(ui, &t("peripheral.beacon.stopped"), p.fg_muted);
                }
            });
            // The company ID and the data side by side when the data field keeps at least 240; in
            // a narrower pane the data goes under the company ID. The buttons have a line of
            // their own under the fields, so they are in view with an empty form and in a
            // narrow window too.
            let gap = 12.0;
            let company_w = 150.0;
            let side_by_side = ui.available_width() - company_w - gap >= DATA_MIN_W;
            let data_w = if side_by_side {
                (ui.available_width() - company_w - gap).min(420.0)
            } else {
                ui.available_width().min(420.0)
            };
            let mut fields = |ui: &mut Ui| {
                let company_issues = issues_at(&issues, "companyId");
                let hint = company
                    .map(str::to_owned)
                    .unwrap_or_else(|| t("peripheral.beacon.companyHint").into_owned());
                // Each field keeps its own width, so its hint wraps there and does not widen it.
                ui.scope(|ui| {
                    ui.set_max_width(company_w);
                    ed::labeled(ui, &t("peripheral.beacon.companyId"), Some(&hint), |ui| {
                        ed::text_field(
                            ui,
                            &mut draft.company_id,
                            FieldStyle::default()
                                .width(company_w)
                                .mono()
                                .invalid(!company_issues.is_empty())
                                .hint("004C"),
                        );
                        ed::issue_text(ui, company_issues, describe);
                    });
                });
                let data_issues = issues_at(&issues, "data");
                ui.scope(|ui| {
                    ui.set_max_width(data_w);
                    ed::labeled(
                        ui,
                        &t("peripheral.beacon.data"),
                        Some(&t("peripheral.beacon.dataHint")),
                        |ui| {
                            ed::hex_field(
                                ui,
                                &mut draft.data,
                                true,
                                FieldStyle::default()
                                    .width(data_w)
                                    .invalid(data_issues.iter().any(|i| i.is_error()))
                                    .hint("HEX"),
                            );
                            ed::issue_text(ui, data_issues, describe);
                        },
                    );
                });
            };
            if side_by_side {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    fields(ui);
                });
            } else {
                fields(ui);
            }
            ui.horizontal_wrapped(|ui| {
                if changed
                    && icons::button(
                        ui,
                        ButtonKind::Default,
                        None,
                        &t("peripheral.beacon.restart"),
                        !busy,
                    )
                    .clicked()
                {
                    restart = true;
                }
                let (kind, label, icon) = if running {
                    (
                        ButtonKind::Default,
                        t("peripheral.beacon.stop"),
                        Icon::Square,
                    )
                } else {
                    (
                        ButtonKind::Primary,
                        t("peripheral.beacon.start"),
                        Icon::Radio,
                    )
                };
                let icon = if busy { Icon::LoaderCircle } else { icon };
                toggle = icons::button(
                    ui,
                    kind,
                    Some(icon),
                    &label,
                    !busy && (running || !has_error),
                )
                .clicked();
            });
            if changed {
                ui.label(
                    RichText::new(t("peripheral.beacon.restartHint"))
                        .small()
                        .color(p.warn),
                );
            }
        });
        if toggle {
            if running {
                self.stop(bridge);
            } else if let Some(c) = draft_config.clone() {
                self.start(bridge, c);
            }
        }
        if restart && let Some(c) = draft_config {
            self.start(bridge, c);
        }
    }

    fn ibeacon(&mut self, ui: &mut Ui, p: &Palette, model: &mut Model) {
        let result = build_ibeacon_data(&self.ib);
        let err = result.as_ref().err().copied();
        let mut apply = false;
        section(ui, p, |ui| {
            ui.label(
                RichText::new(t("peripheral.beacon.ibeacon"))
                    .strong()
                    .color(p.fg_muted),
            );
            ed::faint(ui, &t("peripheral.beacon.ibeaconHint"));
            // Everything on one line when it fits; otherwise the UUID, Major and Minor on the
            // first and the power and the button on the second.
            let one_line = ui.available_width() >= IBEACON_ONE_LINE_W;
            let ib = &mut self.ib;
            let num = |invalid: bool| NumOptions {
                integer: true,
                nullable: false,
                style: FieldStyle::default().width(90.0).invalid(invalid),
                ..NumOptions::default()
            };
            // The UUID field is as wide as its 36 characters in the monospace font need.
            let uuid_w = worker_ui::widgets::text_width(
                ui,
                "E2C56DB5-DFFB-48D2-B060-D0F5A71096E0",
                egui::TextStyle::Monospace,
            ) + 28.0;
            let first = |ui: &mut Ui, ib: &mut IBeaconInput| {
                ed::labeled(ui, "UUID", None, |ui| {
                    ui.horizontal_top(|ui| {
                        ed::text_field(
                            ui,
                            &mut ib.uuid,
                            FieldStyle::default()
                                .width(uuid_w)
                                .mono()
                                .invalid(err == Some(IBeaconError::Uuid)),
                        );
                        if dice_button(ui, &t("peripheral.gatt.randomUuid")).clicked() {
                            ib.uuid = random_uuid128().to_uppercase();
                        }
                    });
                    if err == Some(IBeaconError::Uuid) {
                        ui.label(
                            RichText::new(t("peripheral.beacon.ibUuidInvalid"))
                                .small()
                                .color(p.err),
                        );
                    }
                });
                ed::labeled(ui, "Major", None, |ui| {
                    ed::num_field(
                        ui,
                        "ib_major",
                        &mut ib.major,
                        num(err == Some(IBeaconError::Major)),
                    );
                });
                ed::labeled(ui, "Minor", None, |ui| {
                    ed::num_field(
                        ui,
                        "ib_minor",
                        &mut ib.minor,
                        num(err == Some(IBeaconError::Minor)),
                    );
                });
            };
            if one_line {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    first(ui, ib);
                    apply |= ib_second(ui, ib, err, &result, &num);
                });
            } else {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    first(ui, ib);
                });
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    apply |= ib_second(ui, ib, err, &result, &num);
                });
            }
            if let Ok((_, data)) = &result {
                ui.label(
                    RichText::new(format!("{} · {data}", format_company_id(APPLE_COMPANY_ID)))
                        .monospace()
                        .color(p.fg_muted),
                );
            }
        });
        if apply && let Ok((company, data)) = result {
            model.peripheral.beacon_draft.company_id = format_company_id(company);
            model.peripheral.beacon_draft.data = data;
        }
    }
}

fn section(ui: &mut Ui, p: &Palette, content: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(egui::CornerRadius::same(2))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            content(ui);
        });
}

/// The power field with its unit and the button that fills the form from the iBeacon fields.
/// Returns whether the button was pressed.
fn ib_second(
    ui: &mut Ui,
    ib: &mut IBeaconInput,
    err: Option<IBeaconError>,
    result: &Result<(u16, String), IBeaconError>,
    num: &dyn Fn(bool) -> NumOptions<'static>,
) -> bool {
    ed::labeled(
        ui,
        &t("peripheral.beacon.measuredPower"),
        Some(&t("peripheral.beacon.measuredPowerHint")),
        |ui| {
            // FRM-3: the unit after the field, not in the label.
            ui.horizontal(|ui| {
                ed::num_field(
                    ui,
                    "ib_power",
                    &mut ib.measured_power,
                    num(err == Some(IBeaconError::Power)),
                );
                ui.weak(t("common.unit_dbm"));
            });
        },
    );
    ui.vertical(|ui| {
        ui.add_space(16.0);
        icons::button(
            ui,
            ButtonKind::Default,
            Some(Icon::Wand2),
            &t("peripheral.beacon.apply"),
            result.is_ok(),
        )
        .clicked()
    })
    .inner
}
