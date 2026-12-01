//! Simulated peripheral (GATT server) and beacon,
//! with the event, log and error semantics of `win/peripheral.rs` / `win/beacon.rs`:
//!
//! - `peripheral_start` logs the request (`peripheral/tx/advStart`), validates the profile and
//!   its responders (shared [`crate::peripheral_logic`]), "creates" one provider per service
//!   (the OS-reserved 0x1800 / 0x1801 are refused like Windows may do), logs each provider's
//!   advertising status change and the outcome (message = aggregated advertising status), and
//!   emits `peripheral:state`;
//! - while a connectable profile runs, two virtual Centrals use it:
//!   client A subscribes after 1.5 s and reads or writes every 3.5 s; client B joins after 9 s
//!   (subscribes, one request), leaves 14 s later and comes back after 20 s, and so on. Their
//!   requests are answered from the value store and logged as `peripheral/rx/readRequest` /
//!   `writeRequest` (address = client); writes fire the profile's responders; subscription
//!   changes log `peripheral/info/subscribers` per characteristic and emit `peripheral:state`;
//! - `peripheral_notify` (and responders) log `peripheral/tx/notifySent` with the number of
//!   subscribed clients the value was sent to; `peripheral_set_value` only emits state;
//! - beacon start/stop log like `win/beacon.rs` (the simulated radio is always on).
//!
//! With [`super::SimOptions::no_peripheral`] the adapter has no peripheral role: the GATT server
//! commands answer like the WinRT backend on such an adapter (`unsupported`, nothing runs).
//! The beacon keeps working (it only needs the advertisement publisher, which a Central-only
//! adapter may still have; the UI says so).
//!
//! Each running session has a generation number; client tasks and late responder firings of a
//! stopped session change nothing (as the WinRT handlers).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::backend::BackendContext;
use crate::error::{CoreError, CoreResult};
use crate::events::CoreEvent;
use crate::packet_log::LogDraft;
use crate::pattern::{BytePattern, PatternByte};
use crate::peripheral_logic::{
    CompiledResponder, apply_write, check_beacon_data, compile_responders, notify_sent_message,
    origin_prefix, read_slice, running_state, subscribers_message, triggered,
    write_request_message,
};
use crate::types::{LogDir, LogOp, PeripheralCharProperty, PeripheralProfile, PeripheralState};
use crate::{hex, uuid};

use super::rng::Rng;

/// The virtual Centrals.
const CLIENT_A: &str = "00:00:5E:00:53:04";
const CLIENT_B: &str = "00:00:5E:00:53:05";
/// Client A: first subscription, first request, request period.
const A_SUBSCRIBE: Duration = Duration::from_millis(1500);
const A_FIRST: Duration = Duration::from_millis(2500);
const A_PERIOD: Duration = Duration::from_millis(3500);
/// Client B: first join, stay, absence.
const B_JOIN: Duration = Duration::from_millis(9000);
const B_STAY: Duration = Duration::from_millis(14_000);
const B_AWAY: Duration = Duration::from_millis(20_000);
/// 16-bit services Windows reserves for itself (refused here too).
const RESERVED_SERVICES: [u16; 2] = [0x1800, 0x1801];

pub(crate) struct PeripheralArea {
    /// `false`: the adapter has no peripheral role (`SimOptions::no_peripheral`): the GATT
    /// server is unsupported, the beacon is not affected.
    supported: bool,
    shared: Arc<PeriShared>,
    /// Serializes start/stop.
    op: tokio::sync::Mutex<()>,
    beacon: tokio::sync::Mutex<Option<BeaconSession>>,
}

struct PeriShared {
    ctx: BackendContext,
    inner: Mutex<Option<PeriSession>>,
    next_epoch: AtomicU64,
    rng: Mutex<Rng>,
}

struct PeriSession {
    epoch: u64,
    profile_id: String,
    chars: Vec<LocalChar>,
    /// Char UUID → value (first match wins for duplicate UUIDs, contract limitation).
    values: BTreeMap<String, Vec<u8>>,
    /// Char UUID → subscribed client addresses.
    subscribers: BTreeMap<String, Vec<String>>,
    responders: Arc<Vec<CompiledResponder>>,
    /// Advertising status per service (`GattServiceProviderAdvertisementStatus` values).
    statuses: Vec<i32>,
    /// Pattern of each responder (by profile order) for plausible client writes.
    write_hints: Vec<(String, BytePattern)>,
    clients: Vec<JoinHandle<()>>,
}

#[derive(Clone)]
struct LocalChar {
    uuid: String,
    service_uuid: String,
    props: Vec<PeripheralCharProperty>,
}

impl LocalChar {
    fn has(&self, p: PeripheralCharProperty) -> bool {
        self.props.contains(&p)
    }
    fn readable(&self) -> bool {
        self.has(PeripheralCharProperty::Read)
    }
    fn writable(&self) -> bool {
        self.has(PeripheralCharProperty::Write)
            || self.has(PeripheralCharProperty::WriteWithoutResponse)
    }
    fn notifiable(&self) -> bool {
        self.has(PeripheralCharProperty::Notify) || self.has(PeripheralCharProperty::Indicate)
    }
}

struct BeaconSession;

impl PeriSession {
    fn state(&self) -> PeripheralState {
        running_state(
            &self.profile_id,
            &self.statuses,
            &self.subscribers,
            &self.values,
        )
    }

    fn char(&self, uuid: &str) -> Option<&LocalChar> {
        self.chars.iter().find(|c| c.uuid == uuid)
    }
}

impl PeriShared {
    fn emit_state(&self, state: PeripheralState) {
        self.ctx.events.emit(CoreEvent::PeripheralState(state));
    }

    /// Run `f` on the current session (if `epoch` is given, only if it is that generation).
    fn with_session<R>(
        &self,
        epoch: Option<u64>,
        f: impl FnOnce(&mut PeriSession) -> R,
    ) -> Option<R> {
        let mut g = self.inner.lock();
        match g.as_mut() {
            Some(s) if epoch.is_none_or(|e| e == s.epoch) => Some(f(s)),
            _ => None,
        }
    }

    fn latency(&self) -> Duration {
        self.rng.lock().millis(15.0, 45.0)
    }
}

fn teardown(s: PeriSession) {
    for t in &s.clients {
        t.abort();
    }
}

impl Drop for PeripheralArea {
    fn drop(&mut self) {
        if let Some(s) = self.shared.inner.lock().take() {
            teardown(s);
        }
    }
}

impl PeripheralArea {
    pub(crate) fn new(ctx: &BackendContext, supported: bool, rng: Rng) -> Self {
        Self {
            supported,
            shared: Arc::new(PeriShared {
                ctx: ctx.clone(),
                inner: Mutex::new(None),
                next_epoch: AtomicU64::new(1),
                rng: Mutex::new(rng),
            }),
            op: tokio::sync::Mutex::new(()),
            beacon: tokio::sync::Mutex::new(None),
        }
    }

    pub(crate) fn supported(&self) -> bool {
        self.supported
    }

    // ───────────────────────────── GATT server ─────────────────────────────

    pub(crate) async fn start(&self, profile: PeripheralProfile) -> CoreResult<()> {
        let _op = self.op.lock().await;
        let shared = &self.shared;
        shared.ctx.log.log(
            LogDraft::peripheral(LogDir::Tx, LogOp::AdvStart)
                .message(format!("GATT server, profile \"{}\"", profile.name)),
        );
        let t0 = Instant::now();
        let r = if shared.inner.lock().is_some() {
            Err(CoreError::busy(
                "peripheral already running (stop it first)",
            ))
        } else {
            self.start_session(&profile).await
        };
        let done = LogDraft::peripheral(LogDir::Info, LogOp::AdvStart).duration(t0.elapsed());
        match r {
            Ok(state) => {
                shared
                    .ctx
                    .log
                    .log(done.message(state.advertising_status.clone()));
                shared.emit_state(state);
                Ok(())
            }
            Err(e) => {
                shared.ctx.log.log(done.failed(&e));
                Err(e)
            }
        }
    }

    /// Validate, "create" the providers, publish the session and start advertising.
    async fn start_session(&self, profile: &PeripheralProfile) -> CoreResult<PeripheralState> {
        let shared = &self.shared;
        if profile.services.is_empty() {
            return Err(CoreError::invalid_argument("profile has no services"));
        }
        let responders = Arc::new(compile_responders(profile)?);
        if !self.supported {
            return Err(CoreError::unsupported(
                "this Bluetooth adapter does not support the peripheral role (GATT server)",
            ));
        }
        tokio::time::sleep(shared.latency()).await;
        if let Some(svc) = profile.services.iter().find(|s| {
            uuid::parse(&s.uuid)
                .ok()
                .and_then(uuid::to_u16)
                .is_some_and(|u| RESERVED_SERVICES.contains(&u))
        }) {
            // `check_bluetooth_error(NotSupported, "creating service …")` in win/peripheral.rs.
            return Err(CoreError::unsupported(format!(
                "creating service {}: not supported",
                svc.uuid
            )));
        }

        let mut chars = Vec::new();
        let mut values = BTreeMap::new();
        for svc in &profile.services {
            for c in &svc.characteristics {
                let initial = hex::decode(&c.initial_value)?;
                values.entry(c.uuid.clone()).or_insert(initial);
                chars.push(LocalChar {
                    uuid: c.uuid.clone(),
                    service_uuid: svc.uuid.clone(),
                    props: c.properties.clone(),
                });
            }
        }
        let write_hints = profile
            .responders
            .iter()
            .filter_map(|r| {
                let m = r.r#match.as_deref()?;
                Some((r.on_write_char.clone(), BytePattern::parse(m).ok()?))
            })
            .collect();
        let epoch = shared.next_epoch.fetch_add(1, Ordering::Relaxed);
        let service_uuids: Vec<String> = profile.services.iter().map(|s| s.uuid.clone()).collect();
        let session = PeriSession {
            epoch,
            profile_id: profile.id.clone(),
            chars,
            values,
            subscribers: BTreeMap::new(),
            responders,
            statuses: vec![0; service_uuids.len()],
            write_hints,
            clients: Vec::new(),
        };
        // Publish before advertising so the first requests already find the session.
        *shared.inner.lock() = Some(session);

        // Every provider moves created → started (`AdvertisementStatusChanged`).
        for (idx, svc) in service_uuids.iter().enumerate() {
            let state = shared.with_session(Some(epoch), |s| {
                if let Some(st) = s.statuses.get_mut(idx) {
                    *st = 2;
                }
                s.state()
            });
            let Some(state) = state else { break };
            shared.ctx.log.log(
                LogDraft::peripheral(LogDir::Info, LogOp::AdvStart)
                    .service(svc.clone())
                    .message(format!("service {svc}: advertising started")),
            );
            shared.emit_state(state);
        }

        if profile.connectable {
            let weak = Arc::downgrade(shared);
            let a = tokio::spawn(client_a(weak.clone(), epoch));
            let b = tokio::spawn(client_b(weak, epoch));
            shared.with_session(Some(epoch), |s| s.clients.extend([a, b]));
        }
        shared
            .with_session(Some(epoch), |s| s.state())
            .ok_or_else(|| CoreError::cancelled("peripheral stopped while starting"))
    }

    pub(crate) async fn stop(&self) -> CoreResult<()> {
        let _op = self.op.lock().await;
        let shared = &self.shared;
        let Some(session) = shared.inner.lock().take() else {
            return Ok(());
        };
        let t0 = Instant::now();
        teardown(session);
        shared.ctx.log.log(
            LogDraft::peripheral(LogDir::Tx, LogOp::AdvStop)
                .message("GATT server stopped")
                .duration(t0.elapsed()),
        );
        shared.emit_state(PeripheralState::stopped());
        Ok(())
    }

    pub(crate) fn state(&self) -> PeripheralState {
        self.shared
            .with_session(None, |s| s.state())
            .unwrap_or_else(PeripheralState::stopped)
    }

    pub(crate) fn set_value(&self, char_uuid: &str, value: &[u8]) -> CoreResult<()> {
        let shared = &self.shared;
        let state = shared
            .with_session(None, |s| {
                if s.char(char_uuid).is_none() {
                    return Err(CoreError::not_found(format!(
                        "characteristic {char_uuid} is not in the running profile"
                    )));
                }
                s.values.insert(char_uuid.to_owned(), value.to_vec());
                Ok(s.state())
            })
            .unwrap_or_else(|| Err(CoreError::invalid_argument("peripheral not running")))?;
        shared.emit_state(state);
        Ok(())
    }

    pub(crate) async fn notify(&self, char_uuid: &str, value: &[u8]) -> CoreResult<u32> {
        notify(&self.shared, None, char_uuid, value, None).await
    }

    // ───────────────────────────── beacon ─────────────────────────────

    pub(crate) async fn beacon_start(&self, company_id: u16, data: &[u8]) -> CoreResult<()> {
        let mut guard = self.beacon.lock().await;
        // A running beacon is replaced silently (as `win/beacon.rs`).
        guard.take();
        let log = &self.shared.ctx.log;
        log.log(
            LogDraft::peripheral(LogDir::Tx, LogOp::AdvStart)
                .value_bytes(data)
                .message(format!("beacon, company 0x{company_id:04X}")),
        );
        let t0 = Instant::now();
        let r = match check_beacon_data(data) {
            Err(e) => Err(e),
            // The beacon does not need the peripheral role (a Central-only adapter can still
            // run the advertisement publisher), so `supported` is not checked here.
            Ok(()) => {
                tokio::time::sleep(self.shared.latency()).await;
                Ok(())
            }
        };
        let done = LogDraft::peripheral(LogDir::Info, LogOp::AdvStart)
            .value_bytes(data)
            .duration(t0.elapsed());
        match r {
            Ok(()) => {
                *guard = Some(BeaconSession);
                log.log(done.message("beacon started"));
                Ok(())
            }
            Err(e) => {
                log.log(done.failed(&e));
                Err(e)
            }
        }
    }

    pub(crate) async fn beacon_stop(&self) -> CoreResult<()> {
        if self.beacon.lock().await.take().is_none() {
            return Ok(());
        }
        self.shared
            .ctx
            .log
            .log(LogDraft::peripheral(LogDir::Tx, LogOp::AdvStop).message("beacon stopped"));
        Ok(())
    }
}

// ───────────────────────────── notify ─────────────────────────────

/// Update the value and "send" it to the subscribed clients; logs `peripheral/tx/notifySent`.
/// `epoch` pins the session (responders); `origin` prefixes the log message.
async fn notify(
    shared: &Arc<PeriShared>,
    epoch: Option<u64>,
    uuid: &str,
    value: &[u8],
    origin: Option<&str>,
) -> CoreResult<u32> {
    let t0 = Instant::now();
    let base = LogDraft::peripheral(LogDir::Tx, LogOp::NotifySent)
        .char_uuid(uuid.to_owned())
        .value_bytes(value);
    let prefix = origin_prefix(origin);
    let prep = shared
        .with_session(epoch, |s| {
            let ch = s.char(uuid).cloned().ok_or_else(|| {
                CoreError::not_found(format!(
                    "characteristic {uuid} is not in the running profile"
                ))
            })?;
            if !ch.notifiable() {
                return Err(CoreError::invalid_argument(format!(
                    "characteristic {uuid} has neither notify nor indicate"
                )));
            }
            s.values.insert(uuid.to_owned(), value.to_vec());
            let sent = s.subscribers.get(uuid).map_or(0, Vec::len);
            Ok((ch, sent, s.state()))
        })
        .unwrap_or_else(|| Err(CoreError::invalid_argument("peripheral not running")));
    let (ch, sent, state) = match prep {
        Ok(x) => x,
        Err(e) => {
            let d = base.failed(&e);
            let m = format!("{prefix}{}", d.message.clone().unwrap_or_default());
            shared.ctx.log.log(d.message(m));
            return Err(e);
        }
    };
    shared.emit_state(state);
    if sent > 0 {
        // Air time of the notifications (and of the indication confirmations).
        tokio::time::sleep(shared.latency()).await;
    }
    let sent = u32::try_from(sent).unwrap_or(u32::MAX);
    shared.ctx.log.log(
        base.service(ch.service_uuid)
            .duration(t0.elapsed())
            .message(notify_sent_message(&prefix, sent, &[])),
    );
    Ok(sent)
}

// ───────────────────────────── virtual Centrals ─────────────────────────────

/// Client A: subscribes to everything it can, then reads or writes periodically.
async fn client_a(shared: Weak<PeriShared>, epoch: u64) {
    tokio::time::sleep(A_SUBSCRIBE).await;
    if !set_subscribed(&shared, epoch, CLIENT_A, true) {
        return;
    }
    tokio::time::sleep(A_FIRST - A_SUBSCRIBE).await;
    loop {
        if !client_request(&shared, epoch, CLIENT_A) {
            return;
        }
        tokio::time::sleep(A_PERIOD).await;
    }
}

/// Client B: joins (subscribes, one request), leaves, comes back.
async fn client_b(shared: Weak<PeriShared>, epoch: u64) {
    tokio::time::sleep(B_JOIN).await;
    loop {
        if !set_subscribed(&shared, epoch, CLIENT_B, true)
            || !client_request(&shared, epoch, CLIENT_B)
        {
            return;
        }
        tokio::time::sleep(B_STAY).await;
        if !set_subscribed(&shared, epoch, CLIENT_B, false) {
            return;
        }
        tokio::time::sleep(B_AWAY).await;
    }
}

/// Subscribe `client` to (or unsubscribe it from) every notifiable characteristic. Each
/// changed characteristic logs `peripheral/info/subscribers` and emits state (as WinRT's
/// `SubscribedClientsChanged`). `false` once the session is gone.
fn set_subscribed(shared: &Weak<PeriShared>, epoch: u64, client: &str, on: bool) -> bool {
    let Some(shared) = shared.upgrade() else {
        return false;
    };
    let changes = shared.with_session(Some(epoch), |s| {
        let notifiable: Vec<LocalChar> =
            s.chars.iter().filter(|c| c.notifiable()).cloned().collect();
        let mut changes = Vec::new();
        for c in notifiable {
            // Duplicate UUIDs share one subscriber list (the first characteristic wins).
            if changes
                .iter()
                .any(|(u, _, _, _): &(String, _, _, _)| *u == c.uuid)
            {
                continue;
            }
            let list = s.subscribers.entry(c.uuid.clone()).or_default();
            let had = list.iter().any(|a| a == client);
            if had == on {
                continue;
            }
            if on {
                list.push(client.to_owned());
            } else {
                list.retain(|a| a != client);
            }
            let clients = list.clone();
            changes.push((c.uuid, c.service_uuid, clients, s.state()));
        }
        changes
    });
    let Some(changes) = changes else {
        return false;
    };
    for (char_uuid, service_uuid, clients, state) in changes {
        shared.ctx.log.log(
            LogDraft::peripheral(LogDir::Info, LogOp::Subscribers)
                .service(service_uuid)
                .char_uuid(char_uuid)
                .message(subscribers_message(&clients)),
        );
        shared.emit_state(state);
    }
    true
}

/// What a client request did (logged outside the session lock).
enum Request {
    Read {
        ch: LocalChar,
        value: Vec<u8>,
    },
    Write {
        ch: LocalChar,
        value: Vec<u8>,
        with_response: bool,
        state: PeripheralState,
        responders: Arc<Vec<CompiledResponder>>,
    },
}

/// One read or write of `client`. `false` once the session is gone.
fn client_request(shared: &Weak<PeriShared>, epoch: u64, client: &str) -> bool {
    let Some(shared) = shared.upgrade() else {
        return false;
    };
    let req = shared.with_session(Some(epoch), |s| {
        let mut rng = shared.rng.lock();
        let readable: Vec<&LocalChar> = s.chars.iter().filter(|c| c.readable()).collect();
        let writable: Vec<&LocalChar> = s.chars.iter().filter(|c| c.writable()).collect();
        if readable.is_empty() && writable.is_empty() {
            return None;
        }
        let write = !writable.is_empty() && (readable.is_empty() || rng.chance(0.6));
        if write {
            let ch = writable[rng.below(writable.len() as u64) as usize].clone();
            let value = pick_write_value(&mut rng, &s.write_hints, &ch.uuid);
            let with_response = match (
                ch.has(PeripheralCharProperty::Write),
                ch.has(PeripheralCharProperty::WriteWithoutResponse),
            ) {
                (true, true) => rng.chance(0.5),
                (w, _) => w,
            };
            drop(rng);
            let stored = s.values.entry(ch.uuid.clone()).or_default();
            // A full write (offset 0) of at most 6 bytes always fits.
            apply_write(stored, 0, &value).ok()?;
            Some(Request::Write {
                ch,
                value,
                with_response,
                state: s.state(),
                responders: s.responders.clone(),
            })
        } else {
            let ch = readable[rng.below(readable.len() as u64) as usize].clone();
            let stored = s.values.get(&ch.uuid).cloned().unwrap_or_default();
            let value = read_slice(&stored, 0)
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            Some(Request::Read { ch, value })
        }
    });
    let Some(req) = req else { return false };
    let draft = |op: LogOp, ch: &LocalChar| {
        LogDraft::peripheral(LogDir::Rx, op)
            .service(ch.service_uuid.clone())
            .char_uuid(ch.uuid.clone())
            .address_str(client.to_owned())
    };
    match req {
        None => {}
        Some(Request::Read { ch, value }) => {
            shared
                .ctx
                .log
                .log(draft(LogOp::ReadRequest, &ch).value_bytes(&value));
        }
        Some(Request::Write {
            ch,
            value,
            with_response,
            state,
            responders,
        }) => {
            shared.ctx.log.log(
                draft(LogOp::WriteRequest, &ch)
                    .value_bytes(&value)
                    .message(write_request_message(with_response, 0)),
            );
            shared.emit_state(state);
            for t in triggered(responders.as_slice(), &ch.uuid, &value) {
                let shared = shared.clone();
                tokio::spawn(async move {
                    if t.delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(t.delay_ms)).await;
                    }
                    // Logged (and failures reported) by `notify` itself.
                    let _ = notify(
                        &shared,
                        Some(epoch),
                        &t.notify_char,
                        &t.value,
                        Some("responder"),
                    )
                    .await;
                });
            }
        }
    }
    true
}

/// A value a client could plausibly write: often one that matches a
/// responder pattern of that characteristic, sometimes "PING"/"hello", otherwise 1–4 random
/// bytes.
fn pick_write_value(rng: &mut Rng, hints: &[(String, BytePattern)], char_uuid: &str) -> Vec<u8> {
    let patterns: Vec<&BytePattern> = hints
        .iter()
        .filter(|(u, _)| u == char_uuid)
        .map(|(_, p)| p)
        .collect();
    if !patterns.is_empty() && rng.chance(0.6) {
        let p = patterns[rng.below(patterns.len() as u64) as usize];
        let mut v: Vec<u8> = p
            .bytes
            .iter()
            .map(|b| match b {
                PatternByte::Exact(x) => *x,
                PatternByte::Any => rng.below(256) as u8,
            })
            .collect();
        if p.prefix {
            for _ in 0..rng.below(3) {
                v.push(rng.below(256) as u8);
            }
        }
        return v;
    }
    if rng.chance(0.3) {
        let text: &[u8] = if rng.chance(0.5) { b"PING" } else { b"hello" };
        return text.to_vec();
    }
    (0..1 + rng.below(4))
        .map(|_| rng.below(256) as u8)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_values_follow_patterns() {
        let mut rng = Rng::new(7);
        let hints = vec![(
            "c".to_owned(),
            BytePattern::parse("50??*").expect("pattern"),
        )];
        let mut matched = 0;
        for _ in 0..200 {
            let v = pick_write_value(&mut rng, &hints, "c");
            assert!(!v.is_empty() && v.len() <= 6, "{v:?}");
            if hints[0].1.matches(&v) {
                matched += 1;
            }
        }
        // ~60 % pick the pattern (plus the odd random/"PING" value that happens to match).
        assert!((90..=160).contains(&matched), "{matched}");
        for _ in 0..50 {
            let v = pick_write_value(&mut rng, &hints, "other");
            assert!((1..=5).contains(&v.len()), "{v:?}");
        }
    }
}
