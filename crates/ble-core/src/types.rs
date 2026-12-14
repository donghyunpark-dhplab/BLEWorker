//! The contract between the UI and the backend (NORMATIVE).
//!
//! This module defines every value that crosses the boundary between a UI and [`crate::BleCore`]:
//! command arguments and results, event payloads and the error shape. The behaviour rules are
//! the doc comments in this file. Commands are the public async methods of [`crate::BleCore`]
//! (snake_case names); events are [`crate::events::CoreEvent`], where event names, batching
//! and ordering are documented (see also [Events](#events) below).
//!
//! # Common rules
//!
//! - Bytes ([`Hex`]): uppercase HEX string without separators (`"0A1BFF"`); empty value is `""`.
//! - Addresses ([`Address`]): `"AA:BB:CC:DD:EE:FF"` (uppercase, MSB first).
//! - UUIDs ([`Uuid`]): lowercase full 36-char form (`"0000180f-0000-1000-8000-00805f9b34fb"`).
//!   16/32-bit UUIDs are always expanded.
//! - Times (`ts_ms`, `from_ts_ms`, `to_ts_ms`): Unix epoch milliseconds as `f64`; the fractional
//!   part may carry microseconds. Durations (`duration_ms`, `elapsed_ms`) are `f64` ms; delays
//!   and timeouts (`delay_ms`, `timeout_ms`, `ms`) are `u64` ms.
//! - Every command failure is a [`crate::CoreError`], which serializes to [`IpcError`].
//! - Known limitation: the Peripheral side and macros identify characteristics by UUID. If the
//!   same UUID exists in several services, the first match is used. Central operations identify
//!   characteristics by handle, so they are not affected.
//!
//! # Commands
//!
//! Rules of individual [`crate::BleCore`] methods that are not visible from the types:
//!
//! - `scan_start`: if a scan is already running it restarts with the new [`ScanOptions`] (not
//!   an error). On success a `scan:state` event with `running: true` is emitted.
//! - `central_disconnect` on an address that is still [`ConnectionState::Connecting`] cancels
//!   that attempt; the pending `central_connect` fails with [`ErrorCode::Cancelled`].
//! - `central_pair`: `pin == None` tries Just Works / Confirm only. Failures are reported as
//!   [`ErrorCode::GattError`] (the message carries the pairing result status) or as
//!   `Timeout` / `Cancelled` / `Busy` / `Unsupported`.
//! - `log_query(after_seq, limit, filter)`: with `Some(after_seq)`, the first `limit` entries
//!   whose `seq` is greater than `after_seq`; with `None`, the most recent `limit` entries.
//!   Either way the result is in ascending `seq` order.
//! - `log_set_recording(path)`: `None` stops real-time recording. The recording format is
//!   JSONL.
//! - `log_set_capacity(capacity)`: log ring-buffer size in entries. Allowed range
//!   1 ..= 5,000,000; outside it fails with [`ErrorCode::InvalidArgument`]. Shrinking drops the
//!   oldest entries first.
//! - `app_data_dir`: absolute path of the app data folder (definitions, macros, peripheral
//!   profiles, diagnostic logs).
//! - `macro_run` returns the `run_id` (see [`MacroProgress::run_id`]).
//! - `macro_stop(run_id)`: wakes any pending wait immediately and ends the run as
//!   [`MacroRunState::Stopped`]. A `run_id` that has already finished fails with
//!   [`ErrorCode::NotFound`].
//! - `peripheral_notify`: updates the value and sends it to the subscribed clients. Returns the
//!   number of clients it was sent to (0 when there are no subscribers). If there are
//!   subscribers and sending fails for all of them, it fails with [`ErrorCode::GattError`].
//! - `fs_read_text` / `fs_write_text` (definition/macro import and export): the path is always
//!   one the user picked in a file dialog.
//!
//! # Events
//!
//! All events go from the backend to the UI. Event name → payload:
//!
//! - `scan:batch` → `Vec<`[`AdvReport`]`>`, batched about every 100 ms.
//! - `scan:state` → [`ScanStatePayload`]; `running: false` when the scan was stopped by an
//!   external cause (radio off, ...).
//! - `log:batch` → `Vec<`[`LogEntry`]`>`, batched about every 50 ms, in ascending `seq`
//!   order. Notify/Indicate values are delivered only through this stream.
//! - `central:connection` → [`ConnectionInfo`].
//! - `peripheral:state` → [`PeripheralState`].
//! - `macro:progress` → [`MacroProgress`].
//! - `adapter:state` → [`AdapterInfo`].
//!
//! # Serialization
//!
//! Field names on the wire are camelCase; the Rust names are their snake_case form. Mapping:
//! - structs: `#[serde(rename_all = "camelCase")]`;
//! - string enums: unit enums with `rename_all = "camelCase"` (or the exact literal);
//! - tagged unions: internally tagged enums (`tag = "type"` / `tag = "kind"`);
//! - `Option<T>` with no serde attribute: the key is required; `None` is `null`;
//! - `Option<T>` + `#[serde(default)]`: the key may be missing on input; `None` is serialized
//!   as `null`;
//! - `Option<T>` + `#[serde(default, skip_serializing_if = "Option::is_none")]`: the key may be
//!   missing on input and is omitted (never `null`) on output. Input accepts both `null` and a
//!   missing key.
//!
//! [`Hex`], [`Address`], [`Uuid`] stay plain strings here (wire format). Use [`crate::hex`],
//! [`crate::addr`], [`crate::uuid`] to convert/validate.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Uppercase HEX without separators (`"0A1BFF"`); empty value is `""`.
pub type Hex = String;
/// `"AA:BB:CC:DD:EE:FF"` (uppercase, MSB first).
pub type Address = String;
/// Lowercase full 36-char UUID (`"0000180f-0000-1000-8000-00805f9b34fb"`). 16/32-bit UUIDs are
/// always expanded.
pub type Uuid = String;
/// Byte pattern: HEX plus wildcards (see [`crate::pattern`]). `"??"` matches any one byte; a
/// trailing `"*"` matches any number of further bytes.
///
/// Example: `"01??FF*"` matches 3 or more bytes with `[0] == 0x01` and `[2] == 0xFF`.
pub type BytePattern = String;

// ───────────────────────────── errors ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    NotImplemented,
    AdapterUnavailable,
    RadioOff,
    Unsupported,
    NotConnected,
    NotFound,
    Timeout,
    GattError,
    InvalidArgument,
    Busy,
    Cancelled,
    Io,
    Internal,
}

impl ErrorCode {
    /// All codes, in contract order.
    pub const ALL: [ErrorCode; 13] = [
        ErrorCode::NotImplemented,
        ErrorCode::AdapterUnavailable,
        ErrorCode::RadioOff,
        ErrorCode::Unsupported,
        ErrorCode::NotConnected,
        ErrorCode::NotFound,
        ErrorCode::Timeout,
        ErrorCode::GattError,
        ErrorCode::InvalidArgument,
        ErrorCode::Busy,
        ErrorCode::Cancelled,
        ErrorCode::Io,
        ErrorCode::Internal,
    ];

    /// The wire string (`"notImplemented"`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::NotImplemented => "notImplemented",
            ErrorCode::AdapterUnavailable => "adapterUnavailable",
            ErrorCode::RadioOff => "radioOff",
            ErrorCode::Unsupported => "unsupported",
            ErrorCode::NotConnected => "notConnected",
            ErrorCode::NotFound => "notFound",
            ErrorCode::Timeout => "timeout",
            ErrorCode::GattError => "gattError",
            ErrorCode::InvalidArgument => "invalidArgument",
            ErrorCode::Busy => "busy",
            ErrorCode::Cancelled => "cancelled",
            ErrorCode::Io => "io",
            ErrorCode::Internal => "internal",
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Wire shape of every command failure. Every [`crate::BleCore`] command fails with a
/// [`crate::CoreError`], which serializes to exactly this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcError {
    pub code: ErrorCode,
    pub message: String,
    /// ATT protocol error code (0x01..=0xFF) when `code` is [`ErrorCode::GattError`]
    /// (`"gattError"`).
    #[serde(default)]
    pub protocol_error: Option<u8>,
}

// ───────────────────────────── adapter ─────────────────────────────

/// Which platform backend produced an [`AdapterInfo`]. Wire form: `"winrt" | "bluez" | "sim" |
/// "none"`.
///
/// The UI does not branch on this; it reads the capability flags of [`AdapterInfo`]
/// (`passiveScanSupported`, `rawAdvertisingSupported`) and only *shows* the kind and version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    /// Windows, WinRT `Windows.Devices.Bluetooth`.
    Winrt,
    /// Linux, BlueZ over D-Bus.
    Bluez,
    /// The simulated backend (`--sim`, tests).
    Sim,
    /// No backend on this platform ([`crate::backend::NullBackend`]).
    None,
}

impl BackendKind {
    /// Whether the backend can scan passively (no Scan Request). BlueZ always scans actively.
    pub fn passive_scan_supported(self) -> bool {
        matches!(self, Self::Winrt | Self::Sim)
    }

    /// Whether the backend delivers the raw advertising PDU: AD bytes in order, advertising
    /// type, Scan Response vs. advertising data, connectable flag. BlueZ only exposes parsed
    /// values.
    pub fn raw_advertising_supported(self) -> bool {
        matches!(self, Self::Winrt | Self::Sim)
    }
}

/// Adapter state and capabilities. Result of `adapter_info`; payload of the `adapter:state`
/// event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterInfo {
    pub available: bool,
    pub radio_on: bool,
    pub address: Option<Address>,
    pub name: Option<String>,
    pub central_supported: bool,
    pub peripheral_supported: bool,
    pub extended_advertising_supported: bool,
    /// Platform backend in use (also set when no adapter is present). Display only.
    pub backend: BackendKind,
    /// Backend/stack version for display, e.g. `"5.85"` for BlueZ (from the adapter's
    /// `Modalias`, no root, no subprocess); `None` (`null`) when unknown or not applicable.
    pub backend_version: Option<String>,
    /// `false` = the backend always scans actively; [`ScanOptions::active`] `= false` is
    /// rejected with [`ErrorCode::Unsupported`], so the UI disables the Passive toggle.
    pub passive_scan_supported: bool,
    /// `false` = no raw advertising PDU: [`AdvReport::adv_type`] is always
    /// [`AdvType::Unknown`], [`AdvReport::connectable`] is a placeholder (`false`) and
    /// [`AdvReport::sections`] are rebuilt from parsed values, with no Scan Response
    /// distinction; the UI shows "—" instead of those values.
    pub raw_advertising_supported: bool,
}

impl AdapterInfo {
    /// "No adapter, no backend" value (everything false/null, backend `none`).
    pub fn unavailable() -> Self {
        Self::unavailable_for(BackendKind::None)
    }

    /// "No adapter" for `backend`: availability flags false, capability flags those of the
    /// backend (so the UI shows the right limits even before an adapter appears).
    pub fn unavailable_for(backend: BackendKind) -> Self {
        Self {
            available: false,
            radio_on: false,
            address: None,
            name: None,
            central_supported: false,
            peripheral_supported: false,
            extended_advertising_supported: false,
            backend,
            backend_version: None,
            passive_scan_supported: backend.passive_scan_supported(),
            raw_advertising_supported: backend.raw_advertising_supported(),
        }
    }
}

// ───────────────────────────── scan ─────────────────────────────

/// Argument of `scan_start`. Calling `scan_start` while a scan is running restarts it with the
/// new options (not an error).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanOptions {
    /// true = Active scan (requests Scan Response).
    pub active: bool,
    /// true = also receive Extended Advertising (if the adapter supports it).
    pub extended: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AddressType {
    Public,
    Random,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AdvType {
    ConnectableUndirected,
    ConnectableDirected,
    ScannableUndirected,
    NonConnectableUndirected,
    ScanResponse,
    Extended,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManufacturerData {
    pub company_id: u16,
    pub data: Hex,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceData {
    pub uuid: Uuid,
    pub data: Hex,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdvSection {
    /// AD Type (Bluetooth Assigned Numbers).
    pub ad_type: u8,
    pub data: Hex,
}

/// One advertising packet, delivered in `scan:batch` events (batched about every 100 ms).
/// Merging (advertising + Scan Response) is done by the UI, keyed by address.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdvReport {
    pub address: Address,
    pub address_type: AddressType,
    /// dBm. For packets where the adapter gives no value (e.g. Scan Responses on some
    /// drivers), the backend fills in the last valid value of that device.
    pub rssi: i16,
    /// Tx Power level from the advertisement (dBm); `None` if absent.
    pub tx_power: Option<i16>,
    /// Timestamp, Unix epoch ms (the fraction may carry µs).
    pub ts_ms: f64,
    pub adv_type: AdvType,
    pub connectable: bool,
    pub local_name: Option<String>,
    pub service_uuids: Vec<Uuid>,
    pub manufacturer_data: Vec<ManufacturerData>,
    pub service_data: Vec<ServiceData>,
    /// All raw AD structures (including the ones decoded above).
    pub sections: Vec<AdvSection>,
}

/// Payload of the `scan:state` event. Emitted with `running: true` when `scan_start`
/// succeeds, and with `running: false` when the scan is stopped by an external cause (radio
/// off, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanStatePayload {
    pub running: bool,
    pub error: Option<String>,
}

// ───────────────────────────── central / GATT ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CharProperty {
    Broadcast,
    Read,
    WriteWithoutResponse,
    Write,
    Notify,
    Indicate,
    AuthenticatedSignedWrites,
    ExtendedProperties,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GattDescriptor {
    pub uuid: Uuid,
    /// The descriptor's own attribute handle.
    pub handle: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GattCharacteristic {
    pub uuid: Uuid,
    /// Characteristic **declaration** handle: the key of a characteristic within one
    /// connection (so characteristics sharing a UUID stay distinct). The `handle` /
    /// `char_handle` arguments of the `central_*` commands are this value. Same value as
    /// WinRT `GattCharacteristic.AttributeHandle` and BlueZ `GattCharacteristic1.Handle`. The
    /// ATT value handle on the air is this + 1 (Core spec Vol 3 Part G §3.3).
    pub handle: u16,
    pub properties: Vec<CharProperty>,
    pub descriptors: Vec<GattDescriptor>,
    /// 0x2901 User Description, if it could be read; otherwise `None`.
    pub user_description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GattService {
    pub uuid: Uuid,
    /// Service declaration (start) handle.
    pub handle: u16,
    pub characteristics: Vec<GattCharacteristic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConnectionState {
    /// Connection attempt in progress. `central_disconnect` on this address cancels the
    /// attempt, and `central_connect` fails with [`ErrorCode::Cancelled`].
    Connecting,
    Connected,
    Disconnected,
}

/// One central connection. Result of `central_connect` / `central_connections`; payload of the
/// `central:connection` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInfo {
    pub address: Address,
    pub name: Option<String>,
    pub state: ConnectionState,
    /// ATT MTU (WinRT `GattSession.MaxPduSize`); `None` until known.
    pub mtu: Option<u16>,
    pub paired: bool,
    /// `None` until discovery has completed.
    pub services: Option<Vec<GattService>>,
}

/// Options of `central_connect`. `None` fields take their defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectOptions {
    /// Connect timeout in ms. Default 10000 ([`ConnectOptions::DEFAULT_TIMEOUT_MS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Run GATT discovery right after connecting. Default true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discover: Option<bool>,
}

impl ConnectOptions {
    pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;

    pub fn timeout_ms_or_default(&self) -> u64 {
        self.timeout_ms.unwrap_or(Self::DEFAULT_TIMEOUT_MS)
    }

    pub fn discover_or_default(&self) -> bool {
        self.discover.unwrap_or(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubscribeMode {
    None,
    Notify,
    Indicate,
}

// ───────────────────────────── packet log ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogRole {
    Central,
    Peripheral,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogDir {
    Tx,
    Rx,
    Info,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogOp {
    // central
    Connect,
    Disconnect,
    Discover,
    Read,
    Write,
    WriteNoRsp,
    Notify,
    Indicate,
    Subscribe,
    DescRead,
    DescWrite,
    Mtu,
    Pair,
    // peripheral
    AdvStart,
    AdvStop,
    ReadRequest,
    WriteRequest,
    Subscribers,
    NotifySent,
    // system
    Scan,
    Macro,
    Note,
}

impl LogRole {
    pub fn as_str(self) -> &'static str {
        match self {
            LogRole::Central => "central",
            LogRole::Peripheral => "peripheral",
            LogRole::System => "system",
        }
    }
}

impl LogDir {
    pub fn as_str(self) -> &'static str {
        match self {
            LogDir::Tx => "tx",
            LogDir::Rx => "rx",
            LogDir::Info => "info",
            LogDir::Error => "error",
        }
    }
}

impl LogOp {
    pub fn as_str(self) -> &'static str {
        match self {
            LogOp::Connect => "connect",
            LogOp::Disconnect => "disconnect",
            LogOp::Discover => "discover",
            LogOp::Read => "read",
            LogOp::Write => "write",
            LogOp::WriteNoRsp => "writeNoRsp",
            LogOp::Notify => "notify",
            LogOp::Indicate => "indicate",
            LogOp::Subscribe => "subscribe",
            LogOp::DescRead => "descRead",
            LogOp::DescWrite => "descWrite",
            LogOp::Mtu => "mtu",
            LogOp::Pair => "pair",
            LogOp::AdvStart => "advStart",
            LogOp::AdvStop => "advStop",
            LogOp::ReadRequest => "readRequest",
            LogOp::WriteRequest => "writeRequest",
            LogOp::Subscribers => "subscribers",
            LogOp::NotifySent => "notifySent",
            LogOp::Scan => "scan",
            LogOp::Macro => "macro",
            LogOp::Note => "note",
        }
    }
}

/// One field decoded by a [`ParserDef`]. Display rules: see [`ParserField`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecodedField {
    pub name: String,
    /// Display string (after scale/offset/enum).
    pub value: String,
    pub raw: Hex,
    pub unit: Option<String>,
    pub error: Option<String>,
}

/// Who caused a log entry (`LogEntry::origin`, `LogFilter::origins`).
///
/// Entries carry `Some(Macro)` when the macro engine caused them (its own lines and the
/// connect / read / write steps it ran) and `None` when the user, the device or the OS did, so
/// an older log file without the field reads as "not from a macro". `User` exists for filters:
/// it matches the entries without an origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogOrigin {
    User,
    Macro,
}

impl LogOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            LogOrigin::User => "user",
            LogOrigin::Macro => "macro",
        }
    }
}

/// One packet-log entry. Delivered in `log:batch` events (batched about every 50 ms, in
/// ascending `seq` order) and returned by `log_query` (ascending `seq`). Received
/// Notify/Indicate values are delivered only through this stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    /// Monotonically increasing, per app run.
    pub seq: u64,
    /// Timestamp, Unix epoch ms (the fraction may carry µs).
    pub ts_ms: f64,
    pub role: LogRole,
    pub dir: LogDir,
    pub op: LogOp,
    /// Peer device address; `None` if there is none.
    pub address: Option<Address>,
    pub service_uuid: Option<Uuid>,
    pub char_uuid: Option<Uuid>,
    /// Characteristic operations: the characteristic declaration handle
    /// ([`GattCharacteristic::handle`]); descriptor operations: the descriptor handle. `None`
    /// if not applicable.
    pub handle: Option<u16>,
    pub value: Option<Hex>,
    pub ok: bool,
    pub message: Option<String>,
    /// Request→response time in ms; `None` if not applicable.
    pub duration_ms: Option<f64>,
    /// Decoded with the current parser definitions; `None` if no parser matches.
    pub decoded: Option<Vec<DecodedField>>,
    /// `Some(Macro)` for entries a macro run caused; `None` otherwise (also in files written
    /// before this field existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<LogOrigin>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogFilter {
    /// Who caused the entries: `User` matches those without an origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origins: Option<Vec<LogOrigin>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<LogRole>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirs: Option<Vec<LogDir>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ops: Option<Vec<LogOp>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<Address>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub char_uuid: Option<Uuid>,
    /// Case-insensitive substring search over `message` / `value` (HEX) / `decoded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_ts_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_ts_ms: Option<f64>,
}

impl LogFilter {
    /// True when no criterion is set (matches everything). Empty arrays/strings count as "not set".
    pub fn is_empty(&self) -> bool {
        self.origins.as_ref().is_none_or(Vec::is_empty)
            && self.roles.as_ref().is_none_or(Vec::is_empty)
            && self.dirs.as_ref().is_none_or(Vec::is_empty)
            && self.ops.as_ref().is_none_or(Vec::is_empty)
            && self.address.as_ref().is_none_or(String::is_empty)
            && self.char_uuid.as_ref().is_none_or(String::is_empty)
            && self.text.as_ref().is_none_or(String::is_empty)
            && self.from_ts_ms.is_none()
            && self.to_ts_ms.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogExportFormat {
    Csv,
    Jsonl,
    Txt,
}

// ───────────────────────────── definitions ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UuidKind {
    Service,
    Characteristic,
    Descriptor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UuidName {
    pub uuid: Uuid,
    pub name: String,
    pub kind: UuidKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    U8,
    I8,
    U16,
    I16,
    U24,
    I24,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
    Bool,
    Utf8,
    Hex,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Endian {
    Le,
    Be,
}

/// One field of a [`ParserDef`] (decoded by [`crate::parser`]).
///
/// Display rules:
/// - `utf8` is cut at the first NUL; invalid bytes become U+FFFD (not an error).
/// - `hex` is uppercase, space-separated (`"0A 1B"`).
/// - `bool` is 1 byte; any non-zero value is `"true"`.
/// - A field with too few bytes gets [`DecodedField::error`] set and empty `value` / `raw`;
///   the cursor still moves to that field's end and the following fields are still tried.
/// - `length` is ignored for fixed-size types.
///
/// The shared vectors in `testdata/parser_vectors.json` pin these rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserField {
    pub name: String,
    /// Field type. Serialized as `"type"`.
    #[serde(rename = "type")]
    pub field_type: FieldType,
    /// Absolute byte offset. If `None`, reading continues at the previous field's end. The
    /// cursor moves to this field's end either way.
    #[serde(default)]
    pub at: Option<u32>,
    /// Length (bytes) for `utf8` / `hex` / `skip`. If `None`, the rest of the value.
    #[serde(default)]
    pub length: Option<u32>,
    /// Per-field endianness; `None` = [`ParserDef::endian`].
    #[serde(default)]
    pub endian: Option<Endian>,
    /// Integer-only bitfield: `(raw & mask) >> shift`, computed on the unsigned bit pattern.
    /// Signed types then sign-extend the result to the bit length of `mask >> shift` (like C
    /// `int x : 4`; e.g. `i8`, mask `0x0F`, value `FF` → `-1`). `mask` must be an integer in
    /// `0 ..= 2^53 - 1` (exactly representable as a JSON number).
    ///
    /// Non-integer types ignore `mask` / `shift` / `enum_map`.
    #[serde(default)]
    pub mask: Option<u64>,
    /// Bitfield shift, `0 ..= 63`. See [`ParserField::mask`].
    #[serde(default)]
    pub shift: Option<u32>,
    /// Display value = `raw * scale + offset`. `scale` 1 with `offset` 0 counts as "no scale":
    /// integers are shown as-is (exact, 64-bit included). Scaled values are rounded to 12
    /// significant digits (7 for `f32`, 15 for `f64`) and formatted like JavaScript
    /// `String(Number)`.
    #[serde(default)]
    pub scale: Option<f64>,
    /// See [`ParserField::scale`].
    #[serde(default)]
    pub offset: Option<f64>,
    #[serde(default)]
    pub unit: Option<String>,
    /// Integer value → label. Keys are decimal strings. Looked up with the integer after
    /// mask/shift/sign handling and before scaling; a match takes precedence over scaling.
    /// Serialized as `enumMap`.
    #[serde(default)]
    pub enum_map: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserDef {
    pub id: String,
    pub name: String,
    /// Applies to values of this characteristic UUID.
    pub char_uuid: Uuid,
    /// Ops this applies to; empty = every op that carries a value.
    pub ops: Vec<LogOp>,
    pub endian: Endian,
    pub fields: Vec<ParserField>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Definitions {
    pub uuid_names: Vec<UuidName>,
    pub parsers: Vec<ParserDef>,
}

// ───────────────────────────── macros ─────────────────────────────

/// One macro step. Serialized as an object internally tagged by `type` (the camelCase variant
/// name, e.g. `{"type": "waitNotify", ...}`), with camelCase field names.
///
/// Characteristics are identified by UUID; if the same UUID exists in several services, the
/// first match is used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum MacroStep {
    Connect,
    Disconnect,
    Discover,
    Write {
        char_uuid: Uuid,
        value: Hex,
        with_response: bool,
    },
    Read {
        char_uuid: Uuid,
        /// `None` or an empty string: the read value is not checked.
        #[serde(default)]
        expect: Option<BytePattern>,
    },
    Subscribe {
        char_uuid: Uuid,
        mode: SubscribeMode,
    },
    /// Consumes notifications that arrived since the macro started, in arrival order
    /// (including those that arrived before this step began). Notifications of the same
    /// characteristic that do not match `match` are consumed and skipped; the first matching
    /// one completes the step. Notifications of other characteristics stay queued.
    WaitNotify {
        char_uuid: Uuid,
        /// `None` or an empty string: the first notification counts as a match. Serialized
        /// as `match`.
        #[serde(default)]
        r#match: Option<BytePattern>,
        timeout_ms: u64,
    },
    Delay {
        /// Delay in ms.
        ms: u64,
    },
    Comment {
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MacroDef {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Iterations (>= 1).
    pub repeat: u32,
    pub stop_on_error: bool,
    pub steps: Vec<MacroStep>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MacroRunState {
    Running,
    StepOk,
    StepFail,
    IterationDone,
    Done,
    Failed,
    /// Ended by `macro_stop`, which wakes any pending wait immediately.
    Stopped,
}

/// Payload of the `macro:progress` event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MacroProgress {
    /// The id returned by `macro_run`; the argument of `macro_stop`.
    pub run_id: String,
    pub macro_id: String,
    pub address: Address,
    pub state: MacroRunState,
    /// 0-based.
    pub iteration: u32,
    /// 0-based; `None` for events not tied to a step (`done`, ...).
    pub step_index: Option<u32>,
    pub message: Option<String>,
    pub elapsed_ms: f64,
    pub passed_iterations: u32,
    pub failed_iterations: u32,
}

// ───────────────────────────── peripheral ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PeripheralCharProperty {
    Read,
    Write,
    WriteWithoutResponse,
    Notify,
    Indicate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeripheralCharacteristic {
    pub uuid: Uuid,
    pub properties: Vec<PeripheralCharProperty>,
    pub initial_value: Hex,
    pub user_description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeripheralService {
    pub uuid: Uuid,
    pub characteristics: Vec<PeripheralCharacteristic>,
}

/// What a [`PeripheralResponder`] sends. Wire form: `{"kind": "echo"}` or
/// `{"kind": "fixed", "value": Hex}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ResponderResponse {
    /// Send the received value unchanged.
    Echo,
    /// Send this fixed value.
    Fixed { value: Hex },
}

/// Auto-response rule: a Write on `on_write_char` triggers a Notify/Indicate on `notify_char`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeripheralResponder {
    pub on_write_char: Uuid,
    /// `None` = react to every Write. Serialized as `match`.
    pub r#match: Option<BytePattern>,
    pub notify_char: Uuid,
    pub response: ResponderResponse,
    pub delay_ms: u64,
}

/// A virtual peripheral (GATT server) definition. Characteristics are identified by UUID; if
/// the same UUID exists in several services, the first match is used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeripheralProfile {
    pub id: String,
    pub name: String,
    pub services: Vec<PeripheralService>,
    pub responders: Vec<PeripheralResponder>,
    pub connectable: bool,
    pub discoverable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeripheralSubscriber {
    pub char_uuid: Uuid,
    pub clients: Vec<Address>,
}

/// Result of `peripheral_state`; payload of the `peripheral:state` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeripheralState {
    pub running: bool,
    /// One of `"created"`, `"stopped"`, `"started"`, `"aborted"`,
    /// `"startedWithoutAllAdvertisementData"`.
    pub advertising_status: String,
    pub profile_id: Option<String>,
    pub subscribers: Vec<PeripheralSubscriber>,
    /// Characteristic UUID → current value.
    pub values: BTreeMap<Uuid, Hex>,
}

impl PeripheralState {
    /// Initial "not running" state.
    pub fn stopped() -> Self {
        Self {
            running: false,
            advertising_status: "stopped".to_owned(),
            profile_id: None,
            subscribers: Vec::new(),
            values: BTreeMap::new(),
        }
    }
}

/// Non-connectable beacon advertisement (WinRT `BluetoothLEAdvertisementPublisher`). Runs
/// independently of the GATT server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeaconConfig {
    pub company_id: u16,
    pub data: Hex,
}

// ───────────────────────────── tests ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// Deserialize `v` into `T`, serialize back, and compare with `v` (or `expected`).
    fn round_trip<T>(v: Value) -> T
    where
        T: Serialize + for<'de> Deserialize<'de>,
    {
        let t: T = serde_json::from_value(v.clone()).expect("deserialize");
        let back = serde_json::to_value(&t).expect("serialize");
        assert_eq!(back, v, "round trip mismatch");
        t
    }

    #[test]
    fn macro_steps_round_trip() {
        let steps = json!([
            { "type": "connect" },
            { "type": "disconnect" },
            { "type": "discover" },
            { "type": "write", "charUuid": "0000fff1-0000-1000-8000-00805f9b34fb", "value": "01FF", "withResponse": true },
            { "type": "read", "charUuid": "0000fff2-0000-1000-8000-00805f9b34fb", "expect": "01??*" },
            { "type": "read", "charUuid": "0000fff2-0000-1000-8000-00805f9b34fb", "expect": null },
            { "type": "subscribe", "charUuid": "0000fff3-0000-1000-8000-00805f9b34fb", "mode": "indicate" },
            { "type": "waitNotify", "charUuid": "0000fff3-0000-1000-8000-00805f9b34fb", "match": "AA", "timeoutMs": 2000 },
            { "type": "delay", "ms": 250 },
            { "type": "comment", "text": "hello" }
        ]);
        let parsed: Vec<MacroStep> = round_trip(steps);
        assert!(matches!(parsed[0], MacroStep::Connect));
        assert!(matches!(
            &parsed[3],
            MacroStep::Write { with_response: true, value, .. } if value == "01FF"
        ));
        assert!(matches!(
            &parsed[7],
            MacroStep::WaitNotify { r#match: Some(m), timeout_ms: 2000, .. } if m == "AA"
        ));
    }

    #[test]
    fn macro_step_optional_fields_may_be_missing() {
        // `expect` / `match` may be omitted entirely.
        let r: MacroStep =
            serde_json::from_value(json!({ "type": "read", "charUuid": "x" })).unwrap();
        assert_eq!(
            r,
            MacroStep::Read {
                char_uuid: "x".into(),
                expect: None
            }
        );
        let w: MacroStep = serde_json::from_value(
            json!({ "type": "waitNotify", "charUuid": "x", "timeoutMs": 5 }),
        )
        .unwrap();
        assert_eq!(
            w,
            MacroStep::WaitNotify {
                char_uuid: "x".into(),
                r#match: None,
                timeout_ms: 5
            }
        );
        // Unknown step type is rejected.
        assert!(serde_json::from_value::<MacroStep>(json!({ "type": "jump" })).is_err());
    }

    #[test]
    fn macro_def_round_trip() {
        round_trip::<MacroDef>(json!({
            "id": "m1", "name": "Ping", "description": "", "repeat": 3, "stopOnError": false,
            "steps": [{ "type": "delay", "ms": 10 }]
        }));
    }

    #[test]
    fn peripheral_profile_round_trip() {
        let p: PeripheralProfile = round_trip(json!({
            "id": "p1",
            "name": "Heart rate",
            "services": [{
                "uuid": "0000180d-0000-1000-8000-00805f9b34fb",
                "characteristics": [{
                    "uuid": "00002a37-0000-1000-8000-00805f9b34fb",
                    "properties": ["read", "notify", "writeWithoutResponse"],
                    "initialValue": "0048",
                    "userDescription": null
                }]
            }],
            "responders": [
                {
                    "onWriteChar": "0000fff1-0000-1000-8000-00805f9b34fb",
                    "match": null,
                    "notifyChar": "0000fff2-0000-1000-8000-00805f9b34fb",
                    "response": { "kind": "echo" },
                    "delayMs": 0
                },
                {
                    "onWriteChar": "0000fff1-0000-1000-8000-00805f9b34fb",
                    "match": "01*",
                    "notifyChar": "0000fff2-0000-1000-8000-00805f9b34fb",
                    "response": { "kind": "fixed", "value": "0A0B" },
                    "delayMs": 100
                }
            ],
            "connectable": true,
            "discoverable": true
        }));
        assert_eq!(p.responders[0].response, ResponderResponse::Echo);
        assert_eq!(
            p.responders[1].response,
            ResponderResponse::Fixed {
                value: "0A0B".into()
            }
        );
        assert_eq!(
            p.services[0].characteristics[0].properties[2],
            PeripheralCharProperty::WriteWithoutResponse
        );
    }

    #[test]
    fn peripheral_state_round_trip() {
        round_trip::<PeripheralState>(json!({
            "running": true,
            "advertisingStatus": "startedWithoutAllAdvertisementData",
            "profileId": "p1",
            "subscribers": [{ "charUuid": "00002a37-0000-1000-8000-00805f9b34fb", "clients": ["AA:BB:CC:DD:EE:FF"] }],
            "values": { "00002a37-0000-1000-8000-00805f9b34fb": "0048" }
        }));
    }

    #[test]
    fn log_entry_round_trip() {
        let e: LogEntry = round_trip(json!({
            "seq": 42,
            "tsMs": 1700000000123.456,
            "role": "central",
            "dir": "rx",
            "op": "writeNoRsp",
            "address": "AA:BB:CC:DD:EE:FF",
            "serviceUuid": null,
            "charUuid": "00002a37-0000-1000-8000-00805f9b34fb",
            "handle": 18,
            "value": "0A1BFF",
            "ok": true,
            "message": null,
            "durationMs": 12.5,
            "decoded": [{ "name": "bpm", "value": "72", "raw": "48", "unit": "bpm", "error": null }]
        }));
        assert_eq!(e.op, LogOp::WriteNoRsp);
        assert_eq!(e.handle, Some(18));

        // All nullable fields null.
        round_trip::<LogEntry>(json!({
            "seq": 1, "tsMs": 1.0, "role": "system", "dir": "info", "op": "note",
            "address": null, "serviceUuid": null, "charUuid": null, "handle": null,
            "value": null, "ok": true, "message": "hi", "durationMs": null, "decoded": null
        }));
    }

    #[test]
    fn log_ops_wire_names() {
        let all = [
            "connect",
            "disconnect",
            "discover",
            "read",
            "write",
            "writeNoRsp",
            "notify",
            "indicate",
            "subscribe",
            "descRead",
            "descWrite",
            "mtu",
            "pair",
            "advStart",
            "advStop",
            "readRequest",
            "writeRequest",
            "subscribers",
            "notifySent",
            "scan",
            "macro",
            "note",
        ];
        for name in all {
            let op: LogOp = serde_json::from_value(json!(name)).unwrap();
            assert_eq!(op.as_str(), name);
            assert_eq!(serde_json::to_value(op).unwrap(), json!(name));
        }
    }

    #[test]
    fn log_filter_round_trip_and_omission() {
        // Full filter.
        round_trip::<LogFilter>(json!({
            "roles": ["central", "peripheral"],
            "dirs": ["tx", "error"],
            "ops": ["read", "notifySent"],
            "address": "AA:BB:CC:DD:EE:FF",
            "charUuid": "00002a37-0000-1000-8000-00805f9b34fb",
            "text": "ff",
            "fromTsMs": 1.5,
            "toTsMs": 2.5
        }));
        // Empty filter: missing keys stay missing (an optional key is absent, never null).
        let f: LogFilter = round_trip(json!({}));
        assert!(f.is_empty());
        // Explicit nulls are tolerated on input.
        let f: LogFilter = serde_json::from_value(json!({ "address": null, "roles": [] })).unwrap();
        assert!(f.is_empty());
    }

    #[test]
    fn parser_def_round_trip() {
        let d: ParserDef = round_trip(json!({
            "id": "p", "name": "Temp", "charUuid": "00002a6e-0000-1000-8000-00805f9b34fb",
            "ops": ["read", "notify"], "endian": "le",
            "fields": [
                {
                    "name": "t", "type": "i16", "at": 0, "length": null, "endian": "be",
                    "mask": 4095, "shift": 2, "scale": 0.01, "offset": -40.0, "unit": "°C",
                    "enumMap": { "0": "off", "1": "on" }
                },
                {
                    "name": "rest", "type": "hex", "at": null, "length": null, "endian": null,
                    "mask": null, "shift": null, "scale": null, "offset": null, "unit": null,
                    "enumMap": null
                }
            ]
        }));
        assert_eq!(d.fields[0].field_type, FieldType::I16);
        assert_eq!(d.fields[0].endian, Some(Endian::Be));
        assert_eq!(d.fields[1].field_type, FieldType::Hex);
    }

    #[test]
    fn parser_field_minimal_input() {
        // Optional fields omitted → None.
        let f: ParserField =
            serde_json::from_value(json!({ "name": "x", "type": "utf8" })).unwrap();
        assert_eq!(f.field_type, FieldType::Utf8);
        assert!(f.at.is_none() && f.length.is_none() && f.enum_map.is_none());
        for t in [
            "u8", "i8", "u16", "i16", "u24", "i24", "u32", "i32", "u64", "i64", "f32", "f64",
            "bool", "utf8", "hex", "skip",
        ] {
            let ft: FieldType = serde_json::from_value(json!(t)).unwrap();
            assert_eq!(serde_json::to_value(ft).unwrap(), json!(t));
        }
    }

    #[test]
    fn ipc_error_round_trip() {
        round_trip::<IpcError>(json!({ "code": "gattError", "message": "x", "protocolError": 3 }));
        round_trip::<IpcError>(
            json!({ "code": "notImplemented", "message": "y", "protocolError": null }),
        );
        // protocolError omitted on input.
        let e: IpcError = serde_json::from_value(json!({ "code": "io", "message": "z" })).unwrap();
        assert_eq!(e.protocol_error, None);
        for c in ErrorCode::ALL {
            assert_eq!(serde_json::to_value(c).unwrap(), json!(c.as_str()));
        }
    }

    #[test]
    fn connect_options_defaults() {
        let o: ConnectOptions = round_trip(json!({}));
        assert_eq!(o.timeout_ms_or_default(), 10_000);
        assert!(o.discover_or_default());
        round_trip::<ConnectOptions>(json!({ "timeoutMs": 500, "discover": false }));
    }

    #[test]
    fn adv_report_round_trip() {
        round_trip::<AdvReport>(json!({
            "address": "AA:BB:CC:DD:EE:FF", "addressType": "random", "rssi": -61, "txPower": null,
            "tsMs": 10.25, "advType": "nonConnectableUndirected", "connectable": false,
            "localName": null, "serviceUuids": [], "manufacturerData": [{ "companyId": 76, "data": "0215" }],
            "serviceData": [{ "uuid": "0000feaa-0000-1000-8000-00805f9b34fb", "data": "10" }],
            "sections": [{ "adType": 255, "data": "4C000215" }]
        }));
    }

    #[test]
    fn connection_info_round_trip() {
        round_trip::<ConnectionInfo>(json!({
            "address": "AA:BB:CC:DD:EE:FF", "name": null, "state": "connecting", "mtu": null,
            "paired": false, "services": [{
                "uuid": "0000180f-0000-1000-8000-00805f9b34fb", "handle": 1,
                "characteristics": [{
                    "uuid": "00002a19-0000-1000-8000-00805f9b34fb", "handle": 2,
                    "properties": ["read", "notify", "authenticatedSignedWrites", "extendedProperties"],
                    "descriptors": [{ "uuid": "00002902-0000-1000-8000-00805f9b34fb", "handle": 4 }],
                    "userDescription": "Battery"
                }]
            }]
        }));
    }

    #[test]
    fn definitions_and_misc_round_trip() {
        round_trip::<Definitions>(json!({
            "uuidNames": [{ "uuid": "0000fff0-0000-1000-8000-00805f9b34fb", "name": "Vendor", "kind": "service" }],
            "parsers": []
        }));
        round_trip::<MacroProgress>(json!({
            "runId": "r1", "macroId": "m1", "address": "AA:BB:CC:DD:EE:FF", "state": "iterationDone",
            "iteration": 0, "stepIndex": null, "message": null, "elapsedMs": 5.0,
            "passedIterations": 1, "failedIterations": 0
        }));
        round_trip::<BeaconConfig>(json!({ "companyId": 65535, "data": "" }));
        round_trip::<ScanStatePayload>(json!({ "running": false, "error": "radio off" }));
        round_trip::<AdapterInfo>(json!({
            "available": true, "radioOn": true, "address": "00:00:5E:00:53:07", "name": "PC",
            "centralSupported": true, "peripheralSupported": false, "extendedAdvertisingSupported": true,
            "backend": "bluez", "backendVersion": "5.85",
            "passiveScanSupported": false, "rawAdvertisingSupported": false
        }));
        round_trip::<AdapterInfo>(json!({
            "available": false, "radioOn": false, "address": null, "name": null,
            "centralSupported": false, "peripheralSupported": false, "extendedAdvertisingSupported": false,
            "backend": "none", "backendVersion": null,
            "passiveScanSupported": false, "rawAdvertisingSupported": false
        }));
        for (kind, wire) in [
            (BackendKind::Winrt, "winrt"),
            (BackendKind::Bluez, "bluez"),
            (BackendKind::Sim, "sim"),
            (BackendKind::None, "none"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(wire));
        }
        let v = serde_json::to_value(AdapterInfo::unavailable_for(BackendKind::Sim)).unwrap();
        assert_eq!(v["passiveScanSupported"], json!(true));
        assert_eq!(v["rawAdvertisingSupported"], json!(true));
        assert_eq!(v["backendVersion"], json!(null));
        assert!(v.get("backend_version").is_none());
    }
}
