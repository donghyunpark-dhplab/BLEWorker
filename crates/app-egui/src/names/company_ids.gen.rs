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

/// Company Identifier → registered name, indexed by the identifier. "" = not assigned.
pub static COMPANY_NAMES: &[&str] = &[];

/// Number of assigned identifiers in `COMPANY_NAMES`.
pub const COMPANY_ENTRY_COUNT: usize = 0;

/// `false` when this file is a stub without the Bluetooth SIG data (`gen-sig-tables.mjs --stub`).
pub const SIG_TABLES_INCLUDED: bool = false;
