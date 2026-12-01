//! Tests of the peripheral profile and beacon editing model.

use super::*;
use crate::model::editor::issues::Severity;

const SVC: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
const RX: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e";
const TX: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";

fn ch(
    uuid: &str,
    props: &[PeripheralCharProperty],
    value: &str,
    desc: Option<&str>,
) -> PeripheralCharacteristic {
    PeripheralCharacteristic {
        uuid: uuid.into(),
        properties: props.to_vec(),
        initial_value: value.into(),
        user_description: desc.map(str::to_owned),
    }
}

fn responder(
    on_write: &str,
    m: Option<&str>,
    notify: &str,
    response: ResponderResponse,
    delay: f64,
) -> ResponderDraft {
    ResponderDraft {
        on_write_char: on_write.into(),
        r#match: m.map(str::to_owned),
        notify_char: notify.into(),
        response,
        delay_ms: delay,
    }
}

fn fixed(v: &str) -> ResponderResponse {
    ResponderResponse::Fixed { value: v.into() }
}

use PeripheralCharProperty::{Notify, Read, Write, WriteWithoutResponse};

fn profile() -> ProfileDraft {
    ProfileDraft {
        id: "p1".into(),
        name: "UART".into(),
        connectable: true,
        discoverable: true,
        services: vec![PeripheralService {
            uuid: SVC.into(),
            characteristics: vec![
                ch(RX, &[Write, WriteWithoutResponse], "", None),
                ch(TX, &[Notify, Read], "0102", Some("TX")),
            ],
        }],
        responders: vec![responder(
            RX,
            Some("01??*"),
            TX,
            ResponderResponse::Echo,
            10.0,
        )],
    }
}

fn codes(p: &ProfileDraft) -> Vec<String> {
    validate_profile(p).iter().map(Issue::summary).collect()
}

fn contains_all(have: &[String], want: &[&str]) {
    for w in want {
        assert!(have.iter().any(|h| h == w), "missing {w} in {have:?}");
    }
}

// ── validateProfile ──

#[test]
fn accepts_a_well_formed_profile() {
    assert_eq!(validate_profile(&profile()), vec![]);
    assert_eq!(validate_profile(&new_profile("x")), vec![]);
}

#[test]
fn flags_empty_names_missing_services_bad_uuids() {
    let mut p = profile();
    p.name = "  ".into();
    p.services[0].uuid = "12".into();
    p.services[0].characteristics[1].uuid = String::new();
    contains_all(
        &codes(&p),
        &[
            "error:name:nameEmpty",
            "error:services.0.uuid:uuidInvalid",
            "error:services.0.characteristics.1.uuid:uuidEmpty",
        ],
    );
    let empty = ProfileDraft {
        services: vec![],
        ..profile()
    };
    contains_all(&codes(&empty), &["error:services:noServices"]);
}

#[test]
fn accepts_16bit_forms_and_warns_on_os_reserved_services() {
    let mut p = profile();
    p.services[0].uuid = "1800".into();
    assert_eq!(codes(&p), vec!["warn:services.0.uuid:serviceReserved"]);
}

#[test]
fn flags_duplicate_services_and_characteristic_uuids() {
    let mut p = profile();
    p.services.push(PeripheralService {
        uuid: SVC.to_uppercase(),
        characteristics: vec![ch(RX, &[Read], "", None)],
    });
    contains_all(
        &codes(&p),
        &[
            "error:services.1.uuid:serviceUuidDuplicate",
            "warn:services.1.characteristics.0.uuid:charUuidDuplicate",
        ],
    );
}

#[test]
fn requires_properties_and_valid_initial_hex() {
    let mut p = profile();
    p.services[0].characteristics[0].properties.clear();
    p.services[0].characteristics[1].initial_value = "0G".into();
    contains_all(
        &codes(&p),
        &[
            "error:services.0.characteristics.0.properties:charNoProperties",
            "error:services.0.characteristics.1.initialValue:hexInvalid",
        ],
    );
    p.services[0].characteristics[1].initial_value = "012".into();
    contains_all(
        &codes(&p),
        &["error:services.0.characteristics.1.initialValue:hexOdd"],
    );
}

#[test]
fn validates_responders() {
    let mut p = profile();
    p.responders = vec![
        responder("ffff", Some("0"), RX, fixed("zz"), -1.0),
        responder(TX, Some(""), "bad", fixed(""), 700_000.0),
    ];
    contains_all(
        &codes(&p),
        &[
            "error:responders.0.onWriteChar:writeCharMissing",
            "error:responders.0.match:pattern.oddDigits",
            "warn:responders.0.notifyChar:notifyCharNotNotifiable",
            "error:responders.0.fixed:hexInvalid",
            "error:responders.0.delayMs:delayInvalid",
            "warn:responders.1.onWriteChar:writeCharNotWritable",
            "error:responders.1.notifyChar:notifyCharMissing",
            "warn:responders.1.fixed:fixedValueEmpty",
            "warn:responders.1.delayMs:delayLong",
        ],
    );
}

#[test]
fn resolves_responder_characteristics_by_canonical_uuid() {
    let mut p = profile();
    p.responders[0].on_write_char = RX.to_uppercase();
    assert_eq!(validate_profile(&p), vec![]);
}

// ── normalizeProfile / duplicateProfile ──

#[test]
fn canonicalizes_uuids_hex_and_patterns() {
    let mut p = profile();
    p.name = " UART ".into();
    p.services[0].uuid = "180F".into();
    p.services[0].characteristics[1].initial_value = "0a 0b".into();
    p.services[0].characteristics[1].user_description = Some("  ".into());
    p.responders[0] = responder(
        &RX.to_uppercase(),
        Some(" 01 ?? * "),
        TX,
        fixed("ff ee"),
        5.0,
    );
    let n = normalize_profile(&p);
    assert_eq!(n.name, "UART");
    assert_eq!(n.services[0].uuid, "0000180f-0000-1000-8000-00805f9b34fb");
    assert_eq!(n.services[0].characteristics[1].initial_value, "0A0B");
    assert_eq!(n.services[0].characteristics[1].user_description, None);
    assert_eq!(
        n.responders[0],
        responder(RX, Some("01??*"), TX, fixed("FFEE"), 5.0)
    );
}

#[test]
fn turns_an_empty_pattern_into_none_and_keeps_unparsable_text() {
    let mut p = profile();
    p.responders[0].r#match = Some("   ".into());
    assert_eq!(normalize_profile(&p).responders[0].r#match, None);
    p.responders[0].r#match = Some("0".into());
    assert_eq!(
        normalize_profile(&p).responders[0].r#match.as_deref(),
        Some("0")
    );
}

#[test]
fn duplicates_with_a_new_id_and_an_independent_copy() {
    let p = profile();
    let mut d = duplicate_profile(&p, "UART copy");
    assert_ne!(d.id, p.id);
    assert_eq!(d.name, "UART copy");
    d.services[0].characteristics[0].properties.push(Read);
    assert!(!p.services[0].characteristics[0].properties.contains(&Read));
}

// ── beacon helpers ──

#[test]
fn parses_company_ids_as_hex() {
    assert_eq!(parse_company_id("004C"), Some(0x4c));
    assert_eq!(parse_company_id(" 0xffff "), Some(0xffff));
    assert_eq!(parse_company_id(""), None);
    assert_eq!(parse_company_id("12345"), None);
    assert_eq!(parse_company_id("xyz"), None);
    assert_eq!(format_company_id(0x4c), "004C");
}

#[test]
fn validates_beacon_input() {
    assert_eq!(validate_beacon("004C", "0215"), vec![]);
    let got = validate_beacon("zz", "0");
    assert_eq!(
        got.iter()
            .map(|i| (i.path.as_str(), i.code.as_str(), i.severity))
            .collect::<Vec<_>>(),
        vec![
            ("companyId", "companyInvalid", Severity::Error),
            ("data", "hexOdd", Severity::Error),
        ]
    );
    let long = validate_beacon("004C", &"00".repeat(30));
    assert_eq!(long.len(), 1);
    assert_eq!(
        (long[0].code.as_str(), long[0].severity),
        ("dataLong", Severity::Warn)
    );
    assert_eq!(
        long[0].params,
        vec![("bytes".into(), "30".into()), ("limit".into(), "24".into())]
    );
    let too_long = validate_beacon("004C", &"00".repeat(300));
    assert_eq!(
        (too_long[0].code.as_str(), too_long[0].severity),
        ("dataTooLong", Severity::Error)
    );
}

#[test]
fn builds_a_beacon_config_only_from_valid_text() {
    assert_eq!(
        to_beacon_config("004c", "0a 0b"),
        Some(BeaconConfig {
            company_id: 0x4c,
            data: "0A0B".into()
        })
    );
    assert_eq!(to_beacon_config("nope", "0A"), None);
    assert_eq!(to_beacon_config("004c", "0"), None);
}

fn ib(uuid: &str, major: f64, minor: f64, power: f64) -> IBeaconInput {
    IBeaconInput {
        uuid: uuid.into(),
        major: Some(major),
        minor: Some(minor),
        measured_power: Some(power),
    }
}

const IB_UUID: &str = "E2C56DB5-DFFB-48D2-B060-D0F5A71096E0";

#[test]
fn builds_ibeacon_manufacturer_data() {
    assert_eq!(
        build_ibeacon_data(&ib(IB_UUID, 1.0, 2.0, -59.0)),
        Ok((
            0x4c,
            "0215E2C56DB5DFFB48D2B060D0F5A71096E000010002C5".to_owned()
        ))
    );
}

#[test]
fn rejects_bad_ibeacon_fields() {
    assert_eq!(
        build_ibeacon_data(&ib("180f", 1.0, 2.0, -59.0)),
        Err(IBeaconError::Uuid)
    );
    assert_eq!(
        build_ibeacon_data(&ib(IB_UUID, 70000.0, 2.0, -59.0)),
        Err(IBeaconError::Major)
    );
    assert_eq!(
        build_ibeacon_data(&ib(IB_UUID, 1.0, -1.0, -59.0)),
        Err(IBeaconError::Minor)
    );
    assert_eq!(
        build_ibeacon_data(&ib(IB_UUID, 1.0, 2.0, 200.0)),
        Err(IBeaconError::Power)
    );
    // Empty number fields (NaN).
    let mut empty = ib(IB_UUID, 1.0, 2.0, -59.0);
    empty.major = None;
    assert_eq!(build_ibeacon_data(&empty), Err(IBeaconError::Major));
}

// ── hexIssueCode ──

#[test]
fn classifies_hex_problems() {
    assert_eq!(hex_issue_code(""), None);
    assert_eq!(hex_issue_code("0a 1b"), None);
    assert_eq!(hex_issue_code("0"), Some("hexOdd"));
    assert_eq!(hex_issue_code("xx"), Some("hexInvalid"));
}

// ── Rust-side additions ──

#[test]
fn converts_drafts_to_the_contract() {
    let p = normalize_profile(&profile());
    let c = to_profile(&p).expect("valid");
    assert_eq!(c.responders[0].delay_ms, 10);
    assert_eq!(ProfileDraft::from(&c), p);
    let mut bad = p.clone();
    bad.responders[0].delay_ms = 1.5;
    assert!(to_profile(&bad).is_err());
}

#[test]
fn new_responder_picks_writable_and_notifiable() {
    let r = new_responder(&profile());
    assert_eq!(r.on_write_char, RX);
    assert_eq!(r.notify_char, TX);
    assert_eq!(r.response, ResponderResponse::Echo);
    let none = new_responder(&ProfileDraft {
        services: vec![],
        ..profile()
    });
    assert!(none.on_write_char.is_empty() && none.notify_char.is_empty());
}
