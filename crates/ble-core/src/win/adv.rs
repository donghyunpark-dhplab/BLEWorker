//! Advertisement → [`AdvReport`] (pure; no WinRT types). `scan.rs` copies what the OS gives
//! (address, RSSI, type flags, raw AD sections) into a [`RawAdv`]; [`build_report`] decodes
//! the AD structures (Core Supplement Part A) into the report's convenience fields.

use crate::addr::BtAddr;
use crate::hex;
use crate::types::{AddressType, AdvReport, AdvSection, AdvType, ManufacturerData, ServiceData};
use crate::uuid;

// AD types (Bluetooth Assigned Numbers §2.3).
pub(crate) const AD_INCOMPLETE_16: u8 = 0x02;
pub(crate) const AD_COMPLETE_16: u8 = 0x03;
pub(crate) const AD_INCOMPLETE_32: u8 = 0x04;
pub(crate) const AD_COMPLETE_32: u8 = 0x05;
pub(crate) const AD_INCOMPLETE_128: u8 = 0x06;
pub(crate) const AD_COMPLETE_128: u8 = 0x07;
pub(crate) const AD_SHORT_NAME: u8 = 0x08;
pub(crate) const AD_COMPLETE_NAME: u8 = 0x09;
pub(crate) const AD_TX_POWER: u8 = 0x0A;
pub(crate) const AD_SERVICE_DATA_16: u8 = 0x16;
pub(crate) const AD_SERVICE_DATA_32: u8 = 0x20;
pub(crate) const AD_SERVICE_DATA_128: u8 = 0x21;
pub(crate) const AD_MANUFACTURER: u8 = 0xFF;

/// What the OS reported for one received advertisement (raw WinRT values).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RawAdv {
    /// WinRT `u64` address.
    pub address: u64,
    /// `BluetoothAddressType` (0 public, 1 random, other/None unknown).
    pub address_type: Option<i32>,
    pub rssi: i16,
    /// `BluetoothLEAdvertisementType` (0..=5).
    pub adv_type: Option<i32>,
    /// `IsConnectable` (Windows 10 2004+); derived from `adv_type` when absent.
    pub connectable: Option<bool>,
    /// `IsScanResponse` (Windows 10 2004+).
    pub is_scan_response: Option<bool>,
    pub ts_ms: f64,
    /// `TransmitPowerLevelInDBm` as parsed by the OS.
    pub os_tx_power: Option<i16>,
    /// `Advertisement.LocalName` as parsed by the OS.
    pub os_local_name: Option<String>,
    /// All AD structures `(type, data)` in payload order.
    pub sections: Vec<(u8, Vec<u8>)>,
}

/// Convenience fields decoded from the AD structures.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DecodedAd {
    pub local_name: Option<String>,
    pub service_uuids: Vec<String>,
    pub manufacturer_data: Vec<ManufacturerData>,
    pub service_data: Vec<ServiceData>,
    pub tx_power: Option<i16>,
}

fn push_unique(v: &mut Vec<String>, s: String) {
    if !v.contains(&s) {
        v.push(s);
    }
}

/// Little-endian 128-bit UUID (as on air) → u128.
fn uuid128_le(b: &[u8]) -> Option<u128> {
    let arr: [u8; 16] = b.try_into().ok()?;
    Some(u128::from_le_bytes(arr))
}

fn name_of(data: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(data);
    let s = s.trim_end_matches('\0');
    (!s.trim().is_empty()).then(|| s.to_owned())
}

/// Decode the well-known AD structures. Malformed structures are skipped (they still appear
/// in `sections`). Complete local name wins over the shortened one.
pub(crate) fn decode_sections(sections: &[(u8, Vec<u8>)]) -> DecodedAd {
    let mut out = DecodedAd::default();
    let mut short_name = None;
    for (ad_type, data) in sections {
        let data = data.as_slice();
        match *ad_type {
            AD_INCOMPLETE_16 | AD_COMPLETE_16 => {
                for c in data.as_chunks::<2>().0 {
                    let short = u16::from_le_bytes([c[0], c[1]]);
                    push_unique(&mut out.service_uuids, uuid::format(uuid::from_u16(short)));
                }
            }
            AD_INCOMPLETE_32 | AD_COMPLETE_32 => {
                for c in data.as_chunks::<4>().0 {
                    let short = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    push_unique(&mut out.service_uuids, uuid::format(uuid::from_u32(short)));
                }
            }
            AD_INCOMPLETE_128 | AD_COMPLETE_128 => {
                for c in data.as_chunks::<16>().0 {
                    if let Some(u) = uuid128_le(c) {
                        push_unique(&mut out.service_uuids, uuid::format(u));
                    }
                }
            }
            AD_SHORT_NAME => {
                if short_name.is_none() {
                    short_name = name_of(data);
                }
            }
            AD_COMPLETE_NAME => {
                if out.local_name.is_none() {
                    out.local_name = name_of(data);
                }
            }
            AD_TX_POWER => {
                if let Some(&b) = data.first() {
                    out.tx_power = Some(i16::from(b as i8));
                }
            }
            AD_SERVICE_DATA_16 if data.len() >= 2 => {
                let short = u16::from_le_bytes([data[0], data[1]]);
                out.service_data.push(ServiceData {
                    uuid: uuid::format(uuid::from_u16(short)),
                    data: hex::encode(&data[2..]),
                });
            }
            AD_SERVICE_DATA_32 if data.len() >= 4 => {
                let short = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                out.service_data.push(ServiceData {
                    uuid: uuid::format(uuid::from_u32(short)),
                    data: hex::encode(&data[4..]),
                });
            }
            AD_SERVICE_DATA_128 if data.len() >= 16 => {
                if let Some(u) = uuid128_le(&data[..16]) {
                    out.service_data.push(ServiceData {
                        uuid: uuid::format(u),
                        data: hex::encode(&data[16..]),
                    });
                }
            }
            AD_MANUFACTURER if data.len() >= 2 => {
                out.manufacturer_data.push(ManufacturerData {
                    company_id: u16::from_le_bytes([data[0], data[1]]),
                    data: hex::encode(&data[2..]),
                });
            }
            _ => {}
        }
    }
    if out.local_name.is_none() {
        out.local_name = short_name;
    }
    out
}

/// `BluetoothAddressType` → contract.
pub(crate) fn address_type(t: Option<i32>) -> AddressType {
    match t {
        Some(0) => AddressType::Public,
        Some(1) => AddressType::Random,
        _ => AddressType::Unknown,
    }
}

/// `BluetoothLEAdvertisementType` (+ `IsScanResponse`) → contract.
pub(crate) fn adv_type(t: Option<i32>, is_scan_response: Option<bool>) -> AdvType {
    if is_scan_response == Some(true) {
        return AdvType::ScanResponse;
    }
    match t {
        Some(0) => AdvType::ConnectableUndirected,
        Some(1) => AdvType::ConnectableDirected,
        Some(2) => AdvType::ScannableUndirected,
        Some(3) => AdvType::NonConnectableUndirected,
        Some(4) => AdvType::ScanResponse,
        Some(5) => AdvType::Extended,
        _ => AdvType::Unknown,
    }
}

/// Remembers the last valid RSSI per address, for [`RssiTracker::sanitize`].
#[derive(Debug, Default)]
pub(crate) struct RssiTracker {
    last: std::collections::HashMap<u64, i16>,
}

impl RssiTracker {
    /// Bound on remembered addresses (random addresses rotate; this is a cache).
    const MAX: usize = 8192;

    /// `-127` is Windows' "not available" marker, and some adapters/drivers report `0`
    /// for every scan response. Both are replaced with the last valid RSSI of the same
    /// address (the advertisement it answers, received a few ms earlier); with no history
    /// the raw value is kept.
    pub(crate) fn sanitize(&mut self, address: u64, raw: i16) -> i16 {
        if raw < 0 && raw > -127 {
            if self.last.len() >= Self::MAX && !self.last.contains_key(&address) {
                self.last.clear();
            }
            self.last.insert(address, raw);
            raw
        } else {
            self.last.get(&address).copied().unwrap_or(raw)
        }
    }
}

/// Assemble the contract report. Decoded AD fields win over the OS-parsed ones (they are
/// the same bytes; the OS copies are only fallbacks).
pub(crate) fn build_report(raw: RawAdv) -> AdvReport {
    let decoded = decode_sections(&raw.sections);
    let kind = adv_type(raw.adv_type, raw.is_scan_response);
    let connectable = raw.connectable.unwrap_or(matches!(
        kind,
        AdvType::ConnectableUndirected | AdvType::ConnectableDirected
    ));
    AdvReport {
        address: BtAddr::from_u64_truncate(raw.address).to_string(),
        address_type: address_type(raw.address_type),
        rssi: raw.rssi,
        tx_power: decoded.tx_power.or(raw.os_tx_power),
        ts_ms: raw.ts_ms,
        adv_type: kind,
        connectable,
        local_name: decoded.local_name.or(raw.os_local_name),
        service_uuids: decoded.service_uuids,
        manufacturer_data: decoded.manufacturer_data,
        service_data: decoded.service_data,
        sections: raw
            .sections
            .into_iter()
            .map(|(ad_type, data)| AdvSection {
                ad_type,
                data: hex::encode(&data),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t: u8, d: &[u8]) -> (u8, Vec<u8>) {
        (t, d.to_vec())
    }

    #[test]
    fn rssi_sanitizing() {
        let mut t = RssiTracker::default();
        assert_eq!(t.sanitize(1, 0), 0); // no history: keep raw
        assert_eq!(t.sanitize(1, -60), -60);
        assert_eq!(t.sanitize(1, 0), -60); // scan response with bogus 0
        assert_eq!(t.sanitize(1, -127), -60);
        assert_eq!(t.sanitize(2, -127), -127);
        assert_eq!(t.sanitize(1, -70), -70);
        assert_eq!(t.sanitize(1, 5), -70);
    }

    #[test]
    fn decodes_ibeacon_like_payload() {
        let sections = vec![
            s(0x01, &[0x06]),
            s(AD_MANUFACTURER, &[0x4C, 0x00, 0x02, 0x15, 0xAA, 0xBB, 0xC5]),
        ];
        let d = decode_sections(&sections);
        assert_eq!(
            d.manufacturer_data,
            vec![ManufacturerData {
                company_id: 0x004C,
                data: "0215AABBC5".into()
            }]
        );
        assert!(d.service_uuids.is_empty());
        assert!(d.local_name.is_none());
    }

    #[test]
    fn decodes_uuids_names_tx_and_service_data() {
        let vendor = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
        let vendor_le: Vec<u8> = uuid::parse(vendor).unwrap().to_le_bytes().to_vec();
        let mut sd128 = vendor_le.clone();
        sd128.extend([0x01, 0x02]);
        let sections = vec![
            s(AD_COMPLETE_16, &[0x0F, 0x18, 0x0D, 0x18, 0x0F, 0x18, 0xAA]), // dup + odd byte
            s(AD_INCOMPLETE_32, &[0x78, 0x56, 0x34, 0x12]),
            s(AD_COMPLETE_128, &vendor_le),
            s(AD_SHORT_NAME, b"Shrt"),
            s(AD_COMPLETE_NAME, b"Complete\0"),
            s(AD_TX_POWER, &[0xF4]), // -12 dBm
            s(AD_SERVICE_DATA_16, &[0xAA, 0xFE, 0x10, 0x00]),
            s(AD_SERVICE_DATA_32, &[0x78, 0x56, 0x34, 0x12, 0x09]),
            s(AD_SERVICE_DATA_128, &sd128),
            s(AD_SERVICE_DATA_16, &[0xAA]), // malformed: skipped
            s(AD_MANUFACTURER, &[0x01]),    // malformed: skipped
        ];
        let d = decode_sections(&sections);
        assert_eq!(
            d.service_uuids,
            vec![
                "0000180f-0000-1000-8000-00805f9b34fb",
                "0000180d-0000-1000-8000-00805f9b34fb",
                "12345678-0000-1000-8000-00805f9b34fb",
                vendor,
            ]
        );
        assert_eq!(d.local_name.as_deref(), Some("Complete"));
        assert_eq!(d.tx_power, Some(-12));
        assert_eq!(
            d.service_data,
            vec![
                ServiceData {
                    uuid: "0000feaa-0000-1000-8000-00805f9b34fb".into(),
                    data: "1000".into()
                },
                ServiceData {
                    uuid: "12345678-0000-1000-8000-00805f9b34fb".into(),
                    data: "09".into()
                },
                ServiceData {
                    uuid: vendor.into(),
                    data: "0102".into()
                },
            ]
        );
        assert!(d.manufacturer_data.is_empty());
    }

    #[test]
    fn short_name_is_fallback() {
        let d = decode_sections(&[s(AD_SHORT_NAME, b"Abc")]);
        assert_eq!(d.local_name.as_deref(), Some("Abc"));
        let d = decode_sections(&[s(AD_COMPLETE_NAME, b"")]);
        assert_eq!(d.local_name, None);
    }

    #[test]
    fn builds_report() {
        let raw = RawAdv {
            address: 0xAABB_CCDD_EEFF,
            address_type: Some(1),
            rssi: -61,
            adv_type: Some(0),
            connectable: None,
            is_scan_response: None,
            ts_ms: 12.5,
            os_tx_power: Some(4),
            os_local_name: Some("OS name".into()),
            sections: vec![s(0x01, &[0x06]), s(AD_COMPLETE_NAME, b"Dev")],
        };
        let r = build_report(raw);
        assert_eq!(r.address, "AA:BB:CC:DD:EE:FF");
        assert_eq!(r.address_type, AddressType::Random);
        assert_eq!(r.adv_type, AdvType::ConnectableUndirected);
        assert!(r.connectable);
        assert_eq!(r.local_name.as_deref(), Some("Dev"));
        assert_eq!(r.tx_power, Some(4)); // OS fallback (no 0x0A section)
        assert_eq!(r.ts_ms, 12.5);
        assert_eq!(
            r.sections,
            vec![
                AdvSection {
                    ad_type: 1,
                    data: "06".into()
                },
                AdvSection {
                    ad_type: 9,
                    data: "446576".into()
                },
            ]
        );
    }

    #[test]
    fn report_type_mapping() {
        let base = RawAdv::default();
        let r = build_report(RawAdv {
            adv_type: Some(3),
            ..base.clone()
        });
        assert_eq!(r.adv_type, AdvType::NonConnectableUndirected);
        assert!(!r.connectable);
        assert_eq!(r.address_type, AddressType::Unknown);
        assert_eq!(r.local_name, None);
        let r = build_report(RawAdv {
            adv_type: Some(5),
            connectable: Some(true),
            ..base.clone()
        });
        assert_eq!(r.adv_type, AdvType::Extended);
        assert!(r.connectable);
        let r = build_report(RawAdv {
            adv_type: Some(5),
            is_scan_response: Some(true),
            ..base.clone()
        });
        assert_eq!(r.adv_type, AdvType::ScanResponse);
        assert_eq!(adv_type(Some(42), None), AdvType::Unknown);
        assert_eq!(address_type(Some(0)), AddressType::Public);
    }
}
