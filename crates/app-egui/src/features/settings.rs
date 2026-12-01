//! Settings tab: language, theme, log buffer size, data folder
//! (copy / open), radar defaults and version.

use eframe::egui::{self, RichText, Stroke, Ui};

use crate::i18n::{Locale, fmt_count, t, t_with};
use crate::model::log::{BACKEND_LOG_CAPACITY_OPTIONS, UI_LOG_MAX};
use crate::model::radar::RadarPrefs;
use crate::model::radar::math::RADAR_RANGES;
use crate::model::radar::prefs::{
    FADE_MAX_S, FADE_MIN_S, REF_POWER_MAX, REF_POWER_MIN, REMOVE_MAX_S, REMOVE_MIN_S,
};
use crate::model::scan::distance::{PATH_LOSS_MAX, PATH_LOSS_MIN};
use crate::model::ui::ThemePreference;
use crate::widgets::icons::{self, ButtonKind, Icon};
use crate::widgets::number_field::number_field;
use crate::{theme, widgets};

/// What the page shows; the app applies and persists what it changes.
pub struct SettingsView<'a> {
    /// Locale in effect (picked or detected).
    pub locale: Locale,
    pub theme: ThemePreference,
    pub data_dir: &'a str,
    /// Backend log ring-buffer capacity in effect.
    pub log_capacity: u32,
    /// A capacity change is in flight.
    pub log_capacity_busy: bool,
    /// "Open data folder" is in flight.
    pub opening_folder: bool,
    /// Bluetooth backend and version, e.g. "BlueZ 5.85" (`None` = unknown / no backend).
    pub backend: Option<String>,
    /// Radar settings (shared with the Radar tab).
    pub radar: &'a RadarPrefs,
}

#[derive(Debug, Default, PartialEq)]
pub struct SettingsChange {
    pub locale: Option<Locale>,
    pub theme: Option<ThemePreference>,
    /// New backend log capacity (`log_set_capacity`).
    pub log_capacity: Option<u32>,
    pub copy_data_dir: bool,
    pub open_data_dir: bool,
    /// Changed radar defaults.
    pub radar: Option<RadarPrefs>,
}

/// Choices of the log buffer select: the standard options plus the value in effect, ascending.
pub fn capacity_choices(current: u32) -> Vec<u32> {
    let mut v = BACKEND_LOG_CAPACITY_OPTIONS.to_vec();
    if !v.contains(&current) {
        v.push(current);
    }
    v.sort_unstable();
    v
}

fn log_buffer(ui: &mut Ui, view: &SettingsView<'_>, change: &mut SettingsChange) {
    let p = theme::current(ui.ctx());
    let label = |n: u32| {
        t_with(
            "settings.logBufferOption",
            &[("count", &fmt_count(u64::from(n)))],
        )
    };
    ui.add_enabled_ui(!view.log_capacity_busy, |ui| {
        egui::ComboBox::from_id_salt("settings_log_capacity")
            .width(176.0)
            .selected_text(label(view.log_capacity))
            .show_ui(ui, |ui| {
                for n in capacity_choices(view.log_capacity) {
                    if ui
                        .selectable_label(n == view.log_capacity, label(n))
                        .clicked()
                        && n != view.log_capacity
                    {
                        change.log_capacity = Some(n);
                    }
                }
            })
            .response
            .on_hover_text(t("settings.logBufferSize"));
    });
    ui.label(
        RichText::new(t_with(
            "settings.logBufferUi",
            &[("ui", &fmt_count(UI_LOG_MAX as u64))],
        ))
        .size(12.0)
        .color(p.fg_faint),
    );
}

/// Data folder path (elided; the full path shows on hover and can be selected) with "Copy path" and "Open data folder".
fn data_folder(ui: &mut Ui, view: &SettingsView<'_>, change: &mut SettingsChange) {
    let p = theme::current(ui.ctx());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        egui::Frame::NONE
            .fill(p.surface_2)
            .stroke(Stroke::new(1.0, p.line))
            .corner_radius(egui::CornerRadius::same(2))
            .inner_margin(egui::Margin::symmetric(6, 2))
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(view.data_dir)
                            .monospace()
                            .size(12.0)
                            .color(p.fg),
                    )
                    .selectable(true)
                    // egui shows the full text on hover when it is elided.
                    .truncate(),
                );
            });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if icons::button(
                ui,
                ButtonKind::Default,
                Some(Icon::Copy),
                &t("settings.copyPath"),
                true,
            )
            .clicked()
            {
                change.copy_data_dir = true;
            }
            if icons::button(
                ui,
                ButtonKind::Default,
                None,
                &t("settings.openDataFolder"),
                !view.opening_folder,
            )
            .clicked()
            {
                change.open_data_dir = true;
            }
        });
    });
}

/// Radar defaults (ARCHITECTURE §6 / §9.4): the same persisted settings as
/// the Radar tab. Returns the changed settings.
fn radar_defaults(ui: &mut Ui, current: &RadarPrefs) -> Option<RadarPrefs> {
    let p = theme::current(ui.ctx());
    let mut r = current.clone();
    ui.vertical(|ui| {
        ui.set_max_width(384.0);
        ui.spacing_mut().item_spacing.y = 6.0;
        if let Some(v) = number_field(
            ui,
            "settings_radar_ref_power",
            &t("settings.radarRefPower"),
            f64::from(r.ref_power),
            f64::from(REF_POWER_MIN),
            f64::from(REF_POWER_MAX),
            "dBm",
            80.0,
        ) {
            r.set_ref_power(v);
        }
        ui.add(
            egui::Label::new(
                RichText::new(t("settings.radarRefPowerHint"))
                    .size(11.0)
                    .color(p.fg_faint),
            )
            .wrap(),
        );
        if let Some(v) = number_field(
            ui,
            "settings_radar_path_loss",
            &t("settings.radarPathLoss"),
            r.path_loss,
            PATH_LOSS_MIN,
            PATH_LOSS_MAX,
            "n",
            80.0,
        ) {
            r.set_path_loss(v);
        }
        let sec = t("settings.radarSec");
        if let Some(v) = number_field(
            ui,
            "settings_radar_fade",
            &t("settings.radarFadeAfter"),
            f64::from(r.fade_after_sec),
            f64::from(FADE_MIN_S),
            f64::from(FADE_MAX_S),
            &sec,
            80.0,
        ) {
            r.set_timing(v, f64::from(r.remove_after_sec));
        }
        if let Some(v) = number_field(
            ui,
            "settings_radar_remove",
            &t("settings.radarRemoveAfter"),
            f64::from(r.remove_after_sec),
            f64::from(REMOVE_MIN_S),
            f64::from(REMOVE_MAX_S),
            &sec,
            80.0,
        ) {
            r.set_timing(f64::from(r.fade_after_sec), v);
        }
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(t("settings.radarRange"))
                    .size(12.0)
                    .color(p.fg_muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(36.0);
                egui::ComboBox::from_id_salt("settings_radar_range")
                    .width(112.0)
                    .selected_text(format!("{} m", r.range))
                    .show_ui(ui, |ui| {
                        for m in RADAR_RANGES {
                            if ui
                                .selectable_label(m == r.range, format!("{m} m"))
                                .clicked()
                            {
                                r.set_range(m);
                            }
                        }
                    });
            });
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icons::button(ui, ButtonKind::Ghost, None, &t("settings.radarReset"), true).clicked()
            {
                r.reset();
            }
        });
    });
    (r != *current).then_some(r)
}

fn row(ui: &mut Ui, label: &str, hint: Option<&str>, content: impl FnOnce(&mut Ui)) {
    let p = theme::current(ui.ctx());
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(224.0);
                    ui.label(RichText::new(label).size(13.0).color(p.fg));
                    if let Some(h) = hint {
                        ui.add(
                            egui::Label::new(RichText::new(h).size(12.0).color(p.fg_faint)).wrap(),
                        );
                    }
                });
                ui.add_space(16.0);
                content(ui);
            });
        });
    let r = ui.min_rect();
    ui.painter().hline(
        r.x_range(),
        r.bottom(),
        Stroke::new(1.0, p.line.gamma_multiply(0.6)),
    );
}

fn panel(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui)) {
    let p = theme::current(ui.ctx());
    egui::Frame::NONE
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(egui::CornerRadius::same(4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::section_header(ui, title, |_| {});
            ui.spacing_mut().item_spacing.y = 0.0;
            body(ui);
        });
}

pub fn show(ui: &mut Ui, view: &SettingsView<'_>) -> SettingsChange {
    let p = theme::current(ui.ctx());
    let mut change = SettingsChange::default();
    widgets::section_header(ui, &t("settings.title"), |_| {});
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::NONE
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    ui.set_max_width(768.0);
                    panel(ui, &t("settings.general"), |ui| {
                        row(
                            ui,
                            &t("settings.language"),
                            Some(&t("settings.languageHint")),
                            |ui| {
                                let items: Vec<(Locale, String)> = Locale::ALL
                                    .iter()
                                    .map(|l| (*l, t(l.label_key()).into_owned()))
                                    .collect();
                                change.locale = widgets::segmented(ui, view.locale, &items);
                            },
                        );
                        row(
                            ui,
                            &t("settings.theme"),
                            Some(&t("settings.themeHint")),
                            |ui| {
                                let items: Vec<(ThemePreference, String)> = ThemePreference::ALL
                                    .iter()
                                    .map(|th| (*th, t(th.label_key()).into_owned()))
                                    .collect();
                                change.theme = widgets::segmented(ui, view.theme, &items);
                            },
                        );
                        row(
                            ui,
                            &t("settings.logBufferSize"),
                            Some(&t("settings.logBufferHint")),
                            |ui| log_buffer(ui, view, &mut change),
                        );
                        row(ui, &t("settings.radarDefaults"), None, |ui| {
                            change.radar = radar_defaults(ui, view.radar);
                        });
                        row(
                            ui,
                            &t("settings.dataFolder"),
                            Some(&t("settings.dataFolderHint")),
                            |ui| data_folder(ui, view, &mut change),
                        );
                    });
                    ui.add_space(16.0);
                    panel(ui, &t("settings.about"), |ui| {
                        row(ui, &t("settings.version"), None, |ui| {
                            ui.label(
                                RichText::new(env!("CARGO_PKG_VERSION"))
                                    .monospace()
                                    .size(12.0)
                                    .color(p.fg),
                            );
                        });
                        if let Some(backend) = &view.backend {
                            row(ui, &t("settings.backend"), None, |ui| {
                                ui.label(
                                    RichText::new(backend.as_str())
                                        .monospace()
                                        .size(12.0)
                                        .color(p.fg),
                                );
                            });
                        }
                    });
                });
        });
    change
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_choices_include_the_current_value() {
        assert_eq!(
            capacity_choices(500_000),
            BACKEND_LOG_CAPACITY_OPTIONS.to_vec()
        );
        let c = capacity_choices(300_000);
        assert_eq!(c.len(), BACKEND_LOG_CAPACITY_OPTIONS.len() + 1);
        assert!(c.windows(2).all(|w| w[0] < w[1]), "ascending: {c:?}");
        assert!(c.contains(&300_000));
    }
}
