//! Live panel of the running server: advertising status, subscribed clients,
//! per characteristic the current value, a value editor (HEX / ASCII / DEC) with "Set value"
//! and "Send Notify", and the recent client requests (from the packet log).

use std::collections::HashMap;

use ble_core::types::{PeripheralCharProperty, PeripheralProfile, PeripheralState};
use eframe::egui::{self, RichText, Stroke, Ui, vec2};

use crate::bridge::{Bridge, Pending};
use crate::i18n::{t, t_with};
use crate::model::Model;
use crate::model::conn::value_input::{
    ParseValueOptions, ParsedValue, ValueFormat, ValueParseError, format_value_as,
    parse_value_input,
};
use crate::model::conn::view::hex_to_ascii;
use crate::model::editor::uuid_input::normalize_uuid_input;
use crate::model::fmt::{format_hex, format_time};
use crate::model::peripheral::edit::{is_notifiable, profile_characteristics};
use crate::model::peripheral::{ClientRequest, clients_by_address, subscribers_of, value_of};
use crate::model::toast::ToastKind;
use crate::names::{GattNameKind, short_uuid};
use crate::theme::Palette;
use crate::widgets::editor::{self as ed, FieldStyle};
use crate::widgets::icons::{self, ButtonKind, Icon};

/// Requests shown in the panel (the model keeps more).
const SHOWN_REQUESTS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Set,
    Notify,
}

/// What the user typed for one characteristic.
#[derive(Debug, Clone)]
struct Entry {
    text: String,
    format: ValueFormat,
}

impl Default for Entry {
    fn default() -> Self {
        Entry {
            text: String::new(),
            format: ValueFormat::Hex,
        }
    }
}

struct Job {
    uuid: String,
    action: Action,
    pending: Pending<u32>,
}

#[derive(Default)]
pub struct LiveState {
    entries: HashMap<String, Entry>,
    job: Option<Job>,
}

fn format_label(f: ValueFormat) -> &'static str {
    match f {
        ValueFormat::Hex => "HEX",
        ValueFormat::Ascii => "ASCII",
        ValueFormat::Dec => "DEC",
    }
}

/// Property badge text (`PROP_SHORT`).
fn prop_short(p: PeripheralCharProperty) -> &'static str {
    match p {
        PeripheralCharProperty::Read => "R",
        PeripheralCharProperty::Write => "W",
        PeripheralCharProperty::WriteWithoutResponse => "WNR",
        PeripheralCharProperty::Notify => "N",
        PeripheralCharProperty::Indicate => "I",
    }
}

/// Localized message for a value-input parse error.
pub fn describe_value_error(e: &ValueParseError) -> String {
    match e {
        ValueParseError::Empty => t("peripheral.valueError.empty").into_owned(),
        ValueParseError::HexChar { ch } => t_with("peripheral.valueError.hexChar", &[("char", ch)]),
        ValueParseError::HexOdd => t("peripheral.valueError.hexOdd").into_owned(),
        ValueParseError::DecToken { token } => {
            t_with("peripheral.valueError.decToken", &[("token", token)])
        }
        ValueParseError::DecRange { token } => {
            t_with("peripheral.valueError.decRange", &[("token", token)])
        }
        ValueParseError::Escape { seq } => t_with("peripheral.valueError.escape", &[("seq", seq)]),
        ValueParseError::TooLong { length, max } => t_with(
            "peripheral.valueError.tooLong",
            &[("length", &length.to_string()), ("max", &max.to_string())],
        ),
    }
}

fn parse(e: &Entry) -> Result<ParsedValue, ValueParseError> {
    parse_value_input(
        &e.text,
        e.format,
        ParseValueOptions {
            allow_empty: true,
            ..ParseValueOptions::default()
        },
    )
}

/// Display name of a characteristic: description, else known name, else short UUID.
fn char_title(uuid: &str, description: Option<&str>) -> String {
    if let Some(d) = description.filter(|d| !d.is_empty()) {
        return d.to_owned();
    }
    match normalize_uuid_input(uuid) {
        Some(canon) => {
            crate::model::defs::uuid_display_name(&canon, Some(GattNameKind::Characteristic))
                .map(|n| n.into_owned())
                .unwrap_or_else(|| short_uuid(&canon))
        }
        None => uuid.to_owned(),
    }
}

impl LiveState {
    pub fn poll(&mut self, model: &mut Model, now: f64) {
        let Some(job) = &mut self.job else { return };
        let Some(r) = job.pending.poll() else { return };
        let action = job.action;
        self.job = None;
        let toasts = &mut model.toasts;
        match (action, r) {
            (Action::Set, Ok(_)) => {
                toasts.push(
                    ToastKind::Success,
                    t("peripheral.live.valueSet").into_owned(),
                    None,
                    now,
                );
            }
            (Action::Notify, Ok(0)) => {
                toasts.push(
                    ToastKind::Warn,
                    t("peripheral.live.notifyNoClients").into_owned(),
                    None,
                    now,
                );
            }
            (Action::Notify, Ok(n)) => {
                toasts.push(
                    ToastKind::Success,
                    t_with("peripheral.live.notifySent", &[("count", &n.to_string())]),
                    None,
                    now,
                );
            }
            (Action::Set, Err(e)) => {
                crate::toast::push_error(
                    toasts,
                    &e,
                    Some(t("peripheral.live.setFailed").into_owned()),
                    now,
                );
            }
            (Action::Notify, Err(e)) => crate::toast::push_error(
                toasts,
                &e,
                Some(t("peripheral.live.notifyFailed").into_owned()),
                now,
            ),
        }
    }

    fn run(&mut self, bridge: &Bridge, model: &mut Model, uuid: &str, action: Action, now: f64) {
        if self.job.is_some() {
            return;
        }
        let entry = self.entries.get(uuid).cloned().unwrap_or_default();
        let parsed = match parse(&entry) {
            Ok(v) => v,
            Err(e) => {
                model.toasts.push(
                    ToastKind::Warn,
                    t("peripheral.live.invalidValue").into_owned(),
                    Some(describe_value_error(&e)),
                    now,
                );
                return;
            }
        };
        let u = uuid.to_owned();
        let hex = parsed.hex;
        let pending = match action {
            Action::Set => bridge
                .call(move |c| async move { c.peripheral_set_value(u, hex).await.map(|()| 0) }),
            Action::Notify => {
                bridge.call(move |c| async move { c.peripheral_notify(u, hex).await })
            }
        };
        self.job = Some(Job {
            uuid: uuid.to_owned(),
            action,
            pending,
        });
    }

    /// Draws the panel. Returns `true` when "Start server" (stopped state) was clicked.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        can_start: bool,
    ) -> bool {
        let state = model.peripheral.state.clone();
        if !state.running {
            ui.add_space(40.0);
            super::compact_empty(
                ui,
                &t("peripheral.live.stopped"),
                Some(&t("peripheral.live.stoppedHint")),
            );
            let mut start = false;
            ui.vertical_centered(|ui| {
                start = icons::button(
                    ui,
                    ButtonKind::Primary,
                    None,
                    &t("peripheral.start"),
                    can_start,
                )
                .clicked();
            });
            return start;
        }
        let profile = model.peripheral.live_profile().cloned();
        let requests: Vec<ClientRequest> = model
            .peripheral
            .requests()
            .take(SHOWN_REQUESTS)
            .cloned()
            .collect();
        let now = ui.input(|i| i.time);
        egui::Frame::NONE
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 10.0;
                let clients = clients_by_address(&state);
                ui.horizontal(|ui| {
                    let color = if state.advertising_status == "started" {
                        p.ok
                    } else {
                        p.warn
                    };
                    ed::badge(
                        ui,
                        &format!(
                            "● {}: {}",
                            t("peripheral.live.advertising"),
                            state.advertising_status
                        ),
                        color,
                    );
                    ui.label(
                        RichText::new(format!(
                            "{}: {}",
                            t("peripheral.live.subscribers"),
                            clients.len()
                        ))
                        .size(12.0)
                        .color(p.fg_muted),
                    );
                });
                clients_box(ui, p, &clients, profile.as_ref());
                match &profile {
                    Some(prof) => self.chars(ui, p, bridge, model, prof, &state, now),
                    None => super::compact_empty(ui, &t("peripheral.live.noChars"), None),
                }
                requests_box(ui, p, &requests, profile.as_ref());
            });
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn chars(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        profile: &PeripheralProfile,
        state: &PeripheralState,
        now: f64,
    ) {
        let chars = profile_characteristics(&profile.services);
        if chars.is_empty() {
            super::compact_empty(ui, &t("peripheral.live.noChars"), None);
            return;
        }
        let mut run: Option<(String, Action)> = None;
        for (idx, (_service, c)) in chars.iter().enumerate() {
            let uuid = c.uuid.clone();
            let canon = normalize_uuid_input(&uuid);
            let current = value_of(state, &uuid).map(str::to_owned);
            let subs = subscribers_of(state, &uuid).len();
            let can_notify = is_notifiable(c);
            let title = char_title(&uuid, c.user_description.as_deref());
            egui::Frame::NONE
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.line))
                .corner_radius(egui::CornerRadius::same(2))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 0.0;
                    egui::Frame::NONE
                        .fill(p.surface_2)
                        .inner_margin(egui::Margin::symmetric(10, 4))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&title).size(13.0).strong().color(p.fg));
                                ui.label(
                                    RichText::new(canon.as_deref().unwrap_or(&uuid))
                                        .monospace()
                                        .size(11.0)
                                        .color(p.fg_muted),
                                );
                                for prop in &c.properties {
                                    ed::badge(ui, prop_short(*prop), p.fg_muted);
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(t_with(
                                                "peripheral.live.subscribersOf",
                                                &[("count", &subs.to_string())],
                                            ))
                                            .size(11.0)
                                            .color(p.fg_muted),
                                        );
                                        ed::status_dot(
                                            ui,
                                            if subs > 0 { p.ok } else { p.line_strong },
                                        );
                                    },
                                );
                            });
                        });
                    egui::Frame::NONE
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 6.0;
                            current_value(ui, p, current.as_deref());
                            let entry = self.entries.entry(uuid.clone()).or_default();
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let formats: Vec<(ValueFormat, String)> = ValueFormat::ALL
                                    .iter()
                                    .map(|&f| (f, format_label(f).to_owned()))
                                    .collect();
                                ui.scope(|ui| {
                                    ed::select(
                                        ui,
                                        ("peri_fmt", &profile.id, idx),
                                        &mut entry.format,
                                        &formats,
                                        70.0,
                                        true,
                                    );
                                })
                                .response
                                .on_hover_text(t("peripheral.live.format"));
                                let parsed = (!entry.text.is_empty()).then(|| parse(entry));
                                let hint = current
                                    .as_deref()
                                    .map(|h| format_value_as(h, entry.format))
                                    .filter(|h| !h.is_empty())
                                    .unwrap_or_else(|| t("peripheral.live.newValue").into_owned());
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    let resp = ed::text_field(
                                        ui,
                                        &mut entry.text,
                                        FieldStyle::default()
                                            .width(300.0)
                                            .mono()
                                            .invalid(matches!(parsed, Some(Err(_))))
                                            .hint(&hint),
                                    );
                                    if resp.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                    {
                                        run = Some((uuid.clone(), Action::Set));
                                    }
                                    match &parsed {
                                        Some(Err(e)) => {
                                            ui.label(
                                                RichText::new(describe_value_error(e))
                                                    .size(11.0)
                                                    .color(p.err),
                                            );
                                        }
                                        Some(Ok(v)) => ed::faint(ui, &format!("{} B", v.length)),
                                        None => {}
                                    }
                                });
                                if icons::icon_button(
                                    ui,
                                    Icon::RefreshCw,
                                    &t("peripheral.live.loadCurrent"),
                                    false,
                                )
                                .clicked()
                                    && let Some(h) = &current
                                {
                                    entry.text = format_value_as(h, entry.format);
                                }
                                let set_label = if self_busy(&self.job, &uuid, Action::Set) {
                                    format!("{} …", t("peripheral.live.setValue"))
                                } else {
                                    t("peripheral.live.setValue").into_owned()
                                };
                                let icon = if self_busy(&self.job, &uuid, Action::Set) {
                                    Icon::LoaderCircle
                                } else {
                                    Icon::Save
                                };
                                if icons::button(
                                    ui,
                                    ButtonKind::Default,
                                    Some(icon),
                                    &set_label,
                                    true,
                                )
                                .clicked()
                                {
                                    run = Some((uuid.clone(), Action::Set));
                                }
                                let notify_label = if self_busy(&self.job, &uuid, Action::Notify) {
                                    format!("{} …", t("peripheral.live.sendNotify"))
                                } else {
                                    t("peripheral.live.sendNotify").into_owned()
                                };
                                let icon = if self_busy(&self.job, &uuid, Action::Notify) {
                                    Icon::LoaderCircle
                                } else {
                                    Icon::BellRing
                                };
                                let resp = icons::button(
                                    ui,
                                    ButtonKind::Primary,
                                    Some(icon),
                                    &notify_label,
                                    can_notify,
                                );
                                if !can_notify {
                                    resp.clone().on_hover_text(t("peripheral.live.noNotify"));
                                }
                                if resp.clicked() {
                                    run = Some((uuid.clone(), Action::Notify));
                                }
                            });
                        });
                });
        }
        if let Some((uuid, action)) = run {
            self.run(bridge, model, &uuid, action, now);
        }
    }
}

/// Whether `action` on `uuid` is in flight (takes the field so the entry map can stay borrowed).
fn self_busy(job: &Option<Job>, uuid: &str, action: Action) -> bool {
    job.as_ref()
        .is_some_and(|j| j.uuid == uuid && j.action == action)
}

/// Current value: HEX, ASCII, length (`CurrentValue`).
fn current_value(ui: &mut Ui, p: &Palette, hex: Option<&str>) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        ui.label(
            RichText::new(t("peripheral.live.current"))
                .size(11.0)
                .color(p.fg_muted),
        );
        match hex {
            None => {
                ui.label(RichText::new("—").color(p.fg_faint));
            }
            Some("") => {
                ed::faint(ui, &t("peripheral.live.empty"));
            }
            Some(h) => {
                ui.add(
                    egui::Label::new(
                        RichText::new(format_hex(h, None))
                            .monospace()
                            .size(13.0)
                            .color(p.fg),
                    )
                    .wrap(),
                );
                ui.label(
                    RichText::new(hex_to_ascii(h))
                        .monospace()
                        .size(12.0)
                        .color(p.fg_muted),
                );
                ed::faint(ui, &format!("{} B", h.len() / 2));
            }
        }
    });
}

fn label_of(profile: Option<&PeripheralProfile>, uuid: &str) -> String {
    let desc = profile.and_then(|p| {
        crate::model::peripheral::edit::find_characteristic(&p.services, uuid)
            .and_then(|c| c.user_description.clone())
    });
    char_title(uuid, desc.as_deref())
}

fn boxed(ui: &mut Ui, p: &Palette, title: &str, content: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(egui::CornerRadius::same(2))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::Frame::NONE
                .fill(p.surface_2)
                .inner_margin(egui::Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(title).size(11.0).strong().color(p.fg_muted));
                });
            egui::Frame::NONE
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 3.0;
                    content(ui);
                });
        });
}

fn clients_box(
    ui: &mut Ui,
    p: &Palette,
    clients: &[(String, Vec<String>)],
    profile: Option<&PeripheralProfile>,
) {
    boxed(ui, p, &t("peripheral.live.clients"), |ui| {
        if clients.is_empty() {
            ed::faint(ui, &t("peripheral.live.noClients"));
            return;
        }
        for (address, chars) in clients {
            ui.horizontal(|ui| {
                ed::status_dot(ui, p.ok);
                ui.label(RichText::new(address).monospace().size(12.0).color(p.fg));
                let labels: Vec<String> = chars.iter().map(|u| label_of(profile, u)).collect();
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("→ {}", labels.join(", ")))
                            .size(12.0)
                            .color(p.fg_muted),
                    )
                    .truncate(),
                );
            });
        }
    });
}

fn requests_box(
    ui: &mut Ui,
    p: &Palette,
    requests: &[ClientRequest],
    profile: Option<&PeripheralProfile>,
) {
    boxed(ui, p, &t("peripheral.live.requests"), |ui| {
        if requests.is_empty() {
            ed::faint(ui, &t("peripheral.live.noRequests"));
            return;
        }
        for r in requests {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(10.0, 0.0);
                ui.label(
                    RichText::new(format_time(r.ts_ms))
                        .monospace()
                        .size(11.0)
                        .color(p.fg_faint),
                );
                // Both are requests the server received (rx); the text tells them apart.
                let op = if r.write { "Write" } else { "Read" };
                let color = if r.ok { p.rx } else { p.err };
                ui.label(RichText::new(op).size(12.0).strong().color(color));
                ui.label(
                    RichText::new(r.address.as_deref().unwrap_or("—"))
                        .monospace()
                        .size(11.0)
                        .color(p.fg_muted),
                );
                if let Some(u) = &r.char_uuid {
                    ui.label(RichText::new(label_of(profile, u)).size(12.0).color(p.fg));
                }
                let value = r.value.as_deref().unwrap_or("");
                let mut text = if value.is_empty() {
                    t("peripheral.live.empty").into_owned()
                } else {
                    format_hex(value, Some(16))
                };
                // "write" is the plain case; show "write without response" / offsets.
                if let Some(m) = r.message.as_deref().filter(|m| *m != "write") {
                    text.push_str(&format!("  ({m})"));
                }
                ui.add(
                    egui::Label::new(RichText::new(text).monospace().size(11.0).color(p.fg_muted))
                        .truncate(),
                );
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_errors_are_translated() {
        for e in [
            ValueParseError::Empty,
            ValueParseError::HexChar { ch: "G".into() },
            ValueParseError::HexOdd,
            ValueParseError::DecToken { token: "x".into() },
            ValueParseError::DecRange {
                token: "300".into(),
            },
            ValueParseError::Escape { seq: "\\q".into() },
            ValueParseError::TooLong {
                length: 600,
                max: 512,
            },
        ] {
            let s = describe_value_error(&e);
            assert!(!s.starts_with("peripheral."), "{s}");
            assert!(!s.contains('{'), "{s}");
        }
    }

    #[test]
    fn empty_input_is_an_empty_value() {
        let e = Entry::default();
        assert_eq!(parse(&e).map(|v| v.length), Ok(0));
    }
}
