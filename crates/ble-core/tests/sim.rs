//! Integration tests of the simulated backend through the `BleCore` facade (paused tokio
//! time: fast and deterministic).
#![cfg(feature = "sim")]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ble_core::BleCore;
use ble_core::events::{CoreEvent, EventSink};
use ble_core::sim::{SimBackend, SimOptions};
use ble_core::types::{
    AdvReport, AdvType, BeaconConfig, ConnectOptions, ConnectionInfo, ConnectionState, ErrorCode,
    GattCharacteristic, GattService, LogDir, LogEntry, LogFilter, LogOp, LogOrigin, MacroDef,
    MacroRunState, PeripheralProfile, ScanOptions, SubscribeMode,
};

/// Public-address connectable device ("NUS Dev Board").
const NUS: &str = "00:00:5E:00:53:01";
/// Address that is not in the catalog.
const UNKNOWN: &str = "11:22:33:44:55:66";
/// Non-connectable iBeacon.
const BEACON: &str = "C2:00:5B:3A:77:10";

const DEVICE_NAME: &str = "00002a00-0000-1000-8000-00805f9b34fb";
const UART_RX: &str = "7e2a0002-5c3b-4f7e-9b1a-0d4c3e2f1a00";
const UART_TX: &str = "7e2a0003-5c3b-4f7e-9b1a-0d4c3e2f1a00";
const ENVIRONMENT: &str = "7e2a0004-5c3b-4f7e-9b1a-0d4c3e2f1a00";
const SECURE: &str = "7e2a0005-5c3b-4f7e-9b1a-0d4c3e2f1a00";
const CCCD: &str = "00002902-0000-1000-8000-00805f9b34fb";

#[derive(Default)]
struct Sink(Mutex<Vec<CoreEvent>>);

impl EventSink for Sink {
    fn emit(&self, ev: CoreEvent) {
        self.0.lock().unwrap().push(ev);
    }
}

impl Sink {
    fn take(&self) -> Vec<CoreEvent> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

struct Fixture {
    core: Arc<BleCore>,
    sink: Arc<Sink>,
    dir: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        Self::with_seed(name, 42)
    }

    fn with_seed(name: &str, seed: u64) -> Self {
        Self::with_options(
            name,
            SimOptions {
                seed: Some(seed),
                ..SimOptions::default()
            },
        )
    }

    fn with_options(name: &str, options: SimOptions) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "ble-core-sim-{name}-{:?}-{}",
            options.seed,
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sink = Arc::new(Sink::default());
        let core = BleCore::with_backend(dir.clone(), sink.clone(), move |ctx| {
            Arc::new(SimBackend::with_options(ctx, options))
        });
        Self { core, sink, dir }
    }

    /// Events so far (log batches flushed first).
    fn take(&self) -> Vec<CoreEvent> {
        self.core.logbook().flush();
        self.sink.take()
    }

    async fn finish(self) {
        self.core.shutdown().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn sleep_ms(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

fn logs(events: &[CoreEvent]) -> Vec<LogEntry> {
    events
        .iter()
        .filter_map(|e| match e {
            CoreEvent::LogBatch(v) => Some(v.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn batches(events: &[CoreEvent]) -> Vec<Vec<AdvReport>> {
    events
        .iter()
        .filter_map(|e| match e {
            CoreEvent::ScanBatch(v) => Some(v.clone()),
            _ => None,
        })
        .collect()
}

fn conn_events(events: &[CoreEvent], addr: &str) -> Vec<ConnectionInfo> {
    events
        .iter()
        .filter_map(|e| match e {
            CoreEvent::CentralConnection(i) if i.address == addr => Some(i.clone()),
            _ => None,
        })
        .collect()
}

fn find<'a>(services: &'a [GattService], uuid: &str) -> &'a GattCharacteristic {
    services
        .iter()
        .flat_map(|s| &s.characteristics)
        .find(|c| c.uuid == uuid)
        .unwrap_or_else(|| panic!("characteristic {uuid} missing"))
}

fn entries(logs: &[LogEntry], op: LogOp) -> Vec<&LogEntry> {
    logs.iter().filter(|e| e.op == op).collect()
}

fn no_peripheral() -> SimOptions {
    SimOptions {
        seed: Some(42),
        no_peripheral: true,
        ..SimOptions::default()
    }
}

async fn connected(f: &Fixture, addr: &str) -> Vec<GattService> {
    let info = f
        .core
        .central_connect(addr.into(), None)
        .await
        .expect("connect");
    info.services.expect("discovered on connect")
}

#[tokio::test(start_paused = true)]
async fn adapter_info() {
    let f = Fixture::new("adapter");
    assert_eq!(f.core.backend().name(), "sim");
    let a = f.core.adapter_info().await.unwrap();
    assert!(a.available && a.radio_on && a.central_supported);
    assert!(a.extended_advertising_supported);
    assert!(
        a.peripheral_supported,
        "peripheral role simulated by default"
    );
    assert_eq!(a.name.as_deref(), Some("Simulated adapter"));
    assert!(a.address.is_some());
    f.finish().await;

    let f = Fixture::with_options("adapter-nop", no_peripheral());
    let a = f.core.adapter_info().await.unwrap();
    assert!(a.available && !a.peripheral_supported);
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn scan_batches_then_stop() {
    let f = Fixture::new("scan");
    let opts = ScanOptions {
        active: true,
        extended: true,
    };
    assert!(!f.core.scan_is_running().await.unwrap());
    f.core.scan_start(opts).await.unwrap();
    assert!(f.core.scan_is_running().await.unwrap());
    // Same options again: no restart, no new log entry.
    f.core.scan_start(opts).await.unwrap();
    sleep_ms(3000).await;
    f.core.scan_stop().await.unwrap();
    assert!(!f.core.scan_is_running().await.unwrap());
    let ev = f.take();

    let first = ev
        .iter()
        .position(|e| matches!(e, CoreEvent::ScanState(s) if s.running))
        .expect("scan:state running");
    let last = ev
        .iter()
        .rposition(|e| matches!(e, CoreEvent::ScanState(s) if !s.running && s.error.is_none()))
        .expect("scan:state stopped");
    assert!(first < last);
    // Every batch lies between the two states.
    for (i, e) in ev.iter().enumerate() {
        if matches!(e, CoreEvent::ScanBatch(_)) {
            assert!(first < i && i < last, "batch outside the scan");
        }
    }
    let b = batches(&ev);
    // ~100 ms batching: about 30 batches in 3 s, never empty.
    assert!((20..=40).contains(&b.len()), "{} batches", b.len());
    assert!(b.iter().all(|x| !x.is_empty()));
    let reports: Vec<_> = b.into_iter().flatten().collect();
    let distinct: BTreeSet<_> = reports.iter().map(|r| r.address.clone()).collect();
    assert!(distinct.len() >= 12, "{} devices", distinct.len());
    assert!(reports.iter().any(|r| r.adv_type == AdvType::ScanResponse));
    assert!(reports.iter().any(|r| r.adv_type == AdvType::Extended));
    assert!(reports.iter().all(|r| (-110..=-15).contains(&r.rssi)));
    assert!(
        reports
            .iter()
            .filter(|r| r.adv_type != AdvType::ScanResponse)
            .all(|r| !r.sections.is_empty())
    );
    // Decoded fields come from the sections.
    let nus = reports
        .iter()
        .find(|r| r.address == NUS && r.adv_type == AdvType::ConnectableUndirected)
        .expect("NUS advert");
    assert_eq!(nus.local_name.as_deref(), Some("NUS"));
    assert_eq!(nus.tx_power, Some(-11));
    assert_eq!(
        nus.service_uuids,
        vec!["6e400001-b5a3-f393-e0a9-e50e24dcca9e"]
    );
    // RSSI moves.
    let rssi: BTreeSet<_> = reports
        .iter()
        .filter(|r| r.address == NUS)
        .map(|r| r.rssi)
        .collect();
    assert!(rssi.len() > 3);

    let scan_logs: Vec<_> = logs(&ev)
        .into_iter()
        .filter(|e| e.op == LogOp::Scan)
        .map(|e| e.message.unwrap_or_default())
        .collect();
    assert_eq!(
        scan_logs,
        ["scan started (active, extended)", "scan stopped"]
    );

    // Nothing after the stop; stopping again is a silent no-op.
    sleep_ms(1000).await;
    f.core.scan_stop().await.unwrap();
    let after = f.take();
    assert!(
        after
            .iter()
            .all(|e| !matches!(e, CoreEvent::ScanBatch(_) | CoreEvent::ScanState(_)))
    );
    assert!(logs(&after).is_empty());
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn passive_legacy_scan_and_restart() {
    let f = Fixture::new("passive");
    f.core
        .scan_start(ScanOptions {
            active: false,
            extended: false,
        })
        .await
        .unwrap();
    sleep_ms(2000).await;
    let ev = f.take();
    let reports: Vec<_> = batches(&ev).into_iter().flatten().collect();
    assert!(!reports.is_empty());
    assert!(reports.iter().all(|r| r.adv_type != AdvType::ScanResponse));
    assert!(reports.iter().all(|r| r.adv_type != AdvType::Extended));

    // Restart with other options: no running:false in between.
    f.core
        .scan_start(ScanOptions {
            active: true,
            extended: false,
        })
        .await
        .unwrap();
    sleep_ms(1000).await;
    let ev = f.take();
    assert!(
        ev.iter()
            .all(|e| !matches!(e, CoreEvent::ScanState(s) if !s.running))
    );
    let msgs: Vec<_> = logs(&ev)
        .into_iter()
        .filter_map(|e| (e.op == LogOp::Scan).then_some(e.message))
        .flatten()
        .collect();
    assert_eq!(msgs, ["scan started (active)"]);
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn connect_events_in_winrt_order() {
    let f = Fixture::new("connect");
    let info = f.core.central_connect(NUS.into(), None).await.unwrap();
    assert_eq!(info.state, ConnectionState::Connected);
    assert_eq!(info.name.as_deref(), Some("NUS Dev Board"));
    assert_eq!(info.mtu, Some(23));
    assert!(info.services.is_some());
    sleep_ms(1000).await; // MTU exchange
    // Already connected: the current info, no new events or log entries.
    let again = f.core.central_connect(NUS.into(), None).await.unwrap();
    assert_eq!(again.state, ConnectionState::Connected);
    let list = f.core.central_connections().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].address, NUS);

    let ev = f.take();
    let c = conn_events(&ev, NUS);
    assert_eq!(c[0].state, ConnectionState::Connecting);
    assert_eq!(c[0].name, None);
    assert_eq!(c[1].state, ConnectionState::Connected);
    assert!(c[1].services.is_some());
    assert!(c[1..].iter().all(|i| i.state == ConnectionState::Connected));
    let log = logs(&ev);
    let connect = entries(&log, LogOp::Connect);
    assert_eq!(connect.len(), 2);
    assert_eq!(connect[0].dir, LogDir::Tx);
    assert_eq!(connect[0].message.as_deref(), Some("connect + discover"));
    assert_eq!(connect[1].dir, LogDir::Info);
    assert!(connect[1].ok && connect[1].duration_ms.is_some());
    assert!(
        connect[1]
            .message
            .as_deref()
            .unwrap()
            .starts_with("connected, MTU 23, ")
    );
    // MTU update (if this device negotiates a larger MTU) is logged and emitted.
    let mtu = entries(&log, LogOp::Mtu);
    assert_eq!(mtu.len() + 2, c.len());
    if let Some(m) = mtu.first() {
        let last = c.last().unwrap();
        assert_eq!(m.message, Some(format!("MTU {}", last.mtu.unwrap())));
    }

    f.core.central_disconnect(NUS.into()).await.unwrap();
    let ev = f.take();
    let c = conn_events(&ev, NUS);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].state, ConnectionState::Disconnected);
    assert_eq!(c[0].mtu, None);
    assert_eq!(c[0].services, None);
    let log = logs(&ev);
    let d = entries(&log, LogOp::Disconnect);
    assert_eq!(d.len(), 2);
    assert_eq!((d[0].dir, d[1].dir), (LogDir::Tx, LogDir::Info));
    assert_eq!(d[1].message.as_deref(), Some("disconnected"));
    assert!(f.core.central_connections().await.unwrap().is_empty());
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn discover_read_write_and_log_entries() {
    let f = Fixture::new("rw");
    let info = f
        .core
        .central_connect(
            NUS.into(),
            Some(ConnectOptions {
                timeout_ms: None,
                discover: Some(false),
            }),
        )
        .await
        .unwrap();
    assert!(info.services.is_none());
    // Handles are only known after discovery (like WinRT).
    let e = f.core.central_read(NUS.into(), 2).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);

    let services = f.core.central_discover(NUS.into(), false).await.unwrap();
    assert!(services.len() >= 5);
    let rx = find(&services, UART_RX);
    assert!(rx.user_description.is_some());
    let name = find(&services, DEVICE_NAME).handle;
    let v = f.core.central_read(NUS.into(), name).await.unwrap();
    assert_eq!(v, "4E55532044657620426F617264"); // "NUS Dev Board"
    f.core
        .central_write(NUS.into(), rx.handle, "0102".into(), true)
        .await
        .unwrap();
    f.core
        .central_write(NUS.into(), rx.handle, "03".into(), false)
        .await
        .unwrap();
    // Write to a read-only characteristic: ATT Write Not Permitted.
    let e = f
        .core
        .central_write(NUS.into(), name, "00".into(), true)
        .await
        .unwrap_err();
    assert_eq!(
        (e.code, e.protocol_error),
        (ErrorCode::GattError, Some(0x03))
    );

    let ev = f.take();
    let c = conn_events(&ev, NUS);
    assert!(c.iter().any(|i| i.services.is_some()), "discover emits");
    let log = logs(&ev);
    let disc = entries(&log, LogOp::Discover);
    assert_eq!(disc[0].message.as_deref(), Some("uncached"));
    assert!(disc[1].message.as_deref().unwrap().ends_with(" chars"));

    let reads = entries(&log, LogOp::Read);
    // Failed read before discovery: tx + error entry.
    assert_eq!(reads[0].handle, Some(2));
    assert_eq!(reads[1].dir, LogDir::Error);
    assert!(!reads[1].ok);
    assert!(
        reads[1]
            .message
            .as_deref()
            .unwrap()
            .starts_with("notFound: ")
    );
    let (tx, rx_e) = (reads[2], reads[3]);
    assert_eq!(tx.dir, LogDir::Tx);
    assert_eq!(tx.char_uuid.as_deref(), Some(DEVICE_NAME));
    assert_eq!(
        tx.service_uuid.as_deref(),
        Some("00001800-0000-1000-8000-00805f9b34fb")
    );
    assert_eq!(tx.handle, Some(name));
    assert_eq!(rx_e.dir, LogDir::Rx);
    assert_eq!(rx_e.value.as_deref(), Some("4E55532044657620426F617264"));
    assert!(rx_e.duration_ms.is_some() && rx_e.ok);

    let w = entries(&log, LogOp::Write);
    assert_eq!(w[0].dir, LogDir::Tx);
    assert_eq!(w[0].value.as_deref(), Some("0102"));
    assert_eq!(w[1].dir, LogDir::Info);
    assert!(w[1].ok && w[1].duration_ms.is_some());
    assert_eq!(w[3].dir, LogDir::Error);
    assert!(!w[3].ok);
    let wn = entries(&log, LogOp::WriteNoRsp);
    assert_eq!(wn.len(), 2);
    assert_eq!(wn[0].value.as_deref(), Some("03"));
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn notifications_reach_log_and_hub() {
    let f = Fixture::new("notify");
    let mut hub = f.core.backend().subscribe_notifications();
    let services = connected(&f, NUS).await;
    let env = find(&services, ENVIRONMENT).clone();
    let tx = find(&services, UART_TX).handle;
    let rx = find(&services, UART_RX).handle;

    f.core
        .central_subscribe(NUS.into(), env.handle, SubscribeMode::Notify)
        .await
        .unwrap();
    sleep_ms(2100).await; // 500 ms period
    // The CCCD reflects the subscription.
    let cccd = env.descriptors.iter().find(|d| d.uuid == CCCD).unwrap();
    let v = f
        .core
        .central_read_descriptor(NUS.into(), env.handle, cccd.handle)
        .await
        .unwrap();
    assert_eq!(v, "0100");
    f.core
        .central_subscribe(NUS.into(), env.handle, SubscribeMode::Indicate)
        .await
        .unwrap();
    sleep_ms(1100).await;
    f.core
        .central_subscribe(NUS.into(), env.handle, SubscribeMode::None)
        .await
        .unwrap();
    // UART echo.
    f.core
        .central_subscribe(NUS.into(), tx, SubscribeMode::Notify)
        .await
        .unwrap();
    f.core
        .central_write(NUS.into(), rx, "48656C6C6F".into(), true)
        .await
        .unwrap();
    sleep_ms(200).await;

    let ev = f.take();
    let log = logs(&ev);
    let notify: Vec<_> = log
        .iter()
        .filter(|e| e.op == LogOp::Notify && e.handle == Some(env.handle))
        .collect();
    assert!(
        (3..=5).contains(&notify.len()),
        "{} notifications",
        notify.len()
    );
    for n in &notify {
        assert_eq!(n.dir, LogDir::Rx);
        assert_eq!(n.char_uuid.as_deref(), Some(ENVIRONMENT));
        assert_eq!(n.address.as_deref(), Some(NUS));
        assert_eq!(n.value.as_ref().map(String::len), Some(16)); // 8 bytes
    }
    let ind = entries(&log, LogOp::Indicate);
    assert!(!ind.is_empty());
    let echo: Vec<_> = log
        .iter()
        .filter(|e| e.op == LogOp::Notify && e.handle == Some(tx))
        .collect();
    assert_eq!(echo.len(), 1);
    assert_eq!(echo[0].value.as_deref(), Some("48656C6C6F"));
    let subs = entries(&log, LogOp::Subscribe);
    assert_eq!(subs[0].message.as_deref(), Some("notify"));
    assert_eq!(subs[1].dir, LogDir::Info);

    // The hub saw the same values.
    let mut got = Vec::new();
    while let Ok(n) = hub.try_recv() {
        got.push(n);
    }
    let hub_env = got.iter().filter(|n| n.handle == env.handle).count();
    assert_eq!(hub_env, notify.len() + ind.len());
    assert!(got.iter().any(|n| n.is_indication));
    assert!(
        got.iter()
            .any(|n| n.handle == tx && n.value == b"Hello" && n.char_uuid == UART_TX)
    );

    // Unsubscribed: no more environment values; disconnected: nothing at all.
    sleep_ms(1500).await;
    let ev = f.take();
    assert!(
        logs(&ev)
            .iter()
            .all(|e| !(e.op == LogOp::Notify && e.handle == Some(env.handle)))
    );
    f.core
        .central_write(NUS.into(), rx, "AA01".into(), true)
        .await
        .unwrap(); // 100 Hz stream on TX
    sleep_ms(500).await;
    let ev = f.take();
    let streamed = logs(&ev)
        .iter()
        .filter(|e| e.op == LogOp::Notify && e.handle == Some(tx))
        .count();
    assert!((40..=60).contains(&streamed), "{streamed} stream values");
    f.core.central_disconnect(NUS.into()).await.unwrap();
    f.take();
    sleep_ms(1000).await;
    let ev = f.take();
    assert!(logs(&ev).iter().all(|e| e.op != LogOp::Notify));
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn error_codes_match_winrt() {
    let f = Fixture::new("errors");
    // Not connected.
    let e = f.core.central_read(NUS.into(), 3).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::NotConnected);
    let e = f.core.central_disconnect(NUS.into()).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::NotConnected);
    let e = f.core.central_discover(NUS.into(), true).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::NotConnected);
    // Unknown device: notFound, and its `connecting` is answered with `disconnected`.
    let e = f
        .core
        .central_connect(UNKNOWN.into(), None)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    // Not connectable.
    let e = f
        .core
        .central_connect(BEACON.into(), None)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotConnected);
    // Timeout.
    let e = f
        .core
        .central_connect(
            NUS.into(),
            Some(ConnectOptions {
                timeout_ms: Some(50),
                discover: None,
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Timeout);
    let ev = f.take();
    for a in [UNKNOWN, BEACON, NUS] {
        let states: Vec<_> = conn_events(&ev, a).iter().map(|i| i.state).collect();
        assert_eq!(
            states,
            [ConnectionState::Connecting, ConnectionState::Disconnected],
            "{a}"
        );
    }
    let log = logs(&ev);
    assert!(
        log.iter()
            .filter(|e| e.dir == LogDir::Error)
            .all(|e| !e.ok && e.message.is_some())
    );
    assert_eq!(log.iter().filter(|e| e.dir == LogDir::Error).count(), 6);

    let services = connected(&f, NUS).await;
    let name = find(&services, DEVICE_NAME).clone();
    let env = find(&services, ENVIRONMENT).clone();
    let rx = find(&services, UART_RX).handle;
    let e = f.core.central_read(NUS.into(), 0xFFF0).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    let e = f
        .core
        .central_subscribe(NUS.into(), name.handle, SubscribeMode::Notify)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let e = f.core.central_read(NUS.into(), rx).await.unwrap_err();
    assert_eq!(
        (e.code, e.protocol_error),
        (ErrorCode::GattError, Some(0x02))
    );
    // Descriptor of another characteristic / unknown descriptor.
    let cccd = env.descriptors[0].handle;
    let e = f
        .core
        .central_read_descriptor(NUS.into(), name.handle, cccd)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    let e = f
        .core
        .central_read_descriptor(NUS.into(), env.handle, 0xFFF0)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    // Bad CCCD value.
    let e = f
        .core
        .central_write_descriptor(NUS.into(), env.handle, cccd, "0300".into())
        .await
        .unwrap_err();
    assert_eq!(
        (e.code, e.protocol_error),
        (ErrorCode::GattError, Some(0xFD))
    );
    // Write without response larger than MTU-3 (MTU is 23 right after connecting).
    let big = "00".repeat(30);
    let e = f
        .core
        .central_write(NUS.into(), rx, big, false)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn pairing_unlocks_secure_characteristic() {
    let f = Fixture::new("pair");
    let services = connected(&f, NUS).await;
    let secure = find(&services, SECURE).handle;
    let e = f.core.central_read(NUS.into(), secure).await.unwrap_err();
    assert_eq!(
        (e.code, e.protocol_error),
        (ErrorCode::GattError, Some(0x05))
    );
    sleep_ms(1000).await; // MTU exchange done
    f.take();

    f.core
        .central_pair(NUS.into(), Some("123456".into()))
        .await
        .unwrap();
    assert_eq!(
        f.core.central_read(NUS.into(), secure).await.unwrap(),
        "01003C00"
    );
    f.core.central_pair(NUS.into(), None).await.unwrap(); // already paired
    let ev = f.take();
    let c = conn_events(&ev, NUS);
    assert_eq!(c.len(), 1);
    assert!(c[0].paired);
    let log = logs(&ev);
    let p: Vec<_> = entries(&log, LogOp::Pair)
        .into_iter()
        .filter(|e| e.dir != LogDir::Info || e.duration_ms.is_some())
        .collect();
    assert_eq!(p[0].message.as_deref(), Some("pair (with PIN)"));
    assert_eq!(p[1].message.as_deref(), Some("paired"));
    assert_eq!(p[3].message.as_deref(), Some("already paired"));
    assert!(
        log.iter()
            .all(|e| !e.message.as_deref().unwrap_or("").contains("123456"))
    );

    // The bond survives a reconnect.
    f.core.central_disconnect(NUS.into()).await.unwrap();
    let info = f.core.central_connect(NUS.into(), None).await.unwrap();
    assert!(info.paired);
    f.core.central_unpair(NUS.into()).await.unwrap();
    let e = f.core.central_read(NUS.into(), secure).await.unwrap_err();
    assert_eq!(e.protocol_error, Some(0x05));
    let e = f.core.central_pair(UNKNOWN.into(), None).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    let e = f.core.central_pair(BEACON.into(), None).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Unsupported);
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn disconnect_cancels_a_pending_connect() {
    let f = Fixture::new("cancel");
    let core = f.core.clone();
    let pending = tokio::spawn(async move { core.central_connect(NUS.into(), None).await });
    sleep_ms(100).await;
    // A second connect while the first is in progress: busy.
    let e = f.core.central_connect(NUS.into(), None).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy);
    f.core.central_disconnect(NUS.into()).await.unwrap();
    let e = pending.await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::Cancelled);
    let ev = f.take();
    let states: Vec<_> = conn_events(&ev, NUS).iter().map(|i| i.state).collect();
    assert_eq!(
        states,
        [ConnectionState::Connecting, ConnectionState::Disconnected]
    );
    let log = logs(&ev);
    let d = entries(&log, LogOp::Disconnect);
    assert_eq!(d[1].message.as_deref(), Some("connect cancelled"));
    // A fresh connect works afterwards.
    f.core.central_connect(NUS.into(), None).await.unwrap();
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn macro_runs_against_the_sim() {
    let f = Fixture::new("macro");
    let def: MacroDef = serde_json::from_value(serde_json::json!({
        "id": "echo", "name": "Echo", "description": "", "repeat": 2, "stopOnError": true,
        "steps": [
            { "type": "connect" },
            { "type": "subscribe", "charUuid": UART_TX, "mode": "notify" },
            { "type": "write", "charUuid": UART_RX, "value": "48656C6C6F", "withResponse": true },
            { "type": "waitNotify", "charUuid": UART_TX, "match": "48656C6C6F", "timeoutMs": 2000 },
            { "type": "read", "charUuid": DEVICE_NAME, "expect": "4E5553*" },
            { "type": "disconnect" }
        ]
    }))
    .unwrap();
    f.core.macros_save(def).await.unwrap();
    f.core.macro_run("echo".into(), NUS.into()).await.unwrap();
    let mut seen = Vec::new();
    let end = loop {
        sleep_ms(100).await;
        seen.extend(f.take());
        let last = seen.iter().rev().find_map(|e| match e {
            CoreEvent::MacroProgress(p)
                if matches!(
                    p.state,
                    MacroRunState::Done | MacroRunState::Failed | MacroRunState::Stopped
                ) =>
            {
                Some(p.clone())
            }
            _ => None,
        });
        if let Some(p) = last {
            break p;
        }
        assert!(seen.len() < 100_000, "macro did not finish");
    };
    assert_eq!(end.state, MacroRunState::Done, "{:?}", end.message);
    assert_eq!((end.passed_iterations, end.failed_iterations), (2, 0));
    let states: Vec<_> = conn_events(&seen, NUS).iter().map(|i| i.state).collect();
    assert_eq!(states.first(), Some(&ConnectionState::Connecting));
    assert_eq!(states.last(), Some(&ConnectionState::Disconnected));

    // #23: what the macro did says so, down in the backend's own lines (the task-local origin
    // reaches them); what the device sent on its own does not.
    let log = logs(&seen);
    for op in [
        LogOp::Connect,
        LogOp::Write,
        LogOp::Read,
        LogOp::Subscribe,
        LogOp::Macro,
    ] {
        let list = entries(&log, op);
        assert!(!list.is_empty(), "{op:?} was logged");
        assert!(
            list.iter().all(|e| e.origin == Some(LogOrigin::Macro)),
            "{op:?}: {:?}",
            list.iter().map(|e| e.origin).collect::<Vec<_>>()
        );
    }
    let notifies = entries(&log, LogOp::Notify);
    assert!(!notifies.is_empty());
    assert!(notifies.iter().all(|e| e.origin.is_none()));
    // The filter sees the same split, and a user's own write after the run has no origin.
    let only = |o| LogFilter {
        origins: Some(vec![o]),
        ..LogFilter::default()
    };
    let services = connected(&f, NUS).await;
    let rx = find(&services, UART_RX).handle;
    f.core
        .central_write(NUS.into(), rx, "01".into(), true)
        .await
        .unwrap();
    let user = f
        .core
        .log_query(None, 10_000, Some(only(LogOrigin::User)))
        .await
        .unwrap();
    assert!(
        user.iter()
            .any(|e| e.op == LogOp::Write && e.origin.is_none())
    );
    assert!(user.iter().all(|e| e.origin.is_none()));
    let mac = f
        .core
        .log_query(None, 10_000, Some(only(LogOrigin::Macro)))
        .await
        .unwrap();
    assert!(!mac.is_empty() && mac.iter().all(|e| e.origin == Some(LogOrigin::Macro)));
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn shutdown_stops_scan_and_connections() {
    let f = Fixture::new("shutdown");
    f.core
        .scan_start(ScanOptions {
            active: true,
            extended: true,
        })
        .await
        .unwrap();
    let services = connected(&f, NUS).await;
    let env = find(&services, ENVIRONMENT).handle;
    f.core
        .central_subscribe(NUS.into(), env, SubscribeMode::Notify)
        .await
        .unwrap();
    sleep_ms(600).await;
    f.core.shutdown().await;
    let ev = f.take();
    assert!(
        ev.iter()
            .any(|e| matches!(e, CoreEvent::ScanState(s) if !s.running))
    );
    assert_eq!(
        conn_events(&ev, NUS).last().map(|i| i.state),
        Some(ConnectionState::Disconnected)
    );
    assert!(
        logs(&ev)
            .iter()
            .any(|e| e.message.as_deref() == Some("disconnected (shutdown)"))
    );
    sleep_ms(2000).await;
    let ev = f.take();
    assert!(ev.is_empty(), "events after shutdown: {ev:?}");
    assert!(!f.core.scan_is_running().await.unwrap());
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// Same seed → same scan stream (ignoring wall-clock timestamps).
#[tokio::test(start_paused = true)]
async fn same_seed_same_scan() {
    async fn run(seed: u64, tag: &str) -> Vec<(String, i16, AdvType)> {
        let f = Fixture::with_seed(tag, seed);
        f.core
            .scan_start(ScanOptions {
                active: true,
                extended: true,
            })
            .await
            .unwrap();
        sleep_ms(1500).await;
        f.core.scan_stop().await.unwrap();
        let out = batches(&f.take())
            .into_iter()
            .flatten()
            .map(|r| (r.address, r.rssi, r.adv_type))
            .collect();
        f.finish().await;
        out
    }
    let a = run(7, "seed-a").await;
    let b = run(7, "seed-b").await;
    let c = run(8, "seed-c").await;
    assert!(!a.is_empty());
    assert_eq!(a, b);
    assert_ne!(a, c);
}

/// `SimOptions::no_peripheral`: the GATT server is unsupported like WinRT on an adapter without
/// the peripheral role; the beacon (advertisement publisher) still works.
#[tokio::test(start_paused = true)]
async fn peripheral_is_unsupported_but_the_beacon_works() {
    let f = Fixture::with_options("peripheral-nop", no_peripheral());
    let profile: PeripheralProfile = serde_json::from_value(serde_json::json!({
        "id": "p", "name": "Demo", "connectable": true, "discoverable": true,
        "services": [{ "uuid": "180D", "characteristics": [
            { "uuid": "2A37", "properties": ["notify"], "initialValue": "", "userDescription": null }
        ] }],
        "responders": []
    }))
    .unwrap();
    let e = f.core.peripheral_start(profile).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Unsupported);
    assert!(e.message.contains("peripheral role"));
    f.core
        .beacon_start(BeaconConfig {
            company_id: 0x0059,
            data: "0102".into(),
        })
        .await
        .unwrap();
    f.core.beacon_stop().await.unwrap();
    // The server never ran: its stop succeeds silently, value commands say so.
    f.core.peripheral_stop().await.unwrap();
    f.core.beacon_stop().await.unwrap();
    assert!(!f.core.peripheral_state().await.unwrap().running);
    let chr = "00002a37-0000-1000-8000-00805f9b34fb".to_owned();
    let e = f
        .core
        .peripheral_set_value(chr.clone(), "01".into())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let e = f
        .core
        .peripheral_notify(chr, "01".into())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);

    let ev = f.take();
    let log = logs(&ev);
    let starts = entries(&log, LogOp::AdvStart);
    assert_eq!(starts.len(), 4); // server: request + failed outcome; beacon: request + started
    assert_eq!(starts[0].dir, LogDir::Tx);
    assert_eq!(
        starts[0].message.as_deref(),
        Some("GATT server, profile \"Demo\"")
    );
    assert_eq!(starts[1].dir, LogDir::Error);
    assert!(!starts[1].ok && starts[1].duration_ms.is_some());
    assert!(
        starts[1]
            .message
            .as_deref()
            .unwrap()
            .starts_with("unsupported: ")
    );
    assert_eq!(starts[2].message.as_deref(), Some("beacon, company 0x0059"));
    assert_eq!(starts[2].value.as_deref(), Some("0102"));
    assert!(starts[3].ok, "beacon started on a Central-only adapter");
    assert_eq!(starts[3].message.as_deref(), Some("beacon started"));
    let stops = entries(&log, LogOp::AdvStop);
    assert_eq!(stops.len(), 1, "only the running beacon logs a stop");
    assert_eq!(stops[0].message.as_deref(), Some("beacon stopped"));
    let sent = entries(&log, LogOp::NotifySent);
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].ok);
    assert!(
        ev.iter()
            .all(|e| !matches!(e, CoreEvent::PeripheralState(_)))
    );
    f.finish().await;
}

/// 200 load-test devices: ~500 adverts/s in total.
#[tokio::test(start_paused = true)]
async fn stress_devices_load() {
    let f = Fixture::with_options(
        "stress",
        SimOptions {
            seed: Some(42),
            stress_devices: 200,
            ..SimOptions::default()
        },
    );
    f.core
        .scan_start(ScanOptions {
            active: true,
            extended: true,
        })
        .await
        .unwrap();
    sleep_ms(1000).await; // warm-up: every device has started advertising
    f.take();
    const SECS: u64 = 5;
    sleep_ms(SECS * 1000).await;
    let reports: Vec<_> = batches(&f.take()).into_iter().flatten().collect();
    let distinct: BTreeSet<_> = reports.iter().map(|r| r.address.clone()).collect();
    let per_s = reports.len() as f64 / SECS as f64;
    println!("{} devices, {per_s} adverts/s", distinct.len());
    assert!(distinct.len() >= 200, "{} devices", distinct.len());
    assert!((400.0..=650.0).contains(&per_s), "{per_s} adverts/s");
    // Stress devices are mostly connectable, with a generic GATT database.
    let conn = reports
        .iter()
        .find(|r| {
            r.connectable
                && r.local_name
                    .as_deref()
                    .is_some_and(|n| n.starts_with("Stress "))
        })
        .expect("connectable stress device")
        .address
        .clone();
    f.core.scan_stop().await.unwrap();
    let info = f.core.central_connect(conn, None).await.unwrap();
    assert!(info.name.as_deref().unwrap().starts_with("Stress "));
    assert!(info.services.unwrap().len() >= 5);
    f.finish().await;
}

const NUS_SVC: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
const NUS_RX: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e";
const NUS_TX: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";
const BATTERY: &str = "00002a19-0000-1000-8000-00805f9b34fb";

/// A "UART echo" sample profile plus a readable battery level.
fn uart_profile(connectable: bool) -> PeripheralProfile {
    serde_json::from_value(serde_json::json!({
        "id": "uart", "name": "UART echo", "connectable": connectable, "discoverable": true,
        "services": [
            { "uuid": NUS_SVC, "characteristics": [
                { "uuid": NUS_RX, "properties": ["write", "writeWithoutResponse"],
                  "initialValue": "", "userDescription": "RX" },
                { "uuid": NUS_TX, "properties": ["notify", "read"],
                  "initialValue": "", "userDescription": "TX" }
            ] },
            { "uuid": "180F", "characteristics": [
                { "uuid": "2A19", "properties": ["read", "notify"], "initialValue": "5A",
                  "userDescription": null }
            ] }
        ],
        "responders": [
            { "onWriteChar": NUS_RX, "match": "50494E47", "notifyChar": NUS_TX,
              "response": { "kind": "fixed", "value": "504F4E47" }, "delayMs": 50 },
            { "onWriteChar": NUS_RX, "match": null, "notifyChar": NUS_TX,
              "response": { "kind": "echo" }, "delayMs": 20 }
        ]
    }))
    .unwrap()
}

fn peripheral_states(events: &[CoreEvent]) -> Vec<ble_core::types::PeripheralState> {
    events
        .iter()
        .filter_map(|e| match e {
            CoreEvent::PeripheralState(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// GATT server with the virtual Centrals: start/stop log and events like `win/peripheral.rs`,
/// reads/writes/subscriptions of clients A and B, responders, notify, set value.
#[tokio::test(start_paused = true)]
async fn peripheral_server_with_virtual_centrals() {
    let f = Fixture::new("peripheral-run");
    f.core.peripheral_start(uart_profile(true)).await.unwrap();
    let ev = f.take();
    let log = logs(&ev);
    let starts = entries(&log, LogOp::AdvStart);
    assert_eq!(starts.len(), 4, "request, one status per service, outcome");
    assert_eq!(starts[0].dir, LogDir::Tx);
    assert_eq!(
        starts[0].message.as_deref(),
        Some("GATT server, profile \"UART echo\"")
    );
    assert_eq!(starts[1].service_uuid.as_deref(), Some(NUS_SVC));
    assert_eq!(
        starts[1].message.as_deref(),
        Some(format!("service {NUS_SVC}: advertising started").as_str())
    );
    assert_eq!(starts[3].dir, LogDir::Info);
    assert_eq!(starts[3].message.as_deref(), Some("started"));
    assert!(starts[3].ok && starts[3].duration_ms.is_some());
    let last = peripheral_states(&ev).pop().expect("peripheral:state");
    assert!(last.running);
    assert_eq!(last.advertising_status, "started");
    assert_eq!(last.profile_id.as_deref(), Some("uart"));
    assert_eq!(last.values.get(BATTERY).map(String::as_str), Some("5A"));
    assert!(last.subscribers.is_empty());
    assert_eq!(f.core.peripheral_state().await.unwrap(), last);

    // One server at a time.
    let e = f
        .core
        .peripheral_start(uart_profile(true))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy);

    // Client A subscribes to both notifiable characteristics after 1.5 s.
    sleep_ms(1600).await;
    let ev = f.take();
    let subs = logs(&ev);
    let subs = entries(&subs, LogOp::Subscribers);
    assert_eq!(subs.len(), 2);
    assert_eq!(
        subs[0].message.as_deref(),
        Some("1 subscribed client: 00:00:5E:00:53:04")
    );
    assert!(
        subs.iter()
            .all(|e| e.dir == LogDir::Info && e.address.is_none())
    );
    let st = f.core.peripheral_state().await.unwrap();
    assert_eq!(st.subscribers.len(), 2);

    // Notify / set value from the app.
    assert_eq!(
        f.core
            .peripheral_notify("2a19".into(), "64".into())
            .await
            .unwrap(),
        1
    );
    f.core
        .peripheral_set_value(NUS_TX.into(), "AABB".into())
        .await
        .unwrap();
    let e = f
        .core
        .peripheral_notify(NUS_RX.into(), "01".into())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let e = f
        .core
        .peripheral_set_value("fff9".into(), "01".into())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    let ev = f.take();
    let log = logs(&ev);
    let sent = entries(&log, LogOp::NotifySent);
    assert_eq!(
        sent.len(),
        2,
        "set value logs nothing; the failed notify does"
    );
    assert_eq!(sent[0].message.as_deref(), Some("sent to 1 client"));
    assert_eq!(
        sent[0].service_uuid.as_deref(),
        Some("0000180f-0000-1000-8000-00805f9b34fb")
    );
    assert!(!sent[1].ok);
    let st = peripheral_states(&ev).pop().unwrap();
    assert_eq!(st.values.get(NUS_TX).map(String::as_str), Some("AABB"));
    assert_eq!(st.values.get(BATTERY).map(String::as_str), Some("64"));

    // A minute of client traffic: A and B read and write, B joins and leaves.
    sleep_ms(60_000).await;
    let ev = f.take();
    let log = logs(&ev);
    let reads = entries(&log, LogOp::ReadRequest);
    let writes = entries(&log, LogOp::WriteRequest);
    assert!(
        !reads.is_empty() && !writes.is_empty(),
        "{} reads, {} writes",
        reads.len(),
        writes.len()
    );
    for r in reads.iter().chain(&writes) {
        assert_eq!(r.dir, LogDir::Rx);
        assert!(r.ok);
        assert!(matches!(
            r.address.as_deref(),
            Some("00:00:5E:00:53:04" | "00:00:5E:00:53:05")
        ));
    }
    assert!(
        writes
            .iter()
            .all(|w| w.char_uuid.as_deref() == Some(NUS_RX))
    );
    assert!(writes.iter().all(|w| matches!(
        w.message.as_deref(),
        Some("write" | "write without response")
    )));
    assert!(
        reads
            .iter()
            .any(|r| r.char_uuid.as_deref() == Some(BATTERY) && r.value.as_deref() == Some("64")),
        "reads are answered from the value store"
    );
    let addrs: BTreeSet<_> = reads
        .iter()
        .chain(&writes)
        .filter_map(|e| e.address.clone())
        .collect();
    assert_eq!(addrs.len(), 2, "both clients made requests");
    // Responders: the echo rule answers every write, "PING" also gets "PONG".
    let responses: Vec<_> = entries(&log, LogOp::NotifySent)
        .into_iter()
        .filter(|e| {
            e.message
                .as_deref()
                .is_some_and(|m| m.starts_with("responder: sent to "))
        })
        .collect();
    assert!(responses.len() >= writes.len());
    for w in &writes {
        assert!(
            responses
                .iter()
                .any(|r| r.value == w.value && r.char_uuid.as_deref() == Some(NUS_TX))
        );
        if w.value.as_deref() == Some("50494E47") {
            assert!(
                responses
                    .iter()
                    .any(|r| r.value.as_deref() == Some("504F4E47"))
            );
        }
    }
    let sub_msgs: Vec<_> = entries(&log, LogOp::Subscribers)
        .iter()
        .filter_map(|e| e.message.clone())
        .collect();
    assert!(
        sub_msgs
            .iter()
            .any(|m| m.starts_with("2 subscribed clients: ")),
        "{sub_msgs:?}"
    );
    assert!(
        sub_msgs
            .iter()
            .any(|m| m == "1 subscribed client: 00:00:5E:00:53:04"),
        "B left"
    );

    // Stop: log + stopped state, client traffic ends.
    f.core.peripheral_stop().await.unwrap();
    let ev = f.take();
    let log = logs(&ev);
    let stops = entries(&log, LogOp::AdvStop);
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0].message.as_deref(), Some("GATT server stopped"));
    assert!(!peripheral_states(&ev).pop().unwrap().running);
    f.core.peripheral_stop().await.unwrap();
    sleep_ms(30_000).await;
    let ev = f.take();
    assert!(logs(&ev).is_empty(), "{:?}", logs(&ev));
    assert!(peripheral_states(&ev).is_empty());
    let e = f
        .core
        .peripheral_notify(NUS_TX.into(), "01".into())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    f.finish().await;
}

/// Start failures (validation, OS-reserved service), non-connectable servers, shutdown.
#[tokio::test(start_paused = true)]
async fn peripheral_start_rules() {
    let f = Fixture::new("peripheral-rules");
    let mut p = uart_profile(true);
    p.services.clear();
    let e = f.core.peripheral_start(p).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let mut p = uart_profile(true);
    p.responders[0].notify_char = NUS_RX.into(); // write-only
    let e = f.core.peripheral_start(p).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.starts_with("responder #1"), "{}", e.message);
    let mut p = uart_profile(true);
    p.services[1].uuid = "1801".into();
    let e = f.core.peripheral_start(p).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Unsupported);
    assert!(
        e.message.contains("creating service 00001801"),
        "{}",
        e.message
    );
    assert!(!f.core.peripheral_state().await.unwrap().running);
    let ev = f.take();
    let log = logs(&ev);
    let starts = entries(&log, LogOp::AdvStart);
    assert_eq!(starts.len(), 6, "request + failed outcome, three times");
    assert!(
        starts
            .iter()
            .skip(1)
            .step_by(2)
            .all(|e| !e.ok && e.dir == LogDir::Error)
    );
    assert!(peripheral_states(&ev).is_empty());

    // Not connectable: advertising only, no client ever shows up.
    f.core.peripheral_start(uart_profile(false)).await.unwrap();
    sleep_ms(40_000).await;
    let log = logs(&f.take());
    assert!(entries(&log, LogOp::Subscribers).is_empty());
    assert!(entries(&log, LogOp::ReadRequest).is_empty());
    // Shutdown stops the server.
    f.core.shutdown().await;
    let log = logs(&f.take());
    assert_eq!(entries(&log, LogOp::AdvStop).len(), 1);
    assert!(!f.core.peripheral_state().await.unwrap().running);
    f.finish().await;
}

/// Beacon start / replace / stop like `win/beacon.rs`.
#[tokio::test(start_paused = true)]
async fn beacon_start_stop() {
    let f = Fixture::new("beacon");
    let ib = "0215E2C56DB5DFFB48D2B060D0F5A71096E000010002C5";
    f.core
        .beacon_start(BeaconConfig {
            company_id: 0x004C,
            data: ib.into(),
        })
        .await
        .unwrap();
    // Starting again replaces the running beacon (no stop entry).
    f.core
        .beacon_start(BeaconConfig {
            company_id: 0xFFFF,
            data: "0102".into(),
        })
        .await
        .unwrap();
    f.core.beacon_stop().await.unwrap();
    f.core.beacon_stop().await.unwrap();
    // Too long for a legacy advertisement (and, as on Windows, a failed start leaves no beacon).
    let e = f
        .core
        .beacon_start(BeaconConfig {
            company_id: 0xFFFF,
            data: "00".repeat(28),
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    f.core.beacon_stop().await.unwrap();
    let ev = f.take();
    let log = logs(&ev);
    let starts = entries(&log, LogOp::AdvStart);
    assert_eq!(starts.len(), 6);
    assert_eq!(starts[0].message.as_deref(), Some("beacon, company 0x004C"));
    assert_eq!(starts[0].value.as_deref(), Some(ib));
    assert_eq!(starts[1].message.as_deref(), Some("beacon started"));
    assert!(starts[1].ok && starts[1].duration_ms.is_some());
    assert_eq!(starts[2].message.as_deref(), Some("beacon, company 0xFFFF"));
    assert!(!starts[5].ok);
    let stops = entries(&log, LogOp::AdvStop);
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0].message.as_deref(), Some("beacon stopped"));
    assert!(
        peripheral_states(&ev).is_empty(),
        "the beacon has no state event"
    );
    f.finish().await;
}
