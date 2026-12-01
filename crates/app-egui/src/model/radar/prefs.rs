//! Persisted radar settings: the optional `radar` object of
//! `ui-settings.json`, read with a lenient merge.

use serde_json::{Map, Value, json};

use super::finder::{FinderVolume, TrendWindow};
use super::math::RADAR_RANGES;
use crate::model::scan::distance::{DEFAULT_PATH_LOSS, DEFAULT_REF_POWER, clamp_path_loss};

/// Width (px) of the radar's detail panel and its resize range (`SplitPane min/max`).
pub const RADAR_DETAIL_DEFAULT_WIDTH: f32 = 360.0;
pub const RADAR_DETAIL_MIN_WIDTH: f32 = 280.0;
pub const RADAR_DETAIL_MAX_WIDTH: f32 = 720.0;
/// Reference power input range (dBm).
pub const REF_POWER_MIN: i32 = -100;
pub const REF_POWER_MAX: i32 = -20;
/// Fade / remove input ranges (s).
pub const FADE_MIN_S: u32 = 1;
pub const FADE_MAX_S: u32 = 600;
pub const REMOVE_MIN_S: u32 = 2;
pub const REMOVE_MAX_S: u32 = 3600;

#[derive(Debug, Clone, PartialEq)]
pub struct RadarPrefs {
    /// Maximum range (m), one of [`RADAR_RANGES`].
    pub range: u32,
    /// Path loss exponent n, 2.0 … 4.0.
    pub path_loss: f64,
    /// Default 1 m reference power (dBm) for devices without Tx Power / beacon calibration.
    pub ref_power: i32,
    /// Blips start dimming after this many seconds without an advert.
    pub fade_after_sec: u32,
    /// Blips are removed after this many seconds without an advert (pinned stay, dimmed).
    pub remove_after_sec: u32,
    pub show_labels: bool,
    /// Pinned devices (shown in the "pinned" colour, never removed).
    pub pinned: Vec<String>,
    /// Width (px) of the radar's detail panel.
    pub detail_width: f32,
    /// Finder: time window of the trend fit.
    pub finder_window: TrendWindow,
    /// Finder: audio cue enabled (still needs a gesture this session).
    pub finder_audio: bool,
    pub finder_volume: FinderVolume,
}

impl Default for RadarPrefs {
    fn default() -> Self {
        RadarPrefs {
            range: 20,
            path_loss: DEFAULT_PATH_LOSS,
            ref_power: DEFAULT_REF_POWER as i32,
            fade_after_sec: 10,
            remove_after_sec: 30,
            show_labels: true,
            pinned: Vec::new(),
            detail_width: RADAR_DETAIL_DEFAULT_WIDTH,
            finder_window: TrendWindow::Normal,
            finder_audio: false,
            finder_volume: FinderVolume::Medium,
        }
    }
}

/// JavaScript `Math.round` (halves toward +∞), as used for clamping integers.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn clamp_int(v: f64, lo: i64, hi: i64) -> i64 {
    (js_round(v) as i64).clamp(lo, hi)
}

/// Sanitizes timings: fade 1…600 s, remove fade+1…3600 s; non-finite → defaults.
pub fn sanitize_timing(fade: f64, remove: f64) -> (u32, u32) {
    let d = RadarPrefs::default();
    let f = clamp_int(
        if fade.is_finite() {
            fade
        } else {
            f64::from(d.fade_after_sec)
        },
        i64::from(FADE_MIN_S),
        i64::from(FADE_MAX_S),
    );
    let r = clamp_int(
        if remove.is_finite() {
            remove
        } else {
            f64::from(d.remove_after_sec)
        },
        f + 1,
        i64::from(REMOVE_MAX_S),
    );
    (f as u32, r as u32)
}

/// Detail panel width within the resizable range; non-finite → default.
pub fn clean_detail_width(w: f32) -> f32 {
    if w.is_finite() {
        w.clamp(RADAR_DETAIL_MIN_WIDTH, RADAR_DETAIL_MAX_WIDTH)
    } else {
        RADAR_DETAIL_DEFAULT_WIDTH
    }
}

impl RadarPrefs {
    pub fn set_range(&mut self, r: u32) {
        if RADAR_RANGES.contains(&r) {
            self.range = r;
        }
    }

    /// Clamped to 2.0 … 4.0 and rounded to 0.1.
    pub fn set_path_loss(&mut self, n: f64) {
        self.path_loss = js_round(clamp_path_loss(n) * 10.0) / 10.0;
    }

    pub fn set_ref_power(&mut self, dbm: f64) {
        self.ref_power = clamp_int(dbm, i64::from(REF_POWER_MIN), i64::from(REF_POWER_MAX)) as i32;
    }

    pub fn set_timing(&mut self, fade: f64, remove: f64) {
        (self.fade_after_sec, self.remove_after_sec) = sanitize_timing(fade, remove);
    }

    pub fn is_pinned(&self, address: &str) -> bool {
        self.pinned.iter().any(|a| a == address)
    }

    pub fn toggle_pin(&mut self, address: &str) {
        if let Some(i) = self.pinned.iter().position(|a| a == address) {
            self.pinned.remove(i);
        } else {
            self.pinned.push(address.to_owned());
        }
    }

    /// "Restore defaults": pins, panel width and the finder preferences (set in the finder
    /// itself) are kept.
    pub fn reset(&mut self) {
        let keep = std::mem::take(self);
        *self = RadarPrefs {
            pinned: keep.pinned,
            detail_width: keep.detail_width,
            finder_window: keep.finder_window,
            finder_audio: keep.finder_audio,
            finder_volume: keep.finder_volume,
            ..RadarPrefs::default()
        };
    }

    /// Reads the `radar` object. Every field is checked on its own, a bad
    /// or missing field keeps its default. Problems are appended to `problems`.
    pub fn from_json(v: &Value, problems: &mut Vec<String>) -> RadarPrefs {
        let mut s = RadarPrefs::default();
        let Some(obj) = v.as_object() else {
            problems.push(format!("radar: invalid value {v}"));
            return s;
        };
        let mut bad =
            |field: &str, v: &Value| problems.push(format!("radar.{field}: invalid value {v}"));
        let num = |o: &Map<String, Value>, k: &str| o.get(k).and_then(Value::as_f64);

        if let Some(v) = obj.get("range") {
            match v
                .as_u64()
                .and_then(|r| u32::try_from(r).ok())
                .filter(|r| RADAR_RANGES.contains(r))
            {
                Some(r) => s.range = r,
                None => bad("range", v),
            }
        }
        if let Some(v) = obj.get("pathLoss") {
            match v.as_f64() {
                Some(n) => s.path_loss = clamp_path_loss(n),
                None => bad("pathLoss", v),
            }
        }
        if let Some(v) = obj.get("refPower") {
            match v.as_f64() {
                Some(n) => s.set_ref_power(n),
                None => bad("refPower", v),
            }
        }
        for key in ["fadeAfterSec", "removeAfterSec"] {
            if let Some(v) = obj.get(key)
                && !v.is_number()
            {
                bad(key, v);
            }
        }
        (s.fade_after_sec, s.remove_after_sec) = sanitize_timing(
            num(obj, "fadeAfterSec").unwrap_or(f64::from(s.fade_after_sec)),
            num(obj, "removeAfterSec").unwrap_or(f64::from(s.remove_after_sec)),
        );
        if let Some(v) = obj.get("showLabels") {
            match v.as_bool() {
                Some(b) => s.show_labels = b,
                None => bad("showLabels", v),
            }
        }
        if let Some(v) = obj.get("pinned") {
            match v.as_array() {
                // Non-string entries are dropped.
                Some(a) => {
                    s.pinned = a
                        .iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect()
                }
                None => bad("pinned", v),
            }
        }
        if let Some(v) = obj.get("detailWidth") {
            match v.as_f64().filter(|w| w.is_finite() && *w > 0.0) {
                Some(w) => s.detail_width = clean_detail_width(w as f32),
                None => bad("detailWidth", v),
            }
        }
        if let Some(v) = obj.get("finderWindow") {
            match v.as_str().and_then(TrendWindow::parse) {
                Some(w) => s.finder_window = w,
                None => bad("finderWindow", v),
            }
        }
        if let Some(v) = obj.get("finderAudio") {
            match v.as_bool() {
                Some(b) => s.finder_audio = b,
                None => bad("finderAudio", v),
            }
        }
        if let Some(v) = obj.get("finderVolume") {
            match v.as_str().and_then(FinderVolume::parse) {
                Some(x) => s.finder_volume = x,
                None => bad("finderVolume", v),
            }
        }
        s
    }

    pub fn to_json(&self) -> Value {
        json!({
            "range": self.range,
            "pathLoss": self.path_loss,
            "refPower": self.ref_power,
            "fadeAfterSec": self.fade_after_sec,
            "removeAfterSec": self.remove_after_sec,
            "showLabels": self.show_labels,
            "pinned": self.pinned,
            "detailWidth": self.detail_width,
            "finderWindow": self.finder_window.id(),
            "finderAudio": self.finder_audio,
            "finderVolume": self.finder_volume.id(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let mut p = RadarPrefs::default();
        p.set_range(50);
        p.set_path_loss(3.13);
        p.set_ref_power(-65.4);
        p.set_timing(5.0, 12.0);
        p.show_labels = false;
        p.toggle_pin("AA:BB");
        p.detail_width = 400.0;
        p.finder_window = TrendWindow::Long;
        p.finder_audio = true;
        p.finder_volume = FinderVolume::High;
        let mut problems = Vec::new();
        let back = RadarPrefs::from_json(&p.to_json(), &mut problems);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(back, p);
        assert_eq!(back.path_loss, 3.1);
        assert_eq!(back.ref_power, -65);
    }

    #[test]
    fn setters_clamp_like_the_store() {
        let mut p = RadarPrefs::default();
        p.set_range(7);
        assert_eq!(p.range, 20, "not a selectable range → unchanged");
        p.set_path_loss(9.0);
        assert_eq!(p.path_loss, 4.0);
        p.set_path_loss(f64::NAN);
        assert_eq!(p.path_loss, 2.5);
        p.set_ref_power(-5.0);
        assert_eq!(p.ref_power, -20);
        p.set_ref_power(-59.5);
        assert_eq!(p.ref_power, -59, "Math.round");
        p.set_timing(0.0, 0.0);
        assert_eq!((p.fade_after_sec, p.remove_after_sec), (1, 2));
        p.set_timing(30.0, 10.0);
        assert_eq!(
            (p.fade_after_sec, p.remove_after_sec),
            (30, 31),
            "remove > fade"
        );
        p.set_timing(f64::NAN, 99999.0);
        assert_eq!((p.fade_after_sec, p.remove_after_sec), (10, 3600));
        p.toggle_pin("A");
        p.toggle_pin("B");
        p.toggle_pin("A");
        assert_eq!(p.pinned, ["B"]);
        assert!(p.is_pinned("B") && !p.is_pinned("A"));
    }

    #[test]
    fn reset_keeps_pins_width_and_finder_prefs() {
        let mut p = RadarPrefs {
            range: 5,
            path_loss: 3.0,
            ref_power: -70,
            show_labels: false,
            pinned: vec!["X".into()],
            detail_width: 500.0,
            finder_window: TrendWindow::Short,
            finder_audio: true,
            finder_volume: FinderVolume::Low,
            ..RadarPrefs::default()
        };
        p.reset();
        assert_eq!(p.range, 20);
        assert_eq!(p.path_loss, 2.5);
        assert_eq!(p.ref_power, -59);
        assert!(p.show_labels);
        assert_eq!(p.pinned, ["X"]);
        assert_eq!(p.detail_width, 500.0);
        assert_eq!(p.finder_window, TrendWindow::Short);
        assert!(p.finder_audio);
        assert_eq!(p.finder_volume, FinderVolume::Low);
    }

    #[test]
    fn lenient_merge_per_field() {
        let mut problems = Vec::new();
        let v: Value = serde_json::from_str(
            r#"{"range":7,"pathLoss":1.0,"refPower":"x","fadeAfterSec":40,"removeAfterSec":20,
                "showLabels":1,"pinned":["A",3,"B"],"detailWidth":-1,"finderWindow":"huge",
                "finderAudio":true,"finderVolume":"low"}"#,
        )
        .expect("json");
        let p = RadarPrefs::from_json(&v, &mut problems);
        assert_eq!(p.range, 20);
        assert_eq!(p.path_loss, 2.0, "clamped, not rejected");
        assert_eq!(p.ref_power, -59);
        assert_eq!((p.fade_after_sec, p.remove_after_sec), (40, 41));
        assert!(p.show_labels);
        assert_eq!(p.pinned, ["A", "B"]);
        assert_eq!(p.detail_width, RADAR_DETAIL_DEFAULT_WIDTH);
        assert_eq!(p.finder_window, TrendWindow::Normal);
        assert!(p.finder_audio);
        assert_eq!(p.finder_volume, FinderVolume::Low);
        assert_eq!(problems.len(), 5, "{problems:?}");
        let mut problems = Vec::new();
        assert_eq!(
            RadarPrefs::from_json(&Value::Bool(true), &mut problems),
            RadarPrefs::default()
        );
        assert_eq!(problems.len(), 1);
    }
}
