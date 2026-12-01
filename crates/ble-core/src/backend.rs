//! Platform abstraction (ARCHITECTURE §9.2). `BleCore`, the macro engine and the log only see
//! [`BleBackend`]; `win::WinBackend` is the v1 implementation, [`NullBackend`] is used on
//! non-Windows targets (and is a handy base for fakes in tests).
//!
//! # Division of responsibilities
//! - **Facade (`BleCore`)** validates and normalizes command arguments *before* calling the
//!   backend: addresses are parsed into [`BtAddr`], HEX is decoded into bytes, UUIDs are
//!   canonical lowercase 36-char strings. Backends never re-validate wire strings.
//! - **Backend** talks to the OS, and is responsible for *all* packet-log entries and events
//!   of its area, as documented per method below (ARCHITECTURE §3.3–3.5). Every operation logs its
//!   request/result with `durationMs`; failures log `ok:false` (use
//!   [`crate::packet_log::LogDraft::result`] / [`crate::packet_log::LogDraft::failed`]) **and**
//!   return the `CoreError`.
//! - Errors: GATT `ProtocolError` → [`CoreError::gatt`] with `protocolError`; `Unreachable` →
//!   `notConnected`; `AccessDenied` → `gattError` (cause in message); missing adapter →
//!   `adapterUnavailable`; radio off → `radioOff`; unsupported role/feature → `unsupported`;
//!   unknown address/handle/char → `notFound`; elapsed timeout → `timeout`.
//!
//! # Threading
//! Methods are called concurrently from tokio worker threads. WinRT event handlers must only
//! enqueue (channel / [`crate::events::Batcher`] / [`PacketLog::log`] / [`EventSink::emit`])
//! and return. Never hold a `parking_lot` lock across an `.await`.
//!
//! # Why `async-trait`
//! The trait must be object-safe (`Arc<dyn BleBackend>`) and its futures must be `Send` (they
//! run inside `tokio::spawn`ed command tasks). Native `async fn` in traits is still not
//! dyn-compatible on stable without boxing by hand, so `#[async_trait]` (boxed `Send` futures)
//! is the simplest correct choice; the per-call allocation is irrelevant next to radio I/O.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::addr::BtAddr;
use crate::error::{CoreError, CoreResult};
use crate::events::EventSink;
use crate::packet_log::PacketLog;
use crate::types::{
    AdapterInfo, ConnectOptions, ConnectionInfo, GattService, PeripheralProfile, PeripheralState,
    ScanOptions, SubscribeMode, Uuid,
};

/// What a backend receives at construction to report things.
#[derive(Clone)]
pub struct BackendContext {
    /// `scan:batch`, `scan:state`, `central:connection`, `peripheral:state`, `adapter:state`.
    pub events: Arc<dyn EventSink>,
    /// Packet log (the `Logbook`).
    pub log: Arc<dyn PacketLog>,
}

/// One incoming notification/indication on a central connection, broadcast to observers
/// (the macro engine's `waitNotify`). The packet-log entry is written separately by the
/// backend; this stream carries no logging obligations.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub address: BtAddr,
    /// Characteristic (declaration) handle.
    pub handle: u16,
    /// Canonical lowercase UUID of the characteristic.
    pub char_uuid: Uuid,
    pub value: Vec<u8>,
    pub is_indication: bool,
    /// Receive time (Unix ms), same clock as the log entry.
    pub ts_ms: f64,
}

/// Broadcast hub for [`Notification`]s; backends embed one and expose it via
/// [`BleBackend::subscribe_notifications`]. Publishing never blocks and is fine with zero
/// subscribers. Slow subscribers see `RecvError::Lagged` and must cope.
#[derive(Clone)]
pub struct NotificationHub {
    tx: broadcast::Sender<Notification>,
}

impl NotificationHub {
    pub const DEFAULT_CAPACITY: usize = 4096;

    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity.max(1));
        Self { tx }
    }

    pub fn publish(&self, n: Notification) {
        // Err only means "no receivers", which is fine.
        let _ = self.tx.send(n);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Notification> {
        self.tx.subscribe()
    }
}

impl Default for NotificationHub {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAPACITY)
    }
}

/// The BLE platform backend.
///
/// Log-entry conventions below: `role/dir/op`. "Logs request+result" means one `tx` entry for
/// the request and one entry for the outcome (`rx` with value for reads, `info` otherwise),
/// the outcome carrying `durationMs`; on failure the outcome is `dir:"error", ok:false` with
/// the error in `message`. A single combined entry (with `durationMs`) is also acceptable for
/// value-less operations as long as failures are `ok:false`.
#[async_trait]
pub trait BleBackend: Send + Sync {
    /// Short backend name for diagnostics (`"winrt"`, `"null"`, `"fake"`).
    fn name(&self) -> &'static str;

    // ─────────────── adapter ───────────────

    /// Current adapter info. Never fails just because there is no adapter: return
    /// `AdapterInfo { available: false, .. }`; errors are for unexpected OS failures.
    /// Emits `adapter:state` on its own whenever radio/adapter state changes (radio toggled,
    /// adapter removed) — not from this call.
    async fn adapter_info(&self) -> CoreResult<AdapterInfo>;

    // ─────────────── scan (ARCHITECTURE §3.3) ───────────────

    /// Start the advertisement watcher (`ScanningMode` Active/Passive,
    /// `AllowExtendedAdvertisements = options.extended`). If already running with other
    /// options, restart with the new ones.
    /// - Every received advertisement → `AdvReport` → batch; emit `scan:batch` every ~100 ms
    ///   (never empty batches). Advertisements are NOT written to the packet log.
    /// - Watcher `Stopped` with an error → emit `scan:state {running:false, error}`.
    /// - Log: `system/info/scan` "scan started (active|passive[, extended])".
    /// - Errors: `adapterUnavailable`, `radioOff`, `unsupported` (extended requested but not
    ///   supported — or silently fall back and say so in the log message).
    async fn scan_start(&self, options: ScanOptions) -> CoreResult<()>;

    /// Stop scanning (idempotent; Ok if not running). Flushes the pending batch.
    /// Log: `system/info/scan` "scan stopped". Emit `scan:state {running:false, error:null}`.
    async fn scan_stop(&self) -> CoreResult<()>;

    async fn scan_is_running(&self) -> CoreResult<bool>;

    // ─────────────── central (ARCHITECTURE §3.4) ───────────────

    /// Connect: `FromBluetoothAddressAsync` → `GattSession` (`MaintainConnection = true`) →
    /// (if `options.discover_or_default()`) uncached discovery to force the link, all within
    /// `options.timeout_ms_or_default()` (→ `timeout`).
    /// - Emits `central:connection` with `state:"connecting"`, then `"connected"` (with
    ///   `services` if discovered, `mtu` if known). Subsequent `ConnectionStatusChanged` /
    ///   `MaxPduSizeChanged` also emit `central:connection`; MTU change also logs
    ///   `central/info/mtu` with the new value in `message`.
    /// - On remote/link loss: clean up subscriptions, emit `state:"disconnected"`, remove
    ///   from the table, log `central/info/disconnect` with the reason.
    /// - Already connected → return the current `ConnectionInfo` (no error).
    /// - Log: `central/tx/connect` + outcome (`durationMs`).
    async fn central_connect(
        &self,
        address: BtAddr,
        options: ConnectOptions,
    ) -> CoreResult<ConnectionInfo>;

    /// Disconnect: unsubscribe (best effort), dispose session/device, emit
    /// `central:connection {state:"disconnected"}`. Unknown address → `notConnected`.
    /// An address whose `central_connect` is still in progress: cancel that attempt (the
    /// pending connect rejects with `cancelled`) and return Ok.
    /// Log: `central/tx/disconnect` + outcome.
    async fn central_disconnect(&self, address: BtAddr) -> CoreResult<()>;

    /// Snapshot of the connection table (any state except removed ones).
    async fn central_connections(&self) -> CoreResult<Vec<ConnectionInfo>>;

    /// GATT discovery (`cached` → `BluetoothCacheMode::Cached`, else `Uncached`). Caches the
    /// result so later calls address characteristics/descriptors by **attribute handle**.
    /// Reads 0x2901 User Description where readable. Emits `central:connection` with the new
    /// `services`. Log: `central/tx/discover` + outcome (message: "N services, M chars").
    async fn central_discover(&self, address: BtAddr, cached: bool)
    -> CoreResult<Vec<GattService>>;

    /// Read characteristic value by handle (uncached read). Unknown handle → `notFound`.
    /// Log: `central/tx/read` (address, serviceUuid, charUuid, handle) + `central/rx/read`
    /// with `value` and `durationMs`.
    async fn central_read(&self, address: BtAddr, handle: u16) -> CoreResult<Vec<u8>>;

    /// Write by handle; `with_response` → `WriteWithResponse` else `WriteWithoutResponse`.
    /// Log: `central/tx/write|writeNoRsp` with `value` + outcome with `durationMs`.
    async fn central_write(
        &self,
        address: BtAddr,
        handle: u16,
        value: &[u8],
        with_response: bool,
    ) -> CoreResult<()>;

    /// Write CCCD (`none`/`notify`/`indicate`) and (un)register `ValueChanged`.
    /// - Each received value: log `central/rx/notify|indicate` (address, serviceUuid,
    ///   charUuid, handle, value) — values reach the UI only via `log:batch` — AND publish a
    ///   [`Notification`] on the hub.
    /// - Log: `central/tx/subscribe` (message = mode) + outcome.
    async fn central_subscribe(
        &self,
        address: BtAddr,
        handle: u16,
        mode: SubscribeMode,
    ) -> CoreResult<()>;

    /// Read a descriptor. Log: `central/tx/descRead` (handle = descriptor handle, charUuid =
    /// owning characteristic) + `central/rx/descRead` with value.
    async fn central_read_descriptor(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
    ) -> CoreResult<Vec<u8>>;

    /// Write a descriptor. Log: `central/tx/descWrite` with value + outcome.
    async fn central_write_descriptor(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
        value: &[u8],
    ) -> CoreResult<()>;

    /// Pair via `DeviceInformation.Pairing.Custom` (ConfirmOnly / ProvidePin /
    /// ConfirmPinMatch); `pin` is used for ProvidePin, `None` → Just Works / confirm only.
    /// Emits `central:connection` with updated `paired`. Log: `central/tx/pair` + outcome
    /// (message = pairing result status).
    async fn central_pair(&self, address: BtAddr, pin: Option<String>) -> CoreResult<()>;

    /// Unpair. Emits `central:connection` with `paired:false`. Log: `central/tx/pair`
    /// (message "unpair") + outcome.
    async fn central_unpair(&self, address: BtAddr) -> CoreResult<()>;

    /// Subscribe to incoming notifications/indications of *all* connections (filter by
    /// address on the receiver side). Used by the macro engine, which subscribes when a run
    /// starts so `waitNotify` never misses values that arrive before the step begins.
    fn subscribe_notifications(&self) -> broadcast::Receiver<Notification>;

    // ─────────────── peripheral (ARCHITECTURE §3.5) ───────────────

    /// Start the GATT server: check `IsPeripheralRoleSupported` (→ `unsupported`), create a
    /// `GattServiceProvider` per service and `GattLocalCharacteristic`s with
    /// Read/Write/SubscribedClientsChanged handlers, then advertise
    /// (`IsConnectable`/`IsDiscoverable` from the profile). Already running → `busy`.
    /// - Value store: char UUID → bytes (initialised from `initialValue`).
    /// - ReadRequested: answer from the store (honour offset); log
    ///   `peripheral/rx/readRequest` (address = client, charUuid, value = returned bytes).
    /// - WriteRequested: store, log `peripheral/rx/writeRequest` with value, respond if
    ///   requested, then evaluate responders: if `onWriteChar` matches and `match` (a
    ///   [`crate::pattern::BytePattern`]) matches, after `delayMs` notify `notifyChar` with
    ///   echo/fixed value (logged like `peripheral_notify`).
    /// - Subscribed clients changed: log `peripheral/info/subscribers`, emit
    ///   `peripheral:state`.
    /// - Advertisement status changes: emit `peripheral:state`.
    /// - Log: `peripheral/tx/advStart` + outcome (message = advertisingStatus).
    async fn peripheral_start(&self, profile: PeripheralProfile) -> CoreResult<()>;

    /// Stop advertising and tear down providers (idempotent). Log `peripheral/tx/advStop`.
    /// Emit `peripheral:state` (`running:false`).
    async fn peripheral_stop(&self) -> CoreResult<()>;

    /// Current state (`PeripheralState::stopped()` when not running).
    async fn peripheral_state(&self) -> CoreResult<PeripheralState>;

    /// Update the stored value only (served on the next ReadRequested; no notification).
    /// Unknown char → `notFound`; peripheral not running → `invalidArgument`
    /// ("peripheral not running"). Emits `peripheral:state` (new `values`). No log entry.
    async fn peripheral_set_value(&self, char_uuid: &str, value: &[u8]) -> CoreResult<()>;

    /// Update the value and `NotifyValueAsync` to subscribed clients; returns the number of
    /// clients it was sent to. Log `peripheral/tx/notifySent` (charUuid, value, message =
    /// "sent to N clients", per-client failures in message / ok:false if all failed).
    async fn peripheral_notify(&self, char_uuid: &str, value: &[u8]) -> CoreResult<u32>;

    // ─────────────── beacon (ARCHITECTURE §3.5) ───────────────

    /// Start a `BluetoothLEAdvertisementPublisher` with one Manufacturer Data section
    /// (`company_id`, `data`). Independent of the GATT server. Restart if already running.
    /// Log: `peripheral/tx/advStart` (message "beacon", value = data) + outcome.
    async fn beacon_start(&self, company_id: u16, data: &[u8]) -> CoreResult<()>;

    /// Stop the beacon (idempotent). Log `peripheral/tx/advStop` (message "beacon").
    async fn beacon_stop(&self) -> CoreResult<()>;

    // ─────────────── lifecycle ───────────────

    /// Best-effort cleanup on app exit: stop scan, beacon, peripheral; disconnect all.
    async fn shutdown(&self) {}
}

/// Backend for platforms without an implementation: `adapter_info` reports
/// `available:false`, every other operation fails with `adapterUnavailable`.
pub struct NullBackend {
    hub: NotificationHub,
}

impl NullBackend {
    pub fn new(_ctx: BackendContext) -> Self {
        Self {
            hub: NotificationHub::new(16),
        }
    }

    fn unavailable<T>() -> CoreResult<T> {
        Err(CoreError::adapter_unavailable(
            "no BLE backend on this platform",
        ))
    }
}

#[async_trait]
impl BleBackend for NullBackend {
    fn name(&self) -> &'static str {
        "null"
    }
    async fn adapter_info(&self) -> CoreResult<AdapterInfo> {
        Ok(AdapterInfo::unavailable())
    }
    async fn scan_start(&self, _options: ScanOptions) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn scan_stop(&self) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn scan_is_running(&self) -> CoreResult<bool> {
        Ok(false)
    }
    async fn central_connect(&self, _a: BtAddr, _o: ConnectOptions) -> CoreResult<ConnectionInfo> {
        Self::unavailable()
    }
    async fn central_disconnect(&self, _a: BtAddr) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn central_connections(&self) -> CoreResult<Vec<ConnectionInfo>> {
        Ok(Vec::new())
    }
    async fn central_discover(&self, _a: BtAddr, _cached: bool) -> CoreResult<Vec<GattService>> {
        Self::unavailable()
    }
    async fn central_read(&self, _a: BtAddr, _h: u16) -> CoreResult<Vec<u8>> {
        Self::unavailable()
    }
    async fn central_write(&self, _a: BtAddr, _h: u16, _v: &[u8], _r: bool) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn central_subscribe(&self, _a: BtAddr, _h: u16, _m: SubscribeMode) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn central_read_descriptor(&self, _a: BtAddr, _c: u16, _d: u16) -> CoreResult<Vec<u8>> {
        Self::unavailable()
    }
    async fn central_write_descriptor(
        &self,
        _a: BtAddr,
        _c: u16,
        _d: u16,
        _v: &[u8],
    ) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn central_pair(&self, _a: BtAddr, _pin: Option<String>) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn central_unpair(&self, _a: BtAddr) -> CoreResult<()> {
        Self::unavailable()
    }
    fn subscribe_notifications(&self) -> broadcast::Receiver<Notification> {
        self.hub.subscribe()
    }
    async fn peripheral_start(&self, _p: PeripheralProfile) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn peripheral_stop(&self) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn peripheral_state(&self) -> CoreResult<PeripheralState> {
        Ok(PeripheralState::stopped())
    }
    async fn peripheral_set_value(&self, _c: &str, _v: &[u8]) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn peripheral_notify(&self, _c: &str, _v: &[u8]) -> CoreResult<u32> {
        Self::unavailable()
    }
    async fn beacon_start(&self, _company_id: u16, _data: &[u8]) -> CoreResult<()> {
        Self::unavailable()
    }
    async fn beacon_stop(&self) -> CoreResult<()> {
        Self::unavailable()
    }
}
