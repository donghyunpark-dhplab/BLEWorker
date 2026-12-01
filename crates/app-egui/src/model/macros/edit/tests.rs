//! Tests of the macro editing model.

use super::*;

const CHAR: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e";

fn write(uuid: &str, value: &str, with_response: bool) -> StepDraft {
    StepDraft::Write {
        char_uuid: uuid.into(),
        value: value.into(),
        with_response,
    }
}

fn macro_with(steps: Vec<StepDraft>) -> MacroDraft {
    MacroDraft {
        id: "m1".into(),
        name: "Echo test".into(),
        description: String::new(),
        repeat: 3.0,
        stop_on_error: false,
        steps,
    }
}

fn macro_() -> MacroDraft {
    macro_with(vec![
        StepDraft::Connect,
        StepDraft::Discover,
        StepDraft::Subscribe {
            char_uuid: CHAR.into(),
            mode: SubscribeMode::Notify,
        },
        write(CHAR, "0102", true),
        StepDraft::WaitNotify {
            char_uuid: CHAR.into(),
            pattern: Some("01??*".into()),
            timeout_ms: 2000.0,
        },
        StepDraft::Read {
            char_uuid: CHAR.into(),
            expect: None,
        },
        StepDraft::Delay { ms: 100.0 },
        StepDraft::Comment {
            text: "done".into(),
        },
        StepDraft::Disconnect,
    ])
}

fn codes(m: &MacroDraft) -> Vec<String> {
    validate_macro(m).iter().map(Issue::summary).collect()
}

fn has(list: &[String], items: &[&str]) {
    for i in items {
        assert!(list.iter().any(|c| c == i), "missing {i} in {list:?}");
    }
}

#[test]
fn accepts_a_valid_macro_and_fresh_defaults() {
    assert_eq!(validate_macro(&macro_()), vec![]);
    assert_eq!(codes(&new_macro("x")), ["warn:steps:noSteps"]);
}

#[test]
fn validates_macro_level_fields() {
    let m = MacroDraft {
        name: " ".into(),
        repeat: 0.0,
        ..macro_()
    };
    has(
        &codes(&m),
        &["error:name:nameEmpty", "error:repeat:repeatInvalid"],
    );
    for bad in [1.5, 2_000_000.0, f64::NAN, -1.0] {
        let m = MacroDraft {
            repeat: bad,
            ..macro_()
        };
        has(&codes(&m), &["error:repeat:repeatInvalid"]);
    }
}

#[test]
fn validates_per_step_fields() {
    let m = macro_with(vec![
        write("", "0", false),
        write("xyz", "", true),
        StepDraft::Read {
            char_uuid: CHAR.into(),
            expect: Some("0?".into()),
        },
        StepDraft::WaitNotify {
            char_uuid: "180f".into(),
            pattern: Some("0102*3".into()),
            timeout_ms: 0.0,
        },
        StepDraft::Delay { ms: -5.0 },
        StepDraft::Subscribe {
            char_uuid: "bad".into(),
            mode: SubscribeMode::Indicate,
        },
    ]);
    has(
        &codes(&m),
        &[
            "error:steps.0.charUuid:uuidEmpty",
            "error:steps.0.value:hexOdd",
            "error:steps.1.charUuid:uuidInvalid",
            "warn:steps.1.value:valueEmpty",
            "error:steps.2.expect:pattern.unpairedWildcard",
            "error:steps.3.match:pattern.starNotAtEnd",
            "error:steps.3.timeoutMs:timeoutInvalid",
            "error:steps.4.ms:delayInvalid",
            "error:steps.5.charUuid:uuidInvalid",
        ],
    );
}

#[test]
fn warns_when_there_is_nothing_to_run() {
    let m = macro_with(vec![StepDraft::Comment { text: "x".into() }]);
    assert_eq!(codes(&m), ["warn:steps:noSteps"]);
}

#[test]
fn normalize_canonicalizes_uuids_hex_and_patterns() {
    let m = MacroDraft {
        name: " T ".into(),
        ..macro_with(vec![
            write("2A19", "0a 0b", false),
            StepDraft::Read {
                char_uuid: CHAR.to_uppercase(),
                expect: Some(" 0A ?? * ".into()),
            },
            StepDraft::WaitNotify {
                char_uuid: CHAR.into(),
                pattern: Some("  ".into()),
                timeout_ms: 10.0,
            },
        ])
    };
    let n = normalize_macro(&m);
    assert_eq!(n.name, "T");
    assert_eq!(
        n.steps[0],
        write("00002a19-0000-1000-8000-00805f9b34fb", "0A0B", false)
    );
    assert_eq!(
        n.steps[1],
        StepDraft::Read {
            char_uuid: CHAR.into(),
            expect: Some("0A??*".into())
        }
    );
    assert!(matches!(
        &n.steps[2],
        StepDraft::WaitNotify { pattern: None, .. }
    ));
}

#[test]
fn keeps_the_characteristic_when_changing_between_char_bound_step_types() {
    let w = new_step(StepType::Write, CHAR);
    assert_eq!(
        change_step_type(&w, StepType::Read),
        StepDraft::Read {
            char_uuid: CHAR.into(),
            expect: None
        }
    );
    assert_eq!(
        change_step_type(&w, StepType::Delay),
        StepDraft::Delay { ms: 1000.0 }
    );
    match change_step_type(&new_step(StepType::Delay, ""), StepType::WaitNotify) {
        StepDraft::WaitNotify { char_uuid, .. } => assert_eq!(char_uuid, ""),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        change_step_type(&w, StepType::Write),
        w,
        "same type: unchanged"
    );
}

#[test]
fn moves_items_and_duplicates_macros_independently() {
    assert_eq!(move_item(&[1, 2, 3, 4], 0, 2), [2, 3, 1, 4]);
    assert_eq!(move_item(&[1, 2, 3], 2, -5), [3, 1, 2]);
    assert_eq!(move_item(&[1, 2], 9, 0), [1, 2]);
    let m = macro_();
    let mut d = duplicate_macro(&m, "copy");
    d.steps.pop();
    assert_ne!(d.id, m.id);
    assert_eq!(d.name, "copy");
    assert_eq!(m.steps.len(), 9);
}

#[test]
fn round_trips_through_the_exported_envelope() {
    let def = to_macro_def(&macro_()).expect("valid");
    let text = serialize_macros(std::slice::from_ref(&def)).expect("serializes");
    let doc: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(doc["schemaVersion"], 1);
    assert_eq!(doc["kind"], "bleworker.macros");
    assert_eq!(doc["macros"][0]["id"], "m1");
    let r = parse_macros_import(&text).expect("imports");
    assert_eq!(r.accepted, vec![def]);
    assert_eq!(r.rejected, vec![]);
}

#[test]
fn accepts_a_bare_array_and_a_single_macro_object() {
    let def = serde_json::to_value(to_macro_def(&macro_()).expect("valid")).expect("json");
    let one = parse_macros_import(&def.to_string()).expect("single object");
    assert_eq!(one.accepted.len(), 1);
    assert_eq!(one.accepted[0].id, "m1");
    let arr = parse_macros_import(&json!([def]).to_string()).expect("array");
    assert_eq!(arr.accepted[0].id, "m1");
}

#[test]
fn rejects_non_json_newer_schemas_and_wrong_shapes() {
    assert_eq!(parse_macros_import("{nope"), Err(MacroImportError::NotJson));
    let e = parse_macros_import(r#"{"schemaVersion":99,"macros":[]}"#).expect_err("version");
    assert_eq!(e, MacroImportError::UnsupportedVersion(99));
    assert_eq!(e.version(), 99);
    assert_eq!(parse_macros_import("42"), Err(MacroImportError::WrongShape));
    assert_eq!(
        parse_macros_import(r#"{"hello":1}"#),
        Err(MacroImportError::WrongShape)
    );
}

#[test]
fn rejects_invalid_macros_individually_and_reports_why() {
    let good = serde_json::to_value(to_macro_def(&macro_()).expect("valid")).expect("json");
    let doc = json!({
        "schemaVersion": 1,
        "macros": [
            good,
            { "id": "bad1", "name": "no steps array" },
            { "id": "bad2", "name": "bad step", "steps": [
                { "type": "teleport" },
                { "type": "write", "charUuid": CHAR, "value": "ZZ", "withResponse": true },
            ] },
            { "id": "bad3", "name": "bad repeat", "repeat": 0, "steps": [] },
            { "id": "bad4", "name": "wrong field type", "steps": [{ "type": "delay", "ms": "soon" }] },
            "text",
        ],
    });
    let r = parse_macros_import(&doc.to_string()).expect("imports");
    let ids: Vec<_> = r.accepted.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["m1"]);
    let idx: Vec<_> = r.rejected.iter().map(|x| x.index).collect();
    assert_eq!(idx, [1, 2, 3, 4, 5]);
    let by = |i: usize| -> Vec<String> {
        r.rejected
            .iter()
            .find(|x| x.index == i)
            .expect("rejected")
            .issues
            .iter()
            .map(|i| format!("{}:{}", i.path, i.code))
            .collect()
    };
    assert_eq!(by(1), ["steps:stepsNotArray"]);
    has(&by(2), &["steps.0:stepTypeUnknown"]);
    has(&by(3), &["repeat:repeatInvalid"]);
    has(&by(4), &["steps.0.ms:fieldType"]);
    assert_eq!(by(5), [":notObject"]);
    assert_eq!(r.rejected[1].name, "bad step");
}

#[test]
fn fills_defaults_for_optional_fields_and_normalizes_accepted_macros() {
    let doc = json!([{ "name": "Min", "steps": [
        { "type": "write", "charUuid": "FFF1", "value": "0a", "withResponse": true },
    ] }]);
    let r = parse_macros_import(&doc.to_string()).expect("imports");
    let m = &r.accepted[0];
    assert_eq!(m.id.len(), 36);
    assert!(m.id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'));
    assert_eq!(
        (m.description.as_str(), m.repeat, m.stop_on_error),
        ("", 1, true)
    );
    assert_eq!(
        m.steps[0],
        MacroStep::Write {
            char_uuid: "0000fff1-0000-1000-8000-00805f9b34fb".into(),
            value: "0A".into(),
            with_response: true
        }
    );
}

#[test]
fn assigns_fresh_ids_on_collisions_unless_overwriting() {
    let def = |id: &str| MacroDef {
        id: id.into(),
        ..to_macro_def(&macro_()).expect("valid")
    };
    let existing: HashSet<String> = HashSet::from(["a".to_owned()]);
    let keep = assign_import_ids(vec![def("a"), def("b"), def("a")], &existing, false);
    assert_eq!(keep[1].id, "b");
    assert_ne!(keep[0].id, "a");
    let unique: HashSet<_> = keep.iter().map(|m| m.id.clone()).collect();
    assert_eq!(unique.len(), 3);
    let over = assign_import_ids(vec![def("a"), def("b"), def("a")], &existing, true);
    assert_eq!(over[0].id, "a");
    assert_ne!(over[2].id, "a");
}

#[test]
fn normalizes_common_address_spellings() {
    assert_eq!(
        normalize_address("aa:bb:cc:dd:ee:ff").as_deref(),
        Some("AA:BB:CC:DD:EE:FF")
    );
    assert_eq!(
        normalize_address(" AA-BB-CC-DD-EE-FF ").as_deref(),
        Some("AA:BB:CC:DD:EE:FF")
    );
    assert_eq!(
        normalize_address("aabbccddeeff").as_deref(),
        Some("AA:BB:CC:DD:EE:FF")
    );
    assert_eq!(normalize_address("AA:BB:CC:DD:EE"), None);
    assert_eq!(normalize_address("GG:BB:CC:DD:EE:FF"), None);
}

#[test]
fn converting_an_invalid_draft_fails_instead_of_truncating() {
    let m = MacroDraft {
        repeat: 0.0,
        ..macro_()
    };
    assert!(to_macro_def(&m).is_err());
    let m = macro_with(vec![StepDraft::Delay { ms: -1.0 }]);
    assert!(to_macro_def(&m).is_err());
    let back = MacroDraft::from(&to_macro_def(&macro_()).expect("valid"));
    assert_eq!(back, normalize_macro(&macro_()));
}
