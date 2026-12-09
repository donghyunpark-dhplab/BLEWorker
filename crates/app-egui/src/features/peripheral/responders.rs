//! Responder rules of a profile: on a Write to one characteristic,
//! when the pattern matches, Notify/Indicate on another (echo or fixed value, after a delay);
//! plus the pattern tester.

use ble_core::types::ResponderResponse;
use eframe::egui::{self, RichText, Stroke, Ui, vec2};

use super::describe;
use crate::i18n::t;
use crate::model::editor::byte_pattern::parse_byte_pattern;
use crate::model::editor::hex_input::{hex_to_bytes, try_normalize_hex};
use crate::model::editor::issues::{Issue, issues_at};
use crate::model::editor::uuid_input::normalize_uuid_input;
use crate::model::macros::edit::move_item;
use crate::model::peripheral::edit::{ProfileDraft, new_responder, profile_characteristics};
use crate::names::{GattNameKind, short_uuid};
use crate::theme::Palette;
use crate::widgets::editor::{self as ed, FieldStyle};
use crate::widgets::icons::{self, ButtonKind, Icon};

/// Pattern tester input (kept between frames).
#[derive(Debug, Default)]
pub struct TesterState {
    pub pattern: String,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Echo,
    Fixed,
}

/// `(uuid, label)` choices for the characteristic selects: description, else known name, with
/// the short UUID.
pub fn char_options(d: &ProfileDraft) -> Vec<(String, String)> {
    profile_characteristics(&d.services)
        .into_iter()
        .map(|(_, c)| {
            let canon = normalize_uuid_input(&c.uuid);
            let name = c
                .user_description
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    canon.as_deref().and_then(|u| {
                        crate::model::defs::uuid_display_name(u, Some(GattNameKind::Characteristic))
                            .map(|n| n.into_owned())
                    })
                });
            let short = match &canon {
                Some(u) => short_uuid(u),
                None if c.uuid.is_empty() => "?".to_owned(),
                None => c.uuid.clone(),
            };
            let label = match name {
                Some(n) => format!("{n} ({short})"),
                None => short,
            };
            (c.uuid.clone(), label)
        })
        .collect()
}

/// A select over `options` bound to `value`; a value not in the list stays visible (and
/// flagged) instead of silently showing another option.
fn char_select(
    ui: &mut Ui,
    salt: (&str, usize, &str),
    value: &mut String,
    options: &[(String, String)],
) {
    let mut items: Vec<(usize, String)> = options
        .iter()
        .enumerate()
        .map(|(i, (_, l))| (i + 1, l.clone()))
        .collect();
    let mut current = options
        .iter()
        .position(|(u, _)| u == value)
        .map_or(0, |i| i + 1);
    if current == 0 {
        let label = if value.is_empty() {
            t("peripheral.responders.choose").into_owned()
        } else {
            format!("{value} ({})", t("peripheral.responders.missing"))
        };
        items.insert(0, (0, label));
    }
    if ed::select(ui, salt, &mut current, &items, 230.0, true)
        && let Some((u, _)) = current.checked_sub(1).and_then(|i| options.get(i))
    {
        value.clone_from(u);
    }
}

enum Action {
    Move(usize, isize),
    Remove(usize),
}

pub fn show(
    ui: &mut Ui,
    p: &Palette,
    d: &mut ProfileDraft,
    issues: &[Issue],
    tester: &mut TesterState,
) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.add(
                egui::Label::new(RichText::new(t("peripheral.responders.intro")).color(p.fg_muted))
                    .wrap(),
            );
            if d.responders.is_empty() {
                super::compact_empty(
                    ui,
                    &t("peripheral.responders.empty"),
                    Some(&t("peripheral.responders.emptyHint")),
                );
            }
            let options = char_options(d);
            let count = d.responders.len();
            let id = d.id.clone();
            let mut action = None;
            for (i, r) in d.responders.iter_mut().enumerate() {
                let rp = format!("responders.{i}");
                let at = |k: &str| issues_at(issues, &format!("{rp}.{k}"));
                let bad = |k: &str| at(k).iter().any(|x| x.is_error());
                egui::Frame::NONE
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.line))
                    .corner_radius(egui::CornerRadius::same(2))
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} {}",
                                    t("peripheral.responders.rule"),
                                    i + 1
                                ))
                                .small()
                                .strong()
                                .color(p.fg_muted),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    if icons::icon_button(
                                        ui,
                                        Icon::Trash2,
                                        &t("common.remove"),
                                        false,
                                    )
                                    .clicked()
                                    {
                                        action = Some(Action::Remove(i));
                                    }
                                    if i + 1 < count
                                        && icons::icon_button(
                                            ui,
                                            Icon::ArrowDown,
                                            &t("peripheral.moveDown"),
                                            false,
                                        )
                                        .clicked()
                                    {
                                        action = Some(Action::Move(i, i as isize + 1));
                                    }
                                    if i > 0
                                        && icons::icon_button(
                                            ui,
                                            Icon::ArrowUp,
                                            &t("peripheral.moveUp"),
                                            false,
                                        )
                                        .clicked()
                                    {
                                        action = Some(Action::Move(i, i as isize - 1));
                                    }
                                },
                            );
                        });
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
                            ed::labeled(ui, &t("peripheral.responders.onWrite"), None, |ui| {
                                char_select(ui, (&id, i, "on"), &mut r.on_write_char, &options);
                                ed::issue_text(ui, at("onWriteChar"), describe);
                            });
                            ed::labeled(
                                ui,
                                &t("peripheral.responders.match"),
                                Some(&t("peripheral.responders.matchHint")),
                                |ui| {
                                    let mut text = r.r#match.clone().unwrap_or_default();
                                    if ed::pattern_field(
                                        ui,
                                        &mut text,
                                        "peripheral.issue",
                                        FieldStyle::default().width(180.0).hint("01??FF*"),
                                    ) {
                                        r.r#match = (!text.is_empty()).then_some(text);
                                    }
                                },
                            );
                            ed::labeled(ui, &t("peripheral.responders.notifyVia"), None, |ui| {
                                char_select(ui, (&id, i, "notify"), &mut r.notify_char, &options);
                                ed::issue_text(ui, at("notifyChar"), describe);
                            });
                        });
                        ui.add_space(6.0);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
                            ed::labeled(ui, &t("peripheral.responders.response"), None, |ui| {
                                ui.horizontal_top(|ui| {
                                    let mut kind = match r.response {
                                        ResponderResponse::Echo => Kind::Echo,
                                        ResponderResponse::Fixed { .. } => Kind::Fixed,
                                    };
                                    let kinds = [
                                        (Kind::Echo, t("peripheral.responders.echo").into_owned()),
                                        (
                                            Kind::Fixed,
                                            t("peripheral.responders.fixed").into_owned(),
                                        ),
                                    ];
                                    if ed::select(
                                        ui,
                                        (&id, i, "kind"),
                                        &mut kind,
                                        &kinds,
                                        150.0,
                                        true,
                                    ) {
                                        r.response = match kind {
                                            Kind::Echo => ResponderResponse::Echo,
                                            Kind::Fixed => ResponderResponse::Fixed {
                                                value: String::new(),
                                            },
                                        };
                                    }
                                    if let ResponderResponse::Fixed { value } = &mut r.response {
                                        ed::hex_field(
                                            ui,
                                            value,
                                            false,
                                            FieldStyle::default()
                                                .width(150.0)
                                                .invalid(bad("fixed"))
                                                .hint("HEX"),
                                        );
                                    }
                                });
                                ed::issue_text(ui, at("fixed"), describe);
                            });
                            ed::labeled(ui, &t("peripheral.responders.delay"), None, |ui| {
                                // FRM-3: the unit after the field, not in the label.
                                ui.horizontal(|ui| {
                                    ed::int_field(
                                        ui,
                                        ("peri_delay", &id, i),
                                        &mut r.delay_ms,
                                        FieldStyle::default().width(90.0).invalid(bad("delayMs")),
                                    );
                                    ui.weak(t("common.unit_ms"));
                                });
                                ed::issue_text(ui, at("delayMs"), describe);
                            });
                        });
                    });
            }
            match action {
                Some(Action::Move(i, to)) => d.responders = move_item(&d.responders, i, to),
                Some(Action::Remove(i)) if i < d.responders.len() => {
                    d.responders.remove(i);
                }
                _ => {}
            }
            if icons::button(
                ui,
                ButtonKind::Default,
                Some(Icon::Plus),
                &t("peripheral.responders.add"),
                true,
            )
            .clicked()
            {
                let r = new_responder(d);
                d.responders.push(r);
            }
            tester_box(ui, p, tester);
        });
}

/// `Some(matches)` once both inputs are valid (the tester's result).
pub fn test_result(pattern: &str, value: &str) -> Option<bool> {
    if pattern.trim().is_empty() {
        return None;
    }
    let bytes = hex_to_bytes(&try_normalize_hex(value)?);
    parse_byte_pattern(pattern).ok().map(|p| p.matches(&bytes))
}

fn tester_box(ui: &mut Ui, p: &Palette, tester: &mut TesterState) {
    egui::Frame::NONE
        .fill(p.surface_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(egui::CornerRadius::same(2))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(t("peripheral.responders.tester"))
                    .small()
                    .strong()
                    .color(p.fg_muted),
            );
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ed::labeled(ui, &t("peripheral.responders.match"), None, |ui| {
                    ed::pattern_field(
                        ui,
                        &mut tester.pattern,
                        "peripheral.issue",
                        FieldStyle::default().width(180.0).hint("01??FF*"),
                    );
                });
                let bad_value =
                    !tester.value.is_empty() && try_normalize_hex(&tester.value).is_none();
                ed::labeled(ui, &t("peripheral.responders.testValue"), None, |ui| {
                    ed::text_field(
                        ui,
                        &mut tester.value,
                        FieldStyle::default()
                            .width(200.0)
                            .mono()
                            .invalid(bad_value)
                            .hint("01 02 FF"),
                    );
                });
                ui.vertical(|ui| {
                    ui.add_space(18.0);
                    match test_result(&tester.pattern, &tester.value) {
                        None => {
                            ui.label(RichText::new("–").color(p.fg_faint));
                        }
                        Some(true) => {
                            ui.label(
                                RichText::new(t("peripheral.responders.testMatch"))
                                    .strong()
                                    .color(p.ok),
                            );
                        }
                        Some(false) => {
                            ui.label(
                                RichText::new(t("peripheral.responders.testNoMatch"))
                                    .strong()
                                    .color(p.err),
                            );
                        }
                    }
                });
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::peripheral::edit::new_profile;

    #[test]
    fn tester_needs_both_inputs() {
        assert_eq!(test_result("", "01"), None);
        assert_eq!(test_result("01??*", "zz"), None);
        assert_eq!(test_result("0", "01"), None, "invalid pattern");
        assert_eq!(test_result("01??*", "01 02 03"), Some(true));
        assert_eq!(test_result("01??", "01 02 03"), Some(false));
    }

    #[test]
    fn options_label_characteristics() {
        // Needs the real SIG tables: skipped with the stubs of the public source release.
        if !crate::names::SIG_TABLES_INCLUDED {
            return;
        }
        let mut d = new_profile("p");
        let c = &mut d.services[0].characteristics[0];
        c.uuid = "2a19".into();
        c.user_description = None;
        let opts = char_options(&d);
        assert_eq!(opts[0].0, "2a19");
        assert!(opts[0].1.ends_with("(2A19)"), "{}", opts[0].1);
        d.services[0].characteristics[0].user_description = Some("Level".into());
        assert_eq!(char_options(&d)[0].1, "Level (2A19)");
    }
}
