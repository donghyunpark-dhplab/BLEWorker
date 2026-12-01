//! UUID helpers. Wire format is always the lowercase 36-char 128-bit form
//! (`"0000180f-0000-1000-8000-00805f9b34fb"`); 16/32-bit SIG UUIDs are expanded with the
//! Bluetooth Base UUID `00000000-0000-1000-8000-00805F9B34FB`.
//!
//! Parsing is tolerant: case-insensitive, optional `{}` braces, optional `0x` prefix for short
//! forms, 4/8 hex digits (16/32-bit), 32 hex digits (no dashes) or the dashed 8-4-4-4-12 form.

use crate::error::{CoreError, CoreResult};

/// Bluetooth Base UUID.
pub const BASE_UUID: u128 = 0x0000_0000_0000_1000_8000_0080_5F9B_34FB;
const SHORT_MASK: u128 = 0x0000_0000_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF;

pub const fn from_u16(short: u16) -> u128 {
    BASE_UUID | ((short as u128) << 96)
}

pub const fn from_u32(short: u32) -> u128 {
    BASE_UUID | ((short as u128) << 96)
}

/// True if `u` is derived from the Bluetooth Base UUID (i.e. has a 32-bit short form).
pub const fn is_sig_based(u: u128) -> bool {
    (u & SHORT_MASK) == BASE_UUID
}

/// 16-bit short form, if `u` is a SIG 16-bit UUID.
pub const fn to_u16(u: u128) -> Option<u16> {
    if is_sig_based(u) && (u >> 96) <= 0xFFFF {
        Some((u >> 96) as u16)
    } else {
        None
    }
}

/// 32-bit short form, if `u` is SIG-based.
pub const fn to_u32(u: u128) -> Option<u32> {
    if is_sig_based(u) {
        Some((u >> 96) as u32)
    } else {
        None
    }
}

/// u128 → canonical lowercase dashed string.
pub fn format(u: u128) -> String {
    let (d1, d2, d3, d4) = to_guid_fields(u);
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        d1, d2, d3, d4[0], d4[1], d4[2], d4[3], d4[4], d4[5], d4[6], d4[7]
    )
}

/// Tolerant parse → u128.
pub fn parse(s: &str) -> CoreResult<u128> {
    let err = || CoreError::invalid_argument(format!("invalid UUID {s:?}"));
    let t = s.trim();
    let t = t
        .strip_prefix('{')
        .and_then(|x| x.strip_suffix('}'))
        .unwrap_or(t);
    let short = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"));
    let is_hex = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_hexdigit());

    if let Some(h) = short {
        // 0x-prefixed: only short forms make sense.
        return match h.len() {
            4 | 8 if is_hex(h) => u32::from_str_radix(h, 16).map(from_u32).map_err(|_| err()),
            _ => Err(err()),
        };
    }
    match t.len() {
        4 | 8 if is_hex(t) => u32::from_str_radix(t, 16).map(from_u32).map_err(|_| err()),
        32 if is_hex(t) => u128::from_str_radix(t, 16).map_err(|_| err()),
        36 => {
            let b = t.as_bytes();
            if b[8] != b'-' || b[13] != b'-' || b[18] != b'-' || b[23] != b'-' {
                return Err(err());
            }
            let compact: String = t.chars().filter(|&c| c != '-').collect();
            if compact.len() != 32 || !is_hex(&compact) {
                return Err(err());
            }
            u128::from_str_radix(&compact, 16).map_err(|_| err())
        }
        _ => Err(err()),
    }
}

/// Tolerant input → canonical lowercase 36-char string.
pub fn normalize(s: &str) -> CoreResult<String> {
    parse(s).map(format)
}

pub fn is_valid(s: &str) -> bool {
    parse(s).is_ok()
}

/// Split into GUID fields `(Data1, Data2, Data3, Data4)` (big-endian textual order, as used by
/// `windows::core::GUID`).
pub const fn to_guid_fields(u: u128) -> (u32, u16, u16, [u8; 8]) {
    let d4 = (u as u64).to_be_bytes();
    ((u >> 96) as u32, (u >> 80) as u16, (u >> 64) as u16, d4)
}

pub const fn from_guid_fields(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> u128 {
    ((d1 as u128) << 96)
        | ((d2 as u128) << 80)
        | ((d3 as u128) << 64)
        | (u64::from_be_bytes(d4) as u128)
}

/// `windows::core::GUID` conversions (Windows only).
#[cfg(windows)]
pub fn to_guid(u: u128) -> windows::core::GUID {
    windows::core::GUID::from_u128(u)
}

#[cfg(windows)]
pub fn from_guid(g: &windows::core::GUID) -> u128 {
    g.to_u128()
}

/// Canonical string from a WinRT GUID.
#[cfg(windows)]
pub fn guid_to_string(g: &windows::core::GUID) -> String {
    format(g.to_u128())
}

/// Parse a (tolerant) UUID string into a WinRT GUID.
#[cfg(windows)]
pub fn guid_from_str(s: &str) -> CoreResult<windows::core::GUID> {
    parse(s).map(to_guid)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BATTERY: &str = "0000180f-0000-1000-8000-00805f9b34fb";

    #[test]
    fn expand_short_forms() {
        assert_eq!(format(from_u16(0x180F)), BATTERY);
        assert_eq!(normalize("180f").unwrap(), BATTERY);
        assert_eq!(normalize("180F").unwrap(), BATTERY);
        assert_eq!(normalize("0x180F").unwrap(), BATTERY);
        assert_eq!(normalize("0000180F").unwrap(), BATTERY);
        assert_eq!(
            normalize("12345678").unwrap(),
            "12345678-0000-1000-8000-00805f9b34fb"
        );
    }

    #[test]
    fn full_forms() {
        assert_eq!(normalize(BATTERY).unwrap(), BATTERY);
        assert_eq!(normalize(&BATTERY.to_uppercase()).unwrap(), BATTERY);
        assert_eq!(normalize(&format!("{{{BATTERY}}}")).unwrap(), BATTERY);
        assert_eq!(
            normalize(" 0000180F00001000800000805F9B34FB ").unwrap(),
            BATTERY
        );
        let vendor = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
        assert_eq!(normalize(vendor).unwrap(), vendor);
    }

    #[test]
    fn rejects() {
        for bad in [
            "",
            "18",
            "180g",
            "0x12345",
            "0000180f-0000-1000-8000-00805f9b34f",
            "0000180f00001000-8000-00805f9b34fb0",
            "0000180f-0000-1000-8000_00805f9b34fb",
            "zzzz180f-0000-1000-8000-00805f9b34fb",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn short_extraction() {
        let u = parse(BATTERY).unwrap();
        assert!(is_sig_based(u));
        assert_eq!(to_u16(u), Some(0x180F));
        assert_eq!(to_u32(u), Some(0x180F));
        let big = from_u32(0x1234_5678);
        assert_eq!(to_u16(big), None);
        assert_eq!(to_u32(big), Some(0x1234_5678));
        let vendor = parse("6e400001-b5a3-f393-e0a9-e50e24dcca9e").unwrap();
        assert!(!is_sig_based(vendor));
        assert_eq!(to_u32(vendor), None);
    }

    #[test]
    fn guid_fields_round_trip() {
        let u = parse("6e400001-b5a3-f393-e0a9-e50e24dcca9e").unwrap();
        let (d1, d2, d3, d4) = to_guid_fields(u);
        assert_eq!(d1, 0x6e40_0001);
        assert_eq!(d2, 0xb5a3);
        assert_eq!(d3, 0xf393);
        assert_eq!(d4, [0xe0, 0xa9, 0xe5, 0x0e, 0x24, 0xdc, 0xca, 0x9e]);
        assert_eq!(from_guid_fields(d1, d2, d3, d4), u);
    }

    #[cfg(windows)]
    #[test]
    fn winrt_guid() {
        let u = parse(BATTERY).unwrap();
        let g = to_guid(u);
        assert_eq!(g.data1, 0x0000_180F);
        assert_eq!(g.data4, [0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB]);
        assert_eq!(guid_to_string(&g), BATTERY);
        assert_eq!(from_guid(&guid_from_str("180f").unwrap()), u);
    }
}
