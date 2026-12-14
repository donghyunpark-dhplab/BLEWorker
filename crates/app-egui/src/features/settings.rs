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
use crate::widgets::number_field::number_row;
use crate::{theme, widgets};
use worker_ui::about::{self, About, AboutTexts};
use worker_ui::path::{PathText, path_label};
use worker_ui::widgets::FormGrid;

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
                worker_ui::widgets::menu_items(ui);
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
        .color(p.fg_faint),
    );
}

/// Data folder path (TST-2: broken only after folder separators, the file name on a line of its
/// own, selectable) with "Copy path" and "Open data folder".
fn data_folder(ui: &mut Ui, view: &SettingsView<'_>, change: &mut SettingsChange) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        path_label(ui, view.data_dir, PathText::Value);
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

/// Width of the radar form's input column.
const RADAR_INPUT_W: f32 = 112.0;

/// The radar form's grid (FRM-1): the label column as wide as the widest label, the input column
/// of fixed width, the unit column as wide as the widest unit, so every input starts and ends on
/// one line and "Reset to defaults" sits under the inputs.
fn radar_grid(ui: &Ui) -> FormGrid {
    let labels = [
        t("settings.radarRefPower"),
        t("settings.radarPathLoss"),
        t("settings.radarFadeAfter"),
        t("settings.radarRemoveAfter"),
        t("settings.radarRange"),
    ];
    let labels: Vec<&str> = labels.iter().map(|l| l.as_ref()).collect();
    let sec = t("settings.radarSec");
    FormGrid::new(FormGrid::label_width_for(ui, &labels), RADAR_INPUT_W)
        .unit_column(FormGrid::unit_width_for(ui, &["dBm", &sec, "m"]))
}

/// Radar defaults (ARCHITECTURE §6 / §9.4): the same persisted settings as
/// the Radar tab. Returns the changed settings. The hard terms P_ref and n have a tooltip
/// (FRM-6).
fn radar_defaults(ui: &mut Ui, current: &RadarPrefs) -> Option<RadarPrefs> {
    let mut r = current.clone();
    let grid = radar_grid(ui);
    let sec = t("settings.radarSec");
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        if let Some(v) = number_row(
            ui,
            &grid,
            "settings_radar_ref_power",
            &t("settings.radarRefPower"),
            Some(&t("settings.radarRefPower_tip")),
            f64::from(r.ref_power),
            f64::from(REF_POWER_MIN)..=f64::from(REF_POWER_MAX),
            "dBm",
        )
        .inner
        {
            r.set_ref_power(v);
        }
        if let Some(v) = number_row(
            ui,
            &grid,
            "settings_radar_path_loss",
            &t("settings.radarPathLoss"),
            Some(&t("settings.radarPathLoss_tip")),
            r.path_loss,
            PATH_LOSS_MIN..=PATH_LOSS_MAX,
            "",
        )
        .inner
        {
            r.set_path_loss(v);
        }
        if let Some(v) = number_row(
            ui,
            &grid,
            "settings_radar_fade",
            &t("settings.radarFadeAfter"),
            None,
            f64::from(r.fade_after_sec),
            f64::from(FADE_MIN_S)..=f64::from(FADE_MAX_S),
            &sec,
        )
        .inner
        {
            r.set_timing(v, f64::from(r.remove_after_sec));
        }
        if let Some(v) = number_row(
            ui,
            &grid,
            "settings_radar_remove",
            &t("settings.radarRemoveAfter"),
            None,
            f64::from(r.remove_after_sec),
            f64::from(REMOVE_MIN_S)..=f64::from(REMOVE_MAX_S),
            &sec,
        )
        .inner
        {
            r.set_timing(f64::from(r.fade_after_sec), v);
        }
        grid.row(ui, &t("settings.radarRange"), None, Some("m"), |ui| {
            egui::ComboBox::from_id_salt("settings_radar_range")
                .width(ui.available_width())
                .selected_text(r.range.to_string())
                .show_ui(ui, |ui| {
                    worker_ui::widgets::menu_items(ui);
                    for m in RADAR_RANGES {
                        if ui.selectable_label(m == r.range, m.to_string()).clicked() {
                            r.set_range(m);
                        }
                    }
                });
        });
        // N12: under the input column, not at the far right.
        grid.below(ui, |ui| {
            if icons::button(
                ui,
                ButtonKind::Default,
                None,
                &t("settings.radarReset"),
                true,
            )
            .clicked()
            {
                r.reset();
            }
        });
    });
    (r != *current).then_some(r)
}

/// A row of the settings has its name and its control side by side from this width up (the name
/// takes 224 and a gap of 16; the widest control, the log buffer with its note, needs about 420).
const SIDE_BY_SIDE_MIN_W: f32 = 224.0 + 16.0 + 420.0;

fn row(ui: &mut Ui, label: &str, hint: Option<&str>, content: impl FnOnce(&mut Ui)) {
    let p = theme::current(ui.ctx());
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let name = |ui: &mut Ui| {
                ui.label(RichText::new(label).color(p.fg));
                if let Some(h) = hint {
                    ui.add(egui::Label::new(RichText::new(h).color(p.fg_faint)).wrap());
                }
            };
            if ui.available_width() < SIDE_BY_SIDE_MIN_W {
                // A narrow window: the name and its hint on top, the control under them, in the
                // whole width (beside the name it would be pushed out of the card).
                name(ui);
                ui.add_space(6.0);
                content(ui);
            } else {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(224.0);
                        name(ui);
                    });
                    ui.add_space(16.0);
                    content(ui);
                });
            }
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
                    // At most 768 wide, and never wider than the page (`set_max_width` alone
                    // widens a narrower one).
                    ui.set_max_width(ui.available_width().min(768.0));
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
                                    .color(p.fg),
                            );
                        });
                        if let Some(backend) = &view.backend {
                            row(ui, &t("settings.backend"), None, |ui| {
                                ui.label(RichText::new(backend.as_str()).monospace().color(p.fg));
                            });
                        }
                        // N8: the about window (icon, version, description, logo, licence,
                        // third-party notices, link).
                        row(ui, &t("about.title"), None, |ui| {
                            if worker_ui::widgets::button(ui, t("about.open")).clicked() {
                                ui.data_mut(|d| d.insert_temp(about_open_id(), true));
                            }
                        });
                    });
                });
        });
    about_window(ui.ctx(), view.data_dir);
    change
}

/// Whether the about window is open (the app disables the window behind it from this).
pub fn about_is_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(about_open_id()))
        .unwrap_or(false)
}

/// Opens the about window (tests).
#[cfg(test)]
pub fn open_about(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(about_open_id(), true));
}

/// Where the about window's open flag is kept.
fn about_open_id() -> egui::Id {
    egui::Id::unique("settings_about_open")
}

/// Width of the about window's content.
const ABOUT_W: f32 = 420.0;
const LICENSE: &str = "MIT OR Apache-2.0";
const COPYRIGHT: &str = "Copyright (c) 2026 DHPLab Consulting";
const PROJECT_URL: &str = "https://github.com/donghyunpark-dhplab/BLEWorker";
/// The third-party notices shipped with the program (next to it, or in the Linux doc folder).
const NOTICES_FILE: &str = "THIRD-PARTY-NOTICES.txt";
/// The app icon shown at the top of the about window.
const APP_ICON_PNG: &[u8] = include_bytes!("../../assets/app-icon/bleworker-icon-256.png");

/// The names of the facts grid, for the width of its name column.
const ABOUT_NAMES: [&str; 6] = [
    "about.license",
    "about.copyright",
    "about.dataFolder",
    "about.icons",
    "about.thirdParty",
    "about.project",
];

/// The notices file, looked up once (not every frame).
fn notices_path() -> Option<&'static std::path::Path> {
    static PATH: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        about::notices_candidates(exe.parent()?, NOTICES_FILE, "bleworker")
            .into_iter()
            .find(|p| p.is_file())
    })
    .as_deref()
}

/// The about window (`worker_ui::about::About`): shown while its flag is set, called every
/// frame so the window forgets its place when it closes.
fn about_window(ctx: &egui::Context, data_dir: &str) {
    let mut open = ctx
        .data(|d| d.get_temp::<bool>(about_open_id()))
        .unwrap_or(false);
    let version = t_with("about.version", &[("version", env!("CARGO_PKG_VERSION"))]);
    let close = t("common.close");
    let texts = AboutTexts {
        title: &t("about.title"),
        close: &close,
        version: &version,
        description: &t("about.description"),
    };
    let names: Vec<std::borrow::Cow<'_, str>> = ABOUT_NAMES.iter().map(|k| t(k)).collect();
    let names: Vec<&str> = names.iter().map(|n| n.as_ref()).collect();
    About::new("settings_about", texts, ABOUT_W)
        .app_icon(APP_ICON_PNG)
        .show(ctx, &mut open, &names, |ui, grid| {
            grid.text_row(ui, &t("about.license"), LICENSE);
            grid.text_row(ui, &t("about.copyright"), COPYRIGHT);
            grid.path_row(ui, &t("about.dataFolder"), data_dir);
            grid.text_row(ui, &t("about.icons"), "lucide");
            // Opening the file can fail (no program for .txt); there is nowhere to show it.
            let _ = about::third_party_row(
                ui,
                grid,
                &t("about.thirdParty"),
                NOTICES_FILE,
                &t("about.openFile"),
                &t("about.thirdPartyMissing"),
                notices_path(),
            );
            grid.row(ui, &t("about.project"), |ui| ui.hyperlink(PROJECT_URL));
        });
    ctx.data_mut(|d| d.insert_temp(about_open_id(), open));
}

#[cfg(test)]
mod tests {
    use super::*;
    use worker_ui::test_support::run_frame;

    fn ctx() -> egui::Context {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        theme::apply(&ctx, ThemePreference::Light);
        ctx
    }

    /// FRM-1: the radar form's inputs, with a unit, without one and with the range list, start
    /// and end on the same vertical lines, and the reset button starts under them (N12).
    #[test]
    fn radar_inputs_start_and_end_on_one_line() {
        let ctx = ctx();
        let mut rects = Vec::new();
        let mut below = None;
        run_frame(&ctx, |ui| {
            let grid = radar_grid(ui);
            let a = number_row(
                ui,
                &grid,
                "t_ref",
                &t("settings.radarRefPower"),
                Some(&t("settings.radarRefPower_tip")),
                -59.0,
                -100.0..=-20.0,
                "dBm",
            );
            let b = number_row(
                ui,
                &grid,
                "t_n",
                &t("settings.radarPathLoss"),
                Some(&t("settings.radarPathLoss_tip")),
                2.0,
                1.0..=6.0,
                "",
            );
            let c = grid.row(ui, &t("settings.radarRange"), None, Some("m"), |ui| {
                ui.label("10");
            });
            below = Some(grid.input_offset(ui));
            rects = vec![a.input, b.input, c.input];
        });
        for r in &rects {
            assert_eq!(r.left(), rects[0].left());
            assert_eq!(r.right(), rects[0].right());
        }
        assert!(below.unwrap() > 0.0);
    }

    /// FRM-6: the terms with a tooltip, and the about window's texts, exist in both languages.
    #[test]
    fn the_new_texts_exist_in_both_languages() {
        for key in [
            "settings.radarRefPower_tip",
            "settings.radarPathLoss_tip",
            "about.title",
            "about.open",
            "about.version",
            "about.description",
            "about.license",
            "about.copyright",
            "about.dataFolder",
            "about.icons",
            "about.thirdParty",
            "about.openFile",
            "about.thirdPartyMissing",
            "about.project",
        ] {
            for l in Locale::ALL {
                assert_ne!(crate::i18n::t_in(l, key), key, "{key} missing in {l:?}");
            }
        }
    }

    /// N8: the about window draws while its flag is set and not when it is not.
    #[test]
    fn the_about_window_follows_its_flag() {
        let ctx = ctx();
        ctx.data_mut(|d| d.insert_temp(about_open_id(), true));
        let out = run_frame(&ctx, |ui| about_window(ui.ctx(), "data"));
        assert!(!out.shapes.is_empty(), "the window paints something");
        assert_eq!(
            ctx.data(|d| d.get_temp::<bool>(about_open_id())),
            Some(true)
        );
        ctx.data_mut(|d| d.insert_temp(about_open_id(), false));
        let out = run_frame(&ctx, |ui| about_window(ui.ctx(), "data"));
        assert!(out.shapes.is_empty());
    }

    /// The notices file is looked up next to the program first (the Linux doc folder second).
    #[test]
    fn notices_are_looked_up_next_to_the_program() {
        let dir = std::path::Path::new("prog");
        let c = about::notices_candidates(dir, NOTICES_FILE, "bleworker");
        assert_eq!(c[0], dir.join("THIRD-PARTY-NOTICES.txt"));
        assert_eq!(c.len(), if cfg!(target_os = "linux") { 2 } else { 1 });
    }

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
