//! Macro editing model: factories, normalization,
//! validation and JSON import / export. Semantics: contract types `MacroStep` / `MacroDef`; engine
//! behaviour ARCHITECTURE §3.8.
//!
//! Like the definitions editor, the editor works on drafts with plain `f64` numbers
//! ([`MacroDraft`]), so an out-of-range repeat count or delay is a validation issue instead of
//! an unrepresentable value. [`to_macro_def`] converts a validated draft to the contract type.

use std::collections::HashSet;

use ble_core::types::{MacroDef, MacroStep, SubscribeMode};
use serde_json::{Value, json};

use crate::model::editor::byte_pattern::{parse_byte_pattern, validate_byte_pattern};
use crate::model::editor::hex_input::{hex_issue_code, normalize_hex, try_normalize_hex};
use crate::model::editor::issues::Issue;
use crate::model::editor::json::{
    EnvelopeError, SCHEMA_VERSION, as_int, as_record, unwrap_envelope,
};
use crate::model::editor::uuid_input::{
    UuidInputError, new_id, normalize_uuid_input, parse_uuid_input,
};

pub const MAX_REPEAT: f64 = 1_000_000.0;
pub const MAX_STEP_MS: f64 = 3_600_000.0;
pub const DEFAULT_WAIT_TIMEOUT_MS: f64 = 5000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepType {
    Connect,
    Disconnect,
    Discover,
    Write,
    Read,
    Subscribe,
    WaitNotify,
    Delay,
    Comment,
}

pub const STEP_TYPES: [StepType; 9] = [
    StepType::Connect,
    StepType::Disconnect,
    StepType::Discover,
    StepType::Write,
    StepType::Read,
    StepType::Subscribe,
    StepType::WaitNotify,
    StepType::Delay,
    StepType::Comment,
];

impl StepType {
    /// Wire name (`"waitNotify"`), also the suffix of `macros.step.<name>`.
    pub fn name(self) -> &'static str {
        match self {
            StepType::Connect => "connect",
            StepType::Disconnect => "disconnect",
            StepType::Discover => "discover",
            StepType::Write => "write",
            StepType::Read => "read",
            StepType::Subscribe => "subscribe",
            StepType::WaitNotify => "waitNotify",
            StepType::Delay => "delay",
            StepType::Comment => "comment",
        }
    }

    fn parse(s: &str) -> Option<StepType> {
        STEP_TYPES.into_iter().find(|t| t.name() == s)
    }
}

pub const SUBSCRIBE_MODES: [SubscribeMode; 3] = [
    SubscribeMode::None,
    SubscribeMode::Notify,
    SubscribeMode::Indicate,
];

pub fn subscribe_mode_name(m: SubscribeMode) -> &'static str {
    match m {
        SubscribeMode::None => "none",
        SubscribeMode::Notify => "notify",
        SubscribeMode::Indicate => "indicate",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StepDraft {
    Connect,
    Disconnect,
    Discover,
    Write {
        char_uuid: String,
        value: String,
        with_response: bool,
    },
    Read {
        char_uuid: String,
        expect: Option<String>,
    },
    Subscribe {
        char_uuid: String,
        mode: SubscribeMode,
    },
    WaitNotify {
        char_uuid: String,
        pattern: Option<String>,
        timeout_ms: f64,
    },
    Delay {
        ms: f64,
    },
    Comment {
        text: String,
    },
}

impl StepDraft {
    pub fn step_type(&self) -> StepType {
        match self {
            StepDraft::Connect => StepType::Connect,
            StepDraft::Disconnect => StepType::Disconnect,
            StepDraft::Discover => StepType::Discover,
            StepDraft::Write { .. } => StepType::Write,
            StepDraft::Read { .. } => StepType::Read,
            StepDraft::Subscribe { .. } => StepType::Subscribe,
            StepDraft::WaitNotify { .. } => StepType::WaitNotify,
            StepDraft::Delay { .. } => StepType::Delay,
            StepDraft::Comment { .. } => StepType::Comment,
        }
    }

    /// The characteristic UUID text of steps that have one.
    pub fn char_uuid(&self) -> Option<&str> {
        match self {
            StepDraft::Write { char_uuid, .. }
            | StepDraft::Read { char_uuid, .. }
            | StepDraft::Subscribe { char_uuid, .. }
            | StepDraft::WaitNotify { char_uuid, .. } => Some(char_uuid),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MacroDraft {
    pub id: String,
    pub name: String,
    pub description: String,
    pub repeat: f64,
    pub stop_on_error: bool,
    pub steps: Vec<StepDraft>,
}

// ───────────────────────────── factories ─────────────────────────────

pub fn new_step(t: StepType, char_uuid: &str) -> StepDraft {
    let c = || char_uuid.to_owned();
    match t {
        StepType::Connect => StepDraft::Connect,
        StepType::Disconnect => StepDraft::Disconnect,
        StepType::Discover => StepDraft::Discover,
        StepType::Write => StepDraft::Write {
            char_uuid: c(),
            value: String::new(),
            with_response: true,
        },
        StepType::Read => StepDraft::Read {
            char_uuid: c(),
            expect: None,
        },
        StepType::Subscribe => StepDraft::Subscribe {
            char_uuid: c(),
            mode: SubscribeMode::Notify,
        },
        StepType::WaitNotify => StepDraft::WaitNotify {
            char_uuid: c(),
            pattern: None,
            timeout_ms: DEFAULT_WAIT_TIMEOUT_MS,
        },
        StepType::Delay => StepDraft::Delay { ms: 1000.0 },
        StepType::Comment => StepDraft::Comment {
            text: String::new(),
        },
    }
}

/// Switches a step to another type, keeping a characteristic UUID when both types have one.
pub fn change_step_type(step: &StepDraft, t: StepType) -> StepDraft {
    if step.step_type() == t {
        return step.clone();
    }
    new_step(t, step.char_uuid().unwrap_or(""))
}

pub fn new_macro(name: &str) -> MacroDraft {
    MacroDraft {
        id: new_id(),
        name: name.to_owned(),
        description: String::new(),
        repeat: 1.0,
        stop_on_error: true,
        steps: Vec::new(),
    }
}

pub fn duplicate_macro(m: &MacroDraft, name: &str) -> MacroDraft {
    MacroDraft {
        id: new_id(),
        name: name.to_owned(),
        ..m.clone()
    }
}

/// Moves item `from` to index `to` (clamped; `to` may be negative). Returns a new list.
pub fn move_item<T: Clone>(list: &[T], from: usize, to: isize) -> Vec<T> {
    let mut next = list.to_vec();
    if from >= next.len() {
        return next;
    }
    let target = to.clamp(0, next.len() as isize - 1) as usize;
    let item = next.remove(from);
    next.insert(target, item);
    next
}

// ───────────────────────────── contract ↔ draft ─────────────────────────────

impl From<&MacroStep> for StepDraft {
    fn from(s: &MacroStep) -> StepDraft {
        match s {
            MacroStep::Connect => StepDraft::Connect,
            MacroStep::Disconnect => StepDraft::Disconnect,
            MacroStep::Discover => StepDraft::Discover,
            MacroStep::Write {
                char_uuid,
                value,
                with_response,
            } => StepDraft::Write {
                char_uuid: char_uuid.clone(),
                value: value.clone(),
                with_response: *with_response,
            },
            MacroStep::Read { char_uuid, expect } => StepDraft::Read {
                char_uuid: char_uuid.clone(),
                expect: expect.clone(),
            },
            MacroStep::Subscribe { char_uuid, mode } => StepDraft::Subscribe {
                char_uuid: char_uuid.clone(),
                mode: *mode,
            },
            MacroStep::WaitNotify {
                char_uuid,
                r#match,
                timeout_ms,
            } => StepDraft::WaitNotify {
                char_uuid: char_uuid.clone(),
                pattern: r#match.clone(),
                timeout_ms: *timeout_ms as f64,
            },
            MacroStep::Delay { ms } => StepDraft::Delay { ms: *ms as f64 },
            MacroStep::Comment { text } => StepDraft::Comment { text: text.clone() },
        }
    }
}

impl From<&MacroDef> for MacroDraft {
    fn from(m: &MacroDef) -> MacroDraft {
        MacroDraft {
            id: m.id.clone(),
            name: m.name.clone(),
            description: m.description.clone(),
            repeat: f64::from(m.repeat),
            stop_on_error: m.stop_on_error,
            steps: m.steps.iter().map(StepDraft::from).collect(),
        }
    }
}

fn whole(v: f64, min: f64, max: f64, what: &str) -> Result<u64, String> {
    if v.is_finite() && v.fract() == 0.0 && (min..=max).contains(&v) {
        Ok(v as u64)
    } else {
        Err(format!("{what} {v} is out of range"))
    }
}

/// Contract value of a draft (normalized first); fails when a number is out of range, which
/// validation reports beforehand.
pub fn to_macro_def(m: &MacroDraft) -> Result<MacroDef, String> {
    let m = normalize_macro(m);
    let steps = m
        .steps
        .iter()
        .map(|s| {
            Ok(match s {
                StepDraft::Connect => MacroStep::Connect,
                StepDraft::Disconnect => MacroStep::Disconnect,
                StepDraft::Discover => MacroStep::Discover,
                StepDraft::Write {
                    char_uuid,
                    value,
                    with_response,
                } => MacroStep::Write {
                    char_uuid: char_uuid.clone(),
                    value: value.clone(),
                    with_response: *with_response,
                },
                StepDraft::Read { char_uuid, expect } => MacroStep::Read {
                    char_uuid: char_uuid.clone(),
                    expect: expect.clone(),
                },
                StepDraft::Subscribe { char_uuid, mode } => MacroStep::Subscribe {
                    char_uuid: char_uuid.clone(),
                    mode: *mode,
                },
                StepDraft::WaitNotify {
                    char_uuid,
                    pattern,
                    timeout_ms,
                } => MacroStep::WaitNotify {
                    char_uuid: char_uuid.clone(),
                    r#match: pattern.clone(),
                    timeout_ms: whole(*timeout_ms, 1.0, MAX_STEP_MS, "timeout")?,
                },
                StepDraft::Delay { ms } => MacroStep::Delay {
                    ms: whole(*ms, 0.0, MAX_STEP_MS, "delay")?,
                },
                StepDraft::Comment { text } => MacroStep::Comment { text: text.clone() },
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(MacroDef {
        id: m.id,
        name: m.name,
        description: m.description,
        repeat: whole(m.repeat, 1.0, MAX_REPEAT, "repeat")? as u32,
        stop_on_error: m.stop_on_error,
        steps,
    })
}

// ───────────────────────────── normalization ─────────────────────────────

fn normalize_pattern(p: &Option<String>) -> Option<String> {
    let text = p.as_deref().map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return None;
    }
    Some(
        parse_byte_pattern(text)
            .map(|p| p.to_string())
            .unwrap_or_else(|_| text.to_owned()),
    )
}

fn normalize_uuid(u: &str) -> String {
    normalize_uuid_input(u).unwrap_or_else(|| u.to_owned())
}

fn normalize_step(s: &StepDraft) -> StepDraft {
    match s {
        StepDraft::Write {
            char_uuid,
            value,
            with_response,
        } => StepDraft::Write {
            char_uuid: normalize_uuid(char_uuid),
            value: try_normalize_hex(value).unwrap_or_else(|| value.clone()),
            with_response: *with_response,
        },
        StepDraft::Read { char_uuid, expect } => StepDraft::Read {
            char_uuid: normalize_uuid(char_uuid),
            expect: normalize_pattern(expect),
        },
        StepDraft::Subscribe { char_uuid, mode } => StepDraft::Subscribe {
            char_uuid: normalize_uuid(char_uuid),
            mode: *mode,
        },
        StepDraft::WaitNotify {
            char_uuid,
            pattern,
            timeout_ms,
        } => StepDraft::WaitNotify {
            char_uuid: normalize_uuid(char_uuid),
            pattern: normalize_pattern(pattern),
            timeout_ms: *timeout_ms,
        },
        other => other.clone(),
    }
}

/// Canonical form sent to the backend (UUIDs lowercase, HEX uppercase compact, empty pattern
/// → none).
pub fn normalize_macro(m: &MacroDraft) -> MacroDraft {
    MacroDraft {
        name: m.name.trim().to_owned(),
        steps: m.steps.iter().map(normalize_step).collect(),
        ..m.clone()
    }
}

// ───────────────────────────── validation ─────────────────────────────

fn ms_ok(v: f64) -> bool {
    v.is_finite() && v.fract() == 0.0 && (0.0..=MAX_STEP_MS).contains(&v)
}

fn check_uuid(out: &mut Vec<Issue>, path: String, text: &str) {
    match parse_uuid_input(text) {
        Ok(_) => {}
        Err(UuidInputError::Empty) => out.push(Issue::error(path, "uuidEmpty")),
        Err(UuidInputError::Invalid) => out.push(Issue::error(path, "uuidInvalid")),
    }
}

fn check_pattern(out: &mut Vec<Issue>, path: String, text: Option<&str>) {
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return;
    };
    if let Some(code) = validate_byte_pattern(text) {
        out.push(Issue::error(path, code.issue_code()));
    }
}

pub fn validate_macro(m: &MacroDraft) -> Vec<Issue> {
    let mut out = Vec::new();
    if m.name.trim().is_empty() {
        out.push(Issue::error("name", "nameEmpty"));
    }
    if !(m.repeat.is_finite() && m.repeat.fract() == 0.0 && (1.0..=MAX_REPEAT).contains(&m.repeat))
    {
        out.push(Issue::error("repeat", "repeatInvalid"));
    }
    if m.steps
        .iter()
        .all(|s| matches!(s, StepDraft::Comment { .. }))
    {
        // Also covers "no steps at all".
        out.push(Issue::warn("steps", "noSteps"));
    }

    for (i, s) in m.steps.iter().enumerate() {
        let p = format!("steps.{i}");
        match s {
            StepDraft::Write {
                char_uuid, value, ..
            } => {
                check_uuid(&mut out, format!("{p}.charUuid"), char_uuid);
                if let Some(code) = hex_issue_code(value) {
                    out.push(Issue::error(format!("{p}.value"), code));
                } else if normalize_hex(value).is_ok_and(|h| h.is_empty()) {
                    out.push(Issue::warn(format!("{p}.value"), "valueEmpty"));
                }
            }
            StepDraft::Read { char_uuid, expect } => {
                check_uuid(&mut out, format!("{p}.charUuid"), char_uuid);
                check_pattern(&mut out, format!("{p}.expect"), expect.as_deref());
            }
            StepDraft::Subscribe { char_uuid, .. } => {
                check_uuid(&mut out, format!("{p}.charUuid"), char_uuid);
            }
            StepDraft::WaitNotify {
                char_uuid,
                pattern,
                timeout_ms,
            } => {
                check_uuid(&mut out, format!("{p}.charUuid"), char_uuid);
                check_pattern(&mut out, format!("{p}.match"), pattern.as_deref());
                let ok = timeout_ms.is_finite()
                    && timeout_ms.fract() == 0.0
                    && (1.0..=MAX_STEP_MS).contains(timeout_ms);
                if !ok {
                    out.push(Issue::error(format!("{p}.timeoutMs"), "timeoutInvalid"));
                }
            }
            StepDraft::Delay { ms } => {
                if !ms_ok(*ms) {
                    out.push(Issue::error(format!("{p}.ms"), "delayInvalid"));
                }
            }
            StepDraft::Connect
            | StepDraft::Disconnect
            | StepDraft::Discover
            | StepDraft::Comment { .. } => {}
        }
    }
    out
}

// ───────────────────────────── import / export ─────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct MacroImportRejected {
    /// Index in the imported array.
    pub index: usize,
    pub name: String,
    pub issues: Vec<Issue>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MacroImportError {
    NotJson,
    UnsupportedVersion(i64),
    WrongShape,
}

impl MacroImportError {
    /// Suffix of `macros.import.fatal.<code>`.
    pub fn code(&self) -> &'static str {
        match self {
            MacroImportError::NotJson => "notJson",
            MacroImportError::UnsupportedVersion(_) => "unsupportedVersion",
            MacroImportError::WrongShape => "wrongShape",
        }
    }

    pub fn version(&self) -> i64 {
        match self {
            MacroImportError::UnsupportedVersion(v) => *v,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MacroImport {
    pub accepted: Vec<MacroDef>,
    pub rejected: Vec<MacroImportRejected>,
}

/// `str(v, fallback, path, issues)`: absent / null → `fallback`; a string; anything else is a
/// `fieldType` issue.
fn str_or(v: Option<&Value>, path: &str, issues: &mut Vec<Issue>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            issues.push(Issue::error(path, "fieldType"));
            String::new()
        }
    }
}

/// `None` for absent / null, else the string (issue + empty on a wrong type).
fn opt_str(v: Option<&Value>, path: &str, issues: &mut Vec<Issue>) -> Option<String> {
    match v {
        None | Some(Value::Null) => None,
        other => Some(str_or(other, path, issues)),
    }
}

fn coerce_step(raw: &Value, path: &str, issues: &mut Vec<Issue>) -> Option<StepDraft> {
    let Some(rec) = as_record(raw) else {
        issues.push(Issue::error(path, "stepNotObject"));
        return None;
    };
    let Some(t) = rec
        .get("type")
        .and_then(Value::as_str)
        .and_then(StepType::parse)
    else {
        issues.push(Issue::error(path, "stepTypeUnknown"));
        return None;
    };
    let uuid =
        |issues: &mut Vec<Issue>| str_or(rec.get("charUuid"), &format!("{path}.charUuid"), issues);
    Some(match t {
        StepType::Connect => StepDraft::Connect,
        StepType::Disconnect => StepDraft::Disconnect,
        StepType::Discover => StepDraft::Discover,
        StepType::Write => StepDraft::Write {
            char_uuid: uuid(issues),
            value: str_or(rec.get("value"), &format!("{path}.value"), issues),
            with_response: rec
                .get("withResponse")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        },
        StepType::Read => StepDraft::Read {
            char_uuid: uuid(issues),
            expect: opt_str(rec.get("expect"), &format!("{path}.expect"), issues),
        },
        StepType::Subscribe => {
            let mode = rec.get("mode");
            let known = mode.and_then(Value::as_str).and_then(|m| {
                SUBSCRIBE_MODES
                    .into_iter()
                    .find(|x| subscribe_mode_name(*x) == m)
            });
            if mode.is_some() && known.is_none() {
                issues.push(Issue::error(format!("{path}.mode"), "fieldType"));
            }
            StepDraft::Subscribe {
                char_uuid: uuid(issues),
                mode: known.unwrap_or(SubscribeMode::Notify),
            }
        }
        StepType::WaitNotify => {
            let timeout = rec.get("timeoutMs");
            if timeout.is_some() && timeout.and_then(as_int).is_none() {
                issues.push(Issue::error(format!("{path}.timeoutMs"), "fieldType"));
            }
            StepDraft::WaitNotify {
                char_uuid: uuid(issues),
                pattern: opt_str(rec.get("match"), &format!("{path}.match"), issues),
                timeout_ms: timeout.and_then(as_int).unwrap_or(DEFAULT_WAIT_TIMEOUT_MS),
            }
        }
        StepType::Delay => {
            let ms = rec.get("ms").and_then(as_int);
            if ms.is_none() {
                issues.push(Issue::error(format!("{path}.ms"), "fieldType"));
            }
            StepDraft::Delay {
                ms: ms.unwrap_or(0.0),
            }
        }
        StepType::Comment => StepDraft::Comment {
            text: str_or(rec.get("text"), &format!("{path}.text"), issues),
        },
    })
}

/// Builds a draft from untrusted JSON. Structural problems are collected in `issues`.
fn coerce_macro(raw: &Value, issues: &mut Vec<Issue>) -> Option<MacroDraft> {
    let Some(rec) = as_record(raw) else {
        issues.push(Issue::error("", "notObject"));
        return None;
    };
    let Some(Value::Array(raw_steps)) = rec.get("steps") else {
        issues.push(Issue::error("steps", "stepsNotArray"));
        return None;
    };
    let steps = raw_steps
        .iter()
        .enumerate()
        .filter_map(|(i, s)| coerce_step(s, &format!("steps.{i}"), issues))
        .collect();
    let repeat = rec.get("repeat");
    if repeat.is_some() && repeat.and_then(as_int).is_none() {
        issues.push(Issue::error("repeat", "fieldType"));
    }
    Some(MacroDraft {
        id: match rec.get("id").and_then(Value::as_str) {
            Some(id) if !id.is_empty() => id.to_owned(),
            _ => new_id(),
        },
        name: str_or(rec.get("name"), "name", issues),
        description: str_or(rec.get("description"), "description", issues),
        repeat: repeat.and_then(as_int).unwrap_or(1.0),
        stop_on_error: rec
            .get("stopOnError")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        steps,
    })
}

/// Parses an exported macros file: `{ schemaVersion, macros: [...] }`, a bare array, or a
/// single macro object. Each macro is coerced and validated; invalid ones are rejected
/// individually (never imported), valid ones are returned normalized.
pub fn parse_macros_import(text: &str) -> Result<MacroImport, MacroImportError> {
    let payload = unwrap_envelope(text, "macros").map_err(|e| match e {
        EnvelopeError::NotJson => MacroImportError::NotJson,
        EnvelopeError::UnsupportedVersion(v) => MacroImportError::UnsupportedVersion(v),
    })?;
    let list: Vec<&Value> = match &payload {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) if o.get("steps").is_some_and(Value::is_array) => vec![&payload],
        _ => return Err(MacroImportError::WrongShape),
    };

    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    for (index, raw) in list.into_iter().enumerate() {
        let mut issues = Vec::new();
        let raw_name = as_record(raw)
            .and_then(|r| r.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let macro_ = coerce_macro(raw, &mut issues);
        let display = macro_
            .as_ref()
            .map(|m| m.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or(raw_name);
        if let Some(m) = macro_ {
            let normalized = normalize_macro(&m);
            issues.extend(
                validate_macro(&normalized)
                    .into_iter()
                    .filter(Issue::is_error),
            );
            if issues.is_empty() {
                match to_macro_def(&normalized) {
                    Ok(def) => {
                        accepted.push(def);
                        continue;
                    }
                    // Unreachable after validation; reported instead of dropped.
                    Err(e) => issues.push(Issue::error("", "fieldType").with_param("detail", e)),
                }
            }
        }
        rejected.push(MacroImportRejected {
            index,
            name: display,
            issues,
        });
    }
    Ok(MacroImport { accepted, rejected })
}

/// The exported file: `{ schemaVersion, kind, macros }` (pretty, trailing newline).
pub fn serialize_macros(macros: &[MacroDef]) -> Result<String, String> {
    let list = serde_json::to_value(macros).map_err(|e| e.to_string())?;
    let doc = json!({
        "schemaVersion": SCHEMA_VERSION,
        "kind": "bleworker.macros",
        "macros": list,
    });
    Ok(format!("{doc:#}\n"))
}

/// Gives imported macros fresh ids when they collide with existing ones (or with each other),
/// unless `overwrite` is set (then an id colliding with an existing macro replaces it).
pub fn assign_import_ids(
    macros: Vec<MacroDef>,
    existing_ids: &HashSet<String>,
    overwrite: bool,
) -> Vec<MacroDef> {
    let mut seen = HashSet::new();
    macros
        .into_iter()
        .map(|mut m| {
            let keep = !seen.contains(&m.id) && (overwrite || !existing_ids.contains(&m.id));
            if !keep {
                m.id = new_id();
            }
            seen.insert(m.id.clone());
            m
        })
        .collect()
}

/// `"aa:bb:cc:dd:ee:ff"` / `"AA-BB-CC-DD-EE-FF"` / `"aabbccddeeff"` → `"AA:BB:CC:DD:EE:FF"`;
/// `None` if it is not an address.
pub fn normalize_address(text: &str) -> Option<String> {
    let s: String = text
        .trim()
        .chars()
        .filter(|c| !matches!(c, ':' | '-'))
        .collect();
    if s.len() != 12 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let up = s.to_ascii_uppercase();
    Some(
        up.as_bytes()
            .chunks(2)
            .filter_map(|c| std::str::from_utf8(c).ok())
            .collect::<Vec<_>>()
            .join(":"),
    )
}

#[cfg(test)]
mod tests;
