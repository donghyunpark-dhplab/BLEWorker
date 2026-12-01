//! Tests of the definitions editing model.

use std::collections::BTreeMap;

use super::*;

const CHAR: &str = "00002a1c-0000-1000-8000-00805f9b34fb";

fn enum_map(pairs: &[(&str, &str)]) -> Option<BTreeMap<String, String>> {
    Some(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    )
}

fn field(name: &str, t: FieldType) -> FieldDraft {
    FieldDraft {
        name: name.into(),
        field_type: t,
        ..new_field("")
    }
}

fn parser() -> ParserDraft {
    ParserDraft {
        id: "p1".into(),
        name: "Temperature".into(),
        char_uuid: CHAR.into(),
        ops: vec![LogOp::Read, LogOp::Notify],
        endian: Endian::Le,
        fields: vec![
            FieldDraft {
                enum_map: enum_map(&[("0", "Celsius"), ("1", "Fahrenheit")]),
                ..field("flags", FieldType::U8)
            },
            FieldDraft {
                scale: Some(0.01),
                unit: Some("C".into()),
                ..field("temp", FieldType::I16)
            },
            FieldDraft {
                length: Some(1.0),
                ..field("pad", FieldType::Skip)
            },
            field("label", FieldType::Utf8),
        ],
    }
}

fn defs() -> DefsDraft {
    DefsDraft {
        uuid_names: vec![UuidNameDraft {
            uuid: "fff0".into(),
            name: "Vendor service".into(),
            kind: UuidKind::Service,
        }],
        parsers: vec![parser()],
    }
}

fn codes(d: &DefsDraft) -> Vec<String> {
    validate_defs(d).iter().map(Issue::summary).collect()
}

fn field_codes(f: &FieldDraft) -> Vec<String> {
    validate_field(f, "f").iter().map(Issue::summary).collect()
}

fn has(list: &[String], items: &[&str]) {
    for i in items {
        assert!(list.iter().any(|c| c == i), "missing {i} in {list:?}");
    }
}

#[test]
fn accepts_valid_definitions_and_a_fresh_parser() {
    assert_eq!(validate_defs(&defs()), vec![]);
    let p = new_parser("x", CHAR);
    assert_eq!(
        validate_defs(&DefsDraft {
            uuid_names: vec![],
            parsers: vec![p]
        }),
        vec![]
    );
}

#[test]
fn validates_uuid_name_rows_and_warns_on_duplicates() {
    let mut d = defs();
    let n = |uuid: &str, name: &str, kind| UuidNameDraft {
        uuid: uuid.into(),
        name: name.into(),
        kind,
    };
    d.uuid_names = vec![
        n("", "a", UuidKind::Service),
        n("zz", " ", UuidKind::Service),
        n("FFF0", "dup", UuidKind::Service),
        n("fff0", "dup2", UuidKind::Service),
        n("fff0", "other kind", UuidKind::Characteristic),
    ];
    assert_eq!(
        codes(&d),
        [
            "error:uuidNames.0.uuid:uuidEmpty",
            "error:uuidNames.1.uuid:uuidInvalid",
            "error:uuidNames.1.name:nameEmpty",
            "warn:uuidNames.3.uuid:uuidNameDuplicate",
        ]
    );
}

#[test]
fn validates_parser_fields() {
    let mut d = defs();
    d.parsers[0].name = String::new();
    d.parsers[0].char_uuid = "12".into();
    d.parsers[0].fields = vec![
        field("", FieldType::U8),
        FieldDraft {
            at: Some(-1.0),
            mask: Some(1.5),
            shift: Some(64.0),
            scale: Some(f64::NAN),
            ..field("a", FieldType::U8)
        },
        FieldDraft {
            length: Some(2.0),
            enum_map: enum_map(&[("x", "bad")]),
            ..field("b", FieldType::U16)
        },
        FieldDraft {
            scale: Some(2.0),
            mask: Some(3.0),
            enum_map: enum_map(&[("1", "a")]),
            ..field("c", FieldType::Utf8)
        },
        FieldDraft {
            length: Some(100_000.0),
            ..field("d", FieldType::Hex)
        },
    ];
    has(
        &codes(&d),
        &[
            "error:parsers.0.name:nameEmpty",
            "error:parsers.0.charUuid:uuidInvalid",
            "error:parsers.0.fields.0.name:fieldNameEmpty",
            "error:parsers.0.fields.1.at:atInvalid",
            "error:parsers.0.fields.1.mask:maskInvalid",
            "error:parsers.0.fields.1.shift:shiftInvalid",
            "error:parsers.0.fields.1.scale:scaleInvalid",
            "warn:parsers.0.fields.2.length:lengthIgnored",
            "error:parsers.0.fields.2.enumMap:enumKeyInvalid",
            "warn:parsers.0.fields.3.scale:scaleIgnored",
            "warn:parsers.0.fields.3.mask:maskIgnored",
            "warn:parsers.0.fields.3.enumMap:enumIgnored",
            "error:parsers.0.fields.4.length:lengthInvalid",
        ],
    );
}

#[test]
fn limits_mask_and_shift_to_their_ranges() {
    let two53 = 9_007_199_254_740_992.0_f64;
    let max_safe = 9_007_199_254_740_991.0_f64;
    // Boundaries are accepted.
    let mk = |t, mask, shift| FieldDraft {
        mask,
        shift,
        ..field("a", t)
    };
    assert!(field_codes(&mk(FieldType::U64, Some(max_safe), Some(63.0))).is_empty());
    assert!(field_codes(&mk(FieldType::I64, Some(max_safe), Some(0.0))).is_empty());
    assert!(field_codes(&mk(FieldType::U8, Some(0.0), None)).is_empty());
    // Not a safe integer: 2^53 itself, the rounded 2^64-1 a typed "0xFFFFFFFFFFFFFFFF"
    // becomes, 0xFFFFFFFF00000000.
    for mask in [
        two53,
        18_446_744_073_709_551_615.0,
        18_446_744_073_709_552_000.0,
        4_294_967_295.0 * 4_294_967_296.0,
        -1.0,
        0.5,
        f64::NAN,
    ] {
        assert_eq!(
            field_codes(&mk(FieldType::U64, Some(mask), None)),
            ["error:f.mask:maskInvalid"],
            "{mask}"
        );
        // The range is part of the document format, so it is an error on every type.
        assert_eq!(
            field_codes(&mk(FieldType::Utf8, Some(mask), None)),
            ["error:f.mask:maskInvalid"],
            "{mask}"
        );
    }
    for shift in [64.0, 99.0, -1.0, 1.5, 2f64.powi(60)] {
        assert_eq!(
            field_codes(&mk(FieldType::U64, None, Some(shift))),
            ["error:f.shift:shiftInvalid"],
            "{shift}"
        );
        assert_eq!(
            field_codes(&mk(FieldType::Hex, None, Some(shift))),
            ["error:f.shift:shiftInvalid"],
            "{shift}"
        );
    }
    // In range but not smaller than the integer's width (the backend rejects it too).
    let too_large = validate_field(&mk(FieldType::U16, None, Some(16.0)), "f");
    assert_eq!(too_large.len(), 1);
    assert_eq!(too_large[0].summary(), "error:f.shift:shiftTooLarge");
    assert_eq!(
        too_large[0].params,
        vec![("bits".to_owned(), "16".to_owned())]
    );
    assert!(field_codes(&mk(FieldType::U16, None, Some(15.0))).is_empty());
    // In range on a non-integer type: only the "ignored" warning.
    assert_eq!(
        field_codes(&mk(FieldType::Utf8, Some(255.0), Some(40.0))),
        ["warn:f.mask:maskIgnored", "warn:f.shift:maskIgnored"]
    );

    let mut d = defs();
    d.parsers[0].fields[0].mask = Some(2f64.powi(64));
    assert_eq!(
        crate::model::editor::issues::error_count(&validate_defs(&d)),
        1
    );
}

/// The preview runs on unvalidated drafts: out-of-range values must never panic or error.
#[test]
fn preview_decoder_never_fails_on_out_of_range_mask_and_shift() {
    let bytes = [0xff_u8; 8];
    for mask in [
        2f64.powi(64),
        18_446_744_073_709_552_000.0,
        -1.0,
        -(2f64.powi(60)),
        1e300,
        0.5,
        f64::MAX,
    ] {
        for shift in [0.0, 64.0, 1e300, -3.0, 2.5, f64::MAX] {
            for t in [FieldType::U8, FieldType::I8, FieldType::U64, FieldType::I64] {
                let mut p = parser();
                p.fields = vec![FieldDraft {
                    mask: Some(mask),
                    shift: Some(shift),
                    ..field("a", t)
                }];
                let r = preview_decode(&p, &bytes);
                assert!(r[0].error.is_none(), "{t:?} mask {mask} shift {shift}");
            }
        }
    }
    // A shift of 64 or more yields 0 in the backend; the preview leaves it out as invalid.
    let mut p = parser();
    p.fields = vec![FieldDraft {
        shift: Some(63.0),
        ..field("a", FieldType::U64)
    }];
    assert_eq!(preview_decode(&p, &bytes)[0].value, "1");
}

#[test]
fn skip_fields_need_no_name_and_empty_parsers_warn() {
    assert_eq!(
        validate_field(
            &FieldDraft {
                length: Some(2.0),
                ..field("", FieldType::Skip)
            },
            "f"
        ),
        vec![]
    );
    let mut d = defs();
    d.parsers[0].fields = vec![];
    assert_eq!(codes(&d), ["warn:parsers.0.fields:noFields"]);
}

#[test]
fn warns_when_an_earlier_parser_already_covers_all_ops() {
    let with = |id: &str, name: &str, ops: Vec<LogOp>| ParserDraft {
        id: id.into(),
        name: name.into(),
        ops,
        ..parser()
    };
    let mut d = defs();
    d.parsers = vec![
        with("a", "Temperature", vec![]),
        with("b", "B", vec![LogOp::Notify]),
        with("a", "C", vec![LogOp::Read, LogOp::Notify]),
    ];
    has(
        &codes(&d),
        &[
            "warn:parsers.1.charUuid:parserShadowed",
            "warn:parsers.2.charUuid:parserShadowed",
            "error:parsers.2.name:idDuplicate",
        ],
    );
    d.parsers = vec![
        with("a", "Temperature", vec![LogOp::Write]),
        with("b", "B", vec![LogOp::Notify]),
    ];
    assert_eq!(validate_defs(&d), vec![]);
}

#[test]
fn normalize_canonicalizes_uuids_trims_names_and_omits_unset_fields() {
    let mut d = defs();
    d.uuid_names[0].name = " Vendor ".into();
    d.parsers[0].fields = vec![FieldDraft {
        unit: Some(" ".into()),
        enum_map: Some(BTreeMap::new()),
        ..field(" x ", FieldType::U8)
    }];
    d.parsers[0].char_uuid = "2A1C".into();
    d.parsers[0].ops = vec![LogOp::Notify, LogOp::Read];
    let n = normalize_defs(&d);
    assert_eq!(
        n.uuid_names[0],
        UuidNameDraft {
            uuid: "0000fff0-0000-1000-8000-00805f9b34fb".into(),
            name: "Vendor".into(),
            kind: UuidKind::Service
        }
    );
    assert_eq!(n.parsers[0].char_uuid, CHAR);
    assert_eq!(n.parsers[0].ops, [LogOp::Read, LogOp::Notify]);
    assert_eq!(n.parsers[0].fields[0], field("x", FieldType::U8));
}

#[test]
fn merge_replaces_matching_entries_and_appends_new_ones() {
    let base = defs();
    let incoming = DefsDraft {
        uuid_names: vec![
            UuidNameDraft {
                uuid: "0000fff0-0000-1000-8000-00805f9b34fb".into(),
                name: "Renamed".into(),
                kind: UuidKind::Service,
            },
            UuidNameDraft {
                uuid: "0000fff1-0000-1000-8000-00805f9b34fb".into(),
                name: "New".into(),
                kind: UuidKind::Characteristic,
            },
        ],
        parsers: vec![
            ParserDraft {
                name: "Updated".into(),
                ..parser()
            },
            ParserDraft {
                id: "p2".into(),
                name: "Second".into(),
                ..parser()
            },
        ],
    };
    let merged = merge_defs(&base, &incoming, MergeMode::Merge);
    let names: Vec<_> = merged.uuid_names.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["Renamed", "New"]);
    let parsers: Vec<_> = merged.parsers.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(parsers, ["Updated", "Second"]);
    let empty = DefsDraft::default();
    assert_eq!(merge_defs(&base, &empty, MergeMode::Merge), base);
    assert_eq!(merge_defs(&base, &empty, MergeMode::Replace), empty);
}

#[test]
fn round_trips_through_the_exported_envelope() {
    let text = serialize_defs(&defs());
    assert!(text.ends_with("}\n"));
    let doc: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(doc["schemaVersion"], 1);
    assert_eq!(doc["kind"], "bleworker.definitions");
    assert_eq!(doc["definitions"]["parsers"][0]["id"], "p1");
    // Unset optional fields are omitted, not null.
    assert!(
        doc["definitions"]["parsers"][0]["fields"][0]
            .get("at")
            .is_none()
    );
    let r = parse_defs_import(&text).expect("imports");
    assert_eq!(r.rejected, vec![]);
    assert_eq!(r.defs, normalize_defs(&defs()));
    // The typed contract value survives the same trip.
    let typed = to_definitions(&defs()).expect("valid");
    assert_eq!(DefsDraft::from(&typed), normalize_defs(&defs()));
}

#[test]
fn accepts_a_bare_definitions_object() {
    let typed = to_definitions(&defs()).expect("valid");
    let text = serde_json::to_string(&typed).expect("json");
    let r = parse_defs_import(&text).expect("bare object imports");
    assert_eq!(r.defs.parsers.len(), 1);
    assert_eq!(r.rejected, vec![]);
}

#[test]
fn rejects_bad_documents() {
    assert_eq!(parse_defs_import("nope"), Err(DefsImportError::NotJson));
    assert!(matches!(
        parse_defs_import(r#"{"schemaVersion":2,"definitions":{}}"#),
        Err(DefsImportError::UnsupportedVersion(2))
    ));
    assert_eq!(parse_defs_import("[1,2]"), Err(DefsImportError::WrongShape));
    assert_eq!(
        parse_defs_import(r#"{"foo":1}"#),
        Err(DefsImportError::WrongShape)
    );
}

#[test]
fn rejects_invalid_entries_individually_and_keeps_the_valid_ones() {
    let typed = serde_json::to_value(to_definitions(&defs()).expect("valid")).expect("json");
    let good_parser = typed["parsers"][0].clone();
    let doc = json!({
        "uuidNames": [
            { "uuid": "fff0", "name": "ok", "kind": "service" },
            { "uuid": "fff1", "name": "bad kind", "kind": "nope" },
            { "uuid": "zz", "name": "bad uuid", "kind": "service" },
            7,
        ],
        "parsers": [
            good_parser,
            { "id": "x", "name": "no fields", "charUuid": CHAR },
            { "id": "y", "name": "bad type", "charUuid": CHAR, "fields": [{ "name": "a", "type": "u7" }] },
            { "id": "z", "name": "bad enum", "charUuid": CHAR, "fields": [{ "name": "a", "type": "u8", "enumMap": { "q": "x" } }] },
        ],
    });
    let r = parse_defs_import(&doc.to_string()).expect("imports");
    let names: Vec<_> = r.defs.uuid_names.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["ok"]);
    let ids: Vec<_> = r.defs.parsers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["p1"]);
    let rej: Vec<_> = r
        .rejected
        .iter()
        .map(|x| format!("{:?}:{}", x.kind, x.index))
        .collect();
    assert_eq!(
        rej,
        [
            "UuidName:1",
            "UuidName:2",
            "UuidName:3",
            "Parser:1",
            "Parser:2",
            "Parser:3"
        ]
    );
    let reason = |kind, index| -> Vec<String> {
        r.rejected
            .iter()
            .find(|x| x.kind == kind && x.index == index)
            .expect("rejected entry")
            .issues
            .iter()
            .map(|i| i.code.clone())
            .collect()
    };
    assert!(reason(RejectedKind::UuidName, 1).contains(&"unknownKind".to_owned()));
    assert!(reason(RejectedKind::UuidName, 2).contains(&"uuidInvalid".to_owned()));
    assert!(reason(RejectedKind::Parser, 2).contains(&"unknownFieldType".to_owned()));
    assert!(reason(RejectedKind::Parser, 3).contains(&"enumKeyInvalid".to_owned()));
}

#[test]
fn rejects_parsers_whose_mask_or_shift_is_out_of_range() {
    let with_field = |id: &str, extra: &str| {
        format!(
            r#"{{"id":"{id}","name":"{id}","charUuid":"{CHAR}","ops":[],"endian":"le","fields":[{{"name":"a","type":"u64"{extra}}}]}}"#
        )
    };
    // Raw JSON text: 18446744073709551615 (2^64-1) is parsed as a number that is no longer an
    // exact integer below 2^53.
    let parsers = [
        with_field("max", r#","mask":9007199254740991,"shift":63"#),
        with_field("big", r#","mask":18446744073709551615"#),
        with_field("over", r#","mask":9007199254740992"#),
        with_field("neg", r#","mask":-1"#),
        with_field("shift", r#","shift":64"#),
        with_field("textutf8", r#","mask":"0xFF""#),
    ]
    .join(",");
    let text = format!(r#"{{"uuidNames":[],"parsers":[{parsers}]}}"#);
    let r = parse_defs_import(&text).expect("imports");
    let ids: Vec<_> = r.defs.parsers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["max"]);
    assert_eq!(
        r.defs.parsers[0].fields[0].mask,
        Some(9_007_199_254_740_991.0)
    );
    assert_eq!(r.defs.parsers[0].fields[0].shift, Some(63.0));
    let reason = |index: usize| -> Vec<String> {
        r.rejected
            .iter()
            .find(|x| x.index == index)
            .expect("rejected")
            .issues
            .iter()
            .map(|i| format!("{}:{}", i.path, i.code))
            .collect()
    };
    assert_eq!(reason(1), ["fields.0.mask:maskInvalid"]);
    assert_eq!(reason(2), ["fields.0.mask:maskInvalid"]);
    assert_eq!(reason(3), ["fields.0.mask:maskInvalid"]);
    assert_eq!(reason(4), ["fields.0.shift:shiftInvalid"]);
    assert_eq!(reason(5), ["fields.0.mask:fieldType"]);
}

#[test]
fn converting_an_invalid_draft_to_the_contract_fails_instead_of_truncating() {
    let mut d = defs();
    d.parsers[0].fields[0].mask = Some(-1.0);
    assert!(to_definitions(&d).is_err());
    d.parsers[0].fields[0].mask = None;
    d.parsers[0].fields[0].at = Some(70_000.0);
    assert!(to_definitions(&d).is_err());
}

#[test]
fn the_preview_decodes_with_the_shared_parser() {
    let p = parser();
    // flags=1 → "Fahrenheit"; temp = 0x0A0B (LE) i16 * 0.01 = 25.89; skip 1; label "hi\0".
    let out = preview_decode(&p, &[1, 0x0b, 0x0a, 0x00, b'h', b'i', 0]);
    let shown: Vec<_> = out
        .iter()
        .map(|f| (f.name.as_str(), f.value.as_str()))
        .collect();
    assert_eq!(
        shown,
        [("flags", "Fahrenheit"), ("temp", "25.71"), ("label", "hi")]
    );
}
