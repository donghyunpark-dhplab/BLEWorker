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

/// AD types (ad_types.yaml), type byte → name.
pub static SIG_AD_TYPES: &[(u8, &str)] = &[];

/// Appearance categories (appearance_values.yaml), category (bits 15..6) → name.
pub static SIG_APPEARANCE_CATEGORIES: &[(u16, &str)] = &[];

/// Appearance sub-categories (appearance_values.yaml), full 16-bit appearance value → name.
pub static SIG_APPEARANCE_SUBCATEGORIES: &[(u16, &str)] = &[];

/// `false` when this file is a stub without the Bluetooth SIG data (`gen-sig-tables.mjs --stub`).
pub const SIG_TABLES_INCLUDED: bool = false;
