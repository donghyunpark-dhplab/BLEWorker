//! Command results vs. events, the snapshot race, and the log-derived state (`ingest_log`).
//! Events and results are delivered in a chosen order; here the same orders are just method
//! calls.

use super::*;
use ble_core::types::{CharProperty, GattCharacteristic, GattDescriptor};

const A: &str = "C0:FF:EE:00:12:34";
const B: &str = "C0:FF:EE:00:56:78";

fn svc(handle: u16) -> GattService {
    GattService {
        uuid: "0000180f-0000-1000-8000-00805f9b34fb".into(),
        handle,
        characteristics: vec![],
    }
}

fn info(
    address: &str,
    state: ConnectionState,
    services: Option<Vec<GattService>>,
) -> ConnectionInfo {
    ConnectionInfo {
        address: address.into(),
        name: None,
        state,
        mtu: None,
        paired: false,
        services,
    }
}

use ConnectionState::{Connected, Connecting, Disconnected};

#[test]
fn tracks_connection_events_and_counts() {
    let mut m = ConnModel::default();
    assert_eq!(m.summary(), "0");
    m.apply(info("A", Connecting, None));
    m.apply(info("B", Connected, None));
    assert_eq!(m.counts(), (1, 1));
    assert_eq!(m.summary(), "1 (+1)");
    m.apply(info("A", Connected, None));
    assert_eq!(m.summary(), "2");
    // Appearance order, not address order.
    m.apply(info("0", Connected, None));
    let order: Vec<_> = m.connections().map(|c| c.address.as_str()).collect();
    assert_eq!(order, ["A", "B", "0"]);
    m.apply(info("B", Disconnected, None));
    assert_eq!(m.counts(), (2, 0));
    assert!(m.get("B").is_none());
    assert!(m.is_connected("A") && !m.is_connected("B"));
}

#[test]
fn selection_follows_new_connections_and_falls_back() {
    let mut m = ConnModel::default();
    assert!(m.selected().is_none());
    m.apply(info(A, Connected, None));
    assert_eq!(m.selected().map(|c| c.address.as_str()), Some(A));
    m.apply(info(B, Connecting, None));
    assert_eq!(
        m.selected().map(|c| c.address.as_str()),
        Some(B),
        "new one selected"
    );
    m.select(Some(A));
    m.apply(info(B, Connected, None));
    assert_eq!(
        m.selected().map(|c| c.address.as_str()),
        Some(A),
        "known: kept"
    );
    m.apply(info(A, Disconnected, None));
    assert_eq!(m.selected().map(|c| c.address.as_str()), Some(B));
    m.select_handle(B, Some(3));
    assert_eq!(m.selected_handle(B), Some(3));
    m.select_handle(B, None);
    assert_eq!(m.selected_handle(B), None);
}

#[test]
fn keeps_services_when_an_update_omits_them() {
    let mut m = ConnModel::default();
    m.apply(info(A, Connected, Some(vec![svc(1)])));
    let mut paired = info(A, Connected, None);
    paired.paired = true;
    m.apply(paired);
    let c = m.get(A).expect("connected");
    assert!(c.paired);
    assert_eq!(c.services, Some(vec![svc(1)]));
}

// ─────────────── command results vs. events ───────────────

#[test]
fn normal_path_result_without_event_is_applied_and_selected() {
    let mut m = ConnModel::default();
    let seq = m.event_seq(A);
    m.apply_connect_result(seq, info(A, Connected, Some(vec![svc(1)])));
    assert_eq!(
        m.get(A).and_then(|c| c.services.clone()),
        Some(vec![svc(1)])
    );
    assert_eq!(m.selected().map(|c| c.address.as_str()), Some(A));
}

#[test]
fn normal_path_events_first_then_matching_result() {
    let mut m = ConnModel::default();
    let seq = m.event_seq(A);
    m.apply(info(A, Connecting, None));
    m.apply(info(A, Connected, Some(vec![svc(1)])));
    m.apply_connect_result(seq, info(A, Connected, Some(vec![svc(1)])));
    assert_eq!(m.get(A).map(|c| c.state), Some(Connected));
    assert_eq!(m.selected().map(|c| c.address.as_str()), Some(A));
}

#[test]
fn late_connect_result_after_disconnect_leaves_the_address_absent() {
    let mut m = ConnModel::default();
    let seq = m.event_seq(A);
    m.apply(info(A, Connecting, None));
    m.apply(info(A, Connected, Some(vec![svc(1)])));
    m.apply(info(A, Disconnected, None));
    assert!(m.get(A).is_none());
    m.apply_connect_result(seq, info(A, Connected, Some(vec![svc(1)]))); // stale
    assert!(m.get(A).is_none());
    assert!(!m.runtime.contains_key(A));
    assert!(m.selected().is_none());
}

#[test]
fn later_connection_is_not_affected_by_an_older_stale_result() {
    let mut m = ConnModel::default();
    let seq = m.event_seq(A);
    m.apply(info(A, Connected, Some(vec![svc(1)])));
    m.apply(info(A, Disconnected, None));
    m.apply(info(A, Connected, Some(vec![svc(1)])));
    m.apply_connect_result(seq, info(A, Connected, None));
    assert_eq!(
        m.get(A).and_then(|c| c.services.clone()),
        Some(vec![svc(1)])
    );
}

#[test]
fn connect_result_for_a_is_not_dropped_because_of_events_for_b() {
    let mut m = ConnModel::default();
    let seq = m.event_seq(A);
    m.apply(info(B, Connected, None));
    m.apply(info(B, Disconnected, None));
    m.apply_connect_result(seq, info(A, Connected, None));
    assert_eq!(m.get(A).map(|c| c.state), Some(Connected));
}

#[test]
fn connect_error_leaves_the_store_alone() {
    // The error itself is surfaced by the caller; the connecting event selected A before.
    let mut m = ConnModel::default();
    m.apply(info(A, Connecting, None));
    assert_eq!(m.selected().map(|c| c.address.as_str()), Some(A));
}

#[test]
fn late_rediscover_result_after_disconnect_is_dropped() {
    let mut m = ConnModel::default();
    m.apply(info(A, Connected, None));
    let seq = m.event_seq(A);
    m.apply(info(A, Disconnected, None));
    m.apply_discover_result(A, seq, vec![svc(1)]);
    assert!(m.get(A).is_none());
}

#[test]
fn rediscover_result_is_applied_when_no_event_arrived() {
    let mut m = ConnModel::default();
    m.apply(info(A, Connected, None));
    let seq = m.event_seq(A);
    m.apply_discover_result(A, seq, vec![svc(1)]);
    assert_eq!(
        m.get(A).and_then(|c| c.services.clone()),
        Some(vec![svc(1)])
    );
}

#[test]
fn late_rediscover_result_does_not_overwrite_newer_services() {
    let mut m = ConnModel::default();
    m.apply(info(A, Connected, None));
    let seq = m.event_seq(A);
    m.apply(info(A, Connected, Some(vec![svc(9)])));
    m.apply_discover_result(A, seq, vec![svc(1)]);
    assert_eq!(
        m.get(A).and_then(|c| c.services.clone()),
        Some(vec![svc(9)])
    );
}

#[test]
fn late_subscribe_result_after_disconnect_creates_no_runtime() {
    let mut m = ConnModel::default();
    m.apply(info(A, Connected, Some(vec![svc(1)])));
    let seq = m.event_seq(A);
    m.apply(info(A, Disconnected, None));
    m.apply_subscribe_result(A, seq, 5, SubscribeMode::Notify);
    assert!(!m.runtime.contains_key(A));
    assert!(m.get(A).is_none());
}

#[test]
fn subscribe_result_is_applied_when_no_event_arrived() {
    let mut m = ConnModel::default();
    m.apply(info(A, Connected, Some(vec![svc(1)])));
    let seq = m.event_seq(A);
    m.apply_subscribe_result(A, seq, 5, SubscribeMode::Indicate);
    assert_eq!(m.subscription(A, 5), SubscribeMode::Indicate);
}

#[test]
fn set_subscription_and_set_services_never_recreate_a_connection() {
    let mut m = ConnModel::default();
    m.set_subscription(A, 5, SubscribeMode::Notify);
    m.set_services(A, vec![svc(1)]);
    assert!(!m.runtime.contains_key(A));
    assert!(m.get(A).is_none());
}

// ─────────────── initial snapshot race ───────────────

#[test]
fn snapshot_does_not_resurrect_an_address_disconnected_meanwhile() {
    let mut m = ConnModel::default();
    let before = m.seq_snapshot();
    m.apply(info(A, Connected, Some(vec![svc(1)])));
    m.apply(info(A, Disconnected, None));
    m.apply_snapshot(
        &before,
        vec![
            info(A, Connected, Some(vec![svc(1)])),
            info(B, Connected, None),
        ],
    );
    assert!(m.get(A).is_none());
    assert_eq!(
        m.get(B).map(|c| c.state),
        Some(Connected),
        "untouched addresses filled in"
    );
}

#[test]
fn snapshot_does_not_overwrite_newer_event_state() {
    let mut m = ConnModel::default();
    m.apply(info(A, Connected, Some(vec![svc(1)])));
    // Start-up snapshot (requested before any event was processed).
    m.replace_all(vec![info(A, Connecting, None)]);
    assert_eq!(m.get(A).map(|c| c.state), Some(Connected));
}

#[test]
fn snapshot_is_applied_normally_when_no_event_arrived() {
    let mut m = ConnModel::default();
    m.replace_all(vec![
        info(A, Connected, Some(vec![svc(1)])),
        info(B, Disconnected, None),
    ]);
    assert_eq!(
        m.get(A).and_then(|c| c.services.clone()),
        Some(vec![svc(1)])
    );
    assert!(m.get(B).is_none());
}

// ─────────────── log-derived state (ingest_log) ───────────────

const RA: &str = "AA:BB:CC:DD:EE:FF";

fn base() -> ConnModel {
    let mut m = ConnModel::default();
    let mut i = info(
        RA,
        Connected,
        Some(vec![GattService {
            uuid: "0000180f-0000-1000-8000-00805f9b34fb".into(),
            handle: 1,
            characteristics: vec![GattCharacteristic {
                uuid: "00002a19-0000-1000-8000-00805f9b34fb".into(),
                handle: 3,
                properties: vec![CharProperty::Read, CharProperty::Notify],
                descriptors: vec![GattDescriptor {
                    uuid: "00002902-0000-1000-8000-00805f9b34fb".into(),
                    handle: 4,
                }],
                user_description: None,
            }],
        }]),
    );
    i.mtu = Some(247);
    m.apply(i);
    m
}

/// Test entry: a central `tx read` of handle 3 unless overridden.
struct E(LogEntry);

fn entry(dir: LogDir, op: LogOp) -> E {
    E(LogEntry {
        seq: 0,
        ts_ms: 1000.0,
        role: LogRole::Central,
        dir,
        op,
        address: Some(RA.into()),
        service_uuid: None,
        char_uuid: None,
        handle: Some(3),
        value: None,
        ok: true,
        message: None,
        duration_ms: None,
        decoded: None,
        origin: None,
    })
}

impl E {
    fn value(mut self, v: &str) -> E {
        self.0.value = Some(v.into());
        self
    }
    fn duration(mut self, ms: f64) -> E {
        self.0.duration_ms = Some(ms);
        self
    }
    fn message(mut self, m: &str) -> E {
        self.0.message = Some(m.into());
        self
    }
    fn handle(mut self, h: Option<u16>) -> E {
        self.0.handle = h;
        self
    }
    fn failed(mut self) -> E {
        self.0.ok = false;
        self
    }
}

fn ingest(m: &mut ConnModel, entries: Vec<E>) {
    let v: Vec<LogEntry> = entries.into_iter().map(|e| e.0).collect();
    m.ingest_log(&v);
}

#[test]
fn takes_read_results_and_notifications_as_latest_value_with_history() {
    let mut m = base();
    let decoded = vec![DecodedField {
        name: "Level".into(),
        value: "80".into(),
        raw: "50".into(),
        unit: Some("%".into()),
        error: None,
    }];
    let mut rx = entry(LogDir::Rx, LogOp::Read).value("50").duration(12.0);
    rx.0.decoded = Some(decoded.clone());
    ingest(
        &mut m,
        vec![
            entry(LogDir::Tx, LogOp::Read),
            rx,
            entry(LogDir::Rx, LogOp::Notify).value("4F"),
        ],
    );
    let rt = m.runtime(RA, 3).expect("runtime");
    assert_eq!(rt.value.as_deref(), Some("4F"));
    assert_eq!(rt.op, Some(LogOp::Notify));
    assert_eq!(rt.count, 2);
    let hist: Vec<_> = rt.history.iter().map(|h| h.value.as_str()).collect();
    assert_eq!(hist, ["50", "4F"]);
    assert_eq!(rt.subscription, SubscribeMode::Notify, "implied by traffic");
    assert_eq!(rt.decoded, None, "decoded of the latest value");
}

#[test]
fn history_is_capped() {
    let mut m = base();
    let batch: Vec<E> = (0..40)
        .map(|i| entry(LogDir::Rx, LogOp::Notify).value(&format!("{i:02X}")))
        .collect();
    ingest(&mut m, batch);
    let rt = m.runtime(RA, 3).expect("runtime");
    assert_eq!(rt.count, 40);
    assert_eq!(rt.history.len(), VALUE_HISTORY_LENGTH);
    assert_eq!(rt.history.front().map(|h| h.value.as_str()), Some("08"));
    assert_eq!(rt.history.back().map(|h| h.value.as_str()), Some("27"));
}

#[test]
fn applies_subscribe_on_the_successful_outcome_only() {
    let mut m = base();
    ingest(
        &mut m,
        vec![entry(LogDir::Tx, LogOp::Subscribe).message("indicate")],
    );
    assert_eq!(m.subscription(RA, 3), SubscribeMode::None);
    ingest(
        &mut m,
        vec![entry(LogDir::Info, LogOp::Subscribe).duration(20.0)],
    );
    assert_eq!(m.subscription(RA, 3), SubscribeMode::Indicate);
    ingest(
        &mut m,
        vec![entry(LogDir::Tx, LogOp::Subscribe).message("none")],
    );
    ingest(
        &mut m,
        vec![
            entry(LogDir::Error, LogOp::Subscribe)
                .failed()
                .message("gattError: x"),
        ],
    );
    let rt = m.runtime(RA, 3).expect("runtime");
    assert_eq!(rt.subscription, SubscribeMode::Indicate);
    assert_eq!(
        rt.last_error.as_ref().map(|e| e.message.as_str()),
        Some("gattError: x")
    );
    // The outcome message naming the mode is understood without a pending request.
    ingest(
        &mut m,
        vec![
            entry(LogDir::Info, LogOp::Subscribe)
                .message("none")
                .duration(3.0),
        ],
    );
    assert_eq!(m.subscription(RA, 3), SubscribeMode::None);
}

#[test]
fn tracks_writes_and_cccd_descriptor_writes() {
    let mut m = base();
    ingest(&mut m, vec![entry(LogDir::Tx, LogOp::Write).value("0102")]);
    let w = m
        .runtime(RA, 3)
        .and_then(|r| r.last_write.clone())
        .expect("write");
    assert_eq!(
        (w.value.as_str(), w.ok, w.with_response),
        ("0102", None, true)
    );
    ingest(
        &mut m,
        vec![entry(LogDir::Info, LogOp::Write).duration(9.0)],
    );
    assert_eq!(
        m.runtime(RA, 3).and_then(|r| r.last_write.as_ref()?.ok),
        Some(true)
    );
    ingest(
        &mut m,
        vec![
            entry(LogDir::Tx, LogOp::DescWrite)
                .handle(Some(4))
                .value("0100"),
            entry(LogDir::Info, LogOp::DescWrite)
                .handle(Some(4))
                .duration(5.0),
        ],
    );
    assert_eq!(m.desc_value(RA, 4).map(|d| d.value.as_str()), Some("0100"));
    assert_eq!(m.subscription(RA, 3), SubscribeMode::Notify);
    // A failed write marks the last write and keeps the error.
    ingest(
        &mut m,
        vec![
            entry(LogDir::Tx, LogOp::WriteNoRsp).value("FF"),
            entry(LogDir::Error, LogOp::WriteNoRsp)
                .failed()
                .message("timeout: x"),
        ],
    );
    let rt = m.runtime(RA, 3).expect("runtime");
    let w = rt.last_write.as_ref().expect("write");
    assert_eq!((w.ok, w.with_response), (Some(false), false));
    assert_eq!(
        rt.last_error.as_ref().map(|e| e.op),
        Some(LogOp::WriteNoRsp)
    );
    // Descriptor reads.
    ingest(
        &mut m,
        vec![
            entry(LogDir::Rx, LogOp::DescRead)
                .handle(Some(4))
                .value("0200")
                .duration(1.0),
        ],
    );
    assert_eq!(m.desc_value(RA, 4).map(|d| d.value.as_str()), Some("0200"));
}

#[test]
fn ignores_non_central_handle_less_and_unknown_address_entries() {
    let mut m = base();
    let mut peri = entry(LogDir::Rx, LogOp::NotifySent).value("01");
    peri.0.role = LogRole::Peripheral;
    let mut other = entry(LogDir::Rx, LogOp::Notify).value("01");
    other.0.address = Some(B.into());
    ingest(
        &mut m,
        vec![
            peri,
            entry(LogDir::Rx, LogOp::Notify).handle(None).value("01"),
            other,
        ],
    );
    assert!(m.runtime.is_empty());
}

#[test]
fn disconnect_drops_runtime_and_pending_state() {
    let mut m = base();
    ingest(
        &mut m,
        vec![
            entry(LogDir::Rx, LogOp::Notify).value("01"),
            entry(LogDir::Tx, LogOp::Subscribe).message("notify"),
            entry(LogDir::Tx, LogOp::DescWrite)
                .handle(Some(4))
                .value("0100"),
        ],
    );
    assert!(m.runtime(RA, 3).is_some());
    m.apply(info(RA, Disconnected, None));
    assert!(m.runtime.is_empty() && m.desc_values.is_empty());
    assert!(m.pending_subscribe.is_empty() && m.pending_desc_write.is_empty());
    // Late entries of the old link are ignored.
    ingest(&mut m, vec![entry(LogDir::Rx, LogOp::Notify).value("02")]);
    assert!(m.runtime.is_empty());
}

#[test]
fn parses_modes_and_cccd_values() {
    assert_eq!(parse_mode(Some("Indicate")), Some(SubscribeMode::Indicate));
    assert_eq!(
        parse_mode(Some("mode: notify")),
        Some(SubscribeMode::Notify)
    );
    assert_eq!(parse_mode(Some("none")), Some(SubscribeMode::None));
    assert_eq!(parse_mode(Some("notifyx")), None);
    assert_eq!(parse_mode(None), None);
    assert_eq!(cccd_mode("0200"), Some(SubscribeMode::Indicate));
    assert_eq!(cccd_mode("0100"), Some(SubscribeMode::Notify));
    assert_eq!(cccd_mode("0000"), Some(SubscribeMode::None));
    assert_eq!(cccd_mode("0"), None);
}
