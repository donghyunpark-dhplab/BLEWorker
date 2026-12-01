// GENERATED STUB — do not edit by hand. Written by:
//   node scripts/gen-sig-tables.mjs --stub
//
// The Bluetooth SIG Assigned Numbers data is NOT included in this source release: the SIG
// publishes it under its own terms. These tables are empty, so the app shows company
// identifiers, UUIDs, AD types and appearance values as numbers (e.g. company 0x0059).
//
// To build with the names, generate the real tables from the SIG's YAML files
// (https://bitbucket.org/bluetooth-SIG/public, folder `assigned_numbers/`). From the
// repository root:
//   git clone --depth 1 https://bitbucket.org/bluetooth-SIG/public.git <sig-folder>
//   node scripts/gen-sig-tables.mjs <sig-folder>/assigned_numbers
// This overwrites company_ids.gen.rs, gatt_names.gen.rs and ad_types.gen.rs in
// crates/app-egui/src/names.

/// GATT services (service_uuids.yaml), 16-bit UUID → name.
pub static SIG_SERVICES: &[(u16, &str)] = &[];

/// GATT characteristics (characteristic_uuids.yaml), 16-bit UUID → name.
pub static SIG_CHARACTERISTICS: &[(u16, &str)] = &[];

/// GATT descriptors (descriptors.yaml), 16-bit UUID → name.
pub static SIG_DESCRIPTORS: &[(u16, &str)] = &[];

/// 16-bit UUIDs assigned to SIG member companies (member_uuids.yaml), UUID → company.
pub static SIG_MEMBER_UUIDS: &[(u16, &str)] = &[];

/// 16-bit UUIDs assigned to standards organizations (sdo_uuids.yaml), UUID → name.
pub static SIG_SDO_UUIDS: &[(u16, &str)] = &[];

/// `false` when this file is a stub without the Bluetooth SIG data (`gen-sig-tables.mjs --stub`).
pub const SIG_TABLES_INCLUDED: bool = false;
