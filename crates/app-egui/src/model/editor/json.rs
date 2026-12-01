//! Small helpers for validating untrusted JSON (imported files).

use serde_json::{Map, Value};

pub type JsonRecord = Map<String, Value>;

/// Current on-disk / export schema version of user data files (ARCHITECTURE §9.4).
pub const SCHEMA_VERSION: i64 = 1;

pub fn as_record(v: &Value) -> Option<&JsonRecord> {
    v.as_object()
}

/// A JSON number that is a finite number (always true for parsed JSON, kept for symmetry).
pub fn as_finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

/// `Number.isInteger`: `5` and `5.0` are integers, `5.5` is not.
pub fn as_int(v: &Value) -> Option<f64> {
    as_finite(v).filter(|x| x.fract() == 0.0)
}

/// Parses JSON text (a leading BOM is ignored); `None` on a syntax error.
pub fn parse_json(text: &str) -> Option<Value> {
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()
}

#[derive(Debug, Clone, PartialEq)]
pub enum EnvelopeError {
    NotJson,
    /// `schemaVersion` missing a valid value or newer than [`SCHEMA_VERSION`].
    UnsupportedVersion(i64),
}

/// Unwraps an exported file: `{ schemaVersion, kind?, data | <key> }` → the payload. Bare
/// payloads (no `schemaVersion`) pass through so hand-written files still import.
pub fn unwrap_envelope(text: &str, key: &str) -> Result<Value, EnvelopeError> {
    let v = parse_json(text).ok_or(EnvelopeError::NotJson)?;
    if let Some(rec) = v.as_object()
        && let Some(version) = rec.get("schemaVersion")
    {
        return match as_int(version) {
            Some(n) if n >= 1.0 && n <= SCHEMA_VERSION as f64 => Ok(rec
                .get(key)
                .or_else(|| rec.get("data"))
                .cloned()
                .unwrap_or(Value::Null)),
            other => Err(EnvelopeError::UnsupportedVersion(
                other.map_or(0, |n| n as i64),
            )),
        };
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn number_checks() {
        assert_eq!(as_int(&json!(5)), Some(5.0));
        assert_eq!(as_int(&json!(5.0)), Some(5.0));
        assert_eq!(as_int(&json!(5.5)), None);
        assert_eq!(as_int(&json!("5")), None);
        assert_eq!(as_finite(&json!(null)), None);
    }

    #[test]
    fn unwraps_envelopes() {
        assert_eq!(
            unwrap_envelope("nope", "macros"),
            Err(EnvelopeError::NotJson)
        );
        assert_eq!(
            unwrap_envelope(r#"{"schemaVersion":1,"macros":[1]}"#, "macros"),
            Ok(json!([1]))
        );
        assert_eq!(
            unwrap_envelope(r#"{"schemaVersion":1,"data":[2]}"#, "macros"),
            Ok(json!([2]))
        );
        assert_eq!(
            unwrap_envelope("\u{feff}[3]", "macros"),
            Ok(json!([3])),
            "bare payload with a BOM"
        );
        for bad in [
            r#"{"schemaVersion":2}"#,
            r#"{"schemaVersion":0}"#,
            r#"{"schemaVersion":"1"}"#,
        ] {
            assert!(
                matches!(
                    unwrap_envelope(bad, "macros"),
                    Err(EnvelopeError::UnsupportedVersion(_))
                ),
                "{bad}"
            );
        }
        assert_eq!(
            unwrap_envelope(r#"{"schemaVersion":7}"#, "macros"),
            Err(EnvelopeError::UnsupportedVersion(7))
        );
    }
}
