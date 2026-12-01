//! BlueZ GATT client objects → contract types, and BlueZ GATT error replies → contract errors
//! (pure; no bus access).
//!
//! # Handles
//! The contract keys a characteristic by its **declaration handle**, like WinRT's
//! `GattCharacteristic.AttributeHandle` (verified on Windows hardware: service 0x1801 at 0x0001,
//! characteristic 2A05 at 0x0002, CCCD at 0x0004). BlueZ' client-side `GattCharacteristic1.Handle`
//! property (and the `char%04x` part of its object path) is exactly that declaration handle, so it
//! is used unchanged; the ATT value handle on the air is declaration + 1. Service handles
//! (`Handle`, `service%04x`) are the service declaration (start) handle and descriptor handles
//! (`desc%04x`) the descriptor's own handle.

use std::collections::{BTreeMap, HashMap};

use zbus::OwnedObjectPath;

use crate::error::{CoreError, CoreResult};
use crate::types::{CharProperty, GattCharacteristic, GattDescriptor, GattService};
use crate::uuid;

use super::bus::{GATT_CHAR_IFACE, GATT_DESC_IFACE, GATT_SERVICE_IFACE};
use super::props::{self, IfaceMap, PropMap};

pub(crate) const UUID_USER_DESCRIPTION: u16 = 0x2901;
pub(crate) const UUID_CCCD: u16 = 0x2902;

// Characteristic property bits (Core spec Vol 3 Part G §3.3.1.1), as in `win/gatt_map.rs`.
pub(crate) const PROP_BROADCAST: u32 = 0x01;
pub(crate) const PROP_READ: u32 = 0x02;
pub(crate) const PROP_WRITE_NO_RSP: u32 = 0x04;
pub(crate) const PROP_WRITE: u32 = 0x08;
pub(crate) const PROP_NOTIFY: u32 = 0x10;
pub(crate) const PROP_INDICATE: u32 = 0x20;
pub(crate) const PROP_SIGNED_WRITE: u32 = 0x40;
pub(crate) const PROP_EXTENDED: u32 = 0x80;

/// `GattCharacteristic1.Flags` (client side) → property bits. BlueZ' other flags
/// (`reliable-write`, `writable-auxiliaries`, `encrypt-*`, `authorize`, ...) are extended
/// properties or server-side permissions and have no bit of their own.
pub(crate) fn flag_bits<S: AsRef<str>>(flags: &[S]) -> u32 {
    flags.iter().fold(0, |acc, f| {
        acc | match f.as_ref() {
            "broadcast" => PROP_BROADCAST,
            "read" => PROP_READ,
            "write-without-response" => PROP_WRITE_NO_RSP,
            "write" => PROP_WRITE,
            "notify" => PROP_NOTIFY,
            "indicate" => PROP_INDICATE,
            "authenticated-signed-writes" => PROP_SIGNED_WRITE,
            "extended-properties" => PROP_EXTENDED,
            _ => 0,
        }
    })
}

/// Property bits → contract list (spec order).
pub(crate) fn char_properties(bits: u32) -> Vec<CharProperty> {
    const MAP: [(u32, CharProperty); 8] = [
        (PROP_BROADCAST, CharProperty::Broadcast),
        (PROP_READ, CharProperty::Read),
        (PROP_WRITE_NO_RSP, CharProperty::WriteWithoutResponse),
        (PROP_WRITE, CharProperty::Write),
        (PROP_NOTIFY, CharProperty::Notify),
        (PROP_INDICATE, CharProperty::Indicate),
        (PROP_SIGNED_WRITE, CharProperty::AuthenticatedSignedWrites),
        (PROP_EXTENDED, CharProperty::ExtendedProperties),
    ];
    MAP.iter()
        .filter(|(b, _)| bits & b != 0)
        .map(|(_, p)| *p)
        .collect()
}

/// Handle encoded in the last path element (`.../char0012` with `prefix` `"char"` → 0x12).
pub(crate) fn handle_from_path(path: &str, prefix: &str) -> Option<u16> {
    let last = path.rsplit('/').next()?;
    let hex = last.strip_prefix(prefix)?;
    if hex.is_empty() || hex.len() > 4 {
        return None;
    }
    u16::from_str_radix(hex, 16).ok()
}

/// The object's `Handle` property (BlueZ 5.48+), else the one in its path.
fn object_handle(path: &str, p: &PropMap, prefix: &str) -> Option<u16> {
    props::get_u16(p, "Handle")
        .filter(|h| *h != 0)
        .or_else(|| handle_from_path(path, prefix))
}

/// Canonical lowercase UUID string (BlueZ sends lowercase 128-bit; normalize anyway).
fn canonical_uuid(p: &PropMap) -> Option<String> {
    let s = props::get_str(p, "UUID")?;
    uuid::parse(s).ok().map(uuid::format)
}

fn short_uuid(u: &str) -> Option<u16> {
    uuid::parse(u).ok().and_then(uuid::to_u16)
}

/// One discovered characteristic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CharSlot {
    /// BlueZ object path.
    pub path: String,
    pub service_uuid: String,
    pub char_uuid: String,
    /// Property bits.
    pub properties: u32,
}

/// One discovered descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DescSlot {
    pub path: String,
    /// Value handle of the owning characteristic.
    pub char_handle: u16,
    pub desc_uuid: String,
    /// 16-bit form if SIG-based.
    pub short: Option<u16>,
}

/// declaration handle → characteristic, descriptor handle → descriptor, for one connection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HandleMap {
    chars: HashMap<u16, CharSlot>,
    descs: HashMap<u16, DescSlot>,
}

impl HandleMap {
    pub(crate) fn char_count(&self) -> usize {
        self.chars.len()
    }

    /// Characteristic by declaration handle; unknown → `notFound` (worded like `win/gatt_map.rs`).
    pub(crate) fn char(&self, handle: u16) -> CoreResult<&CharSlot> {
        self.chars.get(&handle).ok_or_else(|| {
            CoreError::not_found(format!(
                "no characteristic with handle 0x{handle:04X} (run discovery first)"
            ))
        })
    }

    /// Descriptor by handle, checked against its owning characteristic → `notFound`.
    pub(crate) fn desc(
        &self,
        char_handle: u16,
        desc_handle: u16,
    ) -> CoreResult<(&CharSlot, &DescSlot)> {
        let ch = self.char(char_handle)?;
        match self.descs.get(&desc_handle) {
            Some(d) if d.char_handle == char_handle => Ok((ch, d)),
            Some(d) => Err(CoreError::not_found(format!(
                "descriptor 0x{desc_handle:04X} belongs to characteristic 0x{:04X}, not 0x{char_handle:04X}",
                d.char_handle
            ))),
            None => Err(CoreError::not_found(format!(
                "no descriptor with handle 0x{desc_handle:04X} (run discovery first)"
            ))),
        }
    }

    /// Characteristic by BlueZ object path → (declaration handle, slot).
    pub(crate) fn char_by_path(&self, path: &str) -> Option<(u16, &CharSlot)> {
        self.chars
            .iter()
            .find(|(_, c)| c.path == path)
            .map(|(h, c)| (*h, c))
    }
}

/// The result of building the GATT tree of one device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Discovery {
    pub services: Vec<GattService>,
    pub map: HandleMap,
    /// (characteristic declaration handle, 0x2901 descriptor path) to read.
    pub user_descriptions: Vec<(u16, String)>,
    /// Problems worth mentioning in the log (skipped objects).
    pub notes: Vec<String>,
    /// ATT MTU as BlueZ reports it on the characteristics (`MTU`, BlueZ 5.62+).
    pub mtu: Option<u16>,
}

impl Discovery {
    /// Log summary: "N services, M chars[; notes]" (as `win/central.rs`).
    pub(crate) fn summary(&self) -> String {
        let mut s = format!(
            "{} services, {} chars",
            self.services.len(),
            self.map.char_count()
        );
        if !self.notes.is_empty() {
            s.push_str("; ");
            s.push_str(&self.notes.join("; "));
        }
        s
    }

    /// Store a read 0x2901 value on its characteristic (first one wins).
    pub(crate) fn set_user_description(&mut self, char_handle: u16, text: String) {
        for svc in &mut self.services {
            for ch in &mut svc.characteristics {
                if ch.handle == char_handle && ch.user_description.is_none() {
                    ch.user_description = Some(text);
                    return;
                }
            }
        }
    }
}

/// 0x2901 value → text (UTF-8, lossy; trailing NULs dropped; blank → none), as `win/`.
pub(crate) fn user_description_text(v: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(v);
    let s = s.trim_end_matches('\0');
    (!s.trim().is_empty()).then(|| s.to_owned())
}

/// Is `path` inside the object tree of device `device_path`?
pub(crate) fn is_under(path: &str, device_path: &str) -> bool {
    path.strip_prefix(device_path)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Build the tree of `device_path` from `GetManagedObjects` output (only the objects below
/// the device are looked at). Services, characteristics and descriptors are ordered by handle.
pub(crate) fn build<'a, I>(device_path: &str, objects: I) -> Discovery
where
    I: IntoIterator<Item = (&'a str, &'a IfaceMap)>,
{
    struct Svc {
        uuid: String,
        handle: u16,
    }
    struct Chr {
        service_path: String,
        uuid: String,
        handle: u16,
        props: u32,
        mtu: Option<u16>,
    }
    struct Dsc {
        char_path: String,
        uuid: String,
        handle: u16,
    }

    let mut d = Discovery::default();
    let mut services: BTreeMap<String, Svc> = BTreeMap::new();
    let mut chars: BTreeMap<String, Chr> = BTreeMap::new();
    let mut descs: Vec<(String, Dsc)> = Vec::new();

    for (path, ifaces) in objects {
        if !is_under(path, device_path) {
            continue;
        }
        if let Some(p) = ifaces.get(GATT_SERVICE_IFACE) {
            match (canonical_uuid(p), object_handle(path, p, "service")) {
                (Some(uuid), Some(handle)) => {
                    services.insert(path.to_owned(), Svc { uuid, handle });
                }
                _ => d
                    .notes
                    .push(format!("skipped service object {path} (no UUID/handle)")),
            }
        }
        if let Some(p) = ifaces.get(GATT_CHAR_IFACE) {
            match (
                canonical_uuid(p),
                object_handle(path, p, "char"),
                props::get_str(p, "Service"),
            ) {
                (Some(uuid), Some(handle), Some(service_path)) => {
                    let flags = props::get_str_list(p, "Flags").unwrap_or_default();
                    chars.insert(
                        path.to_owned(),
                        Chr {
                            service_path: service_path.to_owned(),
                            uuid,
                            handle,
                            props: flag_bits(&flags),
                            mtu: props::get_u16(p, "MTU").filter(|m| *m > 0),
                        },
                    );
                }
                _ => d.notes.push(format!(
                    "skipped characteristic object {path} (no UUID/handle)"
                )),
            }
        }
        if let Some(p) = ifaces.get(GATT_DESC_IFACE) {
            match (
                canonical_uuid(p),
                object_handle(path, p, "desc"),
                props::get_str(p, "Characteristic"),
            ) {
                (Some(uuid), Some(handle), Some(char_path)) => descs.push((
                    path.to_owned(),
                    Dsc {
                        char_path: char_path.to_owned(),
                        uuid,
                        handle,
                    },
                )),
                _ => d
                    .notes
                    .push(format!("skipped descriptor object {path} (no UUID/handle)")),
            }
        }
    }

    // Descriptors per characteristic path, by handle.
    descs.sort_by_key(|(_, x)| x.handle);
    let mut by_char: HashMap<&str, Vec<(&str, &Dsc)>> = HashMap::new();
    for (path, x) in &descs {
        if chars.contains_key(&x.char_path) {
            by_char
                .entry(x.char_path.as_str())
                .or_default()
                .push((path.as_str(), x));
        } else {
            d.notes
                .push(format!("descriptor {path} without its characteristic"));
        }
    }

    // Characteristics per service path, by handle.
    let mut chars_by_service: HashMap<&str, Vec<(&str, &Chr)>> = HashMap::new();
    for (path, c) in &chars {
        if services.contains_key(&c.service_path) {
            chars_by_service
                .entry(c.service_path.as_str())
                .or_default()
                .push((path.as_str(), c));
        } else {
            d.notes
                .push(format!("characteristic {path} without its service"));
        }
    }

    let mut svc_list: Vec<(&String, &Svc)> = services.iter().collect();
    svc_list.sort_by_key(|(_, s)| s.handle);
    for (spath, svc) in svc_list {
        let mut list = chars_by_service.remove(spath.as_str()).unwrap_or_default();
        list.sort_by_key(|(_, c)| c.handle);
        let mut out = Vec::new();
        for (cpath, c) in list {
            if let Some(m) = c.mtu {
                d.mtu = Some(d.mtu.map_or(m, |x| x.max(m)));
            }
            let mut descriptors = Vec::new();
            for (dpath, x) in by_char.remove(cpath).unwrap_or_default() {
                let short = short_uuid(&x.uuid);
                if short == Some(UUID_USER_DESCRIPTION)
                    && !d.user_descriptions.iter().any(|(h, _)| *h == c.handle)
                {
                    d.user_descriptions.push((c.handle, dpath.to_owned()));
                }
                descriptors.push(GattDescriptor {
                    uuid: x.uuid.clone(),
                    handle: x.handle,
                });
                if d.map.descs.contains_key(&x.handle) {
                    d.notes
                        .push(format!("duplicate descriptor handle 0x{:04X}", x.handle));
                    continue;
                }
                d.map.descs.insert(
                    x.handle,
                    DescSlot {
                        path: dpath.to_owned(),
                        char_handle: c.handle,
                        desc_uuid: x.uuid.clone(),
                        short,
                    },
                );
            }
            if d.map.chars.contains_key(&c.handle) {
                d.notes.push(format!(
                    "duplicate characteristic handle 0x{:04X}",
                    c.handle
                ));
                continue;
            }
            d.map.chars.insert(
                c.handle,
                CharSlot {
                    path: cpath.to_owned(),
                    service_uuid: svc.uuid.clone(),
                    char_uuid: c.uuid.clone(),
                    properties: c.props,
                },
            );
            out.push(GattCharacteristic {
                uuid: c.uuid.clone(),
                handle: c.handle,
                properties: char_properties(c.props),
                descriptors,
                user_description: None,
            });
        }
        d.services.push(GattService {
            uuid: svc.uuid.clone(),
            handle: svc.handle,
            characteristics: out,
        });
    }
    d
}

/// [`build`] over a `GetManagedObjects` reply.
pub(crate) fn build_from_objects(
    device_path: &str,
    objects: &HashMap<OwnedObjectPath, IfaceMap>,
) -> Discovery {
    build(device_path, objects.iter().map(|(p, i)| (p.as_str(), i)))
}

// ───────────────────────────── errors ─────────────────────────────

/// Name of an ATT error code (Core spec Vol 3 Part F §3.4.1.1 + CSS Part B §1.2); the same
/// table as `win/util.rs`.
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

fn att(what: &str, code: u8) -> CoreError {
    CoreError::gatt(
        format!("{what}: ATT error 0x{code:02X} ({})", att_error_name(code)),
        Some(code),
    )
}

/// `"Operation failed with ATT error: 0x0e"` → 0x0E.
fn att_code_in(text: &str) -> Option<u8> {
    let i = text.find("0x")?;
    let hex: String = text[i + 2..]
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    if hex.is_empty() || hex.len() > 2 {
        return None;
    }
    u8::from_str_radix(&hex, 16).ok()
}

/// A BlueZ error reply to a GATT operation (`ReadValue`, `WriteValue`, `AcquireNotify`,
/// `StartNotify` on a characteristic or descriptor) → contract error. BlueZ turns ATT errors
/// into D-Bus errors in `create_gatt_dbus_error()` (`src/gatt-client.c`); the ATT code is
/// reported as `protocolError` where it can be recovered exactly.
pub(crate) fn gatt_error(name: &str, description: Option<&str>, what: &str) -> CoreError {
    let desc = description.map(str::trim).unwrap_or_default();
    let lower = desc.to_ascii_lowercase();
    match name {
        "org.bluez.Error.Failed" => {
            if let Some(code) = lower
                .contains("att error")
                .then(|| att_code_in(&lower))
                .flatten()
            {
                att(what, code)
            } else if lower.contains("not connected") {
                CoreError::not_connected(format!("{what}: device unreachable"))
            } else if desc.is_empty() {
                CoreError::gatt(format!("{what}: failed ({name})"), None)
            } else {
                CoreError::gatt(format!("{what}: {desc} ({name})"), None)
            }
        }
        "org.bluez.Error.NotPermitted" => match lower.as_str() {
            "read not permitted" => att(what, 0x02),
            "write not permitted" => att(what, 0x03),
            // Insufficient authentication / encryption / key size (0x05, 0x0F, 0x0C).
            "not paired" => CoreError::gatt(
                format!(
                    "{what}: insufficient authentication or encryption (the device requires pairing)"
                ),
                None,
            ),
            _ => CoreError::gatt(format!("{what}: not permitted: {desc} ({name})"), None),
        },
        "org.bluez.Error.NotAuthorized" => att(what, 0x08),
        "org.bluez.Error.InvalidArguments" | "org.bluez.Error.InvalidOffset"
            if lower.contains("offset") =>
        {
            att(what, 0x07)
        }
        "org.bluez.Error.InvalidArguments" | "org.bluez.Error.InvalidValueLength"
            if lower.contains("length") || name.ends_with("InvalidValueLength") =>
        {
            att(what, 0x0D)
        }
        "org.bluez.Error.NotSupported" => CoreError::gatt(
            format!("{what}: not supported by the device or BlueZ ({name})"),
            None,
        ),
        "org.bluez.Error.ImproperlyConfigured" => att(what, 0xFD),
        "org.bluez.Error.NotConnected" => {
            CoreError::not_connected(format!("{what}: device unreachable"))
        }
        "org.bluez.Error.InProgress" => {
            CoreError::busy(format!("{what}: another operation is in progress ({name})"))
        }
        _ => super::error_map::from_error_name(name, description, what),
    }
}

/// Any zbus failure of a GATT operation.
pub(crate) fn gatt_error_zbus(e: &zbus::Error, what: &str) -> CoreError {
    match e {
        zbus::Error::MethodError(name, desc, _) => gatt_error(name.as_str(), desc.as_deref(), what),
        other => super::error_map::from_zbus(other, what),
    }
}

#[cfg(test)]
mod tests {
    use zbus::OwnedVariant;

    use super::super::props::build::*;
    use super::*;
    use crate::types::ErrorCode;

    const DEV: &str = "/org/bluez/hci1/dev_00_00_5E_00_53_08";

    fn obj(entries: Vec<(&str, PropMap)>) -> IfaceMap {
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect()
    }

    fn path(p: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(p.to_owned()).unwrap()
    }

    /// The `types.rs` fixture as BlueZ would export it: Battery service at 0x0001, Battery
    /// Level declaration 0x0002 (value 0x0003), CCCD 0x0004 — plus a user description and a
    /// second service, inserted out of order.
    fn objects() -> HashMap<OwnedObjectPath, IfaceMap> {
        let mut m = HashMap::new();
        m.insert(
            path(&format!("{DEV}/service0001")),
            obj(vec![(
                GATT_SERVICE_IFACE,
                props(vec![
                    ("UUID", s("0000180f-0000-1000-8000-00805f9b34fb")),
                    ("Primary", OwnedVariant::from(true)),
                    ("Handle", OwnedVariant::from(1u16)),
                ]),
            )]),
        );
        m.insert(
            path(&format!("{DEV}/service0001/char0002")),
            obj(vec![(
                GATT_CHAR_IFACE,
                props(vec![
                    ("UUID", s("00002A19-0000-1000-8000-00805F9B34FB")),
                    (
                        "Service",
                        ov(zbus::Variant::from(
                            zbus::ObjectPath::try_from(format!("{DEV}/service0001")).unwrap(),
                        )),
                    ),
                    ("Flags", strs(&["read", "notify"])),
                    ("Handle", OwnedVariant::from(2u16)),
                    ("MTU", OwnedVariant::from(247u16)),
                ]),
            )]),
        );
        m.insert(
            path(&format!("{DEV}/service0001/char0002/desc0004")),
            obj(vec![(
                GATT_DESC_IFACE,
                props(vec![
                    ("UUID", s("00002902-0000-1000-8000-00805f9b34fb")),
                    ("Characteristic", s(&format!("{DEV}/service0001/char0002"))),
                    ("Handle", OwnedVariant::from(4u16)),
                ]),
            )]),
        );
        m.insert(
            path(&format!("{DEV}/service0001/char0002/desc0005")),
            obj(vec![(
                GATT_DESC_IFACE,
                props(vec![
                    ("UUID", s("00002901-0000-1000-8000-00805f9b34fb")),
                    ("Characteristic", s(&format!("{DEV}/service0001/char0002"))),
                    // No Handle property (old BlueZ): taken from the path.
                ]),
            )]),
        );
        // A second service after the first, with a write-only characteristic.
        m.insert(
            path(&format!("{DEV}/service0010")),
            obj(vec![(
                GATT_SERVICE_IFACE,
                props(vec![("UUID", s("6e400001-b5a3-f393-e0a9-e50e24dcca9e"))]),
            )]),
        );
        m.insert(
            path(&format!("{DEV}/service0010/char0011")),
            obj(vec![(
                GATT_CHAR_IFACE,
                props(vec![
                    ("UUID", s("6e400002-b5a3-f393-e0a9-e50e24dcca9e")),
                    ("Service", s(&format!("{DEV}/service0010"))),
                    (
                        "Flags",
                        strs(&["write", "write-without-response", "reliable-write"]),
                    ),
                ]),
            )]),
        );
        // Another device's objects and the device itself are ignored.
        m.insert(
            path("/org/bluez/hci1/dev_11_22_33_44_55_66/service0001"),
            obj(vec![(
                GATT_SERVICE_IFACE,
                props(vec![("UUID", s("00001800-0000-1000-8000-00805f9b34fb"))]),
            )]),
        );
        m.insert(path(DEV), obj(vec![("org.bluez.Device1", props(vec![]))]));
        m
    }

    #[test]
    fn flags_to_properties() {
        let bits = flag_bits(&[
            "read",
            "write-without-response",
            "notify",
            "indicate",
            "encrypt-read",
        ]);
        assert_eq!(
            bits,
            PROP_READ | PROP_WRITE_NO_RSP | PROP_NOTIFY | PROP_INDICATE
        );
        assert_eq!(
            char_properties(bits),
            vec![
                CharProperty::Read,
                CharProperty::WriteWithoutResponse,
                CharProperty::Notify,
                CharProperty::Indicate
            ]
        );
        let all = flag_bits(&[
            "broadcast",
            "read",
            "write-without-response",
            "write",
            "notify",
            "indicate",
            "authenticated-signed-writes",
            "extended-properties",
        ]);
        assert_eq!(all, 0xFF);
        assert_eq!(char_properties(all).len(), 8);
        assert_eq!(flag_bits::<&str>(&[]), 0);
    }

    #[test]
    fn handles() {
        assert_eq!(
            handle_from_path(&format!("{DEV}/service000a/char000b"), "char"),
            Some(0x0b)
        );
        assert_eq!(
            handle_from_path(&format!("{DEV}/service000a"), "service"),
            Some(0x0a)
        );
        assert_eq!(
            handle_from_path(&format!("{DEV}/service000a/char000b/desc00ff"), "desc"),
            Some(0xff)
        );
        assert_eq!(
            handle_from_path(&format!("{DEV}/service000a"), "char"),
            None
        );
        assert_eq!(handle_from_path("/x/charzz", "char"), None);
        assert_eq!(handle_from_path("/x/char12345", "char"), None);
        assert!(is_under(&format!("{DEV}/service0001"), DEV));
        assert!(!is_under(DEV, DEV));
        assert!(!is_under(&format!("{DEV}0/service0001"), DEV));
    }

    #[test]
    fn tree_matches_contract_fixture() {
        let d = build_from_objects(DEV, &objects());
        assert!(d.notes.is_empty(), "{:?}", d.notes);
        assert_eq!(d.services.len(), 2);
        let bas = &d.services[0];
        assert_eq!(bas.uuid, "0000180f-0000-1000-8000-00805f9b34fb");
        assert_eq!(bas.handle, 1);
        assert_eq!(bas.characteristics.len(), 1);
        let lvl = &bas.characteristics[0];
        assert_eq!(lvl.uuid, "00002a19-0000-1000-8000-00805f9b34fb");
        assert_eq!(lvl.handle, 2, "declaration handle, unchanged from BlueZ");
        assert_eq!(
            lvl.properties,
            vec![CharProperty::Read, CharProperty::Notify]
        );
        assert_eq!(
            lvl.descriptors,
            vec![
                GattDescriptor {
                    uuid: "00002902-0000-1000-8000-00805f9b34fb".into(),
                    handle: 4
                },
                GattDescriptor {
                    uuid: "00002901-0000-1000-8000-00805f9b34fb".into(),
                    handle: 5
                }
            ]
        );
        let uart = &d.services[1];
        assert_eq!(uart.handle, 0x10);
        assert_eq!(uart.characteristics[0].handle, 0x11);
        assert_eq!(
            uart.characteristics[0].properties,
            vec![CharProperty::WriteWithoutResponse, CharProperty::Write]
        );
        assert_eq!(d.mtu, Some(247));
        assert_eq!(
            d.user_descriptions,
            vec![(2, format!("{DEV}/service0001/char0002/desc0005"))]
        );
        assert_eq!(d.summary(), "2 services, 2 chars");

        // Handle map.
        let c = d.map.char(2).unwrap();
        assert_eq!(c.path, format!("{DEV}/service0001/char0002"));
        assert_eq!(c.service_uuid, bas.uuid);
        assert_eq!(d.map.char(3).unwrap_err().code, ErrorCode::NotFound);
        let (_, cccd) = d.map.desc(2, 4).unwrap();
        assert_eq!(cccd.short, Some(UUID_CCCD));
        assert_eq!(cccd.char_handle, 2);
        assert_eq!(d.map.desc(0x11, 4).unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(d.map.desc(2, 9).unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(
            d.map
                .char_by_path(&format!("{DEV}/service0010/char0011"))
                .map(|(h, _)| h),
            Some(0x11)
        );

        let mut d = d;
        d.set_user_description(2, "Level".into());
        assert_eq!(
            d.services[0].characteristics[0].user_description.as_deref(),
            Some("Level")
        );
    }

    #[test]
    fn orphans_are_noted() {
        let mut m = HashMap::new();
        m.insert(
            path(&format!("{DEV}/service0001/char0002")),
            obj(vec![(
                GATT_CHAR_IFACE,
                props(vec![
                    ("UUID", s("00002a19-0000-1000-8000-00805f9b34fb")),
                    ("Service", s(&format!("{DEV}/service0001"))),
                ]),
            )]),
        );
        let d = build_from_objects(DEV, &m);
        assert!(d.services.is_empty());
        assert_eq!(d.notes.len(), 1);
        assert!(d.summary().starts_with("0 services, 0 chars; "));
    }

    #[test]
    fn user_description_values() {
        assert_eq!(user_description_text(b"Temp\0\0").as_deref(), Some("Temp"));
        assert_eq!(user_description_text(b"  \0"), None);
        assert_eq!(user_description_text(b""), None);
    }

    #[test]
    fn gatt_error_mapping() {
        let e = gatt_error(
            "org.bluez.Error.Failed",
            Some("Operation failed with ATT error: 0x0e"),
            "read",
        );
        assert_eq!(
            (e.code, e.protocol_error),
            (ErrorCode::GattError, Some(0x0E))
        );
        assert_eq!(e.message, "read: ATT error 0x0E (Unlikely Error)");
        let e = gatt_error(
            "org.bluez.Error.Failed",
            Some("Operation failed with ATT error: 0x80"),
            "write",
        );
        assert_eq!(e.protocol_error, Some(0x80));
        let e = gatt_error(
            "org.bluez.Error.NotPermitted",
            Some("Read not permitted"),
            "read",
        );
        assert_eq!(e.protocol_error, Some(0x02));
        let e = gatt_error(
            "org.bluez.Error.NotPermitted",
            Some("Write not permitted"),
            "write",
        );
        assert_eq!(e.protocol_error, Some(0x03));
        let e = gatt_error("org.bluez.Error.NotPermitted", Some("Not paired"), "read");
        assert_eq!((e.code, e.protocol_error), (ErrorCode::GattError, None));
        assert!(e.message.contains("pairing"));
        let e = gatt_error("org.bluez.Error.NotAuthorized", None, "read");
        assert_eq!(e.protocol_error, Some(0x08));
        let e = gatt_error(
            "org.bluez.Error.InvalidArguments",
            Some("Invalid offset"),
            "read",
        );
        assert_eq!(e.protocol_error, Some(0x07));
        let e = gatt_error(
            "org.bluez.Error.InvalidArguments",
            Some("Invalid Length"),
            "write",
        );
        assert_eq!(e.protocol_error, Some(0x0D));
        let e = gatt_error("org.bluez.Error.InvalidValueLength", None, "write");
        assert_eq!(e.protocol_error, Some(0x0D));
        let e = gatt_error(
            "org.bluez.Error.InvalidArguments",
            Some("Invalid arguments in method call"),
            "write",
        );
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        let e = gatt_error("org.bluez.Error.Failed", Some("Not connected"), "read");
        assert_eq!(e.code, ErrorCode::NotConnected);
        assert_eq!(e.message, "read: device unreachable");
        let e = gatt_error("org.bluez.Error.NotConnected", None, "write");
        assert_eq!(e.code, ErrorCode::NotConnected);
        let e = gatt_error("org.bluez.Error.Failed", Some("Operation failed"), "read");
        assert_eq!((e.code, e.protocol_error), (ErrorCode::GattError, None));
        let e = gatt_error("org.bluez.Error.InProgress", None, "read");
        assert_eq!(e.code, ErrorCode::Busy);
        let e = gatt_error(
            "org.bluez.Error.ImproperlyConfigured",
            None,
            "descriptor write",
        );
        assert_eq!(e.protocol_error, Some(0xFD));
        let e = gatt_error(
            "org.bluez.Error.NotSupported",
            None,
            "write without response",
        );
        assert_eq!((e.code, e.protocol_error), (ErrorCode::GattError, None));
        let e = gatt_error("org.freedesktop.DBus.Error.ServiceUnknown", None, "read");
        assert_eq!(e.code, ErrorCode::AdapterUnavailable);
    }
}
