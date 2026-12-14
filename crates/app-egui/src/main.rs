//! BLEWorker desktop UI on egui/eframe (docs/ARCHITECTURE.md).
//!
//! Start-up: data folder → diagnostic log + panic hook → UI settings → tokio runtime + `BleCore`
//! (backend chosen by `--sim`) → eframe window.
//!
//! `--sim` (fake devices), `--sim-stress <N>` (plus N load-test devices, implies `--sim`) and
//! `--sim-no-peripheral` (adapter without the peripheral role, implies `--sim`) need the `sim`
//! cargo feature (Linux development / demos / measurements); without it the
//! flags are ignored with a warning.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod app_icon;
mod bridge;
mod desktop;
mod diagnostics;
mod features;
#[cfg(test)]
mod fit_tests;
mod fonts;
mod i18n;
mod model;
mod names;
#[cfg(target_os = "linux")]
mod portal;
mod repaint;
mod settings;
mod theme;
mod toast;
mod widgets;

use std::process::ExitCode;

use eframe::egui;

use crate::bridge::{Backend, Bridge};

/// Simulator flags: `--sim`, `--sim-stress <N>` / `--sim-stress=N`, `--sim-no-peripheral` (both
/// imply `--sim`).
/// Returns `None` without either flag, else `Some(stress)`; a missing/invalid `N` is logged and
/// becomes 0.
fn sim_args(args: &[String]) -> Option<Option<u32>> {
    let mut sim = false;
    let mut stress = None;
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        if a == "--sim" || a == SIM_NO_PERIPHERAL {
            sim = true;
        } else if let Some(v) = a.strip_prefix("--sim-stress=") {
            stress = Some(parse_stress(Some(v)));
        } else if a == "--sim-stress" {
            let v = it.next_if(|v| !v.starts_with("--"));
            stress = Some(parse_stress(v.map(String::as_str)));
        }
    }
    match stress {
        Some(n) => Some(Some(n)),
        None if sim => Some(None),
        None => None,
    }
}

/// Simulator on an adapter without the peripheral role (implies `--sim`).
const SIM_NO_PERIPHERAL: &str = "--sim-no-peripheral";

/// Window title: the product name and its version, e.g. "BLEWorker 0.1.1".
const WINDOW_TITLE: &str = concat!("BLEWorker ", env!("CARGO_PKG_VERSION"));

fn parse_stress(v: Option<&str>) -> u32 {
    match v.map(str::parse::<u32>) {
        Some(Ok(n)) => n,
        _ => {
            tracing::warn!(value = ?v, "--sim-stress expects a device count; using 0");
            0
        }
    }
}

/// Backend from the command line; the bool says whether the simulator runs.
fn backend_from_args(args: &[String]) -> (Backend, bool) {
    let Some(stress) = sim_args(args) else {
        return (Backend::Platform, false);
    };
    #[cfg(feature = "sim")]
    {
        if args.iter().any(|a| a == SIM_NO_PERIPHERAL) {
            (Backend::SimNoPeripheral { stress }, true)
        } else {
            (Backend::Sim { stress }, true)
        }
    }
    #[cfg(not(feature = "sim"))]
    {
        tracing::warn!(
            ?stress,
            "--sim/--sim-stress ignored: this build has no `sim` feature; using the platform backend"
        );
        (Backend::Platform, false)
    }
}

fn main() -> ExitCode {
    let data_dir = match settings::data_dir() {
        Ok(d) => d,
        Err(fallback) => {
            eprintln!("no OS data folder; using {}", fallback.display());
            fallback
        }
    };
    if let Err(e) = std::fs::create_dir_all(&data_dir) {
        eprintln!("cannot create data folder {}: {e}", data_dir.display());
    }
    diagnostics::init(&data_dir.join("logs"));
    tracing::info!(version = env!("CARGO_PKG_VERSION"), data_dir = %data_dir.display(), "BLEWorker (egui) starting");

    let args: Vec<String> = std::env::args().skip(1).collect();
    let (backend, sim) = backend_from_args(&args);
    let ui_settings = settings::load(&data_dir);

    // The same context is used by eframe and by the event sink (repaint requests).
    let ctx = egui::Context::default();
    let bridge = match Bridge::start(data_dir.clone(), ctx.clone(), backend) {
        Ok(b) => b,
        Err(e) => {
            tracing::error!("cannot start the async runtime: {e}");
            eprintln!("BLEWorker failed to start: {e}");
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(backend = bridge.backend_name(), "core started");

    // `app_id` is the app identifier `com.dhplab.bleworker` (also the data folder's name): X11
    // `WM_CLASS` / Wayland `app_id`, which a .desktop entry (`StartupWMClass`) matches the window by.
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_app_id(settings::APP_ID)
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([760.0, 480.0]);
    if let Some(icon) = app_icon::window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let result = eframe::run_native_ext(
        "BLEWorker",
        options,
        Some(ctx),
        Box::new(move |cc| {
            Ok(Box::new(app::App::new(
                &cc.egui_ctx,
                bridge,
                sim,
                data_dir,
                ui_settings,
            )))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("window failed: {e}");
            eprintln!("BLEWorker failed: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_sim_flags() {
        assert_eq!(sim_args(&args(&[])), None);
        assert_eq!(sim_args(&args(&["--other"])), None);
        assert_eq!(sim_args(&args(&["--sim"])), Some(None));
        assert_eq!(sim_args(&args(&["--sim-stress", "200"])), Some(Some(200)));
        assert_eq!(
            sim_args(&args(&["--sim", "--sim-stress=50"])),
            Some(Some(50))
        );
        assert_eq!(sim_args(&args(&["--sim-stress", "lots"])), Some(Some(0)));
        assert_eq!(sim_args(&args(&["--sim-stress", "-3"])), Some(Some(0)));
        assert_eq!(sim_args(&args(&["--sim-stress"])), Some(Some(0)));
        assert_eq!(sim_args(&args(&["--sim-stress", "--sim"])), Some(Some(0)));
        assert_eq!(sim_args(&args(&["--sim-no-peripheral"])), Some(None));
    }

    #[test]
    fn sim_flag_without_feature_falls_back() {
        let (b, sim) = backend_from_args(&[]);
        assert_eq!(b, Backend::Platform);
        assert!(!sim);
        let (b, sim) = backend_from_args(&["--sim".to_owned()]);
        if cfg!(feature = "sim") {
            assert!(sim);
            assert_ne!(b, Backend::Platform);
            #[cfg(feature = "sim")]
            assert_eq!(
                backend_from_args(&["--sim-no-peripheral".to_owned()]).0,
                Backend::SimNoPeripheral { stress: None }
            );
        } else {
            assert_eq!(b, Backend::Platform);
            assert!(!sim);
        }
    }
}
