//! `CoreError`: the single error type of ble-core. Serializes to the `IpcError` wire shape
//! `{ code, message, protocolError }`.
//!
//! `message` is always English (ARCHITECTURE §9.1); the UI translates by `code`.

use serde::{Deserialize, Serialize};

use crate::types::{ErrorCode, IpcError};

pub type CoreResult<T> = Result<T, CoreError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "camelCase")]
#[error("{code}: {message}")]
pub struct CoreError {
    pub code: ErrorCode,
    pub message: String,
    /// ATT protocol error code when `code == GattError`.
    #[serde(default)]
    pub protocol_error: Option<u8>,
}

impl CoreError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            protocol_error: None,
        }
    }

    /// `notImplemented` — `what` names the missing piece (e.g. `"central_read"`).
    pub fn not_implemented(what: impl AsRef<str>) -> Self {
        Self::new(
            ErrorCode::NotImplemented,
            format!("not implemented: {}", what.as_ref()),
        )
    }
    pub fn adapter_unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::AdapterUnavailable, message)
    }
    pub fn radio_off(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::RadioOff, message)
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unsupported, message)
    }
    pub fn not_connected(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotConnected, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }
    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Timeout, message)
    }
    /// `gattError`; pass the ATT error code when the failure was `ProtocolError`.
    pub fn gatt(message: impl Into<String>, protocol_error: Option<u8>) -> Self {
        Self {
            code: ErrorCode::GattError,
            message: message.into(),
            protocol_error,
        }
    }
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }
    pub fn busy(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Busy, message)
    }
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Cancelled, message)
    }
    pub fn io(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Io, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    /// Prefix the message with context, keeping code/protocolError: `"{ctx}: {message}"`.
    #[must_use]
    pub fn context(mut self, ctx: impl AsRef<str>) -> Self {
        self.message = format!("{}: {}", ctx.as_ref(), self.message);
        self
    }

    pub fn is(&self, code: ErrorCode) -> bool {
        self.code == code
    }

    pub fn to_ipc(&self) -> IpcError {
        IpcError {
            code: self.code,
            message: self.message.clone(),
            protocol_error: self.protocol_error,
        }
    }
}

impl From<CoreError> for IpcError {
    fn from(e: CoreError) -> Self {
        IpcError {
            code: e.code,
            message: e.message,
            protocol_error: e.protocol_error,
        }
    }
}

impl From<IpcError> for CoreError {
    fn from(e: IpcError) -> Self {
        CoreError {
            code: e.code,
            message: e.message,
            protocol_error: e.protocol_error,
        }
    }
}

impl From<std::io::Error> for CoreError {
    fn from(e: std::io::Error) -> Self {
        CoreError::io(e.to_string())
    }
}

impl From<tokio::task::JoinError> for CoreError {
    fn from(e: tokio::task::JoinError) -> Self {
        if e.is_cancelled() {
            CoreError::cancelled("task cancelled")
        } else {
            CoreError::internal(format!("task panicked: {e}"))
        }
    }
}

#[cfg(windows)]
impl From<windows::core::Error> for CoreError {
    fn from(e: windows::core::Error) -> Self {
        let hr = e.code().0;
        let msg = e.message();
        let message = if msg.is_empty() {
            format!("HRESULT 0x{:08X}", hr as u32)
        } else {
            format!("{} (HRESULT 0x{:08X})", msg.trim(), hr as u32)
        };
        CoreError::new(code_for_hresult(hr), message)
    }
}

/// Best-effort mapping of common HRESULTs to contract codes. Everything else is `internal`.
/// Backends should prefer explicit mapping from WinRT status enums (e.g.
/// `GattCommunicationStatus`) where one exists; this only covers thrown errors.
pub fn code_for_hresult(hr: i32) -> ErrorCode {
    // HRESULT_FROM_WIN32(x) = 0x8007xxxx
    match hr as u32 {
        0x8000_4001 => ErrorCode::Unsupported,        // E_NOTIMPL
        0x8007_0032 => ErrorCode::Unsupported,        // ERROR_NOT_SUPPORTED
        0x8000_4004 => ErrorCode::Cancelled,          // E_ABORT
        0x8007_04C7 => ErrorCode::Cancelled,          // ERROR_CANCELLED
        0x8007_05B4 => ErrorCode::Timeout,            // ERROR_TIMEOUT
        0x8007_0079 => ErrorCode::Timeout,            // ERROR_SEM_TIMEOUT
        0x8007_0490 => ErrorCode::NotFound,           // ERROR_NOT_FOUND
        0x8007_0002 => ErrorCode::NotFound,           // ERROR_FILE_NOT_FOUND
        0x8007_048F => ErrorCode::NotConnected,       // ERROR_DEVICE_NOT_CONNECTED
        0x8007_10DF => ErrorCode::AdapterUnavailable, // ERROR_DEVICE_NOT_AVAILABLE
        0x8007_0015 => ErrorCode::AdapterUnavailable, // ERROR_NOT_READY
        0x8007_00AA => ErrorCode::Busy,               // ERROR_BUSY
        0x8007_0057 => ErrorCode::InvalidArgument,    // E_INVALIDARG
        _ => ErrorCode::Internal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn serializes_to_ipc_error_shape() {
        let e = CoreError::gatt("write failed", Some(0x03));
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            json!({ "code": "gattError", "message": "write failed", "protocolError": 3 })
        );
        let e = CoreError::not_implemented("central_read");
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            json!({ "code": "notImplemented", "message": "not implemented: central_read", "protocolError": null })
        );
        // Same JSON as the mirror type.
        assert_eq!(
            serde_json::to_value(e.to_ipc()).unwrap(),
            serde_json::to_value(&e).unwrap()
        );
    }

    #[test]
    fn context_and_io() {
        let e: CoreError = std::io::Error::other("disk full").into();
        assert_eq!(e.code, ErrorCode::Io);
        let e = e.context("export");
        assert_eq!(e.message, "export: disk full");
        assert_eq!(e.to_string(), "io: export: disk full");
    }

    #[test]
    fn hresult_mapping() {
        assert_eq!(code_for_hresult(0x8007_05B4_u32 as i32), ErrorCode::Timeout);
        assert_eq!(
            code_for_hresult(0x8000_FFFF_u32 as i32),
            ErrorCode::Internal
        );
    }
}
