//! Tests of the generated SIG tables (the generator's YAML parser is not tested here) and of the
//! curated alias table, including its consistency with `third-party/uuid-aliases.sources.json`.
//! (The display priority with user definitions is tested in `model::defs`.)

use super::*;
use std::collections::BTreeSet;

use super::ad_types::table as ad_tables;
use super::company_ids::table as company_tables;
use super::gatt_names::table as gatt_tables;

fn svc(n: u16) -> String {
    expand_uuid(&format!("{n:04x}")).unwrap()
}

fn check_table<K: Copy + Into<u32>>(t: &[(K, &str)], max: u32) {
    assert!(!t.is_empty());
    for w in t.windows(2) {
        assert!(w[0].0.into() < w[1].0.into(), "table not strictly sorted");
    }
    for (k, name) in t {
        assert!((*k).into() <= max);
        assert_eq!(name.trim(), *name);
        assert!(!name.is_empty());
        assert!(!name.contains(['\\', '{', '}', '\n']), "{name}");
    }
}

fn find<K: Copy + PartialEq>(t: &'static [(K, &str)], k: K) -> Option<&'static str> {
    t.iter().find(|e| e.0 == k).map(|e| e.1)
}

// ───────────────────────── SIG tables ─────────────────────────

#[test]
fn company_has_full_list_with_names_for_every_assigned_id() {
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    // A table generated from a newer SIG revision has more entries.
    let count = std::hint::black_box(COMPANY_COUNT);
    assert!(count >= 4086, "{count}");
    assert_eq!(
        company_tables::COMPANY_NAMES
            .iter()
            .filter(|n| !n.is_empty())
            .count(),
        COMPANY_COUNT
    );
    for n in company_tables::COMPANY_NAMES {
        assert_eq!(n.trim(), *n);
    }
}

#[test]
fn company_spot_checks() {
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    assert_eq!(company_name(0x0000), Some("Ericsson AB"));
    assert_eq!(company_name(0x0006), Some("Microsoft"));
    assert_eq!(company_name(0x004c), Some("Apple, Inc."));
    assert_eq!(company_name(0x0059), Some("Nordic Semiconductor ASA"));
    assert_eq!(company_name(0x0075), Some("Samsung Electronics Co. Ltd."));
    assert_eq!(company_name(0x00e0), Some("Google"));
    assert_eq!(
        company_name(0x02e5),
        Some("Espressif Systems (Shanghai) Co., Ltd.")
    );
    assert_eq!(company_name(0x038f), Some("Xiaomi Inc."));
    assert_eq!(company_name(0x0822), Some("adafruit industries"));
    assert_eq!(company_name(0x1157), Some("Springs Window Fashions, LLC"));
}

#[test]
fn company_unassigned_ids_are_none() {
    assert_eq!(company_name(0x0035), None); // gap in the current SIG list
    assert_eq!(company_name(0xffff), None);
}

#[test]
fn company_constants_and_hex() {
    assert_eq!(company_id_hex(0x004c), "0x004C");
    assert_eq!(company_id_hex(0xffff), "0xFFFF");
    assert_eq!(company_id_hex(0), "0x0000");
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    assert_eq!(company_name(company::APPLE), Some("Apple, Inc."));
    assert_eq!(company_name(company::MICROSOFT), Some("Microsoft"));
    assert_eq!(company_name(company::GOOGLE), Some("Google"));
    assert_eq!(
        company_name(company::NORDIC),
        Some("Nordic Semiconductor ASA")
    );
    // every decoder constant names a registered company
    for id in [
        company::APPLE,
        company::MICROSOFT,
        company::GOOGLE,
        company::SAMSUNG,
        company::NORDIC,
        company::RUUVI,
        company::RADIUS,
        company::ESPRESSIF,
        company::GARMIN,
        company::BOSE,
        company::XIAOMI,
    ] {
        assert!(company_name(id).is_some(), "{id:#06x}");
    }
}

#[test]
fn gatt_entries_are_well_formed() {
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    check_table(gatt_tables::SIG_SERVICES, 0xffff);
    check_table(gatt_tables::SIG_CHARACTERISTICS, 0xffff);
    check_table(gatt_tables::SIG_DESCRIPTORS, 0xffff);
    check_table(gatt_tables::SIG_MEMBER_UUIDS, 0xffff);
    check_table(gatt_tables::SIG_SDO_UUIDS, 0xffff);
    assert!(gatt_tables::SIG_SERVICES.len() >= 76);
    assert!(gatt_tables::SIG_CHARACTERISTICS.len() >= 512);
    assert!(gatt_tables::SIG_DESCRIPTORS.len() >= 24);
    assert!(gatt_tables::SIG_MEMBER_UUIDS.len() >= 732);
    assert!(gatt_tables::SIG_SDO_UUIDS.len() >= 17);
}

#[test]
fn member_uuids_are_in_the_fc00_feff_block_and_do_not_collide_with_services() {
    for (k, _) in gatt_tables::SIG_MEMBER_UUIDS {
        assert!((0xfc00..=0xfeff).contains(k));
        assert_eq!(find(gatt_tables::SIG_SERVICES, *k), None);
        assert_eq!(find(gatt_tables::SIG_SDO_UUIDS, *k), None);
    }
}

#[test]
fn gatt_spot_checks() {
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    use GattNameKind::{Characteristic, Service};
    let n = |u: u16, k| gatt_uuid_name(&svc(u), k);
    assert_eq!(n(0x1800, Some(Service)), Some("GAP"));
    assert_eq!(n(0x180d, Some(Service)), Some("Heart Rate"));
    assert_eq!(n(0x2a19, Some(Characteristic)), Some("Battery Level"));
    assert_eq!(
        n(0x2a29, Some(Characteristic)),
        Some("Manufacturer Name String")
    );
    assert_eq!(n(0x2b8c, Some(Characteristic)), Some("CO2 Concentration")); // LaTeX subscript stripped
    assert_eq!(n(0x2902, None), Some("Client Characteristic Configuration"));
    assert_eq!(
        n(0xfffd, Some(Service)),
        Some("Universal Second Factor Authenticator")
    );
    assert_eq!(n(0xfe59, Some(Service)), Some("Nordic Semiconductor ASA"));
    assert_eq!(member_uuid_owner(0xfe2c), Some("Google LLC"));
    assert_eq!(member_uuid_owner(0xfd6f), Some("Apple, Inc."));
    assert_eq!(member_uuid_owner(0xfeed), Some("Tile, Inc."));
    assert_eq!(member_uuid_owner(0x180f), None);
    assert_eq!(member_uuid_owner(0xfffd), None); // SDO, not a member company
    assert_eq!(n(0x0000, None), None);
}

#[test]
fn ad_type_and_appearance_entries_are_well_formed() {
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    check_table(ad_tables::SIG_AD_TYPES, 0xff);
    check_table(ad_tables::SIG_APPEARANCE_CATEGORIES, 0x3ff);
    check_table(ad_tables::SIG_APPEARANCE_SUBCATEGORIES, 0xffff);
    assert!(ad_tables::SIG_AD_TYPES.len() >= 51);
    assert!(ad_tables::SIG_APPEARANCE_CATEGORIES.len() >= 55);
    assert!(ad_tables::SIG_APPEARANCE_SUBCATEGORIES.len() >= 287);
}

#[test]
fn ad_type_and_appearance_spot_checks() {
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    assert_eq!(
        ad_type_name(0x03),
        Some("Complete List of 16-bit Service or Service Class UUIDs")
    );
    // listed twice by the SIG
    assert_eq!(
        ad_type_name(0x10),
        Some("Device ID / Security Manager TK Value")
    );
    assert_eq!(ad_type_name(0x30), Some("Broadcast_Name"));
    assert_eq!(
        appearance_category_name(0x03c1),
        Some("Human Interface Device")
    );
    assert_eq!(appearance_subcategory_name(0x03c1), Some("Keyboard"));
    assert_eq!(appearance_subcategory_name(0x03c2), Some("Mouse"));
    assert_eq!(appearance_subcategory_name(0x03c0), None);
}

#[test]
fn ad_type_hex_and_constants() {
    assert_eq!(ad_type_hex(0x09), "0x09");
    assert_eq!(ad_type_hex(0xff), "0xFF");
    assert_eq!(ad_type::MANUFACTURER, 0xff);
    assert_eq!(ad_type::COMPLETE_NAME, 0x09);
    assert_eq!(ad_type::UUID16_COMPLETE, 0x03);
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    // every decoder constant is an assigned AD type
    for t in [
        ad_type::FLAGS,
        ad_type::UUID16_INCOMPLETE,
        ad_type::UUID16_COMPLETE,
        ad_type::UUID32_INCOMPLETE,
        ad_type::UUID32_COMPLETE,
        ad_type::UUID128_INCOMPLETE,
        ad_type::UUID128_COMPLETE,
        ad_type::SHORTENED_NAME,
        ad_type::COMPLETE_NAME,
        ad_type::TX_POWER,
        ad_type::CLASS_OF_DEVICE,
        ad_type::CONN_INTERVAL_RANGE,
        ad_type::SOLICIT16,
        ad_type::SOLICIT128,
        ad_type::SERVICE_DATA16,
        ad_type::PUBLIC_TARGET_ADDRESS,
        ad_type::RANDOM_TARGET_ADDRESS,
        ad_type::APPEARANCE,
        ad_type::ADV_INTERVAL,
        ad_type::LE_DEVICE_ADDRESS,
        ad_type::LE_ROLE,
        ad_type::SOLICIT32,
        ad_type::SERVICE_DATA32,
        ad_type::SERVICE_DATA128,
        ad_type::URI,
        ad_type::ADV_INTERVAL_LONG,
        ad_type::BROADCAST_NAME,
        ad_type::MANUFACTURER,
    ] {
        assert!(ad_type_name(t).is_some(), "{t:#04x}");
    }
}

#[test]
fn lookups_never_panic_and_stubs_name_nothing() {
    // Every key of every table, so empty (stub) tables are covered too.
    let mut named = 0usize;
    for id in 0..=u16::MAX {
        named += usize::from(company_name(id).is_some());
        named += usize::from(appearance_category_name(id).is_some());
        named += usize::from(appearance_subcategory_name(id).is_some());
        named += usize::from(member_uuid_owner(id).is_some());
        named += usize::from(gatt_uuid_name(&svc(id), None).is_some());
    }
    for t in 0..=u8::MAX {
        named += usize::from(ad_type_name(t).is_some());
    }
    assert_eq!(named > 0, SIG_TABLES_INCLUDED);
    if !SIG_TABLES_INCLUDED {
        assert_eq!(COMPANY_COUNT, 0);
        // Curated aliases are not SIG data and stay available.
        assert_eq!(builtin_uuid_name(&svc(0xfeaa), None), Some("Eddystone"));
        assert_eq!(builtin_uuid_name(&svc(0x180f), None), None);
        assert_eq!(uuid_vendor(&svc(0xfeaa)), Some("Google"));
    }
}

// ───────────────────────── UUID helpers (uuid16 / expand / short) ─────────────────────────

#[test]
fn uuid_helpers() {
    let base = "0000180f-0000-1000-8000-00805f9b34fb";
    assert_eq!(uuid16(base), Some(0x180f));
    assert_eq!(uuid16(&base.to_uppercase()), Some(0x180f));
    assert_eq!(uuid16("0001180f-0000-1000-8000-00805f9b34fb"), None);
    assert_eq!(uuid16("6e400001-b5a3-f393-e0a9-e50e24dcca9e"), None);
    assert_eq!(uuid16("0000zzzz-0000-1000-8000-00805f9b34fb"), None);
    assert_eq!(uuid16("0000é80f-0000-1000-8000-00805f9b34fb"), None);
    assert_eq!(uuid16(""), None);
    assert_eq!(short_uuid(base), "180F");
    assert_eq!(
        short_uuid("6e400001-b5a3-f393-e0a9-e50e24dcca9e"),
        "6e400001-b5a3-f393-e0a9-e50e24dcca9e"
    );
    assert_eq!(expand_uuid("180f").as_deref(), Some(base));
    assert_eq!(expand_uuid(" 0x180F ").as_deref(), Some(base));
    assert_eq!(
        expand_uuid("0000180F").as_deref(),
        Some("0000180f-0000-1000-8000-00805f9b34fb")
    );
    assert_eq!(
        expand_uuid("0000180F"),
        Some("0000180f-0000-1000-8000-00805f9b34fb".to_owned())
    );
    assert_eq!(
        expand_uuid("6E400001-B5A3-F393-E0A9-E50E24DCCA9E").as_deref(),
        Some("6e400001-b5a3-f393-e0a9-e50e24dcca9e")
    );
    assert_eq!(expand_uuid("180"), None);
    assert_eq!(expand_uuid("18g0"), None);
    assert_eq!(expand_uuid("0x0x180f"), None);
    assert_eq!(expand_uuid("6e400001b5a3f393e0a9e50e24dcca9e"), None);
    assert_eq!(expand_uuid("6e400001-b5a3-f393-e0a9-e50e24dcca9"), None);
    assert_eq!(expand_uuid("6e40000-1b5a3-f393-e0a9-e50e24dcca9e"), None);
    assert_eq!(expand_uuid(""), None);
}

// ───────────────────────── curated UUID aliases ─────────────────────────

const NUS: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
const NUS_TX: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";

fn is_canonical(u: &str) -> bool {
    u.len() == 36
        && u.split('-').map(str::len).eq([8, 4, 4, 4, 12])
        && u.bytes()
            .all(|b| b == b'-' || matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[test]
fn alias_table_has_canonical_unique_uuids_and_nonempty_names() {
    let mut seen = BTreeSet::new();
    for a in UUID_ALIASES {
        assert!(is_canonical(a.uuid), "{}", a.uuid);
        assert_eq!(expand_uuid(a.uuid).as_deref(), Some(a.uuid));
        assert!(seen.insert(a.uuid), "duplicate {}", a.uuid);
        assert_eq!(a.name.trim(), a.name);
        assert!(!a.name.is_empty());
        if let Some(v) = a.vendor {
            assert!(!v.trim().is_empty());
        }
    }
}

#[test]
fn alias_has_a_source_record_for_every_entry_and_vice_versa() {
    let text = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../third-party/uuid-aliases.sources.json"
    ));
    let json: serde_json::Value = serde_json::from_str(text).unwrap();
    let entries = json["entries"].as_object().unwrap();
    let manifest: BTreeSet<&str> = entries.keys().map(String::as_str).collect();
    let table: BTreeSet<&str> = UUID_ALIASES.iter().map(|a| a.uuid).collect();
    assert_eq!(manifest, table);
    for (uuid, r) in entries {
        let s = |k: &str| r[k].as_str().unwrap_or_else(|| panic!("{uuid}: {k}"));
        assert!(s("source").starts_with("https://"), "{uuid}");
        let d = s("retrieved").as_bytes();
        assert!(
            d.len() == 10
                && d.iter().enumerate().all(|(i, b)| if i == 4 || i == 7 {
                    *b == b'-'
                } else {
                    b.is_ascii_digit()
                }),
            "{uuid}"
        );
        assert!(s("quote").contains(s("found")), "{uuid}");
        // The quoted notation is this UUID (dashed, undashed, SDK macro / Java form, or 0xNNNN).
        // Compared after dropping `0x`, a Java `L` suffix, whitespace, commas and dashes.
        let found = s("found").to_lowercase().replace("0x", "");
        let chars: Vec<char> = found.chars().collect();
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let hex: String = chars
            .iter()
            .enumerate()
            .filter(|&(i, &c)| {
                let long_suffix = c == 'l' && chars.get(i + 1).is_none_or(|&n| !is_word(n));
                !(long_suffix || c.is_whitespace() || c == ',' || c == '-')
            })
            .map(|(_, &c)| c)
            .collect();
        let want = uuid.replace('-', "");
        let short = hex.len() == 4 && u16::from_str_radix(&hex, 16).is_ok_and(|n| svc(n) == *uuid);
        assert!(hex == want || short, "{uuid}: {hex}");
    }
}

#[test]
fn alias_lookup_is_case_insensitive_and_kind_restricted() {
    use GattNameKind::{Characteristic, Service};
    assert_eq!(
        uuid_alias_name(&NUS.to_uppercase(), None),
        Some("Nordic UART Service")
    );
    assert_eq!(
        uuid_alias_name(NUS, Some(Service)),
        Some("Nordic UART Service")
    );
    assert_eq!(uuid_alias_name(NUS, Some(Characteristic)), None);
    assert_eq!(
        uuid_alias_name(NUS_TX, Some(Characteristic)),
        Some("Nordic UART TX")
    );
    assert!(uuid_alias("00000000-0000-0000-0000-000000000000", None).is_none());
}

#[test]
fn gatt_uuid_name_stays_sig_only() {
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    assert_eq!(
        gatt_uuid_name(&svc(0xfeaa), Some(GattNameKind::Service)),
        Some("Google LLC")
    );
    assert_eq!(gatt_uuid_name(NUS, None), None);
}

#[test]
fn builtin_name_prefers_the_alias_then_falls_back_to_sig() {
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    use GattNameKind::{Characteristic, Service};
    assert_eq!(
        builtin_uuid_name(&svc(0xfeaa), Some(Service)),
        Some("Eddystone")
    );
    assert_eq!(builtin_uuid_name(&svc(0xfeaa), None), Some("Eddystone"));
    assert_eq!(
        builtin_uuid_name(&svc(0xfe59), Some(Service)),
        Some("Nordic Secure DFU Service")
    );
    assert_eq!(
        builtin_uuid_name(NUS, Some(Service)),
        Some("Nordic UART Service")
    );
    // kind mismatch, no SIG name either
    assert_eq!(builtin_uuid_name(NUS, Some(Characteristic)), None);
    // no alias → SIG
    assert_eq!(
        builtin_uuid_name(&svc(0x180f), Some(Service)),
        Some("Battery")
    );
    // no alias → SIG member owner
    assert_eq!(
        builtin_uuid_name(&svc(0xfeed), Some(Service)),
        Some("Tile, Inc.")
    );
    assert_eq!(
        builtin_uuid_name("12345678-1234-1234-1234-123456789abc", None),
        None
    );
}

#[test]
fn vendor_member_owner_wins_over_alias_vendor() {
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    assert_eq!(uuid_vendor(&svc(0xfeaa)), Some("Google LLC"));
    assert_eq!(uuid_vendor(&svc(0xfe59)), Some("Nordic Semiconductor ASA"));
    assert_eq!(uuid_vendor(NUS), Some("Nordic Semiconductor"));
    // SDO UUID: not a member UUID
    assert_eq!(uuid_vendor(&svc(0xfffd)), Some("FIDO Alliance"));
    assert_eq!(uuid_vendor(&svc(0x180f)), None);
    // The manufacturer inference still uses the SIG member table only.
    assert_eq!(member_uuid_owner(0xfeaa), Some("Google LLC"));
}

#[test]
fn secondary_vendor_is_hidden_when_it_would_repeat_the_shown_name() {
    // Needs the real SIG tables: skipped with the stubs of the public source release.
    if !SIG_TABLES_INCLUDED {
        return;
    }
    assert_eq!(
        uuid_secondary_vendor(&svc(0xfeaa), Some("Eddystone")),
        Some("Google LLC")
    );
    assert_eq!(
        uuid_secondary_vendor(&svc(0xfeed), Some("Tile, Inc.")),
        None
    );
    assert_eq!(
        uuid_secondary_vendor(&svc(0xfeed), Some("My tracker")),
        Some("Tile, Inc.")
    );
    assert_eq!(
        uuid_secondary_vendor(&svc(0xfeed), None),
        Some("Tile, Inc.")
    );
    assert_eq!(uuid_secondary_vendor(&svc(0x180f), Some("Battery")), None);
}
