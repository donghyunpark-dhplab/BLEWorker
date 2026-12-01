//! Bluetooth device address: wire format `"AA:BB:CC:DD:EE:FF"` (uppercase, MSB first);
//! WinRT uses a `u64` with the 48-bit address in the low bits (`0xAABBCCDDEEFF`).
//!
//! Parsing is tolerant: lowercase, `:` / `-` / space separators, or 12 bare hex digits.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{CoreError, CoreResult};

const MAX: u64 = 0xFFFF_FFFF_FFFF;

/// A 48-bit Bluetooth address. `Display`/serde use the canonical string form.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct BtAddr(u64);

impl BtAddr {
    /// From the WinRT `u64` form. Errors if more than 48 bits are set.
    pub fn from_u64(v: u64) -> CoreResult<Self> {
        if v > MAX {
            return Err(CoreError::invalid_argument(format!(
                "address 0x{v:X} exceeds 48 bits"
            )));
        }
        Ok(Self(v))
    }

    /// From the WinRT `u64` form, ignoring bits above 48 (for values the OS hands us).
    pub const fn from_u64_truncate(v: u64) -> Self {
        Self(v & MAX)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Bytes MSB first (`[AA, BB, CC, DD, EE, FF]`).
    pub const fn to_bytes(self) -> [u8; 6] {
        let b = self.0.to_be_bytes();
        [b[2], b[3], b[4], b[5], b[6], b[7]]
    }

    pub const fn from_bytes(b: [u8; 6]) -> Self {
        Self(u64::from_be_bytes([
            0, 0, b[0], b[1], b[2], b[3], b[4], b[5],
        ]))
    }

    /// Tolerant parse.
    pub fn parse(s: &str) -> CoreResult<Self> {
        let err = || CoreError::invalid_argument(format!("invalid Bluetooth address {s:?}"));
        let t = s.trim();
        let parts: Vec<&str> = t.split([':', '-', ' ']).filter(|p| !p.is_empty()).collect();
        let digits: String = match parts.len() {
            6 if parts.iter().all(|p| p.len() == 2) => parts.concat(),
            1 if parts[0].len() == 12 => parts[0].to_owned(),
            _ => return Err(err()),
        };
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(err());
        }
        u64::from_str_radix(&digits, 16)
            .map(Self)
            .map_err(|_| err())
    }
}

impl fmt::Display for BtAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = self.to_bytes();
        write!(
            f,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            b[0], b[1], b[2], b[3], b[4], b[5]
        )
    }
}

impl fmt::Debug for BtAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BtAddr({self})")
    }
}

impl FromStr for BtAddr {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl From<BtAddr> for String {
    fn from(a: BtAddr) -> Self {
        a.to_string()
    }
}

impl Serialize for BtAddr {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for BtAddr {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        BtAddr::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// `u64` → canonical string.
pub fn format_u64(v: u64) -> String {
    BtAddr::from_u64_truncate(v).to_string()
}

/// Tolerant string → `u64`.
pub fn parse_u64(s: &str) -> CoreResult<u64> {
    BtAddr::parse(s).map(BtAddr::as_u64)
}

/// Tolerant string → canonical string.
pub fn normalize(s: &str) -> CoreResult<String> {
    BtAddr::parse(s).map(|a| a.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_and_parse() {
        let a = BtAddr::from_u64(0xAABB_CCDD_EEFF).unwrap();
        assert_eq!(a.to_string(), "AA:BB:CC:DD:EE:FF");
        assert_eq!(BtAddr::parse("AA:BB:CC:DD:EE:FF").unwrap(), a);
        assert_eq!(BtAddr::parse("aa:bb:cc:dd:ee:ff").unwrap(), a);
        assert_eq!(BtAddr::parse("aa-bb-cc-dd-ee-ff").unwrap(), a);
        assert_eq!(BtAddr::parse(" aabbccddeeff ").unwrap(), a);
        assert_eq!(BtAddr::parse("AA BB CC DD EE FF").unwrap(), a);
        assert_eq!(format_u64(0x0000_5E00_5307), "00:00:5E:00:53:07");
        assert_eq!(parse_u64("00:00:5E:00:53:07").unwrap(), 0x0000_5E00_5307);
        assert_eq!(normalize("0a0b0c0d0e0f").unwrap(), "0A:0B:0C:0D:0E:0F");
    }

    #[test]
    fn rejects() {
        for bad in [
            "",
            "AA:BB:CC:DD:EE",
            "AA:BB:CC:DD:EE:FF:00",
            "AA:BB:CC:DD:EE:GG",
            "A:BB:CC:DD:EE:FFF",
            "AABBCCDDEEF",
            "+ABBCCDDEEFF",
        ] {
            assert!(BtAddr::parse(bad).is_err(), "{bad:?}");
        }
        assert!(BtAddr::from_u64(1 << 48).is_err());
        assert_eq!(BtAddr::from_u64_truncate(0x1_0000_0000_0001).as_u64(), 1);
    }

    #[test]
    fn bytes_and_serde() {
        let a = BtAddr::from_bytes([1, 2, 3, 4, 5, 6]);
        assert_eq!(a.as_u64(), 0x0102_0304_0506);
        assert_eq!(a.to_bytes(), [1, 2, 3, 4, 5, 6]);
        assert_eq!(serde_json::to_string(&a).unwrap(), "\"01:02:03:04:05:06\"");
        let b: BtAddr = serde_json::from_str("\"01-02-03-04-05-06\"").unwrap();
        assert_eq!(a, b);
    }
}
