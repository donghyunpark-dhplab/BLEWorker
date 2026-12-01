//! Scanning (ARCHITECTURE §3.3).
//!
//! `BluetoothLEAdvertisementWatcher` (`ScanningMode`, `AllowExtendedAdvertisements`),
//! `Received` → `AdvReport` → `crate::events::Batcher` (100 ms) → `CoreEvent::ScanBatch`;
//! `Stopped` with error → `CoreEvent::ScanState { running:false, error }`.
//! Only start/stop go to the packet log (`system/info/scan`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEAdvertisementWatcherStatus, BluetoothLEAdvertisementWatcherStoppedEventArgs,
    BluetoothLEScanningMode,
};
use windows::Foundation::TypedEventHandler;

use crate::backend::BackendContext;
use crate::error::{CoreError, CoreResult};
use crate::events::{Batcher, CoreEvent};
use crate::packet_log::LogDraft;
use crate::types::{AdvReport, LogDir, LogOp, ScanOptions, ScanStatePayload};

use super::WinBackend;
use super::adapter::{require_adapter, require_radio_on};
use super::adv::{RawAdv, RssiTracker, build_report};
use super::util::{EventToken, bluetooth_error, buffer_to_vec, non_empty, opt_i16, ts_or_now};

/// `scan:batch` period (ARCHITECTURE §3.3).
const BATCH_INTERVAL: Duration = Duration::from_millis(100);

/// Scan-area state. The tokio mutex serializes start/stop.
pub(crate) struct ScanArea {
    session: tokio::sync::Mutex<Option<ScanSession>>,
}

struct ScanSession {
    options: ScanOptions,
    watcher: BluetoothLEAdvertisementWatcher,
    shared: Arc<ScanShared>,
    /// Received + Stopped registrations (dropped → removed).
    tokens: Vec<EventToken>,
}

/// Shared with the WinRT handlers.
struct ScanShared {
    /// False once we stop (or the OS aborts): late `Received` callbacks are ignored.
    active: AtomicBool,
    batcher: Batcher<AdvReport>,
    rssi: parking_lot::Mutex<RssiTracker>,
}

impl ScanArea {
    pub(crate) fn new(_ctx: &BackendContext) -> Self {
        Self {
            session: tokio::sync::Mutex::new(None),
        }
    }
}

impl Drop for ScanArea {
    fn drop(&mut self) {
        if let Some(s) = self.session.get_mut().take() {
            teardown(s);
        }
    }
}

/// Copy one received advertisement out of WinRT and assemble the contract report.
fn report_from_args(
    args: &BluetoothLEAdvertisementReceivedEventArgs,
    rssi: &parking_lot::Mutex<RssiTracker>,
) -> windows::core::Result<AdvReport> {
    let address = args.BluetoothAddress()?;
    let rssi = rssi
        .lock()
        .sanitize(address, args.RawSignalStrengthInDBm()?);
    let adv = args.Advertisement()?;
    let mut sections = Vec::new();
    for s in &adv.DataSections()? {
        sections.push((s.DataType()?, buffer_to_vec(&s.Data()?)?));
    }
    Ok(build_report(RawAdv {
        address,
        address_type: args.BluetoothAddressType().ok().map(|t| t.0),
        rssi,
        adv_type: args.AdvertisementType().ok().map(|t| t.0),
        connectable: args.IsConnectable().ok(),
        is_scan_response: args.IsScanResponse().ok(),
        ts_ms: ts_or_now(args.Timestamp().ok().map(|t| t.UniversalTime)),
        os_tx_power: opt_i16(args.TransmitPowerLevelInDBm()),
        os_local_name: non_empty(adv.LocalName()),
        sections,
    }))
}

/// Stop the watcher and drop its handlers. Returns nothing; failures are only traced (the
/// watcher may already be stopped/aborted).
fn teardown(s: ScanSession) {
    s.shared.active.store(false, Ordering::SeqCst);
    if let Err(e) = s.watcher.Stop() {
        tracing::debug!(error = %e, "watcher.Stop failed");
    }
    drop(s.tokens);
    // Deliver what was received before the stop.
    s.shared.batcher.flush_now();
}

fn mode_text(options: ScanOptions, extended_supported: bool) -> String {
    let mode = if options.active { "active" } else { "passive" };
    match (options.extended, extended_supported) {
        (false, _) => mode.to_owned(),
        (true, true) => format!("{mode}, extended"),
        (true, false) => format!(
            "{mode}; extended advertising not supported by this adapter, receiving legacy advertisements only"
        ),
    }
}

impl WinBackend {
    fn scan_log_error(&self, e: &CoreError, what: &str) {
        self.ctx.log.log(
            LogDraft::system(LogDir::Info, LogOp::Scan)
                .failed(e)
                .message(format!("{what}: {e}")),
        );
    }

    pub(crate) async fn scan_start_impl(&self, options: ScanOptions) -> CoreResult<()> {
        let mut guard = self.scan.session.lock().await;
        if let Some(s) = guard.as_ref()
            && s.options == options
            && s.shared.active.load(Ordering::SeqCst)
        {
            return Ok(());
        }
        // Restart with the new options (or replace an aborted session) without announcing
        // `running:false` in between.
        if let Some(old) = guard.take() {
            teardown(old);
        }
        match self.scan_start_session(options).await {
            Ok((session, text)) => {
                *guard = Some(session);
                self.ctx.log.log(
                    LogDraft::system(LogDir::Info, LogOp::Scan)
                        .message(format!("scan started ({text})")),
                );
                self.ctx.events.emit(CoreEvent::ScanState(ScanStatePayload {
                    running: true,
                    error: None,
                }));
                Ok(())
            }
            Err(e) => {
                self.scan_log_error(&e, "scan start failed");
                Err(e)
            }
        }
    }

    async fn scan_start_session(&self, options: ScanOptions) -> CoreResult<(ScanSession, String)> {
        let adapter = require_adapter().await?;
        require_radio_on(&adapter).await?;
        let ext_supported = adapter.IsExtendedAdvertisingSupported().unwrap_or(false);

        let watcher = BluetoothLEAdvertisementWatcher::new()?;
        watcher.SetScanningMode(if options.active {
            BluetoothLEScanningMode::Active
        } else {
            BluetoothLEScanningMode::Passive
        })?;
        let use_ext = options.extended && ext_supported;
        if use_ext {
            watcher.SetAllowExtendedAdvertisements(true)?;
        }
        // Scan parameters stay at the Windows defaults: `ScanParameters::LowLatency()`
        // (24H2+) and `SamplingInterval = 0` were measured on real hardware and did not
        // increase the report rate.

        let events = self.ctx.events.clone();
        let shared = Arc::new(ScanShared {
            active: AtomicBool::new(true),
            batcher: Batcher::spawn(BATCH_INTERVAL, move |items| {
                events.emit(CoreEvent::ScanBatch(items));
            }),
            rssi: parking_lot::Mutex::new(RssiTracker::default()),
        });
        let mut tokens = Vec::new();

        let sh = shared.clone();
        let received = watcher.Received(&TypedEventHandler::<
            BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementReceivedEventArgs,
        >::new(move |_, args| {
            if !sh.active.load(Ordering::Relaxed) {
                return Ok(());
            }
            if let Some(args) = args.as_ref() {
                match report_from_args(args, &sh.rssi) {
                    Ok(r) => sh.batcher.push(r),
                    Err(e) => tracing::trace!(error = %e, "skipping unreadable advertisement"),
                }
            }
            Ok(())
        }))?;
        let w = watcher.clone();
        tokens.push(EventToken::new("Watcher.Received", move || {
            w.RemoveReceived(received)
        }));

        let sh = shared.clone();
        let events = self.ctx.events.clone();
        let log = self.ctx.log.clone();
        let stopped = watcher.Stopped(&TypedEventHandler::<
            BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementWatcherStoppedEventArgs,
        >::new(move |_, args| {
            // Our own Stop() clears `active` first, so only external stops get here.
            if !sh.active.swap(false, Ordering::SeqCst) {
                return Ok(());
            }
            sh.batcher.flush_now();
            let code = args
                .as_ref()
                .and_then(|a| a.Error().ok())
                .map(|e| e.0)
                .unwrap_or(0);
            let err = bluetooth_error(code, "scan stopped");
            if let Some(e) = &err {
                log.log(LogDraft::system(LogDir::Info, LogOp::Scan).failed(e));
            } else {
                log.log(
                    LogDraft::system(LogDir::Info, LogOp::Scan)
                        .message("scan stopped by the system"),
                );
            }
            events.emit(CoreEvent::ScanState(ScanStatePayload {
                running: false,
                error: err.map(|e| e.message),
            }));
            Ok(())
        }))?;
        let w = watcher.clone();
        tokens.push(EventToken::new("Watcher.Stopped", move || {
            w.RemoveStopped(stopped)
        }));

        let session = ScanSession {
            options,
            watcher,
            shared,
            tokens,
        };
        if let Err(e) = session.watcher.Start() {
            teardown(session);
            return Err(CoreError::from(e).context("starting the advertisement watcher"));
        }
        if session.watcher.Status().ok() == Some(BluetoothLEAdvertisementWatcherStatus::Aborted) {
            teardown(session);
            return Err(CoreError::radio_off(
                "advertisement watcher aborted (is Bluetooth on?)",
            ));
        }
        Ok((session, mode_text(options, ext_supported)))
    }

    pub(crate) async fn scan_stop_impl(&self) -> CoreResult<()> {
        let Some(session) = self.scan.session.lock().await.take() else {
            return Ok(());
        };
        teardown(session);
        self.ctx
            .log
            .log(LogDraft::system(LogDir::Info, LogOp::Scan).message("scan stopped"));
        self.ctx.events.emit(CoreEvent::ScanState(ScanStatePayload {
            running: false,
            error: None,
        }));
        Ok(())
    }

    pub(crate) async fn scan_is_running_impl(&self) -> CoreResult<bool> {
        Ok(self
            .scan
            .session
            .lock()
            .await
            .as_ref()
            .is_some_and(|s| s.shared.active.load(Ordering::SeqCst)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_descriptions() {
        let o = |active, extended| ScanOptions { active, extended };
        assert_eq!(mode_text(o(true, false), false), "active");
        assert_eq!(mode_text(o(false, true), true), "passive, extended");
        assert!(mode_text(o(true, true), false).contains("not supported"));
    }
}
