//! User definitions (`Definitions`: UUID names + parsers).
//!
//! [`DefsModel`] is the loaded copy (read at start-up with `defs_get`, replaced after every
//! successful `defs_set`). It is also published process-wide, so name lookups in views that do
//! not carry the model around — scanner rows, log table, GATT tree — are one function call:
//!
//! * [`uuid_display_name`]: user definition > curated alias > SIG table > `None` (the caller
//!   shows the raw UUID), in the order defined in ARCHITECTURE §5.
//! * [`decode_value`]: a characteristic value decoded with the user's parser for that UUID
//!   (selection and decoding are ble-core's `parser`, shared with the log).
//!
//! The editing model (drafts, validation, import/export) is in [`edit`].

pub mod edit;

use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use ble_core::parser;
use ble_core::types::{DecodedField, Definitions, LogOp, UuidKind, UuidName};
use parking_lot::RwLock;

use crate::names::{GattNameKind, builtin_uuid_name};

static CURRENT: LazyLock<RwLock<Arc<Definitions>>> =
    LazyLock::new(|| RwLock::new(Arc::new(Definitions::default())));

/// The definitions currently in effect (empty until loaded).
#[cfg(test)]
pub fn current() -> Arc<Definitions> {
    CURRENT.read().clone()
}

fn publish(defs: Arc<Definitions>) {
    *CURRENT.write() = defs;
}

fn kind_of(kind: GattNameKind) -> UuidKind {
    match kind {
        GattNameKind::Service => UuidKind::Service,
        GattNameKind::Characteristic => UuidKind::Characteristic,
        GattNameKind::Descriptor => UuidKind::Descriptor,
    }
}

/// Name for `uuid` from `user` names only: the first entry with that UUID (case-insensitive,
/// same text) and, when `kind` is given, that kind.
pub fn user_uuid_name<'a>(
    user: &'a [UuidName],
    uuid: &str,
    kind: Option<GattNameKind>,
) -> Option<&'a str> {
    let want = kind.map(kind_of);
    user.iter()
        .find(|n| n.uuid.eq_ignore_ascii_case(uuid) && want.is_none_or(|k| n.kind == k))
        .map(|n| n.name.as_str())
}

/// [`uuid_display_name`] against an explicit list of user names.
pub fn uuid_display_name_in(
    user: &[UuidName],
    uuid: &str,
    kind: Option<GattNameKind>,
) -> Option<Cow<'static, str>> {
    match user_uuid_name(user, uuid, kind) {
        Some(n) => Some(Cow::Owned(n.to_owned())),
        None => builtin_uuid_name(uuid, kind).map(Cow::Borrowed),
    }
}

/// Display name of a UUID: user definition > curated alias > SIG table > `None`.
pub fn uuid_display_name(uuid: &str, kind: Option<GattNameKind>) -> Option<Cow<'static, str>> {
    uuid_display_name_in(&CURRENT.read().uuid_names, uuid, kind)
}

/// Decodes `bytes` of characteristic `char_uuid` (read/write/notify `op`) with the first
/// matching parser of `defs`; `None` when no parser applies.
pub fn decode_value_in(
    defs: &Definitions,
    char_uuid: &str,
    op: LogOp,
    bytes: &[u8],
) -> Option<Vec<DecodedField>> {
    let def = parser::select(defs, char_uuid, op)?;
    Some(parser::decode(def, bytes))
}

/// [`decode_value_in`] with the current definitions.
pub fn decode_value(char_uuid: &str, op: LogOp, bytes: &[u8]) -> Option<Vec<DecodedField>> {
    decode_value_in(&CURRENT.read(), char_uuid, op, bytes)
}

/// Loaded definitions. Consumers fall back to built-in names while not loaded.
#[derive(Debug, Default)]
pub struct DefsModel {
    defs: Arc<Definitions>,
    loaded: bool,
}

impl DefsModel {
    pub fn shared(&self) -> Arc<Definitions> {
        self.defs.clone()
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// `defs_get` finished, or `defs_set` succeeded: these are now the definitions in effect.
    pub fn set(&mut self, defs: Definitions) {
        self.defs = Arc::new(defs);
        self.loaded = true;
        publish(self.defs.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::{Endian, FieldType, ParserDef, ParserField};

    fn name(uuid: &str, name: &str, kind: UuidKind) -> UuidName {
        UuidName {
            uuid: uuid.into(),
            name: name.into(),
            kind,
        }
    }

    const BATTERY: &str = "00002a19-0000-1000-8000-00805f9b34fb";
    const NUS_TX: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";

    #[test]
    fn user_name_beats_builtin_and_kind_filters() {
        // Needs the real SIG tables: skipped with the stubs of the public source release.
        if !crate::names::SIG_TABLES_INCLUDED {
            return;
        }
        let user = vec![
            name(BATTERY, "My battery", UuidKind::Characteristic),
            name(NUS_TX, "Mine", UuidKind::Service),
        ];
        let got = |u: &str, k| uuid_display_name_in(&user, u, k).map(|c| c.into_owned());
        assert_eq!(
            got(BATTERY, Some(GattNameKind::Characteristic)).as_deref(),
            Some("My battery")
        );
        // Case-insensitive.
        assert_eq!(
            got(&BATTERY.to_uppercase(), None).as_deref(),
            Some("My battery")
        );
        // The user entry is a characteristic name: a service lookup falls through to the
        // built-in tables (0x2A19 is no service → none).
        assert_eq!(got(BATTERY, Some(GattNameKind::Service)), None);
        // Without a user entry the built-in name is used.
        assert_eq!(
            got(
                "0000180f-0000-1000-8000-00805f9b34fb",
                Some(GattNameKind::Service)
            )
            .as_deref(),
            Some("Battery")
        );
        // The first matching entry wins.
        let dup = vec![
            name(BATTERY, "first", UuidKind::Characteristic),
            name(BATTERY, "second", UuidKind::Characteristic),
        ];
        assert_eq!(user_uuid_name(&dup, BATTERY, None), Some("first"));
        assert_eq!(uuid_display_name_in(&[], "not-a-uuid", None), None);
    }

    fn u8_parser(uuid: &str, ops: Vec<LogOp>) -> ParserDef {
        ParserDef {
            id: "p1".into(),
            name: "p".into(),
            char_uuid: uuid.into(),
            ops,
            endian: Endian::Le,
            fields: vec![ParserField {
                name: "level".into(),
                field_type: FieldType::U8,
                at: None,
                length: None,
                endian: None,
                mask: None,
                shift: None,
                scale: None,
                offset: None,
                unit: Some("%".into()),
                enum_map: None,
            }],
        }
    }

    #[test]
    fn decodes_with_the_matching_parser() {
        let defs = Definitions {
            uuid_names: vec![],
            parsers: vec![u8_parser("2a19", vec![LogOp::Notify])],
        };
        let f = decode_value_in(&defs, BATTERY, LogOp::Notify, &[87]).expect("parser applies");
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].name.as_str(), f[0].value.as_str()), ("level", "87"));
        assert_eq!(f[0].unit.as_deref(), Some("%"));
        assert!(
            decode_value_in(&defs, BATTERY, LogOp::Read, &[87]).is_none(),
            "op filter"
        );
        assert!(decode_value_in(&defs, NUS_TX, LogOp::Notify, &[1]).is_none());
        // Too short: the field reports the error, decoding does not fail.
        let f = decode_value_in(&defs, BATTERY, LogOp::Notify, &[]).expect("applies");
        assert!(f[0].error.is_some());
    }

    /// The only test touching the process-wide state; uses its own UUID so parallel tests of
    /// other modules are unaffected.
    #[test]
    fn model_publishes_what_it_loads() {
        const MINE: &str = "7a7a7a7a-0000-4000-8000-00000000d0d0";
        let mut m = DefsModel::default();
        assert!(!m.loaded());
        assert_eq!(uuid_display_name(MINE, None), None);
        m.set(Definitions {
            uuid_names: vec![name(MINE, "Published", UuidKind::Service)],
            parsers: vec![u8_parser(MINE, vec![])],
        });
        assert!(m.loaded());
        assert_eq!(
            uuid_display_name(MINE, Some(GattNameKind::Service)).as_deref(),
            Some("Published")
        );
        assert_eq!(current().parsers.len(), 1);
        assert!(decode_value(MINE, LogOp::Read, &[5]).is_some());
        m.set(Definitions::default());
        assert_eq!(uuid_display_name(MINE, None), None);
    }
}
