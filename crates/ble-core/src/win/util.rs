//! WinRT glue shared by the areas (buffers, cancel-on-drop awaiting, RAII event tokens,
//! timestamps) and the pure status → [`CoreError`] mappings (unit-tested without a radio).

use std::future::{Future, IntoFuture};
use std::time::Duration;

use windows::Devices::Bluetooth::BluetoothError;
use windows::Foundation::IReference;
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
use windows::core::RuntimeType;
use windows_future::IAsyncOperation;

use crate::addr::BtAddr;
use crate::error::{CoreError, CoreResult};
use crate::packet_log::now_ms;
use crate::types::ErrorCode;

// ───────────────────────────── event registrations ─────────────────────────────

/// An event-handler registration that is removed when dropped (RAII). Every WinRT
/// `Foo(handler) -> token` registration in this backend is wrapped in one, so dropping the
/// owning state (session, connection, subscription) can never leak a handler.
pub(crate) struct EventToken {
    remove: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl EventToken {
    /// `what` names the event for diagnostics; `remove` calls the matching `RemoveFoo(token)`.
    pub(crate) fn new<F>(what: &'static str, remove: F) -> Self
    where
        F: FnOnce() -> windows::core::Result<()> + Send + Sync + 'static,
    {
        Self {
            remove: Some(Box::new(move || {
                if let Err(e) = remove() {
                    tracing::debug!(event = what, error = %e, "removing WinRT event handler failed");
                }
            })),
        }
    }
}

impl Drop for EventToken {
    fn drop(&mut self) {
        if let Some(f) = self.remove.take() {
            f();
        }
    }
}

// ───────────────────────────── async ─────────────────────────────

/// Await a WinRT async operation; if the returned future is dropped before completion (e.g.
/// by `tokio::time::timeout`), the operation is `Cancel()`ed instead of left running.
pub(crate) async fn wait<T: RuntimeType + 'static>(
    op: IAsyncOperation<T>,
) -> windows::core::Result<T> {
    struct CancelOnDrop<T: RuntimeType + 'static>(Option<IAsyncOperation<T>>);
    impl<T: RuntimeType + 'static> Drop for CancelOnDrop<T> {
        fn drop(&mut self) {
            if let Some(op) = self.0.take() {
                // Harmless if it already completed.
                let _ = op.Cancel();
            }
        }
    }
    let mut guard = CancelOnDrop(Some(op.clone()));
    let r = op.into_future().await;
    guard.0 = None;
    r
}

/// Run `fut` with a deadline; on expiry → `timeout` ("{what} timed out after N ms").
pub(crate) async fn timed<T, F>(dur: Duration, what: &str, fut: F) -> CoreResult<T>
where
    F: Future<Output = CoreResult<T>>,
{
    match tokio::time::timeout(dur, fut).await {
        Ok(r) => r,
        Err(_) => Err(CoreError::timeout(format!(
            "{what} timed out after {} ms",
            dur.as_millis()
        ))),
    }
}

// ───────────────────────────── conversions ─────────────────────────────

/// `IBuffer` → bytes.
pub(crate) fn buffer_to_vec(buf: &IBuffer) -> windows::core::Result<Vec<u8>> {
    let len = buf.Length()? as usize;
    let mut out = vec![0u8; len];
    if len > 0 {
        let reader = DataReader::FromBuffer(buf)?;
        reader.ReadBytes(&mut out)?;
    }
    Ok(out)
}

/// Bytes → `IBuffer`.
pub(crate) fn vec_to_buffer(bytes: &[u8]) -> windows::core::Result<IBuffer> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(bytes)?;
    writer.DetachBuffer()
}

/// `HSTRING` result → `Some(non-empty string)`.
pub(crate) fn non_empty(h: windows::core::Result<windows::core::HSTRING>) -> Option<String> {
    h.ok()
        .map(|s| s.to_string_lossy())
        .map(|s| s.trim_end_matches('\0').to_owned())
        .filter(|s| !s.trim().is_empty())
}

/// `IReference<u8>` (e.g. `ProtocolError`) → value, `None` when null/absent.
pub(crate) fn opt_u8(r: windows::core::Result<IReference<u8>>) -> Option<u8> {
    r.ok().and_then(|v| v.Value().ok())
}

/// `IReference<i16>` → value, `None` when null/absent.
pub(crate) fn opt_i16(r: windows::core::Result<IReference<i16>>) -> Option<i16> {
    r.ok().and_then(|v| v.Value().ok())
}

/// 100-ns ticks between 1601-01-01 (WinRT `DateTime` epoch) and 1970-01-01.
const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;

/// WinRT `DateTime.UniversalTime` → Unix epoch milliseconds (contract time format).
pub(crate) fn datetime_to_unix_ms(universal_time: i64) -> f64 {
    (universal_time - UNIX_EPOCH_TICKS) as f64 / 10_000.0
}

/// Use an OS-provided timestamp if it is plausible (within a day of now), else now.
pub(crate) fn ts_or_now(universal_time: Option<i64>) -> f64 {
    let now = now_ms();
    match universal_time.map(datetime_to_unix_ms) {
        Some(t) if (t - now).abs() < 86_400_000.0 => t,
        _ => now,
    }
}

/// Remote address from a WinRT Bluetooth device id, e.g.
/// `"BluetoothLE#BluetoothLE00:00:5e:00:53:06-aa:bb:cc:dd:ee:ff"` → `AA:BB:CC:DD:EE:FF`.
pub(crate) fn address_from_device_id(id: &str) -> Option<BtAddr> {
    let tail = id.rsplit('-').next()?.trim();
    if tail.len() != 17 {
        return None;
    }
    BtAddr::parse(tail).ok()
}

/// True if a WinRT call "succeeded" with a null object (windows-rs maps that to an error
/// whose HRESULT is `S_OK`), e.g. `GetDefaultAsync` without an adapter.
pub(crate) fn is_null_result(e: &windows::core::Error) -> bool {
    e.code().is_ok()
}

// ───────────────────────────── status mappings (pure) ─────────────────────────────

/// Name of an ATT error code (Core spec Vol 3 Part F §3.4.1.1 + CSS Part B §1.2).
pub(crate) fn att_error_name(code: u8) -> &'static str {
    match code {
        0x01 => "Invalid Handle",
        0x02 => "Read Not Permitted",
        0x03 => "Write Not Permitted",
        0x04 => "Invalid PDU",
        0x05 => "Insufficient Authentication",
        0x06 => "Request Not Supported",
        0x07 => "Invalid Offset",
        0x08 => "Insufficient Authorization",
        0x09 => "Prepare Queue Full",
        0x0A => "Attribute Not Found",
        0x0B => "Attribute Not Long",
        0x0C => "Encryption Key Size Too Short",
        0x0D => "Invalid Attribute Value Length",
        0x0E => "Unlikely Error",
        0x0F => "Insufficient Encryption",
        0x10 => "Unsupported Group Type",
        0x11 => "Insufficient Resources",
        0x12 => "Database Out Of Sync",
        0x13 => "Value Not Allowed",
        0x80..=0x9F => "Application Error",
        0xFC => "Write Request Rejected",
        0xFD => "CCCD Improperly Configured",
        0xFE => "Procedure Already in Progress",
        0xFF => "Out of Range",
        _ => "Reserved",
    }
}

/// `GattCommunicationStatus` (raw i32) → result (ARCHITECTURE §3.4): `ProtocolError` → `gattError`
/// + `protocolError`, `Unreachable` → `notConnected`, `AccessDenied` → `gattError`.
pub(crate) fn gatt_status(status: i32, protocol_error: Option<u8>, what: &str) -> CoreResult<()> {
    match status {
        0 => Ok(()),
        1 => Err(CoreError::not_connected(format!(
            "{what}: device unreachable"
        ))),
        2 => Err(match protocol_error {
            Some(code) => CoreError::gatt(
                format!("{what}: ATT error 0x{code:02X} ({})", att_error_name(code)),
                Some(code),
            ),
            None => CoreError::gatt(format!("{what}: ATT protocol error"), None),
        }),
        3 => Err(CoreError::gatt(
            format!(
                "{what}: access denied (blocked by Windows, or the device requires pairing / permission)"
            ),
            None,
        )),
        other => Err(CoreError::gatt(
            format!("{what}: unexpected GATT status {other}"),
            None,
        )),
    }
}

/// Name of a `BluetoothError`.
pub(crate) fn bluetooth_error_name(code: i32) -> &'static str {
    match code {
        0 => "success",
        1 => "radio not available",
        2 => "resource in use",
        3 => "device not connected",
        4 => "other error",
        5 => "disabled by policy",
        6 => "not supported",
        7 => "disabled by user",
        8 => "consent required",
        9 => "transport not supported",
        _ => "unknown error",
    }
}

/// `BluetoothError` (raw i32) → `None` for success, else the contract error.
pub(crate) fn bluetooth_error(code: i32, what: &str) -> Option<CoreError> {
    let ec = match code {
        0 => return None,
        1 | 7 => ErrorCode::RadioOff,
        2 => ErrorCode::Busy,
        3 => ErrorCode::NotConnected,
        5 | 6 | 8 | 9 => ErrorCode::Unsupported,
        _ => ErrorCode::Internal,
    };
    Some(CoreError::new(
        ec,
        format!("{what}: {}", bluetooth_error_name(code)),
    ))
}

/// [`bluetooth_error`] for a WinRT `BluetoothError` result.
pub(crate) fn check_bluetooth_error(
    r: windows::core::Result<BluetoothError>,
    what: &str,
) -> CoreResult<()> {
    match bluetooth_error(r?.0, what) {
        None => Ok(()),
        Some(e) => Err(e),
    }
}

/// `DevicePairingResultStatus` (raw i32) → `Ok(name)` when paired, else the contract error.
pub(crate) fn pairing_result(status: i32) -> CoreResult<&'static str> {
    let (name, code) = match status {
        0 => return Ok("paired"),
        3 => return Ok("already paired"),
        1 => ("not ready to pair", ErrorCode::NotConnected),
        2 => ("not paired", ErrorCode::GattError),
        4 => ("connection rejected", ErrorCode::NotConnected),
        5 => ("too many connections", ErrorCode::Busy),
        6 => ("hardware failure", ErrorCode::Internal),
        7 => ("authentication timeout", ErrorCode::Timeout),
        8 => ("authentication not allowed", ErrorCode::GattError),
        9 => ("authentication failure", ErrorCode::GattError),
        10 => ("no supported profiles", ErrorCode::Unsupported),
        11 => ("protection level could not be met", ErrorCode::GattError),
        12 => ("access denied", ErrorCode::GattError),
        13 => ("invalid ceremony data", ErrorCode::GattError),
        14 => ("pairing canceled", ErrorCode::Cancelled),
        15 => ("operation already in progress", ErrorCode::Busy),
        16 => (
            "required handler not registered (the device asks for input such as a PIN; pass a pin)",
            ErrorCode::InvalidArgument,
        ),
        17 => ("rejected by handler", ErrorCode::GattError),
        18 => ("remote device has association", ErrorCode::GattError),
        19 => ("failed", ErrorCode::GattError),
        _ => ("unknown pairing status", ErrorCode::Internal),
    };
    Err(CoreError::new(code, format!("pairing failed: {name}")))
}

/// `DeviceUnpairingResultStatus` (raw i32) → `Ok(name)` when unpaired.
pub(crate) fn unpairing_result(status: i32) -> CoreResult<&'static str> {
    match status {
        0 => Ok("unpaired"),
        1 => Ok("already unpaired"),
        2 => Err(CoreError::busy(
            "unpairing failed: operation already in progress",
        )),
        3 => Err(CoreError::gatt("unpairing failed: access denied", None)),
        _ => Err(CoreError::gatt("unpairing failed", None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gatt_status_mapping() {
        assert!(gatt_status(0, None, "read").is_ok());
        let e = gatt_status(1, None, "read").unwrap_err();
        assert_eq!(e.code, ErrorCode::NotConnected);
        let e = gatt_status(2, Some(0x02), "read").unwrap_err();
        assert_eq!(e.code, ErrorCode::GattError);
        assert_eq!(e.protocol_error, Some(0x02));
        assert_eq!(e.message, "read: ATT error 0x02 (Read Not Permitted)");
        let e = gatt_status(2, None, "write").unwrap_err();
        assert_eq!((e.code, e.protocol_error), (ErrorCode::GattError, None));
        let e = gatt_status(3, None, "write").unwrap_err();
        assert_eq!(e.code, ErrorCode::GattError);
        assert!(e.message.contains("access denied"));
        assert_eq!(
            gatt_status(9, None, "x").unwrap_err().code,
            ErrorCode::GattError
        );
    }

    #[test]
    fn att_names() {
        assert_eq!(att_error_name(0x05), "Insufficient Authentication");
        assert_eq!(att_error_name(0x85), "Application Error");
        assert_eq!(att_error_name(0xFD), "CCCD Improperly Configured");
        assert_eq!(att_error_name(0x50), "Reserved");
    }

    #[test]
    fn bluetooth_error_mapping() {
        assert!(bluetooth_error(0, "x").is_none());
        assert_eq!(
            bluetooth_error(1, "scan").unwrap().code,
            ErrorCode::RadioOff
        );
        assert_eq!(
            bluetooth_error(7, "scan").unwrap().code,
            ErrorCode::RadioOff
        );
        assert_eq!(bluetooth_error(2, "x").unwrap().code, ErrorCode::Busy);
        assert_eq!(
            bluetooth_error(3, "x").unwrap().code,
            ErrorCode::NotConnected
        );
        assert_eq!(
            bluetooth_error(6, "x").unwrap().code,
            ErrorCode::Unsupported
        );
        assert_eq!(bluetooth_error(4, "x").unwrap().code, ErrorCode::Internal);
        assert_eq!(
            bluetooth_error(1, "scan").unwrap().message,
            "scan: radio not available"
        );
    }

    #[test]
    fn pairing_mapping() {
        assert_eq!(pairing_result(0).unwrap(), "paired");
        assert_eq!(pairing_result(3).unwrap(), "already paired");
        assert_eq!(pairing_result(7).unwrap_err().code, ErrorCode::Timeout);
        assert_eq!(pairing_result(14).unwrap_err().code, ErrorCode::Cancelled);
        assert_eq!(
            pairing_result(16).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(pairing_result(9).unwrap_err().code, ErrorCode::GattError);
        assert_eq!(pairing_result(99).unwrap_err().code, ErrorCode::Internal);
        assert_eq!(unpairing_result(1).unwrap(), "already unpaired");
        assert_eq!(unpairing_result(2).unwrap_err().code, ErrorCode::Busy);
    }

    #[test]
    fn device_id_address() {
        let id = "BluetoothLE#BluetoothLE00:00:5e:00:53:06-aa:bb:cc:dd:ee:0f";
        assert_eq!(
            address_from_device_id(id).unwrap().to_string(),
            "AA:BB:CC:DD:EE:0F"
        );
        assert!(address_from_device_id("garbage").is_none());
        assert!(address_from_device_id("x-aa:bb").is_none());
        assert!(address_from_device_id("").is_none());
    }

    #[test]
    fn timestamps() {
        assert_eq!(datetime_to_unix_ms(UNIX_EPOCH_TICKS), 0.0);
        assert_eq!(datetime_to_unix_ms(UNIX_EPOCH_TICKS + 12_345), 1.2345);
        // Implausible OS timestamps fall back to "now".
        let now = now_ms();
        assert!(ts_or_now(Some(0)) >= now);
        assert!(ts_or_now(None) >= now);
        let ticks = (now * 10_000.0) as i64 + UNIX_EPOCH_TICKS;
        assert!((ts_or_now(Some(ticks)) - now).abs() < 1.0);
    }

    #[test]
    fn buffers_round_trip() {
        let b = vec_to_buffer(&[1, 2, 0xFF]).unwrap();
        assert_eq!(buffer_to_vec(&b).unwrap(), vec![1, 2, 0xFF]);
        let empty = vec_to_buffer(&[]).unwrap();
        assert_eq!(buffer_to_vec(&empty).unwrap(), Vec::<u8>::new());
    }
}
