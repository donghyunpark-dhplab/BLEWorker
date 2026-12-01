//! Diagnostic log (ARCHITECTURE §9.4): daily rotating file in `<data dir>/logs/` (+ stderr in debug
//! builds) and a panic hook that writes the panic with a backtrace to that log.
//!
//! Log files are named `bleworker.<date>.log`.

use std::path::Path;
use std::sync::OnceLock;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::prelude::*;

/// Keeps the non-blocking log writer alive for the whole process.
static LOG_GUARD: OnceLock<WorkerGuard> = OnceLock::new();

/// Number of daily diagnostic log files kept.
const LOG_FILES_KEPT: usize = 14;
const FILE_PREFIX: &str = "bleworker";

pub fn init(log_dir: &Path) {
    let file_layer = match std::fs::create_dir_all(log_dir).and_then(|()| {
        RollingFileAppender::builder()
            .rotation(Rotation::DAILY)
            .filename_prefix(FILE_PREFIX)
            .filename_suffix("log")
            .max_log_files(LOG_FILES_KEPT)
            .build(log_dir)
            .map_err(std::io::Error::other)
    }) {
        Ok(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let _ = LOG_GUARD.set(guard);
            Some(
                tracing_subscriber::fmt::layer()
                    .with_writer(writer)
                    .with_ansi(false),
            )
        }
        Err(e) => {
            eprintln!("diagnostic log disabled ({}): {e}", log_dir.display());
            None
        }
    };
    let stderr_layer = cfg!(debug_assertions)
        .then(|| tracing_subscriber::fmt::layer().with_writer(std::io::stderr));

    // Our crates at DEBUG in debug builds; dependencies (winit, glutin, eframe via `log`) at INFO,
    // their DEBUG output is per-frame noise.
    let ours = if cfg!(debug_assertions) {
        LevelFilter::DEBUG
    } else {
        LevelFilter::INFO
    };
    let filter = Targets::new()
        .with_default(LevelFilter::INFO)
        .with_target("bleworker_egui", ours)
        .with_target("ble_core", ours)
        .with_target("panic", LevelFilter::ERROR);
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .try_init();

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        tracing::error!(target: "panic", "{info}\n{bt}");
        default_hook(info);
    }));
}
