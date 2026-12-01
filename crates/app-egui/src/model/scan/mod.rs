//! Scanner state.
//!
//! Performance model (docs/ARCHITECTURE.md §10: 200 devices / 500 adverts per second):
//! - Device records live in a `Vec` with an address index and are updated in place; a whole
//!   `scan:batch` is applied in one pass, O(reports). Reports are moved in, not copied.
//! - [`ScanModel::version`] is bumped once per batch; [`view::VisibleRows`] recomputes the
//!   filtered/sorted list only when the version, filter or sort changed.

pub mod adv;
pub mod beacon;
pub mod device;
pub mod distance;
pub mod prefs;
pub mod rssi;
pub mod view;

use std::collections::HashMap;

use ble_core::CoreError;
use ble_core::types::{AdvReport, ScanOptions, ScanStatePayload};

pub use device::{ScanDevice, ScanFilter, SortDir, SortKey};
pub use prefs::ScanPrefs;

/// Upper bound on remembered devices; the least recently seen record is evicted beyond this.
pub const MAX_DEVICES: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanPending {
    Starting,
    Stopping,
}

#[derive(Debug)]
pub struct ScanModel {
    pub running: bool,
    pub pending: Option<ScanPending>,
    /// Why the scan stopped (backend `scan:state` error), shown on the status item.
    pub error: Option<String>,
    pub options: ScanOptions,
    pub filter: ScanFilter,
    pub sort_key: SortKey,
    pub sort_dir: SortDir,
    /// Width (px) of the detail panel (persisted with the other preferences).
    pub detail_width: f32,
    /// Whether the backend delivers raw advertising data (`AdapterInfo.rawAdvertisingSupported`;
    /// `true` until known). Without it the connectable flag is unknown, so the "Connectable only"
    /// filter cannot apply (see [`ScanModel::set_raw_advertising`]).
    pub raw_advertising: bool,
    /// Total adverts received since the last clear.
    pub total_adverts: u64,
    devices: Vec<ScanDevice>,
    index: HashMap<String, usize>,
    /// Bumped whenever device data changed.
    version: u64,
    /// Bumped whenever device slots changed (added / evicted / cleared): indices are only
    /// stable while this stays the same.
    layout: u64,
}

impl Default for ScanModel {
    fn default() -> Self {
        // Defaults of the persisted scan preferences.
        let defaults = ScanPrefs::default();
        ScanModel {
            running: false,
            pending: None,
            error: None,
            options: defaults.options,
            filter: defaults.filter,
            sort_key: defaults.sort_key,
            sort_dir: defaults.sort_dir,
            detail_width: defaults.detail_width,
            raw_advertising: true,
            total_adverts: 0,
            devices: Vec::new(),
            index: HashMap::new(),
            version: 0,
            layout: 0,
        }
    }
}

impl ScanModel {
    /// The persisted preferences.
    pub fn prefs(&self) -> ScanPrefs {
        ScanPrefs {
            options: self.options,
            filter: self.filter.clone(),
            sort_key: self.sort_key,
            sort_dir: self.sort_dir,
            detail_width: self.detail_width,
        }
    }

    /// Restores persisted preferences (start-up).
    pub fn set_prefs(&mut self, p: ScanPrefs) {
        self.options = p.options;
        self.filter = p.filter;
        self.sort_key = p.sort_key;
        self.sort_dir = p.sort_dir;
        self.detail_width = prefs::clean_detail_width(p.detail_width);
    }

    /// Options actually sent with `scan_start`: the user's Extended and Passive choices are kept
    /// as they are, but only requested when the backend supports them (`None` = not known yet →
    /// as chosen). A backend without Passive scan always gets `active: true`.
    pub fn start_options(
        &self,
        extended_supported: Option<bool>,
        passive_supported: Option<bool>,
    ) -> ScanOptions {
        ScanOptions {
            active: self.options.active || !passive_supported.unwrap_or(true),
            extended: self.options.extended && extended_supported.unwrap_or(true),
        }
    }

    /// Records whether the backend reports raw advertising data. Without it "connectable" is
    /// unknown (a placeholder `false`), so a stored "Connectable only" filter would hide every
    /// device: it is cleared, and the filter bar keeps it disabled. Idempotent; the scanner
    /// is called from [`crate::model::Model`]'s single adapter-info entry point (event or refresh).
    pub fn set_raw_advertising(&mut self, supported: bool) {
        self.raw_advertising = supported;
        if !supported {
            self.filter.connectable_only = false;
        }
    }

    /// Number of known devices.
    pub fn device_count(&self) -> usize {
        self.devices.len()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn layout(&self) -> u64 {
        self.layout
    }

    pub fn devices(&self) -> &[ScanDevice] {
        &self.devices
    }

    pub fn device_at(&self, i: usize) -> Option<&ScanDevice> {
        self.devices.get(i)
    }

    pub fn device(&self, address: &str) -> Option<&ScanDevice> {
        self.index.get(address).and_then(|&i| self.devices.get(i))
    }

    /// `scan:batch`
    pub fn apply_batch(&mut self, batch: Vec<AdvReport>) {
        if batch.is_empty() {
            return;
        }
        self.total_adverts += batch.len() as u64;
        for r in batch {
            match self.index.get(&r.address) {
                Some(&i) => {
                    self.devices[i].apply(r);
                }
                None => {
                    if self.devices.len() >= MAX_DEVICES {
                        self.evict_oldest();
                    }
                    let d = ScanDevice::new(r);
                    self.index.insert(d.address.clone(), self.devices.len());
                    self.devices.push(d);
                    self.layout += 1;
                }
            }
        }
        self.version += 1;
    }

    fn evict_oldest(&mut self) {
        let Some(oldest) = self
            .devices
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.last_seen.total_cmp(&b.1.last_seen))
            .map(|(i, _)| i)
        else {
            return;
        };
        let gone = self.devices.swap_remove(oldest);
        self.index.remove(&gone.address);
        if let Some(moved) = self.devices.get(oldest) {
            self.index.insert(moved.address.clone(), oldest);
        }
        self.layout += 1;
    }

    /// Forgets every device.
    pub fn clear(&mut self) {
        self.devices.clear();
        self.index.clear();
        self.total_adverts = 0;
        self.version += 1;
        self.layout += 1;
    }

    /// `scan:state` — the backend stopped the scan by itself (radio off, ...).
    pub fn apply_state(&mut self, s: &ScanStatePayload) {
        self.running = s.running;
        self.error = if s.running { None } else { s.error.clone() };
        self.pending = None;
    }

    /// Result of `scan_is_running` at start-up.
    pub fn set_running(&mut self, running: bool) {
        self.running = running;
    }

    /// Returns `false` (and does nothing) while another start/stop is in flight.
    pub fn begin(&mut self, what: ScanPending) -> bool {
        if self.pending.is_some() {
            return false;
        }
        self.pending = Some(what);
        true
    }

    /// A start/stop command finished. On failure the running flag is left as it was.
    pub fn finish(&mut self, what: ScanPending, result: &Result<(), CoreError>) {
        if self.pending == Some(what) {
            self.pending = None;
        }
        if result.is_ok() {
            self.running = what == ScanPending::Starting;
            if self.running {
                self.error = None;
            }
        }
    }

    /// Column header click: same key toggles the direction, a new key starts with its natural
    /// direction.
    pub fn toggle_sort(&mut self, key: SortKey) {
        if self.sort_key == key {
            self.sort_dir = match self.sort_dir {
                SortDir::Asc => SortDir::Desc,
                SortDir::Desc => SortDir::Asc,
            };
        } else {
            self.sort_key = key;
            self.sort_dir = key.natural_dir();
        }
    }
}

#[cfg(test)]
pub(crate) fn adv(address: &str) -> AdvReport {
    AdvReport {
        address: address.into(),
        ..device::tests::adv()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_distinct_addresses() {
        let mut m = ScanModel::default();
        m.apply_batch(vec![
            adv("AA:00:00:00:00:01"),
            adv("AA:00:00:00:00:02"),
            adv("AA:00:00:00:00:01"),
        ]);
        m.apply_batch(vec![adv("AA:00:00:00:00:02"), adv("AA:00:00:00:00:03")]);
        assert_eq!(m.device_count(), 3);
        assert_eq!(m.total_adverts, 5);
        assert_eq!(m.version(), 2);
        assert_eq!(m.device("AA:00:00:00:00:01").map(|d| d.adv_count), Some(2));
        m.apply_batch(vec![]);
        assert_eq!(m.version(), 2, "empty batch changes nothing");
        m.clear();
        assert_eq!(m.device_count(), 0);
        assert_eq!(m.total_adverts, 0);
        assert!(m.device("AA:00:00:00:00:01").is_none());
    }

    #[test]
    fn evicts_least_recently_seen_beyond_max() {
        let mut m = ScanModel::default();
        let batch: Vec<AdvReport> = (0..MAX_DEVICES)
            .map(|i| AdvReport {
                ts_ms: i as f64,
                ..adv(&format!("AA:00:00:00:{:02X}:{:02X}", i / 256, i % 256))
            })
            .collect();
        m.apply_batch(batch);
        // Refresh the first one so the second becomes the oldest.
        m.apply_batch(vec![AdvReport {
            ts_ms: 1e9,
            ..adv("AA:00:00:00:00:00")
        }]);
        m.apply_batch(vec![AdvReport {
            ts_ms: 2e9,
            ..adv("BB:00:00:00:00:00")
        }]);
        assert_eq!(m.device_count(), MAX_DEVICES);
        assert!(m.device("AA:00:00:00:00:01").is_none(), "oldest evicted");
        assert!(m.device("AA:00:00:00:00:00").is_some());
        assert!(m.device("BB:00:00:00:00:00").is_some());
        // The index still points at the right records after the swap-remove.
        for d in m.devices() {
            assert_eq!(m.device(&d.address).map(|x| &x.address), Some(&d.address));
        }
    }

    #[test]
    fn start_stop_lifecycle() {
        let mut m = ScanModel::default();
        assert!(m.begin(ScanPending::Starting));
        assert!(!m.begin(ScanPending::Stopping), "one command at a time");
        m.finish(ScanPending::Starting, &Ok(()));
        assert!(m.running);
        assert_eq!(m.pending, None);

        assert!(m.begin(ScanPending::Stopping));
        m.finish(ScanPending::Stopping, &Err(CoreError::busy("x")));
        assert!(m.running, "failed stop keeps running");
        assert_eq!(m.pending, None);

        m.apply_state(&ScanStatePayload {
            running: false,
            error: Some("radio off".into()),
        });
        assert!(!m.running);
        assert_eq!(m.error.as_deref(), Some("radio off"));
        assert!(m.begin(ScanPending::Starting));
        m.finish(
            ScanPending::Starting,
            &Err(CoreError::adapter_unavailable("none")),
        );
        assert!(!m.running);
        assert_eq!(
            m.error.as_deref(),
            Some("radio off"),
            "kept until a start succeeds"
        );
        assert!(m.begin(ScanPending::Starting));
        m.finish(ScanPending::Starting, &Ok(()));
        assert_eq!(m.error, None, "a successful start clears the old error");
    }

    #[test]
    fn extended_is_only_requested_when_supported() {
        let mut m = ScanModel::default();
        assert!(m.options.extended);
        assert!(!m.start_options(Some(false), None).extended);
        assert!(m.options.extended, "the stored choice is kept");
        assert!(m.start_options(Some(true), None).extended);
        assert!(
            m.start_options(None, None).extended,
            "unknown adapter → as chosen"
        );
        m.options.extended = false;
        assert!(!m.start_options(Some(true), None).extended);
        m.options.active = false;
        assert!(!m.start_options(Some(true), Some(true)).active);
        assert!(!m.start_options(Some(true), None).active);
        assert!(
            m.start_options(Some(true), Some(false)).active,
            "no Passive scan on this backend → never send active:false"
        );
        assert!(!m.options.active, "the stored choice is kept");
    }

    #[test]
    fn without_raw_advertising_connectable_only_is_cleared() {
        let mut m = ScanModel::default();
        m.filter.connectable_only = true;
        m.set_raw_advertising(true);
        assert!(m.filter.connectable_only);
        m.set_raw_advertising(false);
        assert!(!m.raw_advertising && !m.filter.connectable_only);
    }

    #[test]
    fn prefs_round_trip_through_the_model() {
        let mut m = ScanModel::default();
        assert_eq!(m.prefs(), ScanPrefs::default());
        let mut p = ScanPrefs::default();
        p.filter.text = "abc".into();
        p.sort_key = SortKey::Name;
        p.detail_width = 10.0;
        m.set_prefs(p.clone());
        assert_eq!(m.filter.text, "abc");
        assert_eq!(m.sort_key, SortKey::Name);
        assert_eq!(m.detail_width, prefs::DETAIL_MIN_WIDTH, "clamped");
    }

    #[test]
    fn toggles_sort() {
        let mut m = ScanModel::default();
        assert_eq!((m.sort_key, m.sort_dir), (SortKey::Rssi, SortDir::Desc));
        m.toggle_sort(SortKey::Rssi);
        assert_eq!(m.sort_dir, SortDir::Asc);
        m.toggle_sort(SortKey::Name);
        assert_eq!((m.sort_key, m.sort_dir), (SortKey::Name, SortDir::Asc));
        m.toggle_sort(SortKey::LastSeen);
        assert_eq!(m.sort_dir, SortDir::Desc);
    }
}
