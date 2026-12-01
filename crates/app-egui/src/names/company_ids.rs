//! Bluetooth SIG Company Identifiers (Manufacturer Specific Data, AD type 0xFF).
//! The table is generated from the SIG Assigned Numbers
//! (`company_identifiers.yaml`) by `scripts/gen-sig-tables.mjs` into `company_ids.gen.rs`;
//! names are the registered names as published (only whitespace is normalized).

#[path = "company_ids.gen.rs"]
#[rustfmt::skip]
// The generated `COMPANY_ENTRY_COUNT` and `SIG_TABLES_INCLUDED` are only read by tests.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) mod table;

/// Registered company name for a Company Identifier, or `None` if not in the built-in table.
pub fn company_name(id: u16) -> Option<&'static str> {
    table::COMPANY_NAMES
        .get(usize::from(id))
        .copied()
        .filter(|n| !n.is_empty())
}

/// "0x004C" style label.
pub fn company_id_hex(id: u16) -> String {
    format!("0x{id:04X}")
}

/// Number of built-in entries (read only by tests).
#[cfg(test)]
pub const COMPANY_COUNT: usize = table::COMPANY_ENTRY_COUNT;

/// Company IDs used by the decoders. Only Apple has a caller (iBeacon); the others are kept for
/// tests that check them against the SIG table.
pub mod company {
    pub const APPLE: u16 = 0x004c;
    #[cfg(test)]
    pub const MICROSOFT: u16 = 0x0006;
    #[cfg(test)]
    pub const GOOGLE: u16 = 0x00e0;
    #[cfg(test)]
    pub const SAMSUNG: u16 = 0x0075;
    #[cfg(test)]
    pub const NORDIC: u16 = 0x0059;
    #[cfg(test)]
    pub const RUUVI: u16 = 0x0499;
    #[cfg(test)]
    pub const RADIUS: u16 = 0x0118;
    #[cfg(test)]
    pub const ESPRESSIF: u16 = 0x02e5;
    #[cfg(test)]
    pub const GARMIN: u16 = 0x0087;
    #[cfg(test)]
    pub const BOSE: u16 = 0x009e;
    #[cfg(test)]
    pub const XIAOMI: u16 = 0x038f;
}
