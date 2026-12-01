//! Advertising Data (AD structure) parsing and decoding.
//!
//! - [`parse_ad_payload`]: raw LTV payload → sections (+ truncated trailing bytes)
//! - [`encode_ad_payload`]: the inverse (raw-payload copy)
//! - [`decode_section`]: one section → a typed, display-ready [`DecodedAd`]
//! - [`uuid_from_le`]: little-endian 16/32/128-bit UUID bytes → canonical UUID string
//!
//! Decoders never fail: a structure whose payload has the wrong length becomes
//! [`DecodedAd::Malformed`] so the UI can still show the raw bytes. Output is data only; the UI
//! maps kinds/flags to i18n keys. HEX conversion is `ble_core::hex`.

use ble_core::hex;
use ble_core::types::AdvSection;

use crate::names::ad_type as t;

const BASE_SUFFIX: &str = "-0000-1000-8000-00805f9b34fb";

// ───────────────────────────── UUIDs ─────────────────────────────

/// 16-bit SIG alias → canonical 128-bit UUID string.
pub fn uuid_from_u16(n: u16) -> String {
    format!("0000{n:04x}{BASE_SUFFIX}")
}

/// 32-bit SIG alias → canonical 128-bit UUID string.
pub fn uuid_from_u32(n: u32) -> String {
    format!("{n:08x}{BASE_SUFFIX}")
}

/// Big-endian 16-byte UUID → canonical lowercase string.
pub fn uuid_from_be(b: &[u8]) -> String {
    let h = hex::encode(b).to_ascii_lowercase();
    if h.len() != 32 {
        return h;
    }
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// Little-endian UUID bytes (2, 4 or 16) → canonical lowercase UUID; `None` for other lengths.
pub fn uuid_from_le(b: &[u8]) -> Option<String> {
    match b.len() {
        2 => Some(uuid_from_u16(u16::from_le_bytes([b[0], b[1]]))),
        4 => Some(uuid_from_u32(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
        16 => {
            let be: Vec<u8> = b.iter().rev().copied().collect();
            Some(uuid_from_be(&be))
        }
        _ => None,
    }
}

// ───────────────────────────── LTV payload ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "tests; peripheral editor (stage 3)")
)]
pub struct ParsedPayload {
    pub sections: Vec<AdvSection>,
    /// Bytes that did not form a complete structure; "" when clean.
    pub trailing: String,
}

/// Splits a raw advertising payload (`[len][type][data…]`*) into sections. A zero length byte
/// ends parsing (the rest is padding, Core spec).
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "tests; peripheral editor (stage 3)")
)]
pub fn parse_ad_payload(input: &str) -> ParsedPayload {
    let Ok(b) = hex::decode(input) else {
        return ParsedPayload {
            sections: vec![],
            trailing: input.to_owned(),
        };
    };
    let mut sections = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let len = usize::from(b[i]);
        if len == 0 {
            break;
        }
        if i + 1 + len > b.len() {
            return ParsedPayload {
                sections,
                trailing: hex::encode(&b[i..]),
            };
        }
        sections.push(AdvSection {
            ad_type: b[i + 1],
            data: hex::encode(&b[i + 2..i + 1 + len]),
        });
        i += 1 + len;
    }
    ParsedPayload {
        sections,
        trailing: String::new(),
    }
}

/// Sections → raw payload HEX.
pub fn encode_ad_payload(sections: &[AdvSection]) -> String {
    let mut out = String::new();
    for s in sections {
        let len = (s.data.len() / 2 + 1) as u8;
        out.push_str(&hex::encode(&[len, s.ad_type]));
        out.push_str(&s.data);
    }
    out
}

// ───────────────────────────── decoding ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagBit {
    LeLimited,
    LeGeneral,
    BrEdrNotSupported,
    SimulController,
    SimulHost,
}

pub const FLAG_BITS: [FlagBit; 5] = [
    FlagBit::LeLimited,
    FlagBit::LeGeneral,
    FlagBit::BrEdrNotSupported,
    FlagBit::SimulController,
    FlagBit::SimulHost,
];

impl FlagBit {
    pub fn label_key(self) -> &'static str {
        match self {
            FlagBit::LeLimited => "scan.flag.leLimited",
            FlagBit::LeGeneral => "scan.flag.leGeneral",
            FlagBit::BrEdrNotSupported => "scan.flag.brEdrNotSupported",
            FlagBit::SimulController => "scan.flag.simulController",
            FlagBit::SimulHost => "scan.flag.simulHost",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeRole {
    PeripheralOnly,
    CentralOnly,
    PeripheralPreferred,
    CentralPreferred,
}

impl LeRole {
    pub fn label_key(self) -> &'static str {
        match self {
            LeRole::PeripheralOnly => "scan.role.peripheralOnly",
            LeRole::CentralOnly => "scan.role.centralOnly",
            LeRole::PeripheralPreferred => "scan.role.peripheralPreferred",
            LeRole::CentralPreferred => "scan.role.centralPreferred",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DecodedAd {
    Flags {
        value: u8,
        bits: Vec<FlagBit>,
    },
    Name {
        complete: bool,
        name: String,
    },
    BroadcastName {
        name: String,
    },
    Uuids {
        bits: u8,
        complete: bool,
        uuids: Vec<String>,
    },
    Solicitation {
        bits: u8,
        uuids: Vec<String>,
    },
    TxPower {
        dbm: i8,
    },
    ServiceData {
        uuid: String,
        data: String,
    },
    Manufacturer {
        company_id: u16,
        data: String,
    },
    Appearance {
        value: u16,
    },
    ConnInterval {
        min_ms: Option<f64>,
        max_ms: Option<f64>,
    },
    AdvInterval {
        ms: f64,
    },
    /// `uri` includes the scheme when the scheme code is known; otherwise only the remainder.
    Uri {
        scheme: u8,
        uri: String,
    },
    LeRole {
        role: Option<LeRole>,
        value: u8,
    },
    Address {
        address: String,
        random: bool,
    },
    TargetAddress {
        random: bool,
        addresses: Vec<String>,
    },
    ClassOfDevice {
        value: u32,
    },
    Malformed,
    Other,
}

impl DecodedAd {
    /// Row label key in the decoded view; `None` = use the AD type name.
    pub fn label_key(&self) -> Option<&'static str> {
        Some(match self {
            DecodedAd::Flags { .. } => "scan.ad.flags",
            DecodedAd::Name { .. } => "scan.ad.localName",
            DecodedAd::BroadcastName { .. } => "scan.ad.broadcastName",
            DecodedAd::Uuids { .. } => "scan.ad.serviceUuids",
            DecodedAd::Solicitation { .. } => "scan.ad.solicitation",
            DecodedAd::TxPower { .. } => "scan.ad.txPower",
            DecodedAd::ServiceData { .. } => "scan.ad.serviceData",
            DecodedAd::Manufacturer { .. } => "scan.ad.manufacturerData",
            DecodedAd::Appearance { .. } => "scan.ad.appearance",
            DecodedAd::ConnInterval { .. } => "scan.ad.connInterval",
            DecodedAd::AdvInterval { .. } => "scan.ad.advInterval",
            DecodedAd::Uri { .. } => "scan.ad.uri",
            DecodedAd::LeRole { .. } => "scan.ad.leRole",
            DecodedAd::Address { .. } => "scan.ad.leAddress",
            DecodedAd::TargetAddress { .. } => "scan.ad.targetAddress",
            DecodedAd::ClassOfDevice { .. } => "scan.ad.classOfDevice",
            DecodedAd::Malformed | DecodedAd::Other => return None,
        })
    }
}

/// One section with its decoding.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedSection {
    pub ad_type: u8,
    pub data: String,
    pub decoded: DecodedAd,
}

/// 6-byte little-endian address → "AA:BB:CC:DD:EE:FF".
pub fn address_from_le(b: &[u8]) -> String {
    let mut parts = Vec::with_capacity(6);
    for i in (0..6).rev() {
        parts.push(format!("{:02X}", b.get(i).copied().unwrap_or(0)));
    }
    parts.join(":")
}

fn uuid_list(b: &[u8], size: usize) -> Option<Vec<String>> {
    if !b.len().is_multiple_of(size) {
        return None;
    }
    Some(b.chunks_exact(size).filter_map(uuid_from_le).collect())
}

/// URI scheme name-space codes (Assigned Numbers "URI Schemes"), most common entries.
fn uri_scheme(code: u8) -> Option<&'static str> {
    match code {
        0x01 => Some(""),
        0x16 => Some("http:"),
        0x17 => Some("https:"),
        _ => None,
    }
}

fn utf8(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Decodes one AD structure. Never fails.
pub fn decode_section(section: &AdvSection) -> DecodedAd {
    let Ok(b) = hex::decode(&section.data) else {
        return DecodedAd::Malformed;
    };
    let ty = section.ad_type;
    match ty {
        t::FLAGS => match b.first() {
            None => DecodedAd::Malformed,
            Some(&v) => DecodedAd::Flags {
                value: v,
                bits: FLAG_BITS
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| v & (1 << i) != 0)
                    .map(|(_, f)| *f)
                    .collect(),
            },
        },
        t::SHORTENED_NAME | t::COMPLETE_NAME => DecodedAd::Name {
            complete: ty == t::COMPLETE_NAME,
            name: utf8(&b),
        },
        t::BROADCAST_NAME => DecodedAd::BroadcastName { name: utf8(&b) },
        t::UUID16_INCOMPLETE
        | t::UUID16_COMPLETE
        | t::UUID32_INCOMPLETE
        | t::UUID32_COMPLETE
        | t::UUID128_INCOMPLETE
        | t::UUID128_COMPLETE => {
            let bits: u8 = if ty <= 0x03 {
                16
            } else if ty <= 0x05 {
                32
            } else {
                128
            };
            match uuid_list(&b, usize::from(bits / 8)) {
                None => DecodedAd::Malformed,
                Some(uuids) => DecodedAd::Uuids {
                    bits,
                    complete: ty & 1 == 1,
                    uuids,
                },
            }
        }
        t::SOLICIT16 | t::SOLICIT32 | t::SOLICIT128 => {
            let bits: u8 = match ty {
                t::SOLICIT16 => 16,
                t::SOLICIT32 => 32,
                _ => 128,
            };
            match uuid_list(&b, usize::from(bits / 8)) {
                None => DecodedAd::Malformed,
                Some(uuids) => DecodedAd::Solicitation { bits, uuids },
            }
        }
        t::TX_POWER => match b.as_slice() {
            [v] => DecodedAd::TxPower {
                dbm: i8::from_le_bytes([*v]),
            },
            _ => DecodedAd::Malformed,
        },
        t::SERVICE_DATA16 | t::SERVICE_DATA32 | t::SERVICE_DATA128 => {
            let size = match ty {
                t::SERVICE_DATA16 => 2,
                t::SERVICE_DATA32 => 4,
                _ => 16,
            };
            if b.len() < size {
                return DecodedAd::Malformed;
            }
            match uuid_from_le(&b[..size]) {
                None => DecodedAd::Malformed,
                Some(uuid) => DecodedAd::ServiceData {
                    uuid,
                    data: hex::encode(&b[size..]),
                },
            }
        }
        t::MANUFACTURER => {
            if b.len() < 2 {
                return DecodedAd::Malformed;
            }
            DecodedAd::Manufacturer {
                company_id: u16::from_le_bytes([b[0], b[1]]),
                data: hex::encode(&b[2..]),
            }
        }
        t::APPEARANCE => match b.as_slice() {
            [lo, hi] => DecodedAd::Appearance {
                value: u16::from_le_bytes([*lo, *hi]),
            },
            _ => DecodedAd::Malformed,
        },
        t::CONN_INTERVAL_RANGE => match b.as_slice() {
            [a, b2, c, d] => {
                let lo = u16::from_le_bytes([*a, *b2]);
                let hi = u16::from_le_bytes([*c, *d]);
                // 0xFFFF = no specific minimum/maximum; units of 1.25 ms.
                let ms = |v: u16| (v != 0xffff).then(|| f64::from(v) * 1.25);
                DecodedAd::ConnInterval {
                    min_ms: ms(lo),
                    max_ms: ms(hi),
                }
            }
            _ => DecodedAd::Malformed,
        },
        t::ADV_INTERVAL | t::ADV_INTERVAL_LONG => {
            // Units of 0.625 ms; 2 bytes (0x1A), 3 or 4 bytes also allowed for 0x2F.
            if b.len() < 2 || b.len() > 4 {
                return DecodedAd::Malformed;
            }
            let v = b
                .iter()
                .rev()
                .fold(0u64, |acc, &x| acc * 256 + u64::from(x));
            DecodedAd::AdvInterval {
                ms: v as f64 * 0.625,
            }
        }
        t::URI => match b.split_first() {
            None => DecodedAd::Malformed,
            Some((&code, rest)) => {
                let rest = utf8(rest);
                DecodedAd::Uri {
                    scheme: code,
                    uri: match uri_scheme(code) {
                        Some(s) => format!("{s}{rest}"),
                        None => rest,
                    },
                }
            }
        },
        t::LE_ROLE => match b.as_slice() {
            [v] => DecodedAd::LeRole {
                role: match v {
                    0 => Some(LeRole::PeripheralOnly),
                    1 => Some(LeRole::CentralOnly),
                    2 => Some(LeRole::PeripheralPreferred),
                    3 => Some(LeRole::CentralPreferred),
                    _ => None,
                },
                value: *v,
            },
            _ => DecodedAd::Malformed,
        },
        t::LE_DEVICE_ADDRESS => {
            if b.len() != 7 {
                return DecodedAd::Malformed;
            }
            DecodedAd::Address {
                address: address_from_le(&b[..6]),
                random: b[6] & 1 == 1,
            }
        }
        t::PUBLIC_TARGET_ADDRESS | t::RANDOM_TARGET_ADDRESS => {
            if b.is_empty() || !b.len().is_multiple_of(6) {
                return DecodedAd::Malformed;
            }
            DecodedAd::TargetAddress {
                random: ty == t::RANDOM_TARGET_ADDRESS,
                addresses: b
                    .as_chunks::<6>()
                    .0
                    .iter()
                    .map(|c| address_from_le(c))
                    .collect(),
            }
        }
        t::CLASS_OF_DEVICE => match b.as_slice() {
            [a, b2, c] => DecodedAd::ClassOfDevice {
                value: u32::from_le_bytes([*a, *b2, *c, 0]),
            },
            _ => DecodedAd::Malformed,
        },
        _ => DecodedAd::Other,
    }
}

/// Decodes every section, keeping the raw bytes alongside.
pub fn decode_sections(sections: &[AdvSection]) -> Vec<DecodedSection> {
    sections
        .iter()
        .map(|s| DecodedSection {
            ad_type: s.ad_type,
            data: s.data.clone(),
            decoded: decode_section(s),
        })
        .collect()
}

/// Flags byte from a section list.
#[cfg_attr(not(test), allow(dead_code, reason = "radar classification (stage 3)"))]
pub fn find_flags(sections: &[AdvSection]) -> Option<u8> {
    sections
        .iter()
        .filter(|s| s.ad_type == t::FLAGS)
        .find_map(|s| match decode_section(s) {
            DecodedAd::Flags { value, .. } => Some(value),
            _ => None,
        })
}

/// Appearance value from a section list.
#[cfg_attr(not(test), allow(dead_code, reason = "radar classification (stage 3)"))]
pub fn find_appearance(sections: &[AdvSection]) -> Option<u16> {
    sections
        .iter()
        .filter(|s| s.ad_type == t::APPEARANCE)
        .find_map(|s| match decode_section(s) {
            DecodedAd::Appearance { value } => Some(value),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sec(ad_type: u8, data: &str) -> AdvSection {
        AdvSection {
            ad_type,
            data: data.into(),
        }
    }

    #[test]
    fn expands_short_uuids() {
        assert_eq!(
            uuid_from_u16(0x180f),
            "0000180f-0000-1000-8000-00805f9b34fb"
        );
        assert_eq!(
            uuid_from_u32(0x1234abcd),
            "1234abcd-0000-1000-8000-00805f9b34fb"
        );
    }

    #[test]
    fn reads_le_uuid_bytes() {
        assert_eq!(
            uuid_from_le(&[0x0f, 0x18]).as_deref(),
            Some("0000180f-0000-1000-8000-00805f9b34fb")
        );
        assert_eq!(
            uuid_from_le(&[0xcd, 0xab, 0x34, 0x12]).as_deref(),
            Some("1234abcd-0000-1000-8000-00805f9b34fb")
        );
        let le = [
            0x9e, 0xca, 0xdc, 0x24, 0x0e, 0xe5, 0xa9, 0xe0, 0x93, 0xf3, 0xa3, 0xb5, 0x01, 0x00,
            0x40, 0x6e,
        ];
        assert_eq!(
            uuid_from_le(&le).as_deref(),
            Some("6e400001-b5a3-f393-e0a9-e50e24dcca9e")
        );
        assert_eq!(uuid_from_le(&[1, 2, 3]), None);
    }

    #[test]
    fn address_from_le_bytes() {
        assert_eq!(
            address_from_le(&[0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa]),
            "AA:BB:CC:DD:EE:FF"
        );
    }

    #[test]
    fn splits_ltv_structures() {
        let hex = "020106".to_owned() + "0909" + "4D79446576696365" + "03030F18";
        let p = parse_ad_payload(&hex);
        assert_eq!(p.trailing, "");
        assert_eq!(
            p.sections,
            vec![
                sec(0x01, "06"),
                sec(0x09, "4D79446576696365"),
                sec(0x03, "0F18")
            ]
        );
        assert_eq!(encode_ad_payload(&p.sections), hex);
    }

    #[test]
    fn stops_at_padding_and_reports_truncation() {
        assert_eq!(parse_ad_payload("0201060000").sections.len(), 1);
        let bad = parse_ad_payload("02010605FF4C00");
        assert_eq!(bad.sections.len(), 1);
        assert_eq!(bad.trailing, "05FF4C00");
        assert!(parse_ad_payload("zz").sections.is_empty());
    }

    #[test]
    fn flags() {
        assert_eq!(
            decode_section(&sec(0x01, "06")),
            DecodedAd::Flags {
                value: 6,
                bits: vec![FlagBit::LeGeneral, FlagBit::BrEdrNotSupported]
            }
        );
        assert_eq!(decode_section(&sec(0x01, "")), DecodedAd::Malformed);
    }

    #[test]
    fn names_utf8() {
        assert_eq!(
            decode_section(&sec(0x09, "4869")),
            DecodedAd::Name {
                complete: true,
                name: "Hi".into()
            }
        );
        assert_eq!(
            decode_section(&sec(0x08, "EAB080")),
            DecodedAd::Name {
                complete: false,
                name: "가".into()
            }
        );
    }

    #[test]
    fn service_uuid_lists() {
        assert_eq!(
            decode_section(&sec(0x03, "0F180A18")),
            DecodedAd::Uuids {
                bits: 16,
                complete: true,
                uuids: vec![
                    "0000180f-0000-1000-8000-00805f9b34fb".into(),
                    "0000180a-0000-1000-8000-00805f9b34fb".into()
                ]
            }
        );
        assert!(matches!(
            decode_section(&sec(0x02, "0F18")),
            DecodedAd::Uuids {
                complete: false,
                ..
            }
        ));
        assert_eq!(decode_section(&sec(0x03, "0F")), DecodedAd::Malformed);
        assert_eq!(
            decode_section(&sec(0x07, "9ECADC240EE5A9E093F3A3B50100406E")),
            DecodedAd::Uuids {
                bits: 128,
                complete: true,
                uuids: vec!["6e400001-b5a3-f393-e0a9-e50e24dcca9e".into()]
            }
        );
    }

    #[test]
    fn tx_power_is_signed() {
        assert_eq!(
            decode_section(&sec(0x0a, "F4")),
            DecodedAd::TxPower { dbm: -12 }
        );
        assert_eq!(
            decode_section(&sec(0x0a, "04")),
            DecodedAd::TxPower { dbm: 4 }
        );
    }

    #[test]
    fn service_and_manufacturer_data() {
        assert_eq!(
            decode_section(&sec(0x16, "AAFE10F203676F6F676C6507")),
            DecodedAd::ServiceData {
                uuid: "0000feaa-0000-1000-8000-00805f9b34fb".into(),
                data: "10F203676F6F676C6507".into()
            }
        );
        assert_eq!(
            decode_section(&sec(0xff, "4C000215")),
            DecodedAd::Manufacturer {
                company_id: 0x004c,
                data: "0215".into()
            }
        );
        assert_eq!(decode_section(&sec(0xff, "4C")), DecodedAd::Malformed);
    }

    #[test]
    fn appearance_intervals_uri_role_address() {
        assert_eq!(
            decode_section(&sec(0x19, "C003")),
            DecodedAd::Appearance { value: 0x03c0 }
        );
        assert_eq!(
            decode_section(&sec(0x12, "0600FFFF")),
            DecodedAd::ConnInterval {
                min_ms: Some(7.5),
                max_ms: None
            }
        );
        assert_eq!(
            decode_section(&sec(0x1a, "A000")),
            DecodedAd::AdvInterval { ms: 100.0 }
        );
        assert_eq!(
            decode_section(&sec(0x24, "172F2F6578616D706C652E636F6D")),
            DecodedAd::Uri {
                scheme: 0x17,
                uri: "https://example.com".into()
            }
        );
        assert_eq!(
            decode_section(&sec(0x1c, "02")),
            DecodedAd::LeRole {
                role: Some(LeRole::PeripheralPreferred),
                value: 2
            }
        );
        assert_eq!(
            decode_section(&sec(0x1b, "FFEEDDCCBBAA01")),
            DecodedAd::Address {
                address: "AA:BB:CC:DD:EE:FF".into(),
                random: true
            }
        );
    }

    #[test]
    fn unknown_and_invalid() {
        assert_eq!(decode_section(&sec(0x3d, "00")), DecodedAd::Other);
        assert_eq!(decode_section(&sec(0x01, "XY")), DecodedAd::Malformed);
    }

    #[test]
    fn helpers() {
        let sections = [sec(0x01, "1A"), sec(0x19, "4000")];
        assert_eq!(find_flags(&sections), Some(0x1a));
        assert_eq!(find_appearance(&sections), Some(0x40));
        assert_eq!(find_flags(&[]), None);
        assert_eq!(decode_sections(&sections).len(), 2);
    }
}
