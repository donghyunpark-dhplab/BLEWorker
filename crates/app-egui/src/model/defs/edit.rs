//! Definitions editing model: factories, normalization,
//! validation, merge and JSON import/export.
//!
//! The editor works on [`DefsDraft`], a mirror of ble-core's `Definitions` whose numbers are
//! plain `f64`: a half-typed or out-of-range value (`-1`, `1.5`, a mask above
//! 2^53-1) can live in the draft and shows up as a validation issue instead of being impossible
//! to type. [`to_definitions`] converts a *validated* draft into the typed contract value.
//! Field decoding for the preview is ble-core's `parser::decode` ([`preview_decode`]).

use std::collections::BTreeMap;

use ble_core::parser;
use ble_core::types::{
    DecodedField, Definitions, Endian, FieldType, LogOp, ParserDef, ParserField, UuidKind, UuidName,
};
use serde_json::{Map, Value, json};

use crate::model::editor::issues::Issue;
use crate::model::editor::json::{
    EnvelopeError, SCHEMA_VERSION, as_finite, as_record, unwrap_envelope,
};
use crate::model::editor::uuid_input::{
    UuidInputError, new_id, normalize_uuid_input, parse_uuid_input, uuid_equals,
};

pub const FIELD_TYPES: [FieldType; 16] = [
    FieldType::U8,
    FieldType::I8,
    FieldType::U16,
    FieldType::I16,
    FieldType::U24,
    FieldType::I24,
    FieldType::U32,
    FieldType::I32,
    FieldType::U64,
    FieldType::I64,
    FieldType::F32,
    FieldType::F64,
    FieldType::Bool,
    FieldType::Utf8,
    FieldType::Hex,
    FieldType::Skip,
];

pub const UUID_KINDS: [UuidKind; 3] = [
    UuidKind::Service,
    UuidKind::Characteristic,
    UuidKind::Descriptor,
];

/// Ops that carry a value, i.e. the ones a parser can apply to (the `ops` filter choices).
pub const VALUE_OPS: [LogOp; 10] = [
    LogOp::Read,
    LogOp::Write,
    LogOp::WriteNoRsp,
    LogOp::Notify,
    LogOp::Indicate,
    LogOp::DescRead,
    LogOp::DescWrite,
    LogOp::ReadRequest,
    LogOp::WriteRequest,
    LogOp::NotifySent,
];

pub const MAX_FIELD_OFFSET: f64 = 65535.0;
/// Largest allowed `shift`.
pub const MAX_FIELD_SHIFT: f64 = 63.0;
/// `Number.MAX_SAFE_INTEGER`: the largest mask a JSON number holds exactly.
pub const MAX_MASK: f64 = 9_007_199_254_740_991.0;

/// Wire name of a field type (`"u8"`, `"utf8"`, …).
pub fn field_type_name(t: FieldType) -> &'static str {
    match t {
        FieldType::U8 => "u8",
        FieldType::I8 => "i8",
        FieldType::U16 => "u16",
        FieldType::I16 => "i16",
        FieldType::U24 => "u24",
        FieldType::I24 => "i24",
        FieldType::U32 => "u32",
        FieldType::I32 => "i32",
        FieldType::U64 => "u64",
        FieldType::I64 => "i64",
        FieldType::F32 => "f32",
        FieldType::F64 => "f64",
        FieldType::Bool => "bool",
        FieldType::Utf8 => "utf8",
        FieldType::Hex => "hex",
        FieldType::Skip => "skip",
    }
}

fn parse_field_type(s: &str) -> Option<FieldType> {
    FIELD_TYPES.into_iter().find(|t| field_type_name(*t) == s)
}

pub fn kind_name(k: UuidKind) -> &'static str {
    match k {
        UuidKind::Service => "service",
        UuidKind::Characteristic => "characteristic",
        UuidKind::Descriptor => "descriptor",
    }
}

fn parse_kind(s: &str) -> Option<UuidKind> {
    UUID_KINDS.into_iter().find(|k| kind_name(*k) == s)
}

fn endian_name(e: Endian) -> &'static str {
    match e {
        Endian::Le => "le",
        Endian::Be => "be",
    }
}

/// Integer field types (the ones `mask` / `shift` / `enumMap` apply to).
pub fn is_integer_type(t: FieldType) -> bool {
    parser::int_width(t).is_some()
}

/// Fixed size in bytes of a numeric / bool type; `None` for utf8 / hex / skip.
pub fn fixed_field_size(t: FieldType) -> Option<usize> {
    parser::fixed_size(t)
}

// ───────────────────────────── drafts ─────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct UuidNameDraft {
    pub uuid: String,
    pub name: String,
    pub kind: UuidKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDraft {
    pub name: String,
    pub field_type: FieldType,
    pub at: Option<f64>,
    pub length: Option<f64>,
    pub endian: Option<Endian>,
    pub mask: Option<f64>,
    pub shift: Option<f64>,
    pub scale: Option<f64>,
    pub offset: Option<f64>,
    pub unit: Option<String>,
    pub enum_map: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParserDraft {
    pub id: String,
    pub name: String,
    pub char_uuid: String,
    pub ops: Vec<LogOp>,
    pub endian: Endian,
    pub fields: Vec<FieldDraft>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DefsDraft {
    pub uuid_names: Vec<UuidNameDraft>,
    pub parsers: Vec<ParserDraft>,
}

impl DefsDraft {
    pub fn is_empty(&self) -> bool {
        self.uuid_names.is_empty() && self.parsers.is_empty()
    }
}

pub fn new_uuid_name(kind: UuidKind) -> UuidNameDraft {
    UuidNameDraft {
        uuid: String::new(),
        name: String::new(),
        kind,
    }
}

pub fn new_field(name: &str) -> FieldDraft {
    FieldDraft {
        name: name.to_owned(),
        field_type: FieldType::U8,
        at: None,
        length: None,
        endian: None,
        mask: None,
        shift: None,
        scale: None,
        offset: None,
        unit: None,
        enum_map: None,
    }
}

pub fn new_parser(name: &str, char_uuid: &str) -> ParserDraft {
    ParserDraft {
        id: new_id(),
        name: name.to_owned(),
        char_uuid: char_uuid.to_owned(),
        ops: Vec::new(),
        endian: Endian::Le,
        fields: vec![new_field("value")],
    }
}

pub fn duplicate_parser(p: &ParserDraft, name: &str) -> ParserDraft {
    ParserDraft {
        id: new_id(),
        name: name.to_owned(),
        ..p.clone()
    }
}

// ───────────────────────────── contract ↔ draft ─────────────────────────────

impl From<&ParserField> for FieldDraft {
    fn from(f: &ParserField) -> FieldDraft {
        FieldDraft {
            name: f.name.clone(),
            field_type: f.field_type,
            at: f.at.map(f64::from),
            length: f.length.map(f64::from),
            endian: f.endian,
            mask: f.mask.map(|m| m as f64),
            shift: f.shift.map(f64::from),
            scale: f.scale,
            offset: f.offset,
            unit: f.unit.clone(),
            enum_map: f.enum_map.clone(),
        }
    }
}

impl From<&Definitions> for DefsDraft {
    fn from(d: &Definitions) -> DefsDraft {
        DefsDraft {
            uuid_names: d
                .uuid_names
                .iter()
                .map(|n| UuidNameDraft {
                    uuid: n.uuid.clone(),
                    name: n.name.clone(),
                    kind: n.kind,
                })
                .collect(),
            parsers: d
                .parsers
                .iter()
                .map(|p| ParserDraft {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    char_uuid: p.char_uuid.clone(),
                    ops: p.ops.clone(),
                    endian: p.endian,
                    fields: p.fields.iter().map(FieldDraft::from).collect(),
                })
                .collect(),
        }
    }
}

fn int_in(v: Option<f64>, max: f64) -> Result<Option<u64>, String> {
    match v {
        None => Ok(None),
        Some(x) if x.is_finite() && x.fract() == 0.0 && (0.0..=max).contains(&x) => {
            Ok(Some(x as u64))
        }
        Some(x) => Err(format!("{x} is out of range")),
    }
}

fn finite(v: Option<f64>) -> Result<Option<f64>, String> {
    match v {
        Some(x) if !x.is_finite() => Err(format!("{x} is not finite")),
        other => Ok(other),
    }
}

fn field_to_contract(f: &FieldDraft) -> Result<ParserField, String> {
    let err = |what: &str, e: String| format!("field {:?}: {what}: {e}", f.name);
    Ok(ParserField {
        name: f.name.clone(),
        field_type: f.field_type,
        at: int_in(f.at, MAX_FIELD_OFFSET)
            .map_err(|e| err("offset", e))?
            .map(|v| v as u32),
        length: int_in(f.length, MAX_FIELD_OFFSET)
            .map_err(|e| err("length", e))?
            .map(|v| v as u32),
        endian: f.endian,
        mask: int_in(f.mask, MAX_MASK).map_err(|e| err("mask", e))?,
        shift: int_in(f.shift, MAX_FIELD_SHIFT)
            .map_err(|e| err("shift", e))?
            .map(|v| v as u32),
        scale: finite(f.scale).map_err(|e| err("scale", e))?,
        offset: finite(f.offset).map_err(|e| err("offset value", e))?,
        unit: f.unit.clone(),
        enum_map: f.enum_map.clone(),
    })
}

/// Typed contract value of a draft (normalized first). Fails when a number cannot be
/// represented, which validation reports beforehand.
pub fn to_definitions(d: &DefsDraft) -> Result<Definitions, String> {
    let d = normalize_defs(d);
    Ok(Definitions {
        uuid_names: d
            .uuid_names
            .iter()
            .map(|n| UuidName {
                uuid: n.uuid.clone(),
                name: n.name.clone(),
                kind: n.kind,
            })
            .collect(),
        parsers: d
            .parsers
            .iter()
            .map(|p| {
                Ok(ParserDef {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    char_uuid: p.char_uuid.clone(),
                    ops: p.ops.clone(),
                    endian: p.endian,
                    fields: p
                        .fields
                        .iter()
                        .map(field_to_contract)
                        .collect::<Result<_, _>>()?,
                })
            })
            .collect::<Result<_, String>>()?,
    })
}

/// Decodes `bytes` with a parser draft for the live preview. The draft is not validated, so
/// values the parser could not take (negative or fractional numbers, out-of-range masks and
/// shifts) are left out instead of failing — the preview shows what the rest would decode to.
pub fn preview_decode(p: &ParserDraft, bytes: &[u8]) -> Vec<DecodedField> {
    let fields = p
        .fields
        .iter()
        .map(|f| ParserField {
            name: f.name.clone(),
            field_type: f.field_type,
            at: int_in(f.at, MAX_FIELD_OFFSET)
                .ok()
                .flatten()
                .map(|v| v as u32),
            length: int_in(f.length, MAX_FIELD_OFFSET)
                .ok()
                .flatten()
                .map(|v| v as u32),
            endian: f.endian,
            mask: int_in(f.mask, MAX_MASK).ok().flatten(),
            shift: int_in(f.shift, MAX_FIELD_SHIFT)
                .ok()
                .flatten()
                .map(|v| v as u32),
            scale: f.scale.filter(|x| x.is_finite()),
            offset: f.offset.filter(|x| x.is_finite()),
            unit: f.unit.clone(),
            enum_map: f.enum_map.clone(),
        })
        .collect();
    parser::decode(
        &ParserDef {
            id: p.id.clone(),
            name: p.name.clone(),
            char_uuid: p.char_uuid.clone(),
            ops: p.ops.clone(),
            endian: p.endian,
            fields,
        },
        bytes,
    )
}

// ───────────────────────────── normalization ─────────────────────────────

fn normalize_field(f: &FieldDraft) -> FieldDraft {
    FieldDraft {
        name: f.name.trim().to_owned(),
        unit: f
            .unit
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_owned),
        enum_map: f.enum_map.clone().filter(|m| !m.is_empty()),
        ..f.clone()
    }
}

/// Canonical form sent to the backend: UUIDs lowercase, trimmed names, unset optional fields
/// omitted, ops in [`VALUE_OPS`] order.
pub fn normalize_defs(d: &DefsDraft) -> DefsDraft {
    DefsDraft {
        uuid_names: d
            .uuid_names
            .iter()
            .map(|n| UuidNameDraft {
                uuid: normalize_uuid_input(&n.uuid).unwrap_or_else(|| n.uuid.clone()),
                name: n.name.trim().to_owned(),
                kind: n.kind,
            })
            .collect(),
        parsers: d
            .parsers
            .iter()
            .map(|p| ParserDraft {
                id: p.id.clone(),
                name: p.name.trim().to_owned(),
                char_uuid: normalize_uuid_input(&p.char_uuid)
                    .unwrap_or_else(|| p.char_uuid.clone()),
                ops: VALUE_OPS
                    .into_iter()
                    .filter(|o| p.ops.contains(o))
                    .collect(),
                endian: p.endian,
                fields: p.fields.iter().map(normalize_field).collect(),
            })
            .collect(),
    }
}

// ───────────────────────────── validation ─────────────────────────────

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

/// `mask` is an integer in 0 ..= 2^53-1 (the range a JSON number represents exactly).
pub fn is_valid_mask(v: f64) -> bool {
    v.is_finite() && v.fract() == 0.0 && (0.0..=MAX_MASK).contains(&v)
}

/// `shift` is an integer in 0 ..= 63.
pub fn is_valid_shift(v: f64) -> bool {
    v.is_finite() && v.fract() == 0.0 && (0.0..=MAX_FIELD_SHIFT).contains(&v)
}

fn is_int_in(v: f64, max: f64) -> bool {
    v.is_finite() && v.fract() == 0.0 && (0.0..=max).contains(&v)
}

fn uuid_issue_code(text: &str) -> Option<&'static str> {
    match parse_uuid_input(text) {
        Ok(_) => None,
        Err(UuidInputError::Empty) => Some("uuidEmpty"),
        Err(UuidInputError::Invalid) => Some("uuidInvalid"),
    }
}

pub fn validate_uuid_name(n: &UuidNameDraft, path: &str) -> Vec<Issue> {
    let mut out = Vec::new();
    if let Some(code) = uuid_issue_code(&n.uuid) {
        out.push(Issue::error(join(path, "uuid"), code));
    }
    if n.name.trim().is_empty() {
        out.push(Issue::error(join(path, "name"), "nameEmpty"));
    }
    out
}

pub fn validate_field(f: &FieldDraft, path: &str) -> Vec<Issue> {
    let mut out = Vec::new();
    let integer = is_integer_type(f.field_type);
    let length_based = matches!(
        f.field_type,
        FieldType::Utf8 | FieldType::Hex | FieldType::Skip
    );
    let at = |k: &str| join(path, k);
    if f.field_type != FieldType::Skip && f.name.trim().is_empty() {
        out.push(Issue::error(at("name"), "fieldNameEmpty"));
    }
    if let Some(v) = f.at
        && !is_int_in(v, MAX_FIELD_OFFSET)
    {
        out.push(Issue::error(at("at"), "atInvalid"));
    }
    if let Some(v) = f.length {
        if !is_int_in(v, MAX_FIELD_OFFSET) {
            out.push(Issue::error(at("length"), "lengthInvalid"));
        } else if !length_based {
            out.push(Issue::warn(at("length"), "lengthIgnored"));
        }
    }
    // The ranges hold for every field type (contract type `ParserField`): a mask beyond 2^53-1
    // cannot survive a JSON number (it is silently rounded, and may no longer fit the
    // backend's u64).
    if let Some(v) = f.mask {
        if !is_valid_mask(v) {
            out.push(Issue::error(at("mask"), "maskInvalid"));
        } else if !integer {
            out.push(Issue::warn(at("mask"), "maskIgnored"));
        }
    }
    if let Some(v) = f.shift {
        let bits = fixed_field_size(f.field_type).unwrap_or(0) * 8;
        if !is_valid_shift(v) {
            out.push(Issue::error(at("shift"), "shiftInvalid"));
        } else if integer && v >= bits as f64 {
            out.push(Issue::error(at("shift"), "shiftTooLarge").with_param("bits", bits));
        } else if !integer && v != 0.0 {
            out.push(Issue::warn(at("shift"), "maskIgnored"));
        }
    }
    let scalable = integer || matches!(f.field_type, FieldType::F32 | FieldType::F64);
    match f.scale {
        Some(v) if !v.is_finite() => out.push(Issue::error(at("scale"), "scaleInvalid")),
        Some(_) if !scalable => out.push(Issue::warn(at("scale"), "scaleIgnored")),
        _ => {}
    }
    match f.offset {
        Some(v) if !v.is_finite() => out.push(Issue::error(at("offset"), "offsetValueInvalid")),
        Some(_) if !scalable => out.push(Issue::warn(at("offset"), "scaleIgnored")),
        _ => {}
    }
    if let Some(map) = f.enum_map.as_ref().filter(|m| !m.is_empty()) {
        if !integer {
            out.push(Issue::warn(at("enumMap"), "enumIgnored"));
        }
        if let Some(bad) = map.keys().find(|k| !is_decimal_int(k)) {
            out.push(Issue::error(at("enumMap"), "enumKeyInvalid").with_param("key", bad));
        }
    }
    out
}

/// `/^-?\d+$/`
pub fn is_decimal_int(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

pub fn validate_parser(p: &ParserDraft, path: &str) -> Vec<Issue> {
    let mut out = Vec::new();
    if p.name.trim().is_empty() {
        out.push(Issue::error(join(path, "name"), "nameEmpty"));
    }
    if let Some(code) = uuid_issue_code(&p.char_uuid) {
        out.push(Issue::error(join(path, "charUuid"), code));
    }
    if p.fields.is_empty() {
        out.push(Issue::warn(join(path, "fields"), "noFields"));
    }
    for (i, f) in p.fields.iter().enumerate() {
        out.extend(validate_field(f, &join(path, &format!("fields.{i}"))));
    }
    out
}

pub fn validate_defs(d: &DefsDraft) -> Vec<Issue> {
    let mut out = Vec::new();
    let mut seen_names: Vec<(UuidKind, String)> = Vec::new();
    for (i, n) in d.uuid_names.iter().enumerate() {
        out.extend(validate_uuid_name(n, &format!("uuidNames.{i}")));
        if let Some(canon) = normalize_uuid_input(&n.uuid) {
            let key = (n.kind, canon);
            if seen_names.contains(&key) {
                out.push(Issue::warn(
                    format!("uuidNames.{i}.uuid"),
                    "uuidNameDuplicate",
                ));
            }
            seen_names.push(key);
        }
    }

    let mut seen_ids: Vec<&str> = Vec::new();
    for (i, p) in d.parsers.iter().enumerate() {
        let path = format!("parsers.{i}");
        out.extend(validate_parser(p, &path));
        if seen_ids.contains(&p.id.as_str()) {
            out.push(Issue::error(format!("{path}.name"), "idDuplicate"));
        }
        seen_ids.push(&p.id);

        // Selection is "first match wins": warn when earlier parsers already cover every op of
        // this one.
        if normalize_uuid_input(&p.char_uuid).is_some() {
            let mut covered: Vec<LogOp> = Vec::new();
            for q in &d.parsers[..i] {
                if !uuid_equals(&q.char_uuid, &p.char_uuid) {
                    continue;
                }
                let ops: &[LogOp] = if q.ops.is_empty() { &VALUE_OPS } else { &q.ops };
                covered.extend_from_slice(ops);
            }
            let mine: &[LogOp] = if p.ops.is_empty() { &VALUE_OPS } else { &p.ops };
            if !covered.is_empty() && mine.iter().all(|o| covered.contains(o)) {
                out.push(Issue::warn(format!("{path}.charUuid"), "parserShadowed"));
            }
        }
    }
    out
}

// ───────────────────────────── merge ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMode {
    Merge,
    Replace,
}

/// `Replace` → the incoming definitions. `Merge` → UUID names replace entries with the same
/// (uuid, kind) and are appended otherwise; parsers replace entries with the same id.
pub fn merge_defs(base: &DefsDraft, incoming: &DefsDraft, mode: MergeMode) -> DefsDraft {
    if mode == MergeMode::Replace {
        return incoming.clone();
    }
    let mut names = base.uuid_names.clone();
    for n in &incoming.uuid_names {
        match names
            .iter()
            .position(|x| x.kind == n.kind && uuid_equals(&x.uuid, &n.uuid))
        {
            Some(at) => names[at] = n.clone(),
            None => names.push(n.clone()),
        }
    }
    let mut parsers = base.parsers.clone();
    for p in &incoming.parsers {
        match parsers.iter().position(|x| x.id == p.id) {
            Some(at) => parsers[at] = p.clone(),
            None => parsers.push(p.clone()),
        }
    }
    DefsDraft {
        uuid_names: names,
        parsers,
    }
}

// ───────────────────────────── import / export ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectedKind {
    UuidName,
    Parser,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DefsImportRejected {
    pub kind: RejectedKind,
    /// Index in the imported array.
    pub index: usize,
    pub name: String,
    pub issues: Vec<Issue>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DefsImportError {
    NotJson,
    UnsupportedVersion(i64),
    WrongShape,
}

impl DefsImportError {
    /// Suffix of `defs.import.fatal.<code>`.
    pub fn code(&self) -> &'static str {
        match self {
            DefsImportError::NotJson => "notJson",
            DefsImportError::UnsupportedVersion(_) => "unsupportedVersion",
            DefsImportError::WrongShape => "wrongShape",
        }
    }

    pub fn version(&self) -> i64 {
        match self {
            DefsImportError::UnsupportedVersion(v) => *v,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DefsImport {
    pub defs: DefsDraft,
    pub rejected: Vec<DefsImportRejected>,
}

fn opt_num(v: Option<&Value>, path: &str, issues: &mut Vec<Issue>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(v) => match as_finite(v) {
            Some(x) => Some(x),
            None => {
                issues.push(Issue::error(path, "fieldType"));
                None
            }
        },
    }
}

fn coerce_field(raw: &Value, path: &str, issues: &mut Vec<Issue>) -> Option<FieldDraft> {
    let Some(rec) = as_record(raw) else {
        issues.push(Issue::error(path, "notObject"));
        return None;
    };
    if !rec.get("name").is_some_and(Value::is_string) {
        issues.push(Issue::error(format!("{path}.name"), "fieldType"));
    }
    let Some(field_type) = rec
        .get("type")
        .and_then(Value::as_str)
        .and_then(parse_field_type)
    else {
        issues.push(Issue::error(format!("{path}.type"), "unknownFieldType"));
        return None;
    };
    let mut f = FieldDraft {
        name: rec
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        field_type,
        at: opt_num(rec.get("at"), &format!("{path}.at"), issues),
        length: opt_num(rec.get("length"), &format!("{path}.length"), issues),
        endian: None,
        mask: opt_num(rec.get("mask"), &format!("{path}.mask"), issues),
        shift: opt_num(rec.get("shift"), &format!("{path}.shift"), issues),
        scale: opt_num(rec.get("scale"), &format!("{path}.scale"), issues),
        offset: opt_num(rec.get("offset"), &format!("{path}.offset"), issues),
        unit: None,
        enum_map: None,
    };
    match rec.get("endian") {
        Some(Value::String(s)) if s == "le" => f.endian = Some(Endian::Le),
        Some(Value::String(s)) if s == "be" => f.endian = Some(Endian::Be),
        None | Some(Value::Null) => {}
        Some(_) => issues.push(Issue::error(format!("{path}.endian"), "fieldType")),
    }
    match rec.get("unit") {
        Some(Value::String(s)) => f.unit = Some(s.clone()),
        None | Some(Value::Null) => {}
        Some(_) => issues.push(Issue::error(format!("{path}.unit"), "fieldType")),
    }
    match rec.get("enumMap") {
        Some(Value::Object(m)) => {
            let mut map = BTreeMap::new();
            for (k, v) in m {
                match v.as_str() {
                    Some(label) => {
                        map.insert(k.clone(), label.to_owned());
                    }
                    None => issues.push(Issue::error(format!("{path}.enumMap"), "fieldType")),
                }
            }
            f.enum_map = Some(map);
        }
        None | Some(Value::Null) => {}
        Some(_) => issues.push(Issue::error(format!("{path}.enumMap"), "fieldType")),
    }
    Some(f)
}

fn coerce_parser(raw: &Value, issues: &mut Vec<Issue>) -> Option<ParserDraft> {
    let Some(rec) = as_record(raw) else {
        issues.push(Issue::error("", "notObject"));
        return None;
    };
    let mut ops = Vec::new();
    match rec.get("ops") {
        Some(Value::Array(list)) => {
            for o in list {
                match o
                    .as_str()
                    .and_then(|s| VALUE_OPS.into_iter().find(|v| v.as_str() == s))
                {
                    Some(op) => ops.push(op),
                    None => issues.push(Issue::error("ops", "fieldType")),
                }
            }
        }
        None | Some(Value::Null) => {}
        Some(_) => issues.push(Issue::error("ops", "fieldType")),
    }
    match rec.get("endian") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s == "le" || s == "be" => {}
        Some(_) => issues.push(Issue::error("endian", "fieldType")),
    }
    let Some(Value::Array(raw_fields)) = rec.get("fields") else {
        issues.push(Issue::error("fields", "fieldType"));
        return None;
    };
    let mut fields = Vec::new();
    for (i, f) in raw_fields.iter().enumerate() {
        if let Some(field) = coerce_field(f, &format!("fields.{i}"), issues) {
            fields.push(field);
        }
    }
    let text = |k: &str| {
        rec.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Some(ParserDraft {
        id: match rec.get("id").and_then(Value::as_str) {
            Some(id) if !id.is_empty() => id.to_owned(),
            _ => new_id(),
        },
        name: text("name"),
        char_uuid: text("charUuid"),
        ops,
        endian: if rec.get("endian").and_then(Value::as_str) == Some("be") {
            Endian::Be
        } else {
            Endian::Le
        },
        fields,
    })
}

fn coerce_uuid_name(raw: &Value, issues: &mut Vec<Issue>) -> Option<UuidNameDraft> {
    let Some(rec) = as_record(raw) else {
        issues.push(Issue::error("", "notObject"));
        return None;
    };
    let kind = rec.get("kind").and_then(Value::as_str).and_then(parse_kind);
    if kind.is_none() {
        issues.push(Issue::error("kind", "unknownKind"));
    }
    let uuid = rec.get("uuid").and_then(Value::as_str);
    if uuid.is_none() {
        issues.push(Issue::error("uuid", "fieldType"));
    }
    let name = rec.get("name").and_then(Value::as_str);
    if name.is_none() {
        issues.push(Issue::error("name", "fieldType"));
    }
    Some(UuidNameDraft {
        uuid: uuid?.to_owned(),
        name: name?.to_owned(),
        kind: kind?,
    })
}

fn raw_name(raw: &Value) -> String {
    as_record(raw)
        .and_then(|r| r.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Parses an exported definitions file: `{ schemaVersion, definitions: {uuidNames, parsers} }`
/// or a bare `{ uuidNames, parsers }`. Entries are validated one by one; invalid ones are
/// rejected (reported), valid ones come back normalized.
pub fn parse_defs_import(text: &str) -> Result<DefsImport, DefsImportError> {
    let payload = unwrap_envelope(text, "definitions").map_err(|e| match e {
        EnvelopeError::NotJson => DefsImportError::NotJson,
        EnvelopeError::UnsupportedVersion(v) => DefsImportError::UnsupportedVersion(v),
    })?;
    let Some(rec) = as_record(&payload) else {
        return Err(DefsImportError::WrongShape);
    };
    let names_raw = rec.get("uuidNames").and_then(Value::as_array);
    let parsers_raw = rec.get("parsers").and_then(Value::as_array);
    if names_raw.is_none() && parsers_raw.is_none() {
        return Err(DefsImportError::WrongShape);
    }

    let mut names = Vec::new();
    let mut parsers = Vec::new();
    let mut rejected = Vec::new();

    for (index, raw) in names_raw.into_iter().flatten().enumerate() {
        let mut issues = Vec::new();
        let n = coerce_uuid_name(raw, &mut issues);
        if let Some(n) = &n {
            issues.extend(
                validate_uuid_name(n, "")
                    .into_iter()
                    .filter(Issue::is_error),
            );
        }
        match n {
            Some(n) if issues.is_empty() => names.push(n),
            other => rejected.push(DefsImportRejected {
                kind: RejectedKind::UuidName,
                index,
                name: other.map_or_else(|| raw_name(raw), |n| n.name),
                issues,
            }),
        }
    }
    for (index, raw) in parsers_raw.into_iter().flatten().enumerate() {
        let mut issues = Vec::new();
        let p = coerce_parser(raw, &mut issues);
        if let Some(p) = &p {
            issues.extend(validate_parser(p, "").into_iter().filter(Issue::is_error));
        }
        match p {
            Some(p) if issues.is_empty() => parsers.push(p),
            other => rejected.push(DefsImportRejected {
                kind: RejectedKind::Parser,
                index,
                name: other.map_or_else(|| raw_name(raw), |p| p.name),
                issues,
            }),
        }
    }
    Ok(DefsImport {
        defs: normalize_defs(&DefsDraft {
            uuid_names: names,
            parsers,
        }),
        rejected,
    })
}

fn num_json(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

fn field_json(f: &FieldDraft) -> Value {
    let mut m = Map::new();
    m.insert("name".into(), json!(f.name));
    m.insert("type".into(), json!(field_type_name(f.field_type)));
    for (key, v) in [
        ("at", f.at),
        ("length", f.length),
        ("mask", f.mask),
        ("shift", f.shift),
        ("scale", f.scale),
        ("offset", f.offset),
    ] {
        if let Some(v) = v {
            m.insert(key.into(), num_json(v));
        }
    }
    if let Some(e) = f.endian {
        m.insert("endian".into(), json!(endian_name(e)));
    }
    if let Some(u) = &f.unit {
        m.insert("unit".into(), json!(u));
    }
    if let Some(map) = &f.enum_map {
        m.insert("enumMap".into(), json!(map));
    }
    Value::Object(m)
}

/// The exported file: `{ schemaVersion, kind, definitions }` (pretty, trailing newline).
pub fn serialize_defs(d: &DefsDraft) -> String {
    let d = normalize_defs(d);
    let doc = json!({
        "schemaVersion": SCHEMA_VERSION,
        "kind": "bleworker.definitions",
        "definitions": {
            "uuidNames": d.uuid_names.iter().map(|n| json!({
                "uuid": n.uuid, "name": n.name, "kind": kind_name(n.kind),
            })).collect::<Vec<_>>(),
            "parsers": d.parsers.iter().map(|p| json!({
                "id": p.id,
                "name": p.name,
                "charUuid": p.char_uuid,
                "ops": p.ops.iter().map(|o| o.as_str()).collect::<Vec<_>>(),
                "endian": endian_name(p.endian),
                "fields": p.fields.iter().map(field_json).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        },
    });
    // `{:#}` is serde_json's pretty printer; printing a `Value` cannot fail.
    format!("{doc:#}\n")
}

#[cfg(test)]
mod tests;
