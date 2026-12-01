//! AD structure builders and the AD → [`AdvReport`] decoding used by the simulated scanner.
//! The decoding mirrors `win/adv.rs` (which is Windows-only), so the convenience fields of a
//! simulated report are always derived from its own raw sections, exactly like on Windows.

use crate::hex;
use crate::types::{AddressType, AdvReport, AdvSection, AdvType, ManufacturerData, ServiceData};
use crate::uuid;

/// One AD structure: `(AD type, data)`.
pub(crate) type Section = (u8, Vec<u8>);

const AD_FLAGS: u8 = 0x01;
const AD_INCOMPLETE_16: u8 = 0x02;
const AD_COMPLETE_16: u8 = 0x03;
const AD_INCOMPLETE_32: u8 = 0x04;
const AD_COMPLETE_32: u8 = 0x05;
const AD_INCOMPLETE_128: u8 = 0x06;
const AD_COMPLETE_128: u8 = 0x07;
pub(crate) const AD_SHORT_NAME: u8 = 0x08;
pub(crate) const AD_COMPLETE_NAME: u8 = 0x09;
const AD_TX_POWER: u8 = 0x0A;
const AD_SERVICE_DATA_16: u8 = 0x16;
const AD_APPEARANCE: u8 = 0x19;
const AD_SERVICE_DATA_32: u8 = 0x20;
const AD_SERVICE_DATA_128: u8 = 0x21;
pub(crate) const AD_BROADCAST_NAME: u8 = 0x30;
const AD_MANUFACTURER: u8 = 0xFF;

// ───────────────────────────── builders ─────────────────────────────

pub(crate) fn flags(v: u8) -> Section {
    (AD_FLAGS, vec![v])
}
pub(crate) fn complete_name(s: &str) -> Section {
    (AD_COMPLETE_NAME, s.as_bytes().to_vec())
}
pub(crate) fn short_name(s: &str) -> Section {
    (AD_SHORT_NAME, s.as_bytes().to_vec())
}
pub(crate) fn tx_power(dbm: i8) -> Section {
    (AD_TX_POWER, vec![dbm as u8])
}
pub(crate) fn uuids16(ns: &[u16]) -> Section {
    (
        AD_COMPLETE_16,
        ns.iter().flat_map(|n| n.to_le_bytes()).collect(),
    )
}
pub(crate) fn uuids128(us: &[u128]) -> Section {
    (
        AD_COMPLETE_128,
        us.iter().flat_map(|u| u.to_le_bytes()).collect(),
    )
}
pub(crate) fn appearance(v: u16) -> Section {
    (AD_APPEARANCE, v.to_le_bytes().to_vec())
}
pub(crate) fn mfg(company_id: u16, data: &[u8]) -> Section {
    let mut d = company_id.to_le_bytes().to_vec();
    d.extend_from_slice(data);
    (AD_MANUFACTURER, d)
}
pub(crate) fn svc_data16(n: u16, data: &[u8]) -> Section {
    let mut d = n.to_le_bytes().to_vec();
    d.extend_from_slice(data);
    (AD_SERVICE_DATA_16, d)
}
pub(crate) fn broadcast_name(s: &str) -> Section {
    (AD_BROADCAST_NAME, s.as_bytes().to_vec())
}

pub(crate) fn be16(n: u16) -> [u8; 2] {
    n.to_be_bytes()
}
pub(crate) fn be32(n: u32) -> [u8; 4] {
    n.to_be_bytes()
}

// ───────────────────────────── decoding ─────────────────────────────

#[derive(Debug, Default)]
struct Decoded {
    local_name: Option<String>,
    service_uuids: Vec<String>,
    manufacturer_data: Vec<ManufacturerData>,
    service_data: Vec<ServiceData>,
    tx_power: Option<i16>,
}

fn push_unique(v: &mut Vec<String>, s: String) {
    if !v.contains(&s) {
        v.push(s);
    }
}

fn uuid128_le(b: &[u8]) -> Option<u128> {
    let arr: [u8; 16] = b.try_into().ok()?;
    Some(u128::from_le_bytes(arr))
}

fn name_of(data: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(data);
    let s = s.trim_end_matches('\0');
    (!s.trim().is_empty()).then(|| s.to_owned())
}

fn decode(sections: &[Section]) -> Decoded {
    let mut out = Decoded::default();
    let mut short = None;
    for (ad_type, data) in sections {
        let data = data.as_slice();
        match *ad_type {
            AD_INCOMPLETE_16 | AD_COMPLETE_16 => {
                for c in data.as_chunks::<2>().0 {
                    let n = u16::from_le_bytes([c[0], c[1]]);
                    push_unique(&mut out.service_uuids, uuid::format(uuid::from_u16(n)));
                }
            }
            AD_INCOMPLETE_32 | AD_COMPLETE_32 => {
                for c in data.as_chunks::<4>().0 {
                    let n = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    push_unique(&mut out.service_uuids, uuid::format(uuid::from_u32(n)));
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
                if short.is_none() {
                    short = name_of(data);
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
            AD_SERVICE_DATA_16 if data.len() >= 2 => out.service_data.push(ServiceData {
                uuid: uuid::format(uuid::from_u16(u16::from_le_bytes([data[0], data[1]]))),
                data: hex::encode(&data[2..]),
            }),
            AD_SERVICE_DATA_32 if data.len() >= 4 => out.service_data.push(ServiceData {
                uuid: uuid::format(uuid::from_u32(u32::from_le_bytes([
                    data[0], data[1], data[2], data[3],
                ]))),
                data: hex::encode(&data[4..]),
            }),
            AD_SERVICE_DATA_128 if data.len() >= 16 => {
                if let Some(u) = uuid128_le(&data[..16]) {
                    out.service_data.push(ServiceData {
                        uuid: uuid::format(u),
                        data: hex::encode(&data[16..]),
                    });
                }
            }
            AD_MANUFACTURER if data.len() >= 2 => out.manufacturer_data.push(ManufacturerData {
                company_id: u16::from_le_bytes([data[0], data[1]]),
                data: hex::encode(&data[2..]),
            }),
            _ => {}
        }
    }
    if out.local_name.is_none() {
        out.local_name = short;
    }
    out
}

/// The name a device would report as its GATT Device Name: complete local name, else the
/// broadcast name.
pub(crate) fn device_name(sections: &[Section]) -> Option<String> {
    sections
        .iter()
        .find(|(t, _)| *t == AD_COMPLETE_NAME)
        .or_else(|| sections.iter().find(|(t, _)| *t == AD_BROADCAST_NAME))
        .and_then(|(_, d)| name_of(d))
}

/// What the report needs besides the payload.
pub(crate) struct ReportMeta {
    pub address: String,
    pub address_type: AddressType,
    pub adv_type: AdvType,
    pub connectable: bool,
    pub rssi: i16,
    pub ts_ms: f64,
}

pub(crate) fn build_report(meta: ReportMeta, sections: Vec<Section>) -> AdvReport {
    let d = decode(&sections);
    AdvReport {
        address: meta.address,
        address_type: meta.address_type,
        rssi: meta.rssi,
        tx_power: d.tx_power,
        ts_ms: meta.ts_ms,
        adv_type: meta.adv_type,
        connectable: meta.connectable,
        local_name: d.local_name,
        service_uuids: d.service_uuids,
        manufacturer_data: d.manufacturer_data,
        service_data: d.service_data,
        sections: sections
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

    #[test]
    fn report_fields_come_from_sections() {
        let nus: u128 = 0x6e40_0001_b5a3_f393_e0a9_e50e_24dc_ca9e;
        let r = build_report(
            ReportMeta {
                address: "AA:BB:CC:DD:EE:FF".into(),
                address_type: AddressType::Random,
                adv_type: AdvType::ConnectableUndirected,
                connectable: true,
                rssi: -50,
                ts_ms: 1.0,
            },
            vec![
                flags(0x06),
                short_name("NUS"),
                uuids16(&[0x180d, 0x180f]),
                uuids128(&[nus]),
                tx_power(-14),
                mfg(0x0059, &[1, 2]),
                svc_data16(0xfeaa, &[0x10]),
            ],
        );
        assert_eq!(r.local_name.as_deref(), Some("NUS"));
        assert_eq!(r.tx_power, Some(-14));
        assert_eq!(
            r.service_uuids,
            vec![
                "0000180d-0000-1000-8000-00805f9b34fb",
                "0000180f-0000-1000-8000-00805f9b34fb",
                "6e400001-b5a3-f393-e0a9-e50e24dcca9e",
            ]
        );
        assert_eq!(r.manufacturer_data[0].company_id, 0x0059);
        assert_eq!(r.manufacturer_data[0].data, "0102");
        assert_eq!(r.service_data[0].data, "10");
        assert_eq!(r.sections.len(), 7);
        assert_eq!(r.sections[0].data, "06");
        assert_eq!(
            device_name(&[broadcast_name("TV"), complete_name("X")]).as_deref(),
            Some("X")
        );
        assert_eq!(device_name(&[broadcast_name("TV")]).as_deref(), Some("TV"));
    }
}
