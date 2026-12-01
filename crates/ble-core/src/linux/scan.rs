//! Scanning over BlueZ (ARCHITECTURE §3.3, docs/ARCHITECTURE.md §12.1), with the semantics of `win/scan.rs`:
//! reports go through a [`Batcher`] (100 ms) as `scan:batch`; start/stop log `system/info/scan`
//! and emit `scan:state`; restarting with other options does not announce `running:false` in
//! between; stopping flushes the pending batch and nothing is emitted after
//! `scan:state {running:false}`; an external stop emits `scan:state {running:false, error}`.
//!
//! BlueZ specifics: always `SetDiscoveryFilter{Transport:"le", DuplicateData:true}` +
//! `StartDiscovery` (the filter makes BlueZ report every RSSI change and non-discoverable
//! devices). BlueZ scans actively only, so `active:false` is `unsupported`; extended
//! advertising cannot be selected (the kernel receives it when the controller supports it), so
//! `extended` is ignored and said so in the start log entry.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use zbus::Variant;
use zbus::message::Sequence;

use crate::backend::BackendContext;
use crate::error::{CoreError, CoreResult};
use crate::events::{Batcher, CoreEvent};
use crate::packet_log::LogDraft;
use crate::types::{AdvReport, ErrorCode, LogDir, LogOp, ScanOptions, ScanStatePayload};

use super::adapter;
use super::bus::{ADAPTER_IFACE, BLUEZ, Bus, CALL_TIMEOUT, Target};
use super::error_map;

/// `scan:batch` period (ARCHITECTURE §3.3).
const BATCH_INTERVAL: Duration = Duration::from_millis(100);

/// When an external stop happened, relative to our `StartDiscovery` reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopAt {
    /// Caused by the signal received at this position (stale if before our StartDiscovery
    /// reply, e.g. the `Discovering:false` of the session we just replaced).
    After(Sequence),
    /// Not positional (adapter removed, bluetoothd gone, connection lost): always applies.
    Always,
}

struct Gate {
    /// False once we stop or an external stop was reported: no more reports.
    active: bool,
    /// Position of our `StartDiscovery` reply; `None` while starting.
    armed: Option<Sequence>,
    /// External stop seen while starting, applied (or dropped as stale) when armed.
    early_stop: Option<(StopAt, CoreError)>,
}

/// Shared between the scan session and the router (`bus.rs`).
pub(crate) struct ScanShared {
    pub(crate) adapter_path: String,
    ctx: BackendContext,
    batcher: Batcher<AdvReport>,
    /// Reports are only pushed while holding this and seeing `active`, so a stop (which clears
    /// `active` under it before the final flush) is never followed by another batch.
    gate: Mutex<Gate>,
}

impl ScanShared {
    fn new(ctx: &BackendContext, adapter_path: String) -> Self {
        let events = ctx.events.clone();
        Self {
            adapter_path,
            ctx: ctx.clone(),
            batcher: Batcher::spawn(BATCH_INTERVAL, move |items| {
                events.emit(CoreEvent::ScanBatch(items));
            }),
            gate: Mutex::new(Gate {
                active: true,
                armed: None,
                early_stop: None,
            }),
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.gate.lock().active
    }

    /// Router: reports for the batch.
    pub(crate) fn offer(&self, reports: Vec<AdvReport>) {
        let g = self.gate.lock();
        if g.active {
            self.batcher.extend(reports);
        }
    }

    /// Router: the scan stopped without us asking.
    pub(crate) fn external_stop(&self, at: StopAt, err: CoreError) {
        {
            let mut g = self.gate.lock();
            if !g.active {
                return;
            }
            match (g.armed, at) {
                (None, _) => {
                    // Starting: decide when the StartDiscovery reply is in. A non-positional
                    // stop is never replaced by a positional one.
                    if !matches!(g.early_stop, Some((StopAt::Always, _))) {
                        g.early_stop = Some((at, err));
                    }
                    return;
                }
                (Some(armed), StopAt::After(seen)) if seen <= armed => return,
                _ => {}
            }
            g.active = false;
        }
        self.report_stopped(&err);
    }

    /// Our StartDiscovery reply arrived at `at`. Returns an external stop that happened in the
    /// meantime (to apply after announcing the start).
    fn arm(&self, at: Sequence) -> Option<CoreError> {
        let mut g = self.gate.lock();
        g.armed = Some(at);
        match g.early_stop.take() {
            Some((StopAt::Always, e)) => Some(e),
            Some((StopAt::After(seen), e)) if seen > at => Some(e),
            _ => None,
        }
    }

    /// Apply an external stop now (see [`ScanShared::arm`]).
    fn stop_now(&self, err: &CoreError) {
        {
            let mut g = self.gate.lock();
            if !g.active {
                return;
            }
            g.active = false;
        }
        self.report_stopped(err);
    }

    /// Our own stop: no more reports (the caller flushes after StopDiscovery).
    fn deactivate(&self) {
        self.gate.lock().active = false;
    }

    /// External stop: deliver what was received, log, announce (as `win/scan.rs`).
    fn report_stopped(&self, err: &CoreError) {
        self.batcher.flush_now();
        tracing::warn!(error = %err, "scan stopped externally");
        self.ctx
            .log
            .log(LogDraft::system(LogDir::Info, LogOp::Scan).failed(err));
        self.ctx.events.emit(CoreEvent::ScanState(ScanStatePayload {
            running: false,
            error: Some(err.message.clone()),
        }));
    }
}

/// Scan-area state. The tokio mutex serializes start/stop.
pub(crate) struct ScanArea {
    ctx: BackendContext,
    bus: Arc<Bus>,
    session: tokio::sync::Mutex<Option<ScanSession>>,
}

struct ScanSession {
    options: ScanOptions,
    shared: Arc<ScanShared>,
    target: Target,
}

fn mode_text(options: ScanOptions) -> String {
    // `active:false` never gets here (unsupported).
    if options.extended {
        "active; extended advertising cannot be selected on BlueZ, it is received when the \
         controller supports it"
            .to_owned()
    } else {
        "active".to_owned()
    }
}

/// Call an `org.bluez.Adapter1` method with a deadline.
async fn adapter_call<B>(target: &Target, method: &str, body: &B) -> CoreResult<zbus::Message>
where
    B: serde::Serialize + zbus::DynamicType,
{
    let call = target.conn.call_method(
        Some(BLUEZ),
        target.path.as_str(),
        Some(ADAPTER_IFACE),
        method,
        body,
    );
    match tokio::time::timeout(CALL_TIMEOUT, call).await {
        Ok(r) => r.map_err(|e| error_map::from_zbus(&e, method)),
        Err(_) => Err(CoreError::timeout(format!(
            "{method} timed out after {} ms",
            CALL_TIMEOUT.as_millis()
        ))),
    }
}

fn le_filter() -> HashMap<&'static str, Variant<'static>> {
    HashMap::from([
        ("Transport", Variant::from("le")),
        ("DuplicateData", Variant::from(true)),
    ])
}

/// Our own StopDiscovery. Failures that only mean "not discovering any more" are expected
/// (adapter powered off, bluetoothd restarted); others are traced.
async fn stop_discovery(target: &Target) {
    match adapter_call(target, "StopDiscovery", &()).await {
        Ok(_) => {}
        Err(e)
            if matches!(e.code, ErrorCode::RadioOff | ErrorCode::AdapterUnavailable)
                || e.message.contains("No discovery started") =>
        {
            tracing::debug!(error = %e, "StopDiscovery: discovery already ended");
        }
        Err(e) => tracing::warn!(error = %e, "StopDiscovery failed"),
    }
}

impl ScanArea {
    pub(crate) fn new(ctx: &BackendContext, bus: Arc<Bus>) -> Self {
        Self {
            ctx: ctx.clone(),
            bus,
            session: tokio::sync::Mutex::new(None),
        }
    }

    fn log_error(&self, e: &CoreError, what: &str) {
        self.ctx.log.log(
            LogDraft::system(LogDir::Info, LogOp::Scan)
                .failed(e)
                .message(format!("{what}: {e}")),
        );
    }

    async fn teardown(&self, s: ScanSession) {
        s.shared.deactivate();
        self.bus.clear_scan(&s.shared);
        stop_discovery(&s.target).await;
        // Deliver what was received before the stop.
        s.shared.batcher.flush_now();
    }

    pub(crate) async fn start(&self, options: ScanOptions) -> CoreResult<()> {
        let mut guard = self.session.lock().await;
        if let Some(s) = guard.as_ref()
            && s.options == options
            && s.shared.is_active()
        {
            return Ok(());
        }
        if !options.active {
            // Checked before touching a running scan: it keeps running.
            let e = CoreError::unsupported(
                "passive scanning is not available on Linux: BlueZ always scans actively",
            );
            self.log_error(&e, "scan start failed");
            return Err(e);
        }
        // Restart with the new options (or replace a stopped session) without announcing
        // `running:false` in between.
        if let Some(old) = guard.take() {
            self.teardown(old).await;
        }
        match self.start_session(options).await {
            Ok((session, pending_stop)) => {
                let shared = session.shared.clone();
                *guard = Some(session);
                self.ctx.log.log(
                    LogDraft::system(LogDir::Info, LogOp::Scan)
                        .message(format!("scan started ({})", mode_text(options))),
                );
                self.ctx.events.emit(CoreEvent::ScanState(ScanStatePayload {
                    running: true,
                    error: None,
                }));
                if let Some(e) = pending_stop {
                    shared.stop_now(&e);
                }
                Ok(())
            }
            Err(e) => {
                self.log_error(&e, "scan start failed");
                Err(e)
            }
        }
    }

    async fn start_session(
        &self,
        options: ScanOptions,
    ) -> CoreResult<(ScanSession, Option<CoreError>)> {
        self.bus.wait_synced().await;
        let target = self.bus.scan_target()?;
        let shared = Arc::new(ScanShared::new(&self.ctx, target.path.clone()));
        // Registered before StartDiscovery so that the first adverts are not missed.
        self.bus.set_scan(shared.clone());
        let started = async {
            adapter_call(&target, "SetDiscoveryFilter", &le_filter()).await?;
            adapter_call(&target, "StartDiscovery", &()).await
        }
        .await;
        match started {
            Ok(reply) => {
                tracing::info!(
                    adapter = adapter::adapter_name(&target.path),
                    "discovery started"
                );
                let pending = shared.arm(reply.recv_position());
                Ok((
                    ScanSession {
                        options,
                        shared,
                        target,
                    },
                    pending,
                ))
            }
            Err(e) => {
                shared.deactivate();
                self.bus.clear_scan(&shared);
                // Drop our pre-set filter (BlueZ keeps it for this client otherwise).
                let empty: HashMap<&str, Variant<'_>> = HashMap::new();
                if let Err(e2) = adapter_call(&target, "SetDiscoveryFilter", &empty).await {
                    tracing::debug!(error = %e2, "clearing the discovery filter failed");
                }
                Err(e.context("starting discovery"))
            }
        }
    }

    /// Idempotent (no log entry or event when not running).
    pub(crate) async fn stop(&self) -> CoreResult<()> {
        let Some(session) = self.session.lock().await.take() else {
            return Ok(());
        };
        self.teardown(session).await;
        self.ctx
            .log
            .log(LogDraft::system(LogDir::Info, LogOp::Scan).message("scan stopped"));
        self.ctx.events.emit(CoreEvent::ScanState(ScanStatePayload {
            running: false,
            error: None,
        }));
        Ok(())
    }

    pub(crate) async fn is_running(&self) -> bool {
        self.session
            .lock()
            .await
            .as_ref()
            .is_some_and(|s| s.shared.is_active())
    }
}

impl Drop for ScanArea {
    fn drop(&mut self) {
        let Some(s) = self.session.get_mut().take() else {
            return;
        };
        s.shared.deactivate();
        self.bus.clear_scan(&s.shared);
        s.shared.batcher.flush_now();
        // Best effort; closing our bus connection also ends BlueZ's session for us.
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { stop_discovery(&s.target).await });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::events::CollectSink;
    use crate::packet_log::PacketLog;
    use crate::types::AddressType;

    #[derive(Default)]
    struct Log(parking_lot::Mutex<Vec<LogDraft>>);
    impl PacketLog for Log {
        fn log(&self, entry: LogDraft) {
            self.0.lock().push(entry);
        }
    }

    fn report() -> AdvReport {
        AdvReport {
            address: "AA:BB:CC:DD:EE:FF".into(),
            address_type: AddressType::Random,
            rssi: -60,
            tx_power: None,
            ts_ms: 1.0,
            adv_type: crate::types::AdvType::Unknown,
            connectable: false,
            local_name: None,
            service_uuids: vec![],
            manufacturer_data: vec![],
            service_data: vec![],
            sections: vec![],
        }
    }

    /// Only a connection hands out distinct receive positions, so positional stops are tested
    /// with the default position (equal to the "reply"), i.e. the stale case.
    #[tokio::test]
    async fn gate_orders_external_stops() {
        let sink = CollectSink::new();
        let log = Arc::new(Log::default());
        let ctx = BackendContext {
            events: sink.clone(),
            log: log.clone(),
        };
        let s = ScanShared::new(&ctx, "/org/bluez/hci0".into());
        // A positional stop while starting, at the same position as the reply: stale.
        s.external_stop(
            StopAt::After(Sequence::default()),
            CoreError::internal("old"),
        );
        assert!(s.arm(Sequence::default()).is_none());
        s.offer(vec![report()]);
        // Stale positional stop after arming: ignored.
        s.external_stop(
            StopAt::After(Sequence::default()),
            CoreError::internal("old"),
        );
        assert!(s.is_active());
        // Non-positional stop: applies, flushes first, then logs + announces.
        s.external_stop(
            StopAt::Always,
            CoreError::adapter_unavailable("scan stopped: gone"),
        );
        assert!(!s.is_active());
        s.offer(vec![report()]); // after the stop: dropped
        s.batcher.flush_now();
        let ev = sink.take();
        assert_eq!(ev.len(), 2, "{ev:?}");
        assert!(matches!(&ev[0], CoreEvent::ScanBatch(b) if b.len() == 1));
        assert!(matches!(
            &ev[1],
            CoreEvent::ScanState(ScanStatePayload { running: false, error: Some(m) })
                if m == "scan stopped: gone"
        ));
        let entries = log.0.lock();
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].ok);
        assert_eq!(entries[0].op, LogOp::Scan);
        assert_eq!(
            entries[0].message.as_deref(),
            Some("adapterUnavailable: scan stopped: gone")
        );
        // A second stop does nothing.
        drop(entries);
        s.external_stop(StopAt::Always, CoreError::internal("again"));
        assert!(sink.take().is_empty());
    }

    #[tokio::test]
    async fn early_non_positional_stop_applies_on_arm() {
        let sink = CollectSink::new();
        let ctx = BackendContext {
            events: sink.clone(),
            log: Arc::new(Log::default()),
        };
        let s = ScanShared::new(&ctx, "/org/bluez/hci0".into());
        s.external_stop(StopAt::Always, CoreError::adapter_unavailable("gone"));
        s.external_stop(StopAt::After(Sequence::default()), CoreError::internal("x"));
        assert!(s.is_active(), "not applied before the start is announced");
        let pending = s.arm(Sequence::default()).expect("pending stop");
        assert_eq!(pending.message, "gone");
        s.stop_now(&pending);
        assert!(!s.is_active());
    }

    #[test]
    fn mode_descriptions() {
        let o = |extended| ScanOptions {
            active: true,
            extended,
        };
        assert_eq!(mode_text(o(false)), "active");
        assert!(mode_text(o(true)).contains("cannot be selected"));
    }
}
