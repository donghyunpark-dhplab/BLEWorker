//! Persisted scanner preferences : scan options,
//! filter, sort and the detail panel width. They are the `scan` object of `ui-settings.json`,
//! read with a lenient merge (each bad field falls back to its default).

use ble_core::types::ScanOptions;
use serde_json::{Map, Value, json};

use super::device::{ScanFilter, SortDir, SortKey};

/// Default width (px) of the scanner's detail panel (`detailWidth: 400`).
pub const DETAIL_DEFAULT_WIDTH: f32 = 400.0;
/// Range the detail panel can be resized to.
pub const DETAIL_MIN_WIDTH: f32 = 300.0;
pub const DETAIL_MAX_WIDTH: f32 = 760.0;

#[derive(Debug, Clone, PartialEq)]
pub struct ScanPrefs {
    pub options: ScanOptions,
    pub filter: ScanFilter,
    pub sort_key: SortKey,
    pub sort_dir: SortDir,
    /// Width (px) of the scanner's detail panel.
    pub detail_width: f32,
}

impl Default for ScanPrefs {
    fn default() -> Self {
        ScanPrefs {
            options: ScanOptions {
                active: true,
                extended: true,
            },
            filter: ScanFilter::default(),
            sort_key: SortKey::Rssi,
            sort_dir: SortDir::Desc,
            detail_width: DETAIL_DEFAULT_WIDTH,
        }
    }
}

/// Detail panel width within the resizable range; non-finite → default.
pub fn clean_detail_width(w: f32) -> f32 {
    if w.is_finite() {
        w.clamp(DETAIL_MIN_WIDTH, DETAIL_MAX_WIDTH)
    } else {
        DETAIL_DEFAULT_WIDTH
    }
}

impl SortKey {
    pub const ALL: [SortKey; 8] = [
        SortKey::Name,
        SortKey::Address,
        SortKey::Rssi,
        SortKey::Interval,
        SortKey::Manufacturer,
        SortKey::Count,
        SortKey::LastSeen,
        SortKey::FirstSeen,
    ];

    /// The persisted `SortKey` string.
    pub fn id(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Address => "address",
            SortKey::Rssi => "rssi",
            SortKey::Interval => "interval",
            SortKey::Manufacturer => "manufacturer",
            SortKey::Count => "count",
            SortKey::LastSeen => "lastSeen",
            SortKey::FirstSeen => "firstSeen",
        }
    }

    pub fn parse(s: &str) -> Option<SortKey> {
        SortKey::ALL.into_iter().find(|k| k.id() == s)
    }
}

impl SortDir {
    pub fn id(self) -> &'static str {
        match self {
            SortDir::Asc => "asc",
            SortDir::Desc => "desc",
        }
    }

    pub fn parse(s: &str) -> Option<SortDir> {
        match s {
            "asc" => Some(SortDir::Asc),
            "desc" => Some(SortDir::Desc),
            _ => None,
        }
    }
}

impl ScanPrefs {
    /// Reads the `scan` object. Every field is checked on its own, a bad
    /// or missing field keeps its default. Problems are appended to `problems`.
    pub fn from_json(v: &Value, problems: &mut Vec<String>) -> ScanPrefs {
        let mut s = ScanPrefs::default();
        let Some(obj) = v.as_object() else {
            problems.push(format!("scan: invalid value {v}"));
            return s;
        };
        let mut bad =
            |field: &str, v: &Value| problems.push(format!("scan.{field}: invalid value {v}"));

        if let Some(v) = obj.get("options") {
            match v.as_object() {
                Some(o) => {
                    read_bool(
                        o,
                        "active",
                        &mut s.options.active,
                        "options.active",
                        &mut bad,
                    );
                    read_bool(
                        o,
                        "extended",
                        &mut s.options.extended,
                        "options.extended",
                        &mut bad,
                    );
                }
                None => bad("options", v),
            }
        }
        if let Some(v) = obj.get("filter") {
            match v.as_object() {
                Some(o) => {
                    if let Some(v) = o.get("minRssi") {
                        match v {
                            Value::Null => {}
                            Value::Number(n) => match n.as_f64().filter(|x| x.is_finite()) {
                                Some(x) if (-200.0..=200.0).contains(&x) => {
                                    s.filter.min_rssi = Some(x.round() as i32)
                                }
                                _ => bad("filter.minRssi", v),
                            },
                            other => bad("filter.minRssi", other),
                        }
                    }
                    if let Some(v) = o.get("text") {
                        match v.as_str() {
                            Some(t) => s.filter.text = t.to_owned(),
                            None => bad("filter.text", v),
                        }
                    }
                    read_bool(
                        o,
                        "namedOnly",
                        &mut s.filter.named_only,
                        "filter.namedOnly",
                        &mut bad,
                    );
                    read_bool(
                        o,
                        "connectableOnly",
                        &mut s.filter.connectable_only,
                        "filter.connectableOnly",
                        &mut bad,
                    );
                }
                None => bad("filter", v),
            }
        }
        if let Some(v) = obj.get("sortKey") {
            match v.as_str().and_then(SortKey::parse) {
                Some(k) => s.sort_key = k,
                None => bad("sortKey", v),
            }
        }
        if let Some(v) = obj.get("sortDir") {
            match v.as_str().and_then(SortDir::parse) {
                Some(d) => s.sort_dir = d,
                None => bad("sortDir", v),
            }
        }
        if let Some(v) = obj.get("detailWidth") {
            match v.as_f64().filter(|w| w.is_finite() && *w > 0.0) {
                Some(w) => s.detail_width = clean_detail_width(w as f32),
                None => bad("detailWidth", v),
            }
        }
        s
    }

    pub fn to_json(&self) -> Value {
        json!({
            "options": {
                "active": self.options.active,
                "extended": self.options.extended,
            },
            "filter": {
                "minRssi": self.filter.min_rssi,
                "text": self.filter.text,
                "namedOnly": self.filter.named_only,
                "connectableOnly": self.filter.connectable_only,
            },
            "sortKey": self.sort_key.id(),
            "sortDir": self.sort_dir.id(),
            // Rounded to whole pixels.
            "detailWidth": self.detail_width.round(),
        })
    }
}

fn read_bool(
    o: &Map<String, Value>,
    key: &str,
    out: &mut bool,
    field: &str,
    bad: &mut impl FnMut(&str, &Value),
) {
    if let Some(v) = o.get(key) {
        match v.as_bool() {
            Some(b) => *out = b,
            None => bad(field, v),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> (ScanPrefs, Vec<String>) {
        let mut problems = Vec::new();
        let v: Value = serde_json::from_str(text).expect("test JSON");
        (ScanPrefs::from_json(&v, &mut problems), problems)
    }

    #[test]
    fn round_trips() {
        let s = ScanPrefs {
            options: ScanOptions {
                active: false,
                extended: false,
            },
            filter: ScanFilter {
                min_rssi: Some(-70),
                text: "beacon".into(),
                named_only: true,
                connectable_only: true,
            },
            sort_key: SortKey::LastSeen,
            sort_dir: SortDir::Asc,
            detail_width: 512.0,
        };
        let mut problems = Vec::new();
        assert_eq!(ScanPrefs::from_json(&s.to_json(), &mut problems), s);
        assert!(problems.is_empty(), "{problems:?}");
        for k in SortKey::ALL {
            assert_eq!(SortKey::parse(k.id()), Some(k));
        }
        let (d, p) = parse("{}");
        assert_eq!(d, ScanPrefs::default());
        assert!(p.is_empty());
    }

    #[test]
    fn bad_fields_fall_back_one_by_one() {
        let (s, p) = parse(
            r#"{"options":{"active":false,"extended":"x"},
                "filter":{"minRssi":"-70","text":5,"namedOnly":true,"connectableOnly":1},
                "sortKey":"bogus","sortDir":"asc","detailWidth":-3}"#,
        );
        assert!(!s.options.active);
        assert!(s.options.extended, "bad value keeps the default");
        assert_eq!(s.filter.min_rssi, None);
        assert_eq!(s.filter.text, "");
        assert!(s.filter.named_only);
        assert!(!s.filter.connectable_only);
        assert_eq!(s.sort_key, SortKey::Rssi);
        assert_eq!(s.sort_dir, SortDir::Asc);
        assert_eq!(s.detail_width, DETAIL_DEFAULT_WIDTH);
        assert_eq!(p.len(), 6, "{p:?}");

        let (s, p) = parse(r#"{"filter":{"minRssi":null},"detailWidth":5000}"#);
        assert_eq!(s.filter.min_rssi, None);
        assert_eq!(
            s.detail_width, DETAIL_MAX_WIDTH,
            "clamped to the panel range"
        );
        assert!(p.is_empty());

        let mut p = Vec::new();
        assert_eq!(
            ScanPrefs::from_json(&json!(3), &mut p),
            ScanPrefs::default()
        );
        assert_eq!(p.len(), 1);
    }
}
