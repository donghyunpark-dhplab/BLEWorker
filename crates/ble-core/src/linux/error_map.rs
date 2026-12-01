//! D-Bus / BlueZ errors → [`CoreError`] (the name mapping is pure and unit-tested).

use zbus::DBusError;

use crate::error::CoreError;
use crate::types::ErrorCode;

/// Contract code for a D-Bus error name (BlueZ `org.bluez.Error.*` and the bus' own errors).
pub(crate) fn code_for_error_name(name: &str) -> ErrorCode {
    match name {
        "org.bluez.Error.NotReady" | "org.bluez.Error.NotPowered" => ErrorCode::RadioOff,
        "org.bluez.Error.InProgress" | "org.bluez.Error.Busy" => ErrorCode::Busy,
        "org.bluez.Error.NotSupported" | "org.bluez.Error.NotAvailable" => ErrorCode::Unsupported,
        "org.bluez.Error.InvalidArguments" | "org.freedesktop.DBus.Error.InvalidArgs" => {
            ErrorCode::InvalidArgument
        }
        "org.bluez.Error.DoesNotExist" => ErrorCode::NotFound,
        "org.bluez.Error.NotConnected" => ErrorCode::NotConnected,
        "org.bluez.Error.AuthenticationCanceled" => ErrorCode::Cancelled,
        // bluetoothd not running / the adapter object vanished.
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner"
        | "org.freedesktop.DBus.Error.UnknownObject"
        | "org.freedesktop.DBus.Error.UnknownInterface"
        | "org.freedesktop.DBus.Error.UnknownMethod"
        | "org.freedesktop.DBus.Error.Disconnected" => ErrorCode::AdapterUnavailable,
        "org.freedesktop.DBus.Error.NoReply" | "org.freedesktop.DBus.Error.Timeout" => {
            ErrorCode::Timeout
        }
        _ => ErrorCode::Internal,
    }
}

/// `CoreError` for a D-Bus error reply: `"{what}: {description} ({name})"`.
pub(crate) fn from_error_name(name: &str, description: Option<&str>, what: &str) -> CoreError {
    let desc = description.map(str::trim).filter(|d| !d.is_empty());
    let message = match desc {
        Some(d) => format!("{what}: {d} ({name})"),
        None => format!("{what}: {name}"),
    };
    CoreError::new(code_for_error_name(name), message)
}

/// Any zbus failure of a method call named `what`.
pub(crate) fn from_zbus(e: &zbus::Error, what: &str) -> CoreError {
    match e {
        zbus::Error::MethodError(name, desc, _) => {
            from_error_name(name.as_str(), desc.as_deref(), what)
        }
        zbus::Error::FDO(fdo) => from_error_name(fdo.name().as_str(), fdo.description(), what),
        zbus::Error::InputOutput(io) => {
            CoreError::adapter_unavailable(format!("{what}: D-Bus connection failed: {io}"))
        }
        other => CoreError::internal(format!("{what}: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluez_error_names() {
        let e = from_error_name(
            "org.bluez.Error.NotReady",
            Some("Resource Not Ready"),
            "start discovery",
        );
        assert_eq!(e.code, ErrorCode::RadioOff);
        assert_eq!(
            e.message,
            "start discovery: Resource Not Ready (org.bluez.Error.NotReady)"
        );
        assert_eq!(
            code_for_error_name("org.bluez.Error.InProgress"),
            ErrorCode::Busy
        );
        assert_eq!(
            code_for_error_name("org.bluez.Error.NotSupported"),
            ErrorCode::Unsupported
        );
        assert_eq!(
            code_for_error_name("org.freedesktop.DBus.Error.ServiceUnknown"),
            ErrorCode::AdapterUnavailable
        );
        assert_eq!(
            code_for_error_name("org.freedesktop.DBus.Error.NoReply"),
            ErrorCode::Timeout
        );
        assert_eq!(
            code_for_error_name("org.bluez.Error.Failed"),
            ErrorCode::Internal
        );
        let e = from_error_name("org.bluez.Error.Failed", Some("  "), "x");
        assert_eq!(e.message, "x: org.bluez.Error.Failed");
    }
}
