//! Curated aliases for well-known UUIDs that the Bluetooth SIG tables do not name usefully
//! (ARCHITECTURE §5). For a 16-bit member UUID the SIG publishes only the owning company (0xFEAA →
//! "Google LLC"), and vendor 128-bit UUIDs (Nordic UART Service, Apple ANCS, …) have no SIG
//! name at all; an alias gives them the name an engineer expects ("Eddystone").
//!
//! Display priority (see `uuid_display_name` in `model::defs` and `builtin_uuid_name` in
//! `names::gatt_names`): user definition > curated alias (this table) > SIG table > raw UUID.
//! The vendor inference for the scanner's manufacturer column is NOT taken from here: it stays
//! on the SIG member table (`member_uuid_owner`).
//!
//! SOURCES — hard rule: every entry was checked against a primary public source (the vendor's or
//! standards body's own specification / documentation / official SDK repository) that shows the
//! exact UUID. The source URL, retrieval date and the quoted text are recorded per UUID in
//! third-party/uuid-aliases.sources.json; the test
//! `alias_has_a_source_record_for_every_entry_and_vice_versa` (names/tests.rs) fails if an entry
//! has no record or a record has no entry, or if a record's quoted notation is not its UUID.
//! Never add an entry from memory or from another tool's table.
//!
//! This file is the source of truth (hand-edited): add an entry here together with its record in
//! the sources manifest.
//!
//! `name` is a display label built from the source's own identifier, prefixed with the service
//! or vendor where the bare identifier would be ambiguous ("Control Point" → "ANCS Control
//! Point"). Names are technical identifiers and are not translated. `vendor` is the organization
//! that defines the UUID (shown as secondary text where the UI shows a vendor).

use super::gatt_names::GattNameKind;

/// One curated alias.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UuidAlias {
    /// Canonical lowercase 36-char UUID.
    pub uuid: &'static str,
    pub name: &'static str,
    pub kind: GattNameKind,
    /// Organization that defines the UUID.
    pub vendor: Option<&'static str>,
}

/// Sorted by vendor / service; one entry per UUID.
pub static UUID_ALIASES: &[UuidAlias] = &[
    UuidAlias {
        uuid: "0000feaa-0000-1000-8000-00805f9b34fb",
        kind: GattNameKind::Service,
        name: "Eddystone",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c87500-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Service,
        name: "Eddystone Configuration Service",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c87501-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone Capabilities",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c87502-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone Active Slot",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c87503-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone Advertising Interval",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c87504-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone Radio Tx Power",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c87505-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone Advertised Tx Power",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c87506-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone Lock State",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c87507-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone Unlock",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c87508-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone Public ECDH Key",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c87509-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone EID Identity Key",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c8750a-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone ADV Slot Data",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c8750b-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone Factory Reset",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "a3c8750c-8ed3-4bdf-8a39-a01bebede295",
        kind: GattNameKind::Characteristic,
        name: "Eddystone Remain Connectable",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "0000fe2c-0000-1000-8000-00805f9b34fb",
        kind: GattNameKind::Service,
        name: "Fast Pair Service",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "fe2c1233-8366-4814-8eb0-01de32100bea",
        kind: GattNameKind::Characteristic,
        name: "Fast Pair Model ID",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "fe2c1234-8366-4814-8eb0-01de32100bea",
        kind: GattNameKind::Characteristic,
        name: "Fast Pair Key-based Pairing",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "fe2c1235-8366-4814-8eb0-01de32100bea",
        kind: GattNameKind::Characteristic,
        name: "Fast Pair Passkey",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "fe2c1236-8366-4814-8eb0-01de32100bea",
        kind: GattNameKind::Characteristic,
        name: "Fast Pair Account Key",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "fe2c1237-8366-4814-8eb0-01de32100bea",
        kind: GattNameKind::Characteristic,
        name: "Fast Pair Additional Data",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "fe2c1239-8366-4814-8eb0-01de32100bea",
        kind: GattNameKind::Characteristic,
        name: "Fast Pair Message Stream PSM",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "fe2c123a-8366-4814-8eb0-01de32100bea",
        kind: GattNameKind::Characteristic,
        name: "Fast Pair Additional Passkey",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "fe2c123b-8366-4814-8eb0-01de32100bea",
        kind: GattNameKind::Characteristic,
        name: "Fast Pair Device Action",
        vendor: Some("Google"),
    },
    UuidAlias {
        uuid: "0000fd6f-0000-1000-8000-00805f9b34fb",
        kind: GattNameKind::Service,
        name: "Exposure Notification Service",
        vendor: Some("Apple / Google"),
    },
    UuidAlias {
        uuid: "6e400001-b5a3-f393-e0a9-e50e24dcca9e",
        kind: GattNameKind::Service,
        name: "Nordic UART Service",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "6e400002-b5a3-f393-e0a9-e50e24dcca9e",
        kind: GattNameKind::Characteristic,
        name: "Nordic UART RX",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "6e400003-b5a3-f393-e0a9-e50e24dcca9e",
        kind: GattNameKind::Characteristic,
        name: "Nordic UART TX",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "00001523-1212-efde-1523-785feabcd123",
        kind: GattNameKind::Service,
        name: "Nordic LED Button Service",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "00001524-1212-efde-1523-785feabcd123",
        kind: GattNameKind::Characteristic,
        name: "LBS Button",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "00001525-1212-efde-1523-785feabcd123",
        kind: GattNameKind::Characteristic,
        name: "LBS LED",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "0000fe59-0000-1000-8000-00805f9b34fb",
        kind: GattNameKind::Service,
        name: "Nordic Secure DFU Service",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "8ec90001-f315-4f60-9fb8-838830daea50",
        kind: GattNameKind::Characteristic,
        name: "Secure DFU Control Point",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "8ec90002-f315-4f60-9fb8-838830daea50",
        kind: GattNameKind::Characteristic,
        name: "Secure DFU Packet",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "8ec90003-f315-4f60-9fb8-838830daea50",
        kind: GattNameKind::Characteristic,
        name: "Buttonless DFU (without bonds)",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "8ec90004-f315-4f60-9fb8-838830daea50",
        kind: GattNameKind::Characteristic,
        name: "Buttonless DFU (with bonds)",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "00001530-1212-efde-1523-785feabcd123",
        kind: GattNameKind::Service,
        name: "Nordic Legacy DFU Service",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "00001531-1212-efde-1523-785feabcd123",
        kind: GattNameKind::Characteristic,
        name: "Legacy DFU Control Point",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "00001532-1212-efde-1523-785feabcd123",
        kind: GattNameKind::Characteristic,
        name: "Legacy DFU Packet",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "00001534-1212-efde-1523-785feabcd123",
        kind: GattNameKind::Characteristic,
        name: "Legacy DFU Version",
        vendor: Some("Nordic Semiconductor"),
    },
    UuidAlias {
        uuid: "0000fffd-0000-1000-8000-00805f9b34fb",
        kind: GattNameKind::Service,
        name: "FIDO Service",
        vendor: Some("FIDO Alliance"),
    },
    UuidAlias {
        uuid: "f1d0fff1-deaa-ecee-b42f-c9ba7ed623bb",
        kind: GattNameKind::Characteristic,
        name: "FIDO Control Point",
        vendor: Some("FIDO Alliance"),
    },
    UuidAlias {
        uuid: "f1d0fff2-deaa-ecee-b42f-c9ba7ed623bb",
        kind: GattNameKind::Characteristic,
        name: "FIDO Status",
        vendor: Some("FIDO Alliance"),
    },
    UuidAlias {
        uuid: "f1d0fff3-deaa-ecee-b42f-c9ba7ed623bb",
        kind: GattNameKind::Characteristic,
        name: "FIDO Control Point Length",
        vendor: Some("FIDO Alliance"),
    },
    UuidAlias {
        uuid: "f1d0fff4-deaa-ecee-b42f-c9ba7ed623bb",
        kind: GattNameKind::Characteristic,
        name: "FIDO Service Revision Bitfield",
        vendor: Some("FIDO Alliance"),
    },
    UuidAlias {
        uuid: "7905f431-b5ce-4e99-a40f-4b1e122d00d0",
        kind: GattNameKind::Service,
        name: "Apple Notification Center Service",
        vendor: Some("Apple"),
    },
    UuidAlias {
        uuid: "9fbf120d-6301-42d9-8c58-25e699a21dbd",
        kind: GattNameKind::Characteristic,
        name: "ANCS Notification Source",
        vendor: Some("Apple"),
    },
    UuidAlias {
        uuid: "69d1d8f3-45e1-49a8-9821-9bbdfdaad9d9",
        kind: GattNameKind::Characteristic,
        name: "ANCS Control Point",
        vendor: Some("Apple"),
    },
    UuidAlias {
        uuid: "22eac6e9-24d6-4bb5-be44-b36ace7c7bfb",
        kind: GattNameKind::Characteristic,
        name: "ANCS Data Source",
        vendor: Some("Apple"),
    },
    UuidAlias {
        uuid: "89d3502b-0f36-433a-8ef4-c502ad55f8dc",
        kind: GattNameKind::Service,
        name: "Apple Media Service",
        vendor: Some("Apple"),
    },
    UuidAlias {
        uuid: "9b3c81d8-57b1-4a8a-b8df-0e56f7ca51c2",
        kind: GattNameKind::Characteristic,
        name: "AMS Remote Command",
        vendor: Some("Apple"),
    },
    UuidAlias {
        uuid: "2f7cabce-808d-411f-9a0c-bb92ba96c102",
        kind: GattNameKind::Characteristic,
        name: "AMS Entity Update",
        vendor: Some("Apple"),
    },
    UuidAlias {
        uuid: "c6b2f38c-23ab-46d8-a6ab-a3a870bbd5d7",
        kind: GattNameKind::Characteristic,
        name: "AMS Entity Attribute",
        vendor: Some("Apple"),
    },
    UuidAlias {
        uuid: "8d53dc1d-1db7-4cd3-868b-8a527460aa84",
        kind: GattNameKind::Service,
        name: "SMP Service (MCUmgr)",
        vendor: Some("Zephyr Project"),
    },
    UuidAlias {
        uuid: "da2e7828-fbce-4e01-ae9e-261174997c48",
        kind: GattNameKind::Characteristic,
        name: "SMP Characteristic (MCUmgr)",
        vendor: Some("Zephyr Project"),
    },
    UuidAlias {
        uuid: "0000fff6-0000-1000-8000-00805f9b34fb",
        kind: GattNameKind::Service,
        name: "Matter BLE Service",
        vendor: Some("Connectivity Standards Alliance"),
    },
    UuidAlias {
        uuid: "18ee2ef5-263d-4559-959f-4f9c429f9d11",
        kind: GattNameKind::Characteristic,
        name: "Matter BLE C1",
        vendor: Some("Connectivity Standards Alliance"),
    },
    UuidAlias {
        uuid: "18ee2ef5-263d-4559-959f-4f9c429f9d12",
        kind: GattNameKind::Characteristic,
        name: "Matter BLE C2",
        vendor: Some("Connectivity Standards Alliance"),
    },
    UuidAlias {
        uuid: "64630238-8772-45f2-b87d-748a83218f04",
        kind: GattNameKind::Characteristic,
        name: "Matter BLE C3",
        vendor: Some("Connectivity Standards Alliance"),
    },
    UuidAlias {
        uuid: "e95d0753-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Service,
        name: "micro:bit Accelerometer Service",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95dca4b-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Accelerometer Data",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95dfb24-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Accelerometer Period",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95df2d8-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Service,
        name: "micro:bit Magnetometer Service",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95dfb11-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Magnetometer Data",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d386c-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Magnetometer Period",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d9715-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Magnetometer Bearing",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95db358-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Magnetometer Calibration",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d9882-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Service,
        name: "micro:bit Button Service",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95dda90-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Button A State",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95dda91-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Button B State",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d127b-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Service,
        name: "micro:bit IO Pin Service",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d8d00-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Pin Data",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d5899-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Pin AD Configuration",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95db9fe-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Pin IO Configuration",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95dd822-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit PWM Control",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95dd91d-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Service,
        name: "micro:bit LED Service",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d7b77-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit LED Matrix State",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d93ee-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit LED Text",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d0d2d-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Scrolling Delay",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d93af-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Service,
        name: "micro:bit Event Service",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95db84c-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit MicroBit Requirements",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d9775-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit MicroBit Event",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d23c4-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Client Requirements",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d5404-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Client Event",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d93b0-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Service,
        name: "micro:bit DFU Control Service",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d93b1-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit DFU Control",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d6100-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Service,
        name: "micro:bit Temperature Service",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d9250-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Temperature",
        vendor: Some("micro:bit"),
    },
    UuidAlias {
        uuid: "e95d1b25-251d-470a-a062-fa1922dfa9a8",
        kind: GattNameKind::Characteristic,
        name: "micro:bit Temperature Period",
        vendor: Some("micro:bit"),
    },
];

/// The curated alias for a UUID (any case), or `None`. With `kind` only an alias of that kind
/// matches (a characteristic alias is not returned for a service lookup).
pub fn uuid_alias(uuid: &str, kind: Option<GattNameKind>) -> Option<&'static UuidAlias> {
    UUID_ALIASES
        .iter()
        .find(|a| a.uuid.eq_ignore_ascii_case(uuid))
        .filter(|a| kind.is_none_or(|k| a.kind == k))
}

/// `uuid_alias(uuid, kind).map(|a| a.name)`.
pub fn uuid_alias_name(uuid: &str, kind: Option<GattNameKind>) -> Option<&'static str> {
    uuid_alias(uuid, kind).map(|a| a.name)
}
