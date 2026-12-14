//! Beacon payload parsing: iBeacon, AltBeacon (manufacturer data)
//! and Eddystone (service data 0xFEAA: UID / URL / TLM / EID). Never fails: malformed payloads
//! give `None`.

use ble_core::hex;
use ble_core::types::{ManufacturerData, ServiceData};

use super::adv::uuid_from_be;
use super::distance::RefPowerSource;
use crate::names::company;

pub const EDDYSTONE_UUID: &str = "0000feaa-0000-1000-8000-00805f9b34fb";

#[derive(Debug, Clone, PartialEq)]
#[allow(
    clippy::enum_variant_names,
    reason = "the format names are iBeacon / AltBeacon"
)]
pub enum Beacon {
    IBeacon {
        uuid: String,
        major: u16,
        minor: u16,
        /// Calibrated RSSI at 1 m (dBm).
        measured_power: i8,
    },
    AltBeacon {
        company_id: u16,
        /// 20-byte beacon ID (HEX).
        beacon_id: String,
        uuid: String,
        id2: u16,
        id3: u16,
        /// Reference RSSI at 1 m (dBm).
        ref_rssi: i8,
        reserved: u8,
    },
    EddystoneUid {
        /// Calibrated Tx power at 0 m (dBm).
        tx_power_0m: i8,
        namespace: String,
        instance: String,
    },
    EddystoneUrl {
        tx_power_0m: i8,
        url: String,
    },
    EddystoneTlm {
        version: u8,
        /// mV, `None` if not supported (0).
        battery_mv: Option<u16>,
        /// °C, `None` if not supported (0x8000).
        temperature_c: Option<f64>,
        adv_count: Option<u32>,
        /// Seconds since power-on (0.1 s resolution).
        uptime_sec: Option<f64>,
        /// Encrypted TLM (version 1) carries opaque data.
        encrypted: bool,
    },
    EddystoneEid {
        tx_power_0m: i8,
        eid: String,
    },
}

/// Beacon family, also the display order (`BEACON_ORDER`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BeaconType {
    IBeacon,
    AltBeacon,
    EddystoneUid,
    EddystoneUrl,
    EddystoneEid,
    EddystoneTlm,
}

impl BeaconType {
    /// Technical label (not translated, `BEACON_LABEL`).
    pub fn label(self) -> &'static str {
        match self {
            BeaconType::IBeacon => "iBeacon",
            BeaconType::AltBeacon => "AltBeacon",
            BeaconType::EddystoneUid => "Eddystone-UID",
            BeaconType::EddystoneUrl => "Eddystone-URL",
            BeaconType::EddystoneTlm => "Eddystone-TLM",
            BeaconType::EddystoneEid => "Eddystone-EID",
        }
    }
}

impl Beacon {
    pub fn kind(&self) -> BeaconType {
        match self {
            Beacon::IBeacon { .. } => BeaconType::IBeacon,
            Beacon::AltBeacon { .. } => BeaconType::AltBeacon,
            Beacon::EddystoneUid { .. } => BeaconType::EddystoneUid,
            Beacon::EddystoneUrl { .. } => BeaconType::EddystoneUrl,
            Beacon::EddystoneTlm { .. } => BeaconType::EddystoneTlm,
            Beacon::EddystoneEid { .. } => BeaconType::EddystoneEid,
        }
    }
}

fn i8_of(v: u8) -> i8 {
    i8::from_le_bytes([v])
}

fn be16(b: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([b[i], b[i + 1]])
}

fn be32(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// iBeacon from manufacturer data (company 0x004C, data `02 15` + 21 bytes).
pub fn parse_ibeacon(m: &ManufacturerData) -> Option<Beacon> {
    if m.company_id != company::APPLE {
        return None;
    }
    let b = hex::decode(&m.data).ok()?;
    if b.len() != 23 || b[0] != 0x02 || b[1] != 0x15 {
        return None;
    }
    Some(Beacon::IBeacon {
        uuid: uuid_from_be(&b[2..18]),
        major: be16(&b, 18),
        minor: be16(&b, 20),
        measured_power: i8_of(b[22]),
    })
}

/// AltBeacon from manufacturer data (any company, `BE AC` + 20-byte ID + ref RSSI + reserved).
pub fn parse_alt_beacon(m: &ManufacturerData) -> Option<Beacon> {
    let b = hex::decode(&m.data).ok()?;
    if b.len() != 24 || b[0] != 0xbe || b[1] != 0xac {
        return None;
    }
    let id = &b[2..22];
    Some(Beacon::AltBeacon {
        company_id: m.company_id,
        beacon_id: hex::encode(id),
        uuid: uuid_from_be(&id[..16]),
        id2: be16(id, 16),
        id3: be16(id, 18),
        ref_rssi: i8_of(b[22]),
        reserved: b[23],
    })
}

const URL_SCHEMES: [&str; 4] = ["http://www.", "https://www.", "http://", "https://"];
const URL_EXPANSIONS: [&str; 14] = [
    ".com/", ".org/", ".edu/", ".net/", ".info/", ".biz/", ".gov/", ".com", ".org", ".edu", ".net",
    ".info", ".biz", ".gov",
];

/// Eddystone-URL: scheme byte + expansion-coded body. `None` if invalid.
pub fn decode_eddystone_url(scheme: u8, body: &[u8]) -> Option<String> {
    let mut s = URL_SCHEMES.get(usize::from(scheme))?.to_string();
    for &c in body {
        if let Some(exp) = URL_EXPANSIONS.get(usize::from(c)) {
            s.push_str(exp);
        } else if c > 0x20 && c < 0x7f {
            s.push(char::from(c));
        } else {
            return None;
        }
    }
    Some(s)
}

/// Eddystone frame from service data with UUID 0xFEAA.
pub fn parse_eddystone(sd: &ServiceData) -> Option<Beacon> {
    if !sd.uuid.eq_ignore_ascii_case(EDDYSTONE_UUID) {
        return None;
    }
    let b = hex::decode(&sd.data).ok()?;
    if b.len() < 2 {
        return None;
    }
    match b[0] {
        // UID: tx, 10-byte namespace, 6-byte instance, (2 RFU optional)
        0x00 => {
            if b.len() != 18 && b.len() != 20 {
                return None;
            }
            Some(Beacon::EddystoneUid {
                tx_power_0m: i8_of(b[1]),
                namespace: hex::encode(&b[2..12]),
                instance: hex::encode(&b[12..18]),
            })
        }
        // URL: tx, scheme, encoded url (≤ 17)
        0x10 => {
            if b.len() < 3 || b.len() > 20 {
                return None;
            }
            let url = decode_eddystone_url(b[2], &b[3..])?;
            Some(Beacon::EddystoneUrl {
                tx_power_0m: i8_of(b[1]),
                url,
            })
        }
        0x20 => match b[1] {
            0x00 => {
                if b.len() != 14 {
                    return None;
                }
                let mv = be16(&b, 2);
                let raw_t = be16(&b, 4);
                let signed_t = i16::from_be_bytes([b[4], b[5]]);
                Some(Beacon::EddystoneTlm {
                    version: 0,
                    battery_mv: (mv != 0).then_some(mv),
                    temperature_c: (raw_t != 0x8000).then(|| f64::from(signed_t) / 256.0),
                    adv_count: Some(be32(&b, 6)),
                    uptime_sec: Some(f64::from(be32(&b, 10)) / 10.0),
                    encrypted: false,
                })
            }
            0x01 => Some(Beacon::EddystoneTlm {
                version: 1,
                battery_mv: None,
                temperature_c: None,
                adv_count: None,
                uptime_sec: None,
                encrypted: true,
            }),
            _ => None,
        },
        // EID: tx, 8-byte ephemeral id
        0x30 => {
            if b.len() != 10 {
                return None;
            }
            Some(Beacon::EddystoneEid {
                tx_power_0m: i8_of(b[1]),
                eid: hex::encode(&b[2..10]),
            })
        }
        _ => None,
    }
}

/// All beacon payloads in a device's manufacturer + service data.
pub fn find_beacons(manufacturer: &[ManufacturerData], service: &[ServiceData]) -> Vec<Beacon> {
    let mut out = Vec::new();
    for m in manufacturer {
        if let Some(b) = parse_ibeacon(m).or_else(|| parse_alt_beacon(m)) {
            out.push(b);
        }
    }
    out.extend(service.iter().filter_map(parse_eddystone));
    out
}

/// Calibrated 1 m reference power carried by a beacon (ARCHITECTURE §6): iBeacon measured power /
/// AltBeacon ref RSSI directly; Eddystone 0 m Tx power − 41.
/// The value comes with the beacon type it was read from (shown as the source of P_ref).
pub fn beacon_reference_power(beacons: &[Beacon]) -> Option<(f64, RefPowerSource)> {
    for b in beacons {
        match b {
            Beacon::IBeacon { measured_power, .. } => {
                return Some((f64::from(*measured_power), RefPowerSource::IBeacon));
            }
            Beacon::AltBeacon { ref_rssi, .. } => {
                return Some((f64::from(*ref_rssi), RefPowerSource::AltBeacon));
            }
            _ => {}
        }
    }
    beacons.iter().find_map(|b| match b {
        Beacon::EddystoneUid { tx_power_0m, .. }
        | Beacon::EddystoneUrl { tx_power_0m, .. }
        | Beacon::EddystoneEid { tx_power_0m, .. } => {
            Some((f64::from(*tx_power_0m) - 41.0, RefPowerSource::Eddystone))
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const IB_UUID: &str = "E2C56DB5DFFB48D2B060D0F5A71096E0";

    fn mfg(company_id: u16, data: &str) -> ManufacturerData {
        ManufacturerData {
            company_id,
            data: data.into(),
        }
    }

    fn sd(uuid: &str, data: &str) -> ServiceData {
        ServiceData {
            uuid: uuid.into(),
            data: data.into(),
        }
    }

    #[test]
    fn ibeacon_valid() {
        let data = format!("0215{IB_UUID}000100FFC5");
        assert_eq!(
            parse_ibeacon(&mfg(0x004c, &data)),
            Some(Beacon::IBeacon {
                uuid: "e2c56db5-dffb-48d2-b060-d0f5a71096e0".into(),
                major: 1,
                minor: 255,
                measured_power: -59
            })
        );
    }

    #[test]
    fn ibeacon_rejects() {
        let data = format!("0215{IB_UUID}000100FFC5");
        assert_eq!(parse_ibeacon(&mfg(0x0059, &data)), None);
        assert_eq!(
            parse_ibeacon(&mfg(0x004c, &format!("1005{IB_UUID}000100FFC5"))),
            None
        );
        assert_eq!(parse_ibeacon(&mfg(0x004c, &data[..data.len() - 2])), None);
    }

    #[test]
    fn alt_beacon() {
        let data = format!("BEAC{IB_UUID}00020003C100");
        let Some(Beacon::AltBeacon {
            company_id,
            uuid,
            id2,
            id3,
            ref_rssi,
            ..
        }) = parse_alt_beacon(&mfg(0x0118, &data))
        else {
            panic!("expected AltBeacon");
        };
        assert_eq!(company_id, 0x0118);
        assert_eq!(uuid, "e2c56db5-dffb-48d2-b060-d0f5a71096e0");
        assert_eq!((id2, id3, ref_rssi), (2, 3, -63));
        assert_eq!(
            parse_alt_beacon(&mfg(0x0118, &format!("BEAD{}", &data[4..]))),
            None
        );
    }

    #[test]
    fn eddystone_uid() {
        let e = parse_eddystone(&sd(
            EDDYSTONE_UUID,
            "00EE00112233445566778899AABBCCDDEEFF0000",
        ));
        assert_eq!(
            e,
            Some(Beacon::EddystoneUid {
                tx_power_0m: -18,
                namespace: "00112233445566778899".into(),
                instance: "AABBCCDDEEFF".into()
            })
        );
    }

    #[test]
    fn eddystone_url_expansions() {
        assert_eq!(
            decode_eddystone_url(0x03, &[0x67, 0x6f, 0x6f, 0x2e, 0x67, 0x6c, 0x2f, 0x41])
                .as_deref(),
            Some("https://goo.gl/A")
        );
        assert_eq!(
            decode_eddystone_url(0x00, &[0x65, 0x78, 0x07]).as_deref(),
            Some("http://www.ex.com")
        );
        assert_eq!(decode_eddystone_url(0x09, &[0x41]), None);
        let e = parse_eddystone(&sd(EDDYSTONE_UUID, "10F2016578616D706C6500646F6373"));
        assert_eq!(
            e,
            Some(Beacon::EddystoneUrl {
                tx_power_0m: -14,
                url: "https://www.example.com/docs".into()
            })
        );
    }

    #[test]
    fn eddystone_tlm() {
        let e = parse_eddystone(&sd(EDDYSTONE_UUID, "20000BB81780000003E800000E10"));
        assert_eq!(
            e,
            Some(Beacon::EddystoneTlm {
                version: 0,
                battery_mv: Some(3000),
                temperature_c: Some(23.5),
                adv_count: Some(1000),
                uptime_sec: Some(360.0),
                encrypted: false
            })
        );
        let neg = parse_eddystone(&sd(EDDYSTONE_UUID, "20000000FF800000000000000000"));
        assert!(matches!(
            neg,
            Some(Beacon::EddystoneTlm {
                battery_mv: None,
                temperature_c: Some(t),
                ..
            }) if t == -0.5
        ));
        let na = parse_eddystone(&sd(EDDYSTONE_UUID, "20000BB880000000000000000000"));
        assert!(matches!(
            na,
            Some(Beacon::EddystoneTlm {
                temperature_c: None,
                ..
            })
        ));
    }

    #[test]
    fn eddystone_eid_and_invalid() {
        assert_eq!(
            parse_eddystone(&sd(EDDYSTONE_UUID, "30EC0102030405060708")),
            Some(Beacon::EddystoneEid {
                tx_power_0m: -20,
                eid: "0102030405060708".into()
            })
        );
        assert_eq!(parse_eddystone(&sd(EDDYSTONE_UUID, "40EC")), None);
        assert_eq!(
            parse_eddystone(&sd("0000180f-0000-1000-8000-00805f9b34fb", "00EE")),
            None
        );
    }

    #[test]
    fn find_and_prioritize_calibrated_power() {
        let ib = mfg(0x004c, &format!("0215{IB_UUID}000100FFC5"));
        let uid = sd(EDDYSTONE_UUID, "00EE00112233445566778899AABBCCDDEEFF");
        let all = find_beacons(&[ib], std::slice::from_ref(&uid));
        assert_eq!(
            all.iter().map(Beacon::kind).collect::<Vec<_>>(),
            [BeaconType::IBeacon, BeaconType::EddystoneUid]
        );
        assert_eq!(
            beacon_reference_power(&all),
            Some((-59.0, RefPowerSource::IBeacon))
        );
        assert_eq!(
            beacon_reference_power(&find_beacons(&[], &[uid])),
            Some((-18.0 - 41.0, RefPowerSource::Eddystone))
        );
        assert_eq!(beacon_reference_power(&[]), None);
    }
}
