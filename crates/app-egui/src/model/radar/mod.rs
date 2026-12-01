//! Radar tab state (ARCHITECTURE §6 / §6.1). Filters are shared with the scanner (`ScanModel::filter`), the selection
//! with `UiModel::selected_address`.
//!
//! Finder mode (find one device by walking around): the target address is runtime-only; the
//! trend window, sound toggle and volume are persisted. Sound only plays once the user made a
//! gesture this session (`finder_audio_armed`): opening the finder from a button or switching
//! the sound on ("no surprise beep").

pub mod blips;
pub mod finder;
pub mod math;
pub mod prefs;

pub use prefs::RadarPrefs;

#[derive(Debug, Default)]
pub struct RadarModel {
    /// Persisted settings (`ui-settings.json` → `radar`).
    pub prefs: RadarPrefs,
    /// Finder target (runtime only). `Some` = the radar tab shows the finder instead of the radar.
    pub finder_target: Option<String>,
    /// The user made a gesture this session that allows sound (runtime only).
    pub finder_audio_armed: bool,
}

impl RadarModel {
    /// Opens the finder for a device. Call from a user action (click).
    pub fn open_finder(&mut self, address: &str) {
        self.finder_target = Some(address.to_owned());
        self.finder_audio_armed = true;
    }

    pub fn close_finder(&mut self) {
        self.finder_target = None;
    }

    pub fn set_finder_audio(&mut self, on: bool) {
        self.prefs.finder_audio = on;
        if on {
            self.finder_audio_armed = true;
        }
    }

    pub fn is_finding(&self, address: &str) -> bool {
        self.finder_target.as_deref() == Some(address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finder_lifecycle_and_audio_arming() {
        let mut m = RadarModel::default();
        assert!(!m.finder_audio_armed);
        m.set_finder_audio(false);
        assert!(
            !m.finder_audio_armed,
            "switching off is not a gesture for sound"
        );
        m.open_finder("AA");
        assert!(m.is_finding("AA") && !m.is_finding("BB"));
        assert!(m.finder_audio_armed);
        m.close_finder();
        assert_eq!(m.finder_target, None);
        let mut m = RadarModel::default();
        m.set_finder_audio(true);
        assert!(m.prefs.finder_audio && m.finder_audio_armed);
    }
}
