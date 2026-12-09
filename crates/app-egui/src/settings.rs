//! `ui-settings.json` in the app data folder (docs/ARCHITECTURE.md §13, §9.4): the UI's own
//! preferences. Lenient on read — a missing/corrupt file or a bad field falls back to the
//! default (with a warning) instead of failing start-up. Written atomically (temp file + rename).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::i18n::Locale;
use crate::model::log::{BACKEND_LOG_DEFAULT_CAPACITY, clean_capacity};
use crate::model::peripheral::BeaconDraft;
use crate::model::radar::RadarPrefs;
use crate::model::scan::ScanPrefs;
use crate::model::ui::{LOG_DOCK_DEFAULT_HEIGHT, Tab, ThemePreference, clean_height};

/// The app identifier: the data folder's name ([`data_dir`]) and the window's app_id (X11
/// `WM_CLASS`, Wayland `app_id`; see `main`).
pub const APP_ID: &str = "com.dhplab.bleworker";
pub const FILE_NAME: &str = "ui-settings.json";
pub const SCHEMA_VERSION: u64 = 1;

/// `dirs::data_dir()/com.dhplab.bleworker` (Windows `%APPDATA%\…`, Linux `$XDG_DATA_HOME/…`).
/// Falls back to the temp folder when the OS reports no data folder (logged by the caller).
pub fn data_dir() -> Result<PathBuf, PathBuf> {
    match dirs::data_dir() {
        Some(d) => Ok(d.join(APP_ID)),
        None => Err(std::env::temp_dir().join(APP_ID)),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UiSettings {
    /// `None` = follow the OS language (until the user picks one).
    pub locale: Option<Locale>,
    pub theme: ThemePreference,
    pub tab: Tab,
    pub log_dock_height: f32,
    /// The user's own open/folded choice; `None` until they make one (the app then decides by
    /// the window height, decision 4-7).
    pub log_dock_collapsed: Option<bool>,
    /// Backend packet-log ring-buffer capacity (`log_set_capacity`). Optional in the file;
    /// re-applied at start-up.
    pub log_capacity: u32,
    /// Scanner preferences: scan options, filter,
    /// sort, detail panel width. Optional in the file, each field checked on its own.
    pub scan: ScanPrefs,
    /// Radar settings and defaults. Optional in the file, each field checked on its own.
    pub radar: RadarPrefs,
    /// Beacon form inputs. Optional in the file, each field checked on its own.
    pub beacon: BeaconDraft,
}

impl Default for UiSettings {
    fn default() -> Self {
        UiSettings {
            locale: None,
            theme: ThemePreference::System,
            tab: Tab::Scan,
            log_dock_height: LOG_DOCK_DEFAULT_HEIGHT,
            log_dock_collapsed: None,
            log_capacity: BACKEND_LOG_DEFAULT_CAPACITY,
            scan: ScanPrefs::default(),
            radar: RadarPrefs::default(),
            beacon: BeaconDraft::default(),
        }
    }
}

impl UiSettings {
    /// Parses the file contents. Never fails: returns the settings plus a list of problems
    /// (each problem only resets the affected field, a broken file resets everything).
    pub fn from_json(text: &str) -> (UiSettings, Vec<String>) {
        let mut s = UiSettings::default();
        let mut problems = Vec::new();
        let obj: Map<String, Value> = match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(o)) => o,
            Ok(_) => {
                problems.push("not a JSON object".to_owned());
                return (s, problems);
            }
            Err(e) => {
                problems.push(format!("invalid JSON: {e}"));
                return (s, problems);
            }
        };
        match obj.get("schemaVersion").and_then(Value::as_u64) {
            Some(SCHEMA_VERSION) => {}
            Some(v) => problems.push(format!("unknown schemaVersion {v}, reading what is known")),
            None => problems.push("missing schemaVersion".to_owned()),
        }
        let mut bad = |field: &str, v: &Value| problems.push(format!("{field}: invalid value {v}"));

        if let Some(v) = obj.get("locale") {
            match v {
                Value::Null => {}
                Value::String(l) if Locale::parse(l).is_some() => s.locale = Locale::parse(l),
                other => bad("locale", other),
            }
        }
        if let Some(v) = obj.get("theme") {
            match v.as_str().and_then(ThemePreference::parse) {
                Some(t) => s.theme = t,
                None => bad("theme", v),
            }
        }
        if let Some(v) = obj.get("tab") {
            match v.as_str().and_then(Tab::parse) {
                Some(t) => s.tab = t,
                None => bad("tab", v),
            }
        }
        if let Some(v) = obj.get("logDockHeight") {
            match v.as_f64().filter(|h| h.is_finite()) {
                Some(h) => s.log_dock_height = clean_height(h as f32),
                None => bad("logDockHeight", v),
            }
        }
        if let Some(v) = obj.get("logDockCollapsed") {
            match v.as_bool() {
                Some(b) => s.log_dock_collapsed = Some(b),
                None if v.is_null() => {}
                None => bad("logDockCollapsed", v),
            }
        }
        if let Some(v) = obj.get("logCapacity") {
            match v.as_u64().and_then(clean_capacity) {
                Some(c) => s.log_capacity = c,
                None => bad("logCapacity", v),
            }
        }
        if let Some(v) = obj.get("scan") {
            s.scan = ScanPrefs::from_json(v, &mut problems);
        }
        if let Some(v) = obj.get("radar") {
            s.radar = RadarPrefs::from_json(v, &mut problems);
        }
        if let Some(v) = obj.get("beacon") {
            s.beacon = BeaconDraft::from_json(v, &mut problems);
        }
        (s, problems)
    }

    pub fn to_json(&self) -> String {
        let v = json!({
            "schemaVersion": SCHEMA_VERSION,
            "locale": self.locale.map(Locale::as_str),
            "theme": self.theme.id(),
            "tab": self.tab.id(),
            "logDockHeight": self.log_dock_height,
            "logDockCollapsed": self.log_dock_collapsed,
            "logCapacity": self.log_capacity,
            "scan": self.scan.to_json(),
            "radar": self.radar.to_json(),
            "beacon": self.beacon.to_json(),
        });
        // Serializing a `Value` built from plain fields cannot fail; keep a fallback anyway.
        serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()) + "\n"
    }
}

/// Reads `<dir>/ui-settings.json`. Missing → defaults (info log); unreadable/corrupt → defaults
/// (warning). Field problems are logged as warnings.
pub fn load(dir: &Path) -> UiSettings {
    let path = dir.join(FILE_NAME);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let (s, problems) = UiSettings::from_json(&text);
            for p in problems {
                tracing::warn!(path = %path.display(), "ui settings: {p}");
            }
            s
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!(path = %path.display(), "no ui settings yet, using defaults");
            UiSettings::default()
        }
        Err(e) => {
            tracing::warn!(path = %path.display(), "ui settings unreadable, using defaults: {e}");
            UiSettings::default()
        }
    }
}

/// Writes `<dir>/ui-settings.json` atomically.
pub fn save(dir: &Path, json: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(FILE_NAME);
    let tmp = dir.join(format!("{FILE_NAME}.tmp"));
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let s = UiSettings {
            locale: Some(Locale::Ko),
            theme: ThemePreference::Light,
            tab: Tab::Settings,
            log_dock_height: 333.0,
            log_dock_collapsed: Some(true),
            log_capacity: 100_000,
            scan: ScanPrefs {
                sort_key: crate::model::scan::SortKey::Name,
                detail_width: 480.0,
                ..ScanPrefs::default()
            },
            radar: RadarPrefs {
                range: 5,
                pinned: vec!["AA:BB:CC:DD:EE:FF".into()],
                finder_audio: true,
                ..RadarPrefs::default()
            },
            beacon: BeaconDraft {
                company_id: "004C".into(),
                data: "0215".into(),
            },
        };
        let (back, problems) = UiSettings::from_json(&s.to_json());
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(back, s);
        assert!(s.to_json().contains("\"schemaVersion\": 1"));
        let (d, problems) = UiSettings::from_json(&UiSettings::default().to_json());
        assert!(problems.is_empty());
        assert_eq!(d.locale, None);
    }

    #[test]
    fn corrupt_or_partial_files_fall_back_per_field() {
        let (s, p) = UiSettings::from_json("{ not json");
        assert_eq!(s, UiSettings::default());
        assert_eq!(p.len(), 1);
        let (s, p) = UiSettings::from_json("[1,2]");
        assert_eq!(s, UiSettings::default());
        assert_eq!(p.len(), 1);

        let (s, p) = UiSettings::from_json(
            r#"{"schemaVersion":1,"locale":"fr","theme":"dark","tab":42,"logDockHeight":5,"logDockCollapsed":"yes","logCapacity":0}"#,
        );
        assert_eq!(s.locale, None);
        assert_eq!(s.theme, ThemePreference::Dark);
        assert_eq!(s.tab, Tab::Scan);
        assert_eq!(s.log_dock_height, 120.0, "clamped to the minimum");
        assert_eq!(s.log_dock_collapsed, None);
        assert_eq!(s.log_capacity, BACKEND_LOG_DEFAULT_CAPACITY);
        assert_eq!(p.len(), 4, "{p:?}");

        let (s, p) = UiSettings::from_json(
            r#"{"schemaVersion":1,"scan":{"sortKey":"count","sortDir":"up","filter":{"text":"x"}}}"#,
        );
        assert_eq!(s.scan.sort_key, crate::model::scan::SortKey::Count);
        assert_eq!(s.scan.sort_dir, crate::model::scan::SortDir::Desc);
        assert_eq!(s.scan.filter.text, "x");
        assert_eq!(p, vec![r#"scan.sortDir: invalid value "up""#.to_owned()]);

        let (s, p) =
            UiSettings::from_json(r#"{"schemaVersion":1,"radar":{"range":50,"showLabels":"no"}}"#);
        assert_eq!(s.radar.range, 50);
        assert!(s.radar.show_labels);
        assert_eq!(
            p,
            vec![r#"radar.showLabels: invalid value "no""#.to_owned()]
        );

        let (s, p) =
            UiSettings::from_json(r#"{"schemaVersion":1,"beacon":{"companyId":"004C","data":7}}"#);
        assert_eq!(s.beacon.company_id, "004C");
        assert_eq!(s.beacon.data, "");
        assert_eq!(p, vec!["beacon.data: invalid value 7".to_owned()]);
        // Files from before this field existed still load without a problem.
        let (s, p) = UiSettings::from_json(r#"{"schemaVersion":1}"#);
        assert_eq!(s.beacon, BeaconDraft::default());
        assert!(p.is_empty());

        let (_, p) = UiSettings::from_json(r#"{"theme":"light"}"#);
        assert_eq!(p, vec!["missing schemaVersion".to_owned()]);
    }

    #[test]
    fn save_and_load_files() {
        let dir =
            std::env::temp_dir().join(format!("app-egui-settings-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load(&dir), UiSettings::default(), "missing file → defaults");
        let s = UiSettings {
            theme: ThemePreference::Light,
            ..UiSettings::default()
        };
        save(&dir, &s.to_json()).expect("save");
        assert_eq!(load(&dir), s);
        std::fs::write(dir.join(FILE_NAME), b"\xff\xfe garbage").expect("write");
        assert_eq!(load(&dir), UiSettings::default(), "corrupt → defaults");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
