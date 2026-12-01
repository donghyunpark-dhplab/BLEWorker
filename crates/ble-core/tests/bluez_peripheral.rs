//! Real-hardware test of the BlueZ peripheral advertising and beacon (Linux), between two
//! adapters of the same machine: `LinuxBackend` on the advertising adapter (`BLEWORKER_ADAPTER`, default
//! `hci1`) runs our GATT server with a random 128-bit test service and a random local name,
//! then a beacon with the SIG test company id 0xFFFF and random data; a second `LinuxBackend`
//! on the scanning adapter (`BLEWORKER_SCAN_ADAPTER`, default `hci0`) only scans and checks
//! that both were received (name, service UUID, manufacturer data).
//!
//! Nothing is connected to, paired with or written to; no adapter setting is changed. The
//! advertiser does **not** become the default pairing agent (`default_agent: false`: on a
//! desktop that would take over the desktop's agent). Everything is unregistered at the end
//! — also when a check fails (the body returns its failures; `shutdown` runs regardless) — and
//! the advertiser's `ActiveInstances` is checked to be back where it started.
//!
//! Run (both adapters powered):
//! `BLEWORKER_BLUEZ_TEST=1 cargo test -p ble-core --test bluez_peripheral -- --ignored --nocapture`
#![cfg(target_os = "linux")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ble_core::backend::{BackendContext, BleBackend};
use ble_core::events::{CoreEvent, EventSink};
use ble_core::linux::{LinuxBackend, LinuxOptions};
use ble_core::packet_log::{LogDraft, PacketLog};
use ble_core::types::{
    AdvReport, LogOp, PeripheralCharProperty, PeripheralCharacteristic, PeripheralProfile,
    PeripheralService, ScanOptions,
};
use zbus::{Connection, OwnedVariant};

type Res<T = ()> = Result<T, String>;

macro_rules! check {
    ($cond:expr, $($fmt:tt)+) => {
        if !$cond {
            return Err(format!("{}:{}: {}", file!(), line!(), format!($($fmt)+)));
        }
    };
}

#[derive(Default)]
struct Sink(Mutex<Vec<CoreEvent>>);
impl EventSink for Sink {
    fn emit(&self, ev: CoreEvent) {
        self.0.lock().unwrap().push(ev);
    }
}
impl Sink {
    fn reports(&self) -> Vec<AdvReport> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                CoreEvent::ScanBatch(b) => Some(b.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }
}

#[derive(Default)]
struct Log(Mutex<Vec<LogDraft>>);
impl PacketLog for Log {
    fn log(&self, entry: LogDraft) {
        self.0.lock().unwrap().push(entry);
    }
}
impl Log {
    fn dump(&self, who: &str) {
        for d in self.0.lock().unwrap().iter() {
            eprintln!(
                "  [{who}] {:?}/{:?}/{:?} ok={} {:?}",
                d.role, d.dir, d.op, d.ok, d.message
            );
        }
    }
}

fn enabled() -> bool {
    if std::env::var("BLEWORKER_BLUEZ_TEST").as_deref() == Ok("1") {
        return true;
    }
    eprintln!("skipped: set BLEWORKER_BLUEZ_TEST=1 to run against real adapters");
    false
}

fn random_u64() -> u64 {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = t ^ (u64::from(std::process::id()) << 32) ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x
}

/// `LEAdvertisingManager1.ActiveInstances` of an adapter (read-only property read).
async fn active_instances(adapter: &str) -> Res<u8> {
    let conn = Connection::system().await.map_err(|e| e.to_string())?;
    let r = conn
        .call_method(
            Some("org.bluez"),
            format!("/org/bluez/{adapter}").as_str(),
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.bluez.LEAdvertisingManager1", "ActiveInstances"),
        )
        .await
        .map_err(|e| format!("ActiveInstances: {e}"))?;
    let v: OwnedVariant = r.body().deserialize().map_err(|e| e.to_string())?;
    u8::try_from(v).map_err(|e| e.to_string())
}

async fn wait_report(
    sink: &Sink,
    timeout: Duration,
    f: impl Fn(&AdvReport) -> bool,
) -> Option<AdvReport> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(r) = sink.reports().into_iter().find(|r| f(r)) {
            return Some(r);
        }
        if Instant::now() >= end {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn backend(adapter: &str) -> (LinuxBackend, Arc<Sink>, Arc<Log>) {
    let sink = Arc::new(Sink::default());
    let log = Arc::new(Log::default());
    let be = LinuxBackend::with_options(
        BackendContext {
            events: sink.clone(),
            log: log.clone(),
        },
        LinuxOptions {
            adapter: Some(adapter.to_owned()),
            default_agent: false,
        },
    );
    (be, sink, log)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs two powered adapters (advertiser hci1, scanner hci0) and BLEWORKER_BLUEZ_TEST=1"]
async fn advertise_and_beacon_hci1_to_hci0() {
    if !enabled() {
        return;
    }
    let adv_name = std::env::var("BLEWORKER_ADAPTER").unwrap_or_else(|_| "hci1".into());
    let scan_name = std::env::var("BLEWORKER_SCAN_ADAPTER").unwrap_or_else(|_| "hci0".into());
    let (adv, _adv_sink, adv_log) = backend(&adv_name);
    let (scan, scan_sink, scan_log) = backend(&scan_name);
    let before = active_instances(&adv_name).await;

    let r = run(&adv, &scan, &scan_sink, &adv_log).await;

    // Always clean up, then judge.
    scan.shutdown().await;
    adv.shutdown().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let after = active_instances(&adv_name).await;
    eprintln!("{adv_name} ActiveInstances before {before:?}, after {after:?}");
    if r.is_err() || std::env::var("BLEWORKER_TEST_VERBOSE").is_ok() {
        adv_log.dump(&adv_name);
        scan_log.dump(&scan_name);
    }
    if let Err(e) = r {
        panic!("{e}");
    }
    assert_eq!(before, after, "an advertisement was left registered");
}

async fn run(adv: &LinuxBackend, scan: &LinuxBackend, sink: &Sink, adv_log: &Log) -> Res {
    let ai = adv.adapter_info().await.map_err(|e| e.to_string())?;
    let si = scan.adapter_info().await.map_err(|e| e.to_string())?;
    eprintln!(
        "advertiser: {:?} {:?} peripheral={} extended={} version={:?}",
        ai.name,
        ai.address,
        ai.peripheral_supported,
        ai.extended_advertising_supported,
        ai.backend_version
    );
    eprintln!("scanner: {:?} {:?}", si.name, si.address);
    check!(ai.available && ai.radio_on, "advertiser not ready: {ai:?}");
    check!(si.available && si.radio_on, "scanner not ready: {si:?}");
    check!(
        ai.peripheral_supported,
        "advertiser has no peripheral role: {ai:?}"
    );

    let r = random_u64();
    let tag = format!("{:04X}", r as u16);
    let name = format!("BW{tag}");
    let svc = format!(
        "{:08x}-{:04x}-4{:03x}-8000-{:012x}",
        (r >> 32) as u32,
        (r >> 16) as u16,
        r as u16 & 0x0fff,
        r & 0xffff_ffff_ffff
    );
    let chr = format!("{}0002{}", &svc[..4], &svc[8..]);
    let profile = PeripheralProfile {
        id: format!("hw-{tag}"),
        name: name.clone(),
        services: vec![PeripheralService {
            uuid: svc.clone(),
            characteristics: vec![PeripheralCharacteristic {
                uuid: chr,
                properties: vec![PeripheralCharProperty::Read, PeripheralCharProperty::Notify],
                initial_value: "00".into(),
                user_description: None,
            }],
        }],
        responders: vec![],
        connectable: true,
        discoverable: true,
    };

    scan.scan_start(ScanOptions {
        active: true,
        extended: false,
    })
    .await
    .map_err(|e| format!("scan_start: {e}"))?;

    // ── connectable GATT-server advertisement ──
    let t0 = Instant::now();
    adv.peripheral_start(profile)
        .await
        .map_err(|e| format!("peripheral_start: {e}"))?;
    let st = adv.peripheral_state().await.map_err(|e| e.to_string())?;
    check!(
        st.running && st.advertising_status == "started",
        "state {st:?}"
    );
    let got = wait_report(sink, Duration::from_secs(20), |r| {
        r.local_name.as_deref() == Some(name.as_str()) || r.service_uuids.contains(&svc)
    })
    .await;
    let Some(rep) = got else {
        return Err(format!("{name} / {svc} not received within 20 s"));
    };
    let first = t0.elapsed();
    // Name (scan response) and UUID may arrive in separate reports; wait for both.
    let both = wait_report(sink, Duration::from_secs(10), |r| {
        r.address == rep.address
            && r.local_name.as_deref() == Some(name.as_str())
            && r.service_uuids.contains(&svc)
    })
    .await;
    eprintln!(
        "peripheral advert received after {:.1} s from {} (adapter {}), rssi {}, name {:?}, uuids {:?}",
        first.as_secs_f64(),
        rep.address,
        ai.address.as_deref().unwrap_or("?"),
        rep.rssi,
        both.as_ref().and_then(|b| b.local_name.clone()),
        both.as_ref().map(|b| b.service_uuids.clone()),
    );
    check!(both.is_some(), "name and service UUID not both seen");
    adv.peripheral_stop()
        .await
        .map_err(|e| format!("peripheral_stop: {e}"))?;

    // ── beacon ──
    let data: Vec<u8> = (0..8).map(|i| (r >> (i * 8)) as u8).collect();
    let hex: String = data.iter().map(|b| format!("{b:02X}")).collect();
    let t1 = Instant::now();
    adv.beacon_start(0xFFFF, &data)
        .await
        .map_err(|e| format!("beacon_start: {e}"))?;
    let got = wait_report(sink, Duration::from_secs(20), |r| {
        r.manufacturer_data
            .iter()
            .any(|m| m.company_id == 0xFFFF && m.data == hex)
    })
    .await;
    let Some(b) = got else {
        return Err(format!("beacon 0xFFFF {hex} not received within 20 s"));
    };
    eprintln!(
        "beacon received after {:.1} s from {} ({}), rssi {}, data {}",
        t1.elapsed().as_secs_f64(),
        b.address,
        if Some(b.address.as_str()) == ai.address.as_deref() {
            "the adapter's address"
        } else {
            "a random address"
        },
        b.rssi,
        hex
    );
    adv.beacon_stop()
        .await
        .map_err(|e| format!("beacon_stop: {e}"))?;
    let notes = adv_log
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|d| d.op == LogOp::AdvStart || d.op == LogOp::Pair)
        .filter_map(|d| d.message.clone())
        .filter(|m| m.contains("interval") || m.contains("random") || m.contains("agent"))
        .collect::<Vec<_>>();
    eprintln!("advertiser notes: {notes:#?}");
    scan.scan_stop().await.map_err(|e| e.to_string())?;
    Ok(())
}
