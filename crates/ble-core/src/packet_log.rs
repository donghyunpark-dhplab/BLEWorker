//! The seam between log *producers* (backends, macro engine, facade) and the log *store*
//! ([`crate::logbook::Logbook`]).
//!
//! Producers build a [`LogDraft`] (a `LogEntry` without `seq`/`decoded`) and hand it to a
//! [`PacketLog`]. The logbook assigns `seq`, stores raw values, and fills `decoded` at
//! emit/query/export time.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::addr::BtAddr;
use crate::error::CoreError;
use crate::hex;
use crate::types::{Address, Hex, LogDir, LogEntry, LogOp, LogOrigin, LogRole, Uuid};

/// Current time as Unix epoch milliseconds with microsecond fraction (contract time format).
pub fn now_ms() -> f64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64() * 1000.0,
        Err(_) => 0.0,
    }
}

/// Duration → milliseconds as `f64` (for `durationMs`).
pub fn duration_ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Sink for packet-log entries. Must be cheap and non-blocking (called from WinRT callback
/// threads and hot paths); implementations enqueue and return.
pub trait PacketLog: Send + Sync {
    fn log(&self, entry: LogDraft);
}

/// Discards entries.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullPacketLog;

impl PacketLog for NullPacketLog {
    fn log(&self, _entry: LogDraft) {}
}

/// A `LogEntry` before the logbook assigns `seq` (and computes `decoded`).
///
/// Build with the role constructors and chain setters:
/// ```
/// use ble_core::packet_log::LogDraft;
/// use ble_core::types::{LogDir, LogOp};
/// let d = LogDraft::central(LogDir::Tx, LogOp::Write)
///     .address_str("AA:BB:CC:DD:EE:FF")
///     .handle(0x12)
///     .value_bytes(&[0x01, 0xFF])
///     .duration_ms(3.2);
/// assert_eq!(d.value.as_deref(), Some("01FF"));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct LogDraft {
    pub ts_ms: f64,
    pub role: LogRole,
    pub dir: LogDir,
    pub op: LogOp,
    pub address: Option<Address>,
    pub service_uuid: Option<Uuid>,
    pub char_uuid: Option<Uuid>,
    pub handle: Option<u16>,
    pub value: Option<Hex>,
    pub ok: bool,
    pub message: Option<String>,
    pub duration_ms: Option<f64>,
    /// Set by [`LogDraft::new`] from [`ORIGIN`]: `Some(Macro)` inside a macro run's task.
    pub origin: Option<LogOrigin>,
}

tokio::task_local! {
    /// Who the current task works for. The macro engine runs its task, and the operations it
    /// starts, inside `ORIGIN.scope(LogOrigin::Macro, ..)`, so every entry the backends draft in
    /// those tasks says it came from a macro without any backend knowing about macros.
    pub static ORIGIN: LogOrigin;
}

/// The origin of the current task: `Some(Macro)` inside a macro run, otherwise `None`.
pub fn current_origin() -> Option<LogOrigin> {
    ORIGIN
        .try_with(|o| *o)
        .ok()
        .filter(|o| *o != LogOrigin::User)
}

impl LogDraft {
    /// New draft stamped with [`now_ms`], `ok = true`, everything else empty.
    pub fn new(role: LogRole, dir: LogDir, op: LogOp) -> Self {
        Self {
            ts_ms: now_ms(),
            role,
            dir,
            op,
            address: None,
            service_uuid: None,
            char_uuid: None,
            handle: None,
            value: None,
            ok: true,
            message: None,
            duration_ms: None,
            origin: current_origin(),
        }
    }

    pub fn central(dir: LogDir, op: LogOp) -> Self {
        Self::new(LogRole::Central, dir, op)
    }

    pub fn peripheral(dir: LogDir, op: LogOp) -> Self {
        Self::new(LogRole::Peripheral, dir, op)
    }

    pub fn system(dir: LogDir, op: LogOp) -> Self {
        Self::new(LogRole::System, dir, op)
    }

    #[must_use]
    pub fn ts(mut self, ts_ms: f64) -> Self {
        self.ts_ms = ts_ms;
        self
    }

    #[must_use]
    pub fn address(mut self, a: BtAddr) -> Self {
        self.address = Some(a.to_string());
        self
    }

    /// Already-canonical address string.
    #[must_use]
    pub fn address_str(mut self, a: impl Into<String>) -> Self {
        self.address = Some(a.into());
        self
    }

    #[must_use]
    pub fn service(mut self, uuid: impl Into<String>) -> Self {
        self.service_uuid = Some(uuid.into());
        self
    }

    #[must_use]
    pub fn char_uuid(mut self, uuid: impl Into<String>) -> Self {
        self.char_uuid = Some(uuid.into());
        self
    }

    #[must_use]
    pub fn handle(mut self, h: u16) -> Self {
        self.handle = Some(h);
        self
    }

    #[must_use]
    pub fn value_bytes(mut self, bytes: &[u8]) -> Self {
        self.value = Some(hex::encode(bytes));
        self
    }

    /// Already-canonical uppercase HEX.
    #[must_use]
    pub fn value_hex(mut self, hex: impl Into<String>) -> Self {
        self.value = Some(hex.into());
        self
    }

    #[must_use]
    pub fn message(mut self, m: impl Into<String>) -> Self {
        self.message = Some(m.into());
        self
    }

    #[must_use]
    pub fn ok(mut self, ok: bool) -> Self {
        self.ok = ok;
        self
    }

    #[must_use]
    pub fn duration(mut self, d: Duration) -> Self {
        self.duration_ms = Some(duration_ms(d));
        self
    }

    #[must_use]
    pub fn duration_ms(mut self, ms: f64) -> Self {
        self.duration_ms = Some(ms);
        self
    }

    /// Mark as failed: `ok = false`, `dir = error`, message = the error's `Display`
    /// (`"{code}: {message}"`).
    #[must_use]
    pub fn failed(mut self, err: &CoreError) -> Self {
        self.ok = false;
        self.dir = LogDir::Error;
        self.message = Some(err.to_string());
        self
    }

    /// Apply a result: `Ok` leaves the draft as is, `Err` → [`LogDraft::failed`].
    #[must_use]
    pub fn result<T>(self, r: &Result<T, CoreError>) -> Self {
        match r {
            Ok(_) => self,
            Err(e) => self.failed(e),
        }
    }

    /// Finalize with a sequence number (`decoded` is left `None`; the logbook fills it).
    pub fn into_entry(self, seq: u64) -> LogEntry {
        LogEntry {
            seq,
            ts_ms: self.ts_ms,
            role: self.role,
            dir: self.dir,
            op: self.op,
            address: self.address,
            service_uuid: self.service_uuid,
            char_uuid: self.char_uuid,
            handle: self.handle,
            value: self.value,
            ok: self.ok,
            message: self.message,
            duration_ms: self.duration_ms,
            decoded: None,
            origin: self.origin,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_and_failure() {
        let a = BtAddr::parse("aa:bb:cc:dd:ee:ff").unwrap();
        let d = LogDraft::central(LogDir::Tx, LogOp::Read)
            .address(a)
            .char_uuid("00002a19-0000-1000-8000-00805f9b34fb")
            .handle(3)
            .result(&Err::<(), _>(CoreError::gatt(
                "read not permitted",
                Some(2),
            )));
        assert!(!d.ok);
        assert_eq!(d.dir, LogDir::Error);
        assert_eq!(d.message.as_deref(), Some("gattError: read not permitted"));
        let e = d.into_entry(7);
        assert_eq!(e.seq, 7);
        assert_eq!(e.address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert!(e.decoded.is_none());
        assert!(e.ts_ms > 1.6e12);
    }
}
