//! Real-hardware test of the BlueZ backend (Linux). Receives advertisements only: never
//! connects, pairs or writes, and does not change any adapter setting.
//!
//! Run with a powered adapter:
//! `BLEWORKER_BLUEZ_TEST=1 [BLEWORKER_ADAPTER=hci1] cargo test -p ble-core --test bluez -- --ignored --nocapture`
#![cfg(target_os = "linux")]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ble_core::backend::{BackendContext, BleBackend};
use ble_core::events::{CoreEvent, EventSink};
use ble_core::linux::LinuxBackend;
use ble_core::packet_log::{LogDraft, PacketLog};
use ble_core::types::{ErrorCode, LogOp, ScanOptions, ScanStatePayload};

#[derive(Default)]
struct Sink(Mutex<Vec<(Instant, CoreEvent)>>);

impl EventSink for Sink {
    fn emit(&self, ev: CoreEvent) {
        self.0.lock().unwrap().push((Instant::now(), ev));
    }
}

#[derive(Default)]
struct Log(Mutex<Vec<LogDraft>>);

impl PacketLog for Log {
    fn log(&self, entry: LogDraft) {
        self.0.lock().unwrap().push(entry);
    }
}

fn enabled() -> bool {
    if std::env::var("BLEWORKER_BLUEZ_TEST").as_deref() == Ok("1") {
        return true;
    }
    eprintln!("skipped: set BLEWORKER_BLUEZ_TEST=1 to run against a real adapter");
    false
}

fn reports(sink: &Sink) -> Vec<ble_core::types::AdvReport> {
    sink.0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(_, e)| match e {
            CoreEvent::ScanBatch(b) => Some(b.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn scan_states(sink: &Sink) -> Vec<ScanStatePayload> {
    sink.0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(_, e)| match e {
            CoreEvent::ScanState(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a powered Bluetooth adapter and BLEWORKER_BLUEZ_TEST=1"]
async fn adapter_scan_stop() {
    if !enabled() {
        return;
    }
    let sink = Arc::new(Sink::default());
    let log = Arc::new(Log::default());
    let backend = LinuxBackend::new(BackendContext {
        events: sink.clone(),
        log: log.clone(),
    });
    assert_eq!(backend.name(), "bluez");

    let info = backend.adapter_info().await.expect("adapter_info");
    eprintln!(
        "adapter: name={:?} radio_on={} central={} peripheral={} extended={}",
        info.name,
        info.radio_on,
        info.central_supported,
        info.peripheral_supported,
        info.extended_advertising_supported
    );
    assert!(info.available, "no adapter: {info:?}");
    assert!(info.radio_on, "adapter powered off: {info:?}");
    assert!(info.address.is_some());

    // Passive scans are not available on BlueZ.
    let e = backend
        .scan_start(ScanOptions {
            active: false,
            extended: false,
        })
        .await
        .expect_err("passive scan must fail");
    assert_eq!(e.code, ErrorCode::Unsupported);
    assert!(!backend.scan_is_running().await.unwrap());

    let active = ScanOptions {
        active: true,
        extended: false,
    };
    let t0 = Instant::now();
    backend.scan_start(active).await.expect("scan_start");
    backend.scan_start(active).await.expect("idempotent start");
    assert!(backend.scan_is_running().await.unwrap());

    // Up to 15 s for the first report, then a few more seconds to measure.
    let deadline = t0 + Duration::from_secs(15);
    while reports(&sink).is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let first = t0.elapsed();
    assert!(!reports(&sink).is_empty(), "no advertisement within 15 s");
    tokio::time::sleep(Duration::from_secs(5)).await;

    // Restart with other options: no `running:false` in between.
    backend
        .scan_start(ScanOptions {
            active: true,
            extended: true,
        })
        .await
        .expect("restart");
    tokio::time::sleep(Duration::from_secs(5)).await;
    let elapsed = t0.elapsed();

    backend.scan_stop().await.expect("scan_stop");
    let stopped_at = Instant::now();
    backend.scan_stop().await.expect("idempotent stop");
    assert!(!backend.scan_is_running().await.unwrap());
    tokio::time::sleep(Duration::from_millis(800)).await;

    let all = reports(&sink);
    let devices: HashSet<&str> = all.iter().map(|r| r.address.as_str()).collect();
    eprintln!(
        "first report after {:.1} s; {} reports from {} devices in {:.1} s ({:.1} reports/s)",
        first.as_secs_f64(),
        all.len(),
        devices.len(),
        elapsed.as_secs_f64(),
        all.len() as f64 / elapsed.as_secs_f64()
    );
    for r in &all {
        assert!(r.rssi < 0 && r.rssi > -128, "bad RSSI {}", r.rssi);
        assert!(r.ts_ms > 1.6e12);
    }

    // Nothing after the stop.
    let late = sink
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, e)| *t > stopped_at && matches!(e, CoreEvent::ScanBatch(_)))
        .count();
    assert_eq!(late, 0, "scan:batch after scan_stop");

    let states = scan_states(&sink);
    assert_eq!(
        states,
        vec![
            ScanStatePayload {
                running: true,
                error: None
            },
            ScanStatePayload {
                running: true,
                error: None
            },
            ScanStatePayload {
                running: false,
                error: None
            },
        ],
        "scan:state sequence"
    );

    // The guard must not live across the `shutdown().await` below.
    let scan: Vec<(bool, String)> = log
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|d| d.op == LogOp::Scan)
        .map(|d| (d.ok, d.message.clone().unwrap_or_default()))
        .collect();
    assert_eq!(scan.len(), 4, "{scan:?}");
    assert!(!scan[0].0 && scan[0].1.contains("unsupported"));
    assert_eq!(scan[1], (true, "scan started (active)".to_owned()));
    assert!(scan[2].0 && scan[2].1.starts_with("scan started (active; extended"));
    assert_eq!(scan[3], (true, "scan stopped".to_owned()));

    backend.shutdown().await;
}
