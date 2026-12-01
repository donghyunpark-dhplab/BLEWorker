//! Central connections.
//!
//! Kept current by `central:connection` ([`ConnModel::apply`]); per-handle latest values and
//! subscription state are derived from `log:batch` ([`ConnModel::ingest_log`]) —
//! notification values reach the UI only through the log stream.
//!
//! Public read API for other screens (scanner, macros): [`ConnModel::connections`] (in the
//! order the connections appeared), [`ConnModel::get`], [`ConnModel::is_connected`],
//! [`ConnModel::counts`] / [`ConnModel::summary`].
//!
//! Derivation rules (`crates/ble-core/src/backend.rs`):
//!  - `central/rx/read` (ok, handle, value) and `central/rx/notify|indicate` → latest value of
//!    that characteristic handle (+ decoded, + short history).
//!  - `central/tx/write|writeNoRsp` → `last_write` (pending); the outcome entry resolves it.
//!  - `central/tx/subscribe` (message = mode) → pending; the successful outcome applies it
//!    (an outcome message naming the mode is understood too). Notify/indicate traffic implies
//!    the mode. A successful `descWrite` to a CCCD (0x2902) also sets the mode.
//!  - `central/rx/descRead` and successful `descWrite` → descriptor value (handle = descriptor).
//!  - Failed outcomes (`dir:error`) are kept as `last_error` of the handle.
//!  - Disconnected → per-address runtime is dropped.
//!  - Entries for addresses that are not in the table are ignored (a late batch after the
//!    `disconnected` event must not recreate state).
//!
//! Events vs. command results: events and command results travel separate paths, so a result
//! can arrive after the event that supersedes it (e.g. `disconnected`). Events are
//! authoritative: capture [`ConnModel::event_seq`] before issuing a command and hand it to the
//! `apply_*_result` method, which writes only if no `central:connection` event for that
//! address arrived meanwhile.

pub mod value_input;
pub mod view;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, VecDeque};

use ble_core::types::{
    ConnectionInfo, ConnectionState, DecodedField, GattService, LogDir, LogEntry, LogOp, LogRole,
    SubscribeMode,
};

/// Values kept per characteristic for the history list.
pub const VALUE_HISTORY_LENGTH: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub struct ValueSample {
    pub ts_ms: f64,
    pub value: String,
    pub op: LogOp,
}

/// Last value written; `ok = None` while the write is in flight.
#[derive(Debug, Clone, PartialEq)]
pub struct LastWrite {
    pub value: String,
    pub ts_ms: f64,
    pub ok: Option<bool>,
    pub with_response: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LastError {
    pub op: LogOp,
    pub message: String,
    pub ts_ms: f64,
}

/// Runtime state of one characteristic (by declaration handle).
#[derive(Debug, Clone, PartialEq)]
pub struct CharRuntime {
    /// Latest value (read / notify / indicate), `None` until one arrives.
    pub value: Option<String>,
    pub ts_ms: Option<f64>,
    pub op: Option<LogOp>,
    /// As decoded by the core when the value was logged.
    pub decoded: Option<Vec<DecodedField>>,
    /// Number of values received for this handle since connecting.
    pub count: u64,
    /// Most recent values, oldest first (at most [`VALUE_HISTORY_LENGTH`]).
    pub history: VecDeque<ValueSample>,
    pub subscription: SubscribeMode,
    pub last_write: Option<LastWrite>,
    pub last_error: Option<LastError>,
}

impl Default for CharRuntime {
    fn default() -> Self {
        CharRuntime {
            value: None,
            ts_ms: None,
            op: None,
            decoded: None,
            count: 0,
            history: VecDeque::new(),
            subscription: SubscribeMode::None,
            last_write: None,
            last_error: None,
        }
    }
}

impl CharRuntime {
    fn push_value(&mut self, e: &LogEntry, value: &str) {
        self.value = Some(value.to_owned());
        self.ts_ms = Some(e.ts_ms);
        self.op = Some(e.op);
        self.decoded = e.decoded.clone();
        self.count += 1;
        if self.history.len() >= VALUE_HISTORY_LENGTH {
            self.history.pop_front();
        }
        self.history.push_back(ValueSample {
            ts_ms: e.ts_ms,
            value: value.to_owned(),
            op: e.op,
        });
    }

    fn set_error(&mut self, e: &LogEntry) {
        self.last_error = Some(LastError {
            op: e.op,
            message: e.message.clone().unwrap_or_default(),
            ts_ms: e.ts_ms,
        });
    }
}

/// Last read / written value of a descriptor.
#[derive(Debug, Clone, PartialEq)]
pub struct DescValue {
    pub value: String,
    pub ts_ms: f64,
}

/// Per-address event counters captured before an initial `central_connections` snapshot.
#[derive(Debug, Clone, Default)]
pub struct SeqSnapshot(HashMap<String, u64>);

#[derive(Debug, Default)]
pub struct ConnModel {
    /// Address → latest info. Entries with state `disconnected` are removed. Read-only outside
    /// this module (change it through [`ConnModel::apply`]); kept public for the scanner.
    pub connections: BTreeMap<String, ConnectionInfo>,
    /// Addresses in the order they appeared (sub-tab order).
    order: Vec<String>,
    /// Connection shown in the Connections tab.
    selected: Option<String>,
    /// Address → characteristic (declaration) handle → runtime state.
    runtime: HashMap<String, HashMap<u16, CharRuntime>>,
    /// Address → descriptor handle → last read / written value.
    desc_values: HashMap<String, HashMap<u16, DescValue>>,
    /// Selected characteristic per connection (kept across reconnects).
    selected_handle: HashMap<String, u16>,
    /// `central:connection` events processed per address. Never reset (see the module docs).
    event_seq: HashMap<String, u64>,
    /// Subscribe requests waiting for their outcome: (address, handle) → requested mode.
    pending_subscribe: HashMap<(String, u16), SubscribeMode>,
    /// Descriptor writes waiting for their outcome: (address, descriptor) → value.
    pending_desc_write: HashMap<(String, u16), String>,
}

impl ConnModel {
    // ───────────────────────────── read API ─────────────────────────────

    /// Connected / connecting devices, in the order they appeared.
    pub fn connections(&self) -> impl Iterator<Item = &ConnectionInfo> + '_ {
        self.order.iter().filter_map(|a| self.connections.get(a))
    }

    pub fn get(&self, address: &str) -> Option<&ConnectionInfo> {
        self.connections.get(address)
    }

    pub fn is_connected(&self, address: &str) -> bool {
        self.get(address)
            .is_some_and(|c| c.state == ConnectionState::Connected)
    }

    pub fn is_empty(&self) -> bool {
        self.connections.is_empty()
    }

    /// (connected, connecting)
    pub fn counts(&self) -> (usize, usize) {
        let connected = self
            .connections
            .values()
            .filter(|c| c.state == ConnectionState::Connected)
            .count();
        (connected, self.connections.len() - connected)
    }

    /// Status-bar value: `"2"` or `"2 (+1)"` while some are still connecting.
    pub fn summary(&self) -> String {
        match self.counts() {
            (c, 0) => c.to_string(),
            (c, p) => format!("{c} (+{p})"),
        }
    }

    /// The connection shown in the Connections tab: the selected one, else the first.
    pub fn selected(&self) -> Option<&ConnectionInfo> {
        self.selected
            .as_deref()
            .and_then(|a| self.connections.get(a))
            .or_else(|| self.connections().next())
    }

    pub fn select(&mut self, address: Option<&str>) {
        self.selected = address.map(str::to_owned);
    }

    pub fn selected_handle(&self, address: &str) -> Option<u16> {
        self.selected_handle.get(address).copied()
    }

    pub fn select_handle(&mut self, address: &str, handle: Option<u16>) {
        match handle {
            Some(h) => {
                self.selected_handle.insert(address.to_owned(), h);
            }
            None => {
                self.selected_handle.remove(address);
            }
        }
    }

    pub fn runtime(&self, address: &str, handle: u16) -> Option<&CharRuntime> {
        self.runtime.get(address)?.get(&handle)
    }

    pub fn subscription(&self, address: &str, handle: u16) -> SubscribeMode {
        self.runtime(address, handle)
            .map_or(SubscribeMode::None, |r| r.subscription)
    }

    pub fn desc_value(&self, address: &str, handle: u16) -> Option<&DescValue> {
        self.desc_values.get(address)?.get(&handle)
    }

    // ───────────────────────────── events ─────────────────────────────

    /// `central:connection` (the only place the event counter advances).
    pub fn apply(&mut self, info: ConnectionInfo) {
        *self.event_seq.entry(info.address.clone()).or_default() += 1;
        self.apply_info(info);
    }

    /// Stores the info (or drops the address when disconnected).
    fn apply_info(&mut self, info: ConnectionInfo) {
        let address = info.address.clone();
        if info.state == ConnectionState::Disconnected {
            self.forget(&address);
            return;
        }
        let known = self.connections.contains_key(&address);
        // Keep previously discovered services when an update omits them (e.g. pairing change).
        let mut info = info;
        if info.services.is_none()
            && info.state == ConnectionState::Connected
            && let Some(prev) = self.connections.get_mut(&address)
            && prev.services.is_some()
        {
            info.services = prev.services.take();
        }
        if !known {
            self.order.push(address.clone());
        }
        self.connections.insert(address.clone(), info);
        // A newly appearing connection becomes the selected one.
        if !(known && self.selected.is_some()) {
            self.selected = Some(address);
        }
    }

    fn forget(&mut self, address: &str) {
        self.connections.remove(address);
        self.order.retain(|a| a != address);
        self.runtime.remove(address);
        self.desc_values.remove(address);
        self.pending_subscribe.retain(|(a, _), _| a != address);
        self.pending_desc_write.retain(|(a, _), _| a != address);
        if self.selected.as_deref() == Some(address) {
            self.selected = self.order.first().cloned();
        }
    }

    /// `log:batch`: derives latest values, writes, subscriptions and descriptor values.
    pub fn ingest_log(&mut self, entries: &[LogEntry]) {
        for e in entries {
            if e.role != LogRole::Central {
                continue;
            }
            let (Some(a), Some(h)) = (e.address.as_deref(), e.handle) else {
                continue;
            };
            if !self.connections.contains_key(a) {
                continue;
            }
            self.ingest_one(e, a, h);
        }
    }

    fn rt(&mut self, address: &str, handle: u16) -> &mut CharRuntime {
        self.runtime
            .entry(address.to_owned())
            .or_default()
            .entry(handle)
            .or_default()
    }

    fn set_desc(&mut self, address: &str, handle: u16, value: String, ts_ms: f64) {
        self.desc_values
            .entry(address.to_owned())
            .or_default()
            .insert(handle, DescValue { value, ts_ms });
    }

    fn ingest_one(&mut self, e: &LogEntry, a: &str, h: u16) {
        let key = || (a.to_owned(), h);
        match e.op {
            LogOp::Read => {
                if e.dir == LogDir::Rx
                    && e.ok
                    && let Some(v) = &e.value
                {
                    self.rt(a, h).push_value(e, v);
                } else if e.dir == LogDir::Error {
                    self.rt(a, h).set_error(e);
                }
            }
            LogOp::Notify | LogOp::Indicate => {
                if e.dir == LogDir::Rx
                    && let Some(v) = &e.value
                {
                    let r = self.rt(a, h);
                    r.push_value(e, v);
                    if r.subscription == SubscribeMode::None {
                        r.subscription = if e.op == LogOp::Notify {
                            SubscribeMode::Notify
                        } else {
                            SubscribeMode::Indicate
                        };
                    }
                }
            }
            LogOp::Write | LogOp::WriteNoRsp => {
                let r = self.rt(a, h);
                if e.dir == LogDir::Tx {
                    // A single combined entry carries the duration (and the outcome).
                    let done = e.duration_ms.is_some();
                    r.last_write = Some(LastWrite {
                        value: e.value.clone().unwrap_or_default(),
                        ts_ms: e.ts_ms,
                        ok: done.then_some(e.ok),
                        with_response: e.op == LogOp::Write,
                    });
                } else if e.dir == LogDir::Error {
                    if let Some(w) = &mut r.last_write {
                        w.ok = Some(false);
                    }
                    r.set_error(e);
                } else if e.ok
                    && let Some(w) = &mut r.last_write
                {
                    w.ok = Some(true);
                }
            }
            LogOp::Subscribe => {
                let requested = parse_mode(e.message.as_deref());
                if e.dir == LogDir::Tx {
                    if let Some(m) = requested {
                        self.pending_subscribe.insert(key(), m);
                        if e.duration_ms.is_some() && e.ok {
                            self.rt(a, h).subscription = m;
                            self.pending_subscribe.remove(&key());
                        }
                    }
                } else if e.dir == LogDir::Error || !e.ok {
                    self.pending_subscribe.remove(&key());
                    self.rt(a, h).set_error(e);
                } else {
                    let mode = self.pending_subscribe.remove(&key()).or(requested);
                    if let Some(m) = mode {
                        self.rt(a, h).subscription = m;
                    }
                }
            }
            LogOp::DescRead => {
                if e.dir == LogDir::Rx
                    && e.ok
                    && let Some(v) = &e.value
                {
                    self.set_desc(a, h, v.clone(), e.ts_ms);
                }
            }
            LogOp::DescWrite => {
                if e.dir == LogDir::Tx
                    && e.duration_ms.is_none()
                    && let Some(v) = &e.value
                {
                    // Remember the written value until the outcome arrives.
                    self.pending_desc_write.insert(key(), v.clone());
                } else if e.ok && e.dir != LogDir::Error {
                    let value = if e.dir == LogDir::Tx {
                        self.pending_desc_write.remove(&key());
                        e.value.clone()
                    } else {
                        self.pending_desc_write.remove(&key())
                    };
                    if let Some(v) = value {
                        let services = self.connections.get(a).and_then(|c| c.services.as_deref());
                        let owner = view::is_cccd(services, h)
                            .then(|| view::char_of_descriptor(services, h))
                            .flatten();
                        let mode = cccd_mode(&v);
                        self.set_desc(a, h, v, e.ts_ms);
                        if let (Some(owner), Some(mode)) = (owner, mode) {
                            self.rt(a, owner).subscription = mode;
                        }
                    }
                } else {
                    self.pending_desc_write.remove(&key());
                }
            }
            _ => {}
        }
    }

    /// Sets the subscription after a successful `central_subscribe`. Never recreates state for
    /// a connection that is gone (late command result).
    pub fn set_subscription(&mut self, address: &str, handle: u16, mode: SubscribeMode) {
        if self.connections.contains_key(address) {
            self.rt(address, handle).subscription = mode;
        }
    }

    pub fn set_services(&mut self, address: &str, services: Vec<GattService>) {
        if let Some(c) = self.connections.get_mut(address) {
            c.services = Some(services);
        }
    }

    // ───────────────────────────── command results ─────────────────────────────

    /// Counter of `central:connection` events for `address` (capture before a command).
    pub fn event_seq(&self, address: &str) -> u64 {
        self.event_seq.get(address).copied().unwrap_or(0)
    }

    /// True when an event for `address` was processed after `seq` was captured.
    pub fn events_since(&self, address: &str, seq: u64) -> bool {
        self.event_seq(address) != seq
    }

    /// `central_connect` result: stored only if no event for the address arrived meanwhile;
    /// the connection is selected if it (still) exists.
    pub fn apply_connect_result(&mut self, seq: u64, info: ConnectionInfo) {
        let address = info.address.clone();
        if !self.events_since(&address, seq) {
            self.apply_info(info);
        }
        if self.connections.contains_key(&address) {
            self.selected = Some(address);
        }
    }

    /// `central_discover` result (the discover event already carries the services; a late
    /// result must not overwrite newer state).
    pub fn apply_discover_result(&mut self, address: &str, seq: u64, services: Vec<GattService>) {
        if !self.events_since(address, seq) {
            self.set_services(address, services);
        }
    }

    /// `central_subscribe` succeeded.
    pub fn apply_subscribe_result(
        &mut self,
        address: &str,
        seq: u64,
        handle: u16,
        mode: SubscribeMode,
    ) {
        if !self.events_since(address, seq) {
            self.set_subscription(address, handle, mode);
        }
    }

    /// Counters to capture right before requesting `central_connections` (a later snapshot
    /// request; the start-up one uses [`ConnModel::replace_all`]).
    #[cfg_attr(not(test), allow(dead_code, reason = "no snapshot after start-up yet"))]
    pub fn seq_snapshot(&self) -> SeqSnapshot {
        SeqSnapshot(self.event_seq.clone())
    }

    /// `central_connections` snapshot. Addresses that received an event after `before` was
    /// captured are skipped: the event stream is newer than the snapshot (and must not be
    /// resurrected after a `disconnected`).
    pub fn apply_snapshot(&mut self, before: &SeqSnapshot, list: Vec<ConnectionInfo>) {
        for c in list {
            let seq = before.0.get(&c.address).copied().unwrap_or(0);
            if !self.events_since(&c.address, seq) {
                self.apply_info(c);
            }
        }
    }

    /// The snapshot requested at start-up, before any event was processed.
    pub fn replace_all(&mut self, list: Vec<ConnectionInfo>) {
        self.apply_snapshot(&SeqSnapshot::default(), list);
    }
}

/// Mode named in a subscribe log message (whole words, case-insensitive).
fn parse_mode(message: Option<&str>) -> Option<SubscribeMode> {
    let m = message?.to_lowercase();
    let has = |w: &str| {
        m.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|t| t == w)
    };
    if has("indicate") {
        Some(SubscribeMode::Indicate)
    } else if has("notify") {
        Some(SubscribeMode::Notify)
    } else if has("none") {
        Some(SubscribeMode::None)
    } else {
        None
    }
}

/// Mode written to a CCCD.
fn cccd_mode(value: &str) -> Option<SubscribeMode> {
    let lo = u8::from_str_radix(value.get(0..2)?, 16).ok()?;
    Some(if lo & 0x02 != 0 {
        SubscribeMode::Indicate
    } else if lo & 0x01 != 0 {
        SubscribeMode::Notify
    } else {
        SubscribeMode::None
    })
}
