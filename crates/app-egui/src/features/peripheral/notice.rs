//! Platform limitations of the peripheral role (ARCHITECTURE §3.5 and
//! ARCHITECTURE §12.1) and the adapter banners of the Peripheral page (unsupported, radio off). Always
//! visible: the limitations cannot be worked around in software.

use ble_core::types::{AdapterInfo, BackendKind};
use eframe::egui::{self, RichText, Stroke, Ui};

use crate::i18n::t;
use crate::theme::Palette;
use crate::widgets::icons::{self, Icon};
use worker_ui::icons::ICON_SMALL;
use worker_ui::widgets::{NoticeKind, notice_band};

/// Which limitation list applies to a backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
}

/// BlueZ gets the Linux notes; WinRT, the simulator (which follows WinRT semantics) and an
/// unknown backend get the Windows ones.
pub fn platform(info: Option<&AdapterInfo>) -> Platform {
    match info.map(|i| i.backend) {
        Some(BackendKind::Bluez) => Platform::Linux,
        Some(BackendKind::Winrt) => Platform::Windows,
        // The simulator (and no backend) runs on the host: its limits are the host's (N9).
        _ if cfg!(target_os = "linux") => Platform::Linux,
        _ => Platform::Windows,
    }
}

/// i18n keys of the notice: title, then the bullet points.
pub fn notice_keys(platform: Platform) -> (&'static str, &'static [&'static str]) {
    match platform {
        Platform::Windows => (
            "peripheral.limits.title",
            &[
                "peripheral.limits.name",
                "peripheral.limits.advertising",
                "peripheral.limits.reserved",
            ],
        ),
        Platform::Linux => (
            "peripheral.limitsLinux.title",
            &[
                "peripheral.limitsLinux.advertising",
                "peripheral.limitsLinux.beaconAddress",
                "peripheral.limitsLinux.agent",
            ],
        ),
    }
}

/// The platform's limitations as a folded information band (`worker_ui::widgets::notice_band`,
/// NTC-3): the title and the first bullet on one line with "…", the whole list when unfolded.
pub fn limitations(ui: &mut Ui, info: Option<&AdapterInfo>) {
    let (title, items) = notice_keys(platform(info));
    let mut text = t(title).into_owned();
    for key in items {
        text.push_str("\n\u{2022}  ");
        text.push_str(&t(key));
    }
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            notice_band(ui, NoticeKind::Info, &text, |_| ());
        });
}

/// The adapter cannot run the server (no adapter / no peripheral role).
pub fn unsupported(ui: &mut Ui, p: &Palette, no_adapter: bool) {
    banner_icon(ui, p.err, Icon::TriangleAlert, |ui| {
        let title = if no_adapter {
            t("peripheral.noAdapter")
        } else {
            t("peripheral.unsupportedTitle")
        };
        ui.label(RichText::new(title).strong().color(p.err));
        ui.add(
            egui::Label::new(RichText::new(t("peripheral.unsupportedBody")).color(p.fg_muted))
                .wrap(),
        );
    });
}

pub fn radio_off(ui: &mut Ui, p: &Palette) {
    banner_icon(ui, p.warn, Icon::TriangleAlert, |ui| {
        ui.label(RichText::new(t("peripheral.radioOff")).color(p.warn));
    });
}

/// [`banner`] with a small icon in the strip's colour left of the content (limitations:
/// `Info`; unsupported / radio off: `TriangleAlert`).
pub fn banner_icon(ui: &mut Ui, color: egui::Color32, icon: Icon, content: impl FnOnce(&mut Ui)) {
    banner(ui, color, |ui| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (r, _) = ui.allocate_exact_size(egui::vec2(ICON_SMALL, 16.0), egui::Sense::hover());
            icons::paint(ui.painter(), r, icon, color);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                content(ui);
            });
        });
    });
}

/// Full-width tinted strip with a bottom line.
pub fn banner(ui: &mut Ui, color: egui::Color32, content: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .fill(color.gamma_multiply(0.10))
        .inner_margin(egui::Margin::symmetric(12, 5))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            content(ui);
        });
    let r = ui.min_rect();
    ui.painter().hline(
        r.x_range(),
        r.bottom(),
        Stroke::new(1.0, color.gamma_multiply(0.4)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(backend: BackendKind) -> AdapterInfo {
        AdapterInfo {
            backend,
            ..AdapterInfo::unavailable()
        }
    }

    /// NTC-3: the platform limitations are a folded information band: one line while folded,
    /// and the whole list is in it.
    #[test]
    fn limitations_are_a_folded_band() {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        crate::theme::apply(&ctx, crate::model::ui::ThemePreference::Light);
        let mut height = 0.0;
        // Two passes: the band remembers nothing, but the first one measures the fonts.
        for _ in 0..2 {
            worker_ui::test_support::run_frame(&ctx, |ui| {
                ui.set_max_width(260.0);
                limitations(ui, Some(&info(BackendKind::Bluez)));
                height = ui.min_rect().height();
            });
        }
        let line = 17.0;
        assert!(
            height < 3.0 * line + 24.0,
            "folded to about one line: {height}"
        );
        // The text of every bullet is part of the band (it shows when unfolded).
        let (title, items) = notice_keys(Platform::Linux);
        assert!(!t(title).is_empty() && items.iter().all(|k| !t(k).is_empty()));
    }

    #[test]
    fn notice_follows_the_backend() {
        // The simulator and no backend take the host's limits (N9).
        let host = if cfg!(target_os = "linux") {
            Platform::Linux
        } else {
            Platform::Windows
        };
        assert_eq!(platform(None), host);
        assert_eq!(platform(Some(&info(BackendKind::Winrt))), Platform::Windows);
        assert_eq!(platform(Some(&info(BackendKind::Sim))), host);
        assert_eq!(platform(Some(&info(BackendKind::Bluez))), Platform::Linux);
        // Every key exists in both languages.
        for pl in [Platform::Windows, Platform::Linux] {
            let (title, items) = notice_keys(pl);
            for key in std::iter::once(&title).chain(items) {
                for l in crate::i18n::Locale::ALL {
                    assert_ne!(crate::i18n::t_in(l, key), *key, "{key} missing");
                }
            }
        }
    }
}
