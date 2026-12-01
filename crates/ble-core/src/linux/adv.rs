//! `org.bluez.Device1` properties → [`AdvReport`] (pure; no bus access).
//!
//! BlueZ does not hand out the received advertising PDU: it parses the AD structures (advert and
//! scan response merged by the kernel) into Device1 properties. The report is built from those
//! values, and `sections` is *rebuilt* from them in a fixed order (Flags, UUID lists, name,
//! Tx Power, Appearance, service data, manufacturer data, other AD types from
//! `AdvertisingData`) — it is not the payload as sent (docs/ARCHITECTURE.md §12.1).
//!
//! A Device1 signal means "advertisement received now" only when it carries one of the
//! properties BlueZ updates per received advert ([`is_sighting`]); see `bus.rs` for when reports
//! are produced.

use crate::addr::BtAddr;
use crate::hex;
use crate::types::{AddressType, AdvReport, AdvSection, AdvType, ManufacturerData, ServiceData};
use crate::uuid;

use super::props::{self, PropMap};

// AD types (Bluetooth Assigned Numbers §2.3).
const AD_FLAGS: u8 = 0x01;
const AD_COMPLETE_16: u8 = 0x03;
const AD_COMPLETE_32: u8 = 0x05;
const AD_COMPLETE_128: u8 = 0x07;
const AD_COMPLETE_NAME: u8 = 0x09;
const AD_TX_POWER: u8 = 0x0A;
const AD_SERVICE_DATA_16: u8 = 0x16;
const AD_APPEARANCE: u8 = 0x19;
const AD_SERVICE_DATA_32: u8 = 0x20;
const AD_SERVICE_DATA_128: u8 = 0x21;
const AD_MANUFACTURER: u8 = 0xFF;

/// Device1 properties that BlueZ (re)sets for every received advertisement while discovering
/// with `DuplicateData:true`: RSSI on every change (filtered discovery reports any delta), the
/// data dictionaries on every advert. Any other change (Connected, Paired, ServicesResolved,
/// Alias, ...) is not a sighting.
const SIGHTING_PROPS: [&str; 4] = ["RSSI", "ManufacturerData", "ServiceData", "AdvertisingData"];

/// True if a `PropertiesChanged` with these changed properties reports a received advert.
/// (Invalidated properties are never a sighting: BlueZ invalidates RSSI when discovery ends.)
pub(crate) fn is_sighting(changed: &PropMap) -> bool {
    SIGHTING_PROPS.iter().any(|k| changed.contains_key(*k))
}

/// Device1 `AddressType` → contract.
pub(crate) fn address_type(s: Option<&str>) -> AddressType {
    match s {
        Some("public") => AddressType::Public,
        Some("random") => AddressType::Random,
        _ => AddressType::Unknown,
    }
}

/// UUID length class for the rebuilt AD sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UuidSize {
    S16(u16),
    S32(u32),
    S128(u128),
}

fn uuid_size(u: u128) -> UuidSize {
    match (uuid::to_u16(u), uuid::to_u32(u)) {
        (Some(s), _) => UuidSize::S16(s),
        (None, Some(s)) => UuidSize::S32(s),
        _ => UuidSize::S128(u),
    }
}

/// Over-the-air (little-endian) bytes of a UUID in its shortest form.
fn uuid_le_bytes(u: u128) -> Vec<u8> {
    match uuid_size(u) {
        UuidSize::S16(s) => s.to_le_bytes().to_vec(),
        UuidSize::S32(s) => s.to_le_bytes().to_vec(),
        UuidSize::S128(u) => u.to_le_bytes().to_vec(),
    }
}

/// Manufacturer data (`a{qv}`), sorted by company id.
fn manufacturer_data(props: &PropMap) -> Vec<(u16, Vec<u8>)> {
    let Some(v) = props::get(props, "ManufacturerData") else {
        return Vec::new();
    };
    let mut out: Vec<(u16, Vec<u8>)> = props::dict_entries(v)
        .into_iter()
        .filter_map(|(k, v)| Some((props::as_u16(k)?, props::as_bytes(v)?)))
        .collect();
    out.sort_by_key(|(k, _)| *k);
    out
}

/// Service data (`a{sv}`) as parsed UUIDs, sorted by UUID.
fn service_data(props: &PropMap) -> Vec<(u128, Vec<u8>)> {
    let Some(v) = props::get(props, "ServiceData") else {
        return Vec::new();
    };
    let mut out: Vec<(u128, Vec<u8>)> = props::dict_entries(v)
        .into_iter()
        .filter_map(|(k, v)| Some((uuid::parse(props::as_str(k)?).ok()?, props::as_bytes(v)?)))
        .collect();
    out.sort_by_key(|(k, _)| *k);
    out
}

/// AD types BlueZ did not parse into a property (`AdvertisingData`, `a{yv}`), sorted by type.
fn other_ad(props: &PropMap) -> Vec<(u8, Vec<u8>)> {
    let Some(v) = props::get(props, "AdvertisingData") else {
        return Vec::new();
    };
    let mut out: Vec<(u8, Vec<u8>)> = props::dict_entries(v)
        .into_iter()
        .filter_map(|(k, v)| Some((props::as_u8(k)?, props::as_bytes(v)?)))
        .collect();
    out.sort_by_key(|(k, _)| *k);
    out
}

/// Service UUIDs (`UUIDs`), canonical and de-duplicated, in BlueZ order. Note that BlueZ also
/// lists the UUIDs of service data entries (and, for bonded devices, GATT services) here.
fn service_uuids(props: &PropMap) -> Vec<u128> {
    let mut out = Vec::new();
    for s in props::get_str_list(props, "UUIDs").unwrap_or_default() {
        if let Ok(u) = uuid::parse(&s)
            && !out.contains(&u)
        {
            out.push(u);
        }
    }
    out
}

/// The advertising values BlueZ parsed into Device1 properties.
#[derive(Debug, Default)]
struct Parsed {
    flags: Option<u8>,
    uuids: Vec<u128>,
    name: Option<String>,
    tx_power: Option<i16>,
    appearance: Option<u16>,
    svc: Vec<(u128, Vec<u8>)>,
    msd: Vec<(u16, Vec<u8>)>,
    other: Vec<(u8, Vec<u8>)>,
}

impl Parsed {
    fn from_props(props: &PropMap) -> Self {
        Self {
            flags: props::get_bytes(props, "AdvertisingFlags").and_then(|b| b.first().copied()),
            uuids: service_uuids(props),
            name: props::get_str(props, "Name")
                .map(str::to_owned)
                .filter(|n| !n.trim().is_empty()),
            tx_power: props::get_i16(props, "TxPower"),
            appearance: props::get_u16(props, "Appearance"),
            svc: service_data(props),
            msd: manufacturer_data(props),
            other: other_ad(props),
        }
    }
}

/// Rebuild AD structures from the parsed values, in a stable order.
fn rebuild_sections(p: &Parsed) -> Vec<(u8, Vec<u8>)> {
    let Parsed {
        flags,
        uuids,
        name,
        tx_power,
        appearance,
        svc,
        msd,
        other,
    } = p;
    let mut out: Vec<(u8, Vec<u8>)> = Vec::new();
    // BlueZ reports Flags 0 when the advert had no Flags structure.
    if let Some(f) = flags.filter(|f| *f != 0) {
        out.push((AD_FLAGS, vec![f]));
    }
    let (mut u16s, mut u32s, mut u128s) = (Vec::new(), Vec::new(), Vec::new());
    for &u in uuids {
        let bytes = uuid_le_bytes(u);
        match uuid_size(u) {
            UuidSize::S16(_) => u16s.extend(bytes),
            UuidSize::S32(_) => u32s.extend(bytes),
            UuidSize::S128(_) => u128s.extend(bytes),
        }
    }
    for (t, b) in [
        (AD_COMPLETE_16, u16s),
        (AD_COMPLETE_32, u32s),
        (AD_COMPLETE_128, u128s),
    ] {
        if !b.is_empty() {
            out.push((t, b));
        }
    }
    if let Some(n) = name.as_deref().filter(|n| !n.is_empty()) {
        out.push((AD_COMPLETE_NAME, n.as_bytes().to_vec()));
    }
    if let Some(p) = *tx_power {
        // Tx Power Level is one signed byte on air.
        out.push((AD_TX_POWER, vec![p.clamp(-127, 127) as i8 as u8]));
    }
    if let Some(a) = *appearance {
        out.push((AD_APPEARANCE, a.to_le_bytes().to_vec()));
    }
    for (u, data) in svc {
        let t = match uuid_size(*u) {
            UuidSize::S16(_) => AD_SERVICE_DATA_16,
            UuidSize::S32(_) => AD_SERVICE_DATA_32,
            UuidSize::S128(_) => AD_SERVICE_DATA_128,
        };
        let mut b = uuid_le_bytes(*u);
        b.extend_from_slice(data);
        out.push((t, b));
    }
    for (company, data) in msd {
        let mut b = company.to_le_bytes().to_vec();
        b.extend_from_slice(data);
        out.push((AD_MANUFACTURER, b));
    }
    for (t, data) in other {
        // Types already rebuilt above are BlueZ's own properties; never duplicate them.
        if !out.iter().any(|(have, _)| have == t) {
            out.push((*t, data.clone()));
        }
    }
    out
}

/// Build the contract report from a device's (merged, current) Device1 properties.
/// `None` if the device has no valid address or no RSSI (not seen in this discovery).
pub(crate) fn report_from_device(props: &PropMap, ts_ms: f64) -> Option<AdvReport> {
    let address = BtAddr::parse(props::get_str(props, "Address")?).ok()?;
    let rssi = props::get_i16(props, "RSSI")?;
    let parsed = Parsed::from_props(props);
    let sections = rebuild_sections(&parsed);
    let Parsed {
        uuids,
        name,
        tx_power,
        svc,
        msd,
        ..
    } = parsed;
    Some(AdvReport {
        address: address.to_string(),
        address_type: address_type(props::get_str(props, "AddressType")),
        rssi,
        tx_power,
        ts_ms,
        // BlueZ does not expose the PDU type.
        adv_type: AdvType::Unknown,
        // BlueZ does not tell whether the advert was connectable. Placeholder: with
        // `AdapterInfo.rawAdvertisingSupported = false` the UI shows "—" instead of this value.
        connectable: false,
        local_name: name,
        service_uuids: uuids.into_iter().map(uuid::format).collect(),
        manufacturer_data: msd
            .iter()
            .map(|(company_id, data)| ManufacturerData {
                company_id: *company_id,
                data: hex::encode(data),
            })
            .collect(),
        service_data: svc
            .iter()
            .map(|(u, data)| ServiceData {
                uuid: uuid::format(*u),
                data: hex::encode(data),
            })
            .collect(),
        sections: sections
            .into_iter()
            .map(|(ad_type, data)| AdvSection {
                ad_type,
                data: hex::encode(&data),
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use zbus::OwnedVariant;

    use super::super::props::build::*;
    use super::*;

    const HR: &str = "0000180d-0000-1000-8000-00805f9b34fb";
    const BAS: &str = "0000180f-0000-1000-8000-00805f9b34fb";
    const U32: &str = "12345678-0000-1000-8000-00805f9b34fb";
    const VENDOR: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
    const EDDYSTONE: &str = "0000feaa-0000-1000-8000-00805f9b34fb";

    fn sec(t: u8, d: &str) -> AdvSection {
        AdvSection {
            ad_type: t,
            data: d.into(),
        }
    }

    fn full_device() -> PropMap {
        props(vec![
            ("Address", s("c2:00:5b:3a:77:10")),
            ("AddressType", s("random")),
            ("Alias", s("C2-00-5B-3A-77-10")),
            ("Name", s("Thermo")),
            ("RSSI", OwnedVariant::from(-67i16)),
            ("TxPower", OwnedVariant::from(-12i16)),
            ("Appearance", OwnedVariant::from(0x0341u16)),
            ("AdvertisingFlags", bytes(&[0x06])),
            (
                "UUIDs",
                strs(&[HR, VENDOR, BAS, U32, HR.to_uppercase().as_str()]),
            ),
            (
                "ManufacturerData",
                msd(&[(0x0075, &[0xAA]), (0x004C, &[0x02, 0x15])]),
            ),
            (
                "ServiceData",
                svc_data(&[(EDDYSTONE, &[0x10, 0x00]), (VENDOR, &[0x01])]),
            ),
            // 0x2E (RSI) is unknown to BlueZ → AdvertisingData; 0x09 duplicates Name.
            (
                "AdvertisingData",
                adv_data(&[(0x2E, &[1, 2, 3]), (0x09, b"X")]),
            ),
            ("Connected", OwnedVariant::from(false)),
        ])
    }

    #[test]
    fn full_report() {
        let r = report_from_device(&full_device(), 123.5).expect("report");
        assert_eq!(r.address, "C2:00:5B:3A:77:10");
        assert_eq!(r.address_type, AddressType::Random);
        assert_eq!(r.rssi, -67);
        assert_eq!(r.tx_power, Some(-12));
        assert_eq!(r.ts_ms, 123.5);
        assert_eq!(r.adv_type, AdvType::Unknown);
        assert!(!r.connectable);
        assert_eq!(r.local_name.as_deref(), Some("Thermo"));
        assert_eq!(r.service_uuids, vec![HR, VENDOR, BAS, U32]);
        assert_eq!(
            r.manufacturer_data,
            vec![
                ManufacturerData {
                    company_id: 0x004C,
                    data: "0215".into()
                },
                ManufacturerData {
                    company_id: 0x0075,
                    data: "AA".into()
                },
            ]
        );
        assert_eq!(
            r.service_data,
            vec![
                ServiceData {
                    uuid: EDDYSTONE.into(),
                    data: "1000".into()
                },
                ServiceData {
                    uuid: VENDOR.into(),
                    data: "01".into()
                },
            ]
        );
        let vendor_le = hex::encode(&uuid::parse(VENDOR).unwrap().to_le_bytes());
        assert_eq!(
            r.sections,
            vec![
                sec(0x01, "06"),
                sec(0x03, "0D180F18"),
                sec(0x05, "78563412"),
                sec(0x07, &vendor_le),
                sec(0x09, "546865726D6F"),
                sec(0x0A, "F4"),
                sec(0x19, "4103"),
                sec(0x16, "AAFE1000"),
                sec(0x21, &format!("{vendor_le}01")),
                sec(0xFF, "4C000215"),
                sec(0xFF, "7500AA"),
                sec(0x2E, "010203"),
            ]
        );
    }

    #[test]
    fn rebuilt_sections_are_stable() {
        let a = report_from_device(&full_device(), 1.0).unwrap();
        let b = report_from_device(&full_device(), 1.0).unwrap();
        assert_eq!(a.sections, b.sections);
    }

    #[test]
    fn minimal_device() {
        let p = props(vec![
            ("Address", s("AA:BB:CC:DD:EE:FF")),
            ("AddressType", s("public")),
            ("RSSI", OwnedVariant::from(-90i16)),
            // No Flags structure in the advert: BlueZ reports 0.
            ("AdvertisingFlags", bytes(&[0x00])),
            ("UUIDs", strs(&[])),
        ]);
        let r = report_from_device(&p, 0.0).unwrap();
        assert_eq!(r.address_type, AddressType::Public);
        assert_eq!(r.local_name, None);
        assert_eq!(r.tx_power, None);
        assert!(r.sections.is_empty());
        assert!(r.service_uuids.is_empty());
    }

    #[test]
    fn no_report_without_rssi_or_address() {
        let mut p = full_device();
        p.remove("RSSI");
        assert!(report_from_device(&p, 0.0).is_none());
        let mut p = full_device();
        p.insert("Address".into(), s("not an address"));
        assert!(report_from_device(&p, 0.0).is_none());
    }

    #[test]
    fn address_types() {
        assert_eq!(address_type(Some("public")), AddressType::Public);
        assert_eq!(address_type(Some("random")), AddressType::Random);
        assert_eq!(address_type(Some("other")), AddressType::Unknown);
        assert_eq!(address_type(None), AddressType::Unknown);
    }

    #[test]
    fn sightings() {
        let p = |k: &str| props(vec![(k, OwnedVariant::from(1i16))]);
        assert!(is_sighting(&p("RSSI")));
        assert!(is_sighting(&p("ManufacturerData")));
        assert!(is_sighting(&p("ServiceData")));
        assert!(is_sighting(&p("AdvertisingData")));
        assert!(!is_sighting(&p("Connected")));
        assert!(!is_sighting(&p("ServicesResolved")));
        assert!(!is_sighting(&p("Alias")));
        assert!(!is_sighting(&PropMap::new()));
    }

    #[test]
    fn tx_power_byte_and_uuid_classes() {
        assert_eq!(uuid_size(uuid::from_u16(0x180F)), UuidSize::S16(0x180F));
        assert_eq!(
            uuid_size(uuid::from_u32(0x1234_5678)),
            UuidSize::S32(0x1234_5678)
        );
        let v = uuid::parse(VENDOR).unwrap();
        assert_eq!(uuid_size(v), UuidSize::S128(v));
        let s = rebuild_sections(&Parsed {
            tx_power: Some(4),
            ..Parsed::default()
        });
        assert_eq!(s, vec![(AD_TX_POWER, vec![0x04])]);
    }
}
