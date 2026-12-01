//! Filtered + sorted device list for the scanner table (visible devices and
//! per-filter device counts).
//!
//! Values update live; the ORDER is recomputed immediately when the filter/sort changes or
//! devices appear/disappear, and at most once per [`RESORT_S`] otherwise (rows don't jump
//! constantly). Nothing is recomputed while the model version, filter and sort are unchanged.

use super::ScanModel;
use super::device::{DeviceFilter, ScanFilter, SortDir, SortKey, compare_devices};

/// Minimum time between re-sorts when only values changed (seconds).
pub const RESORT_S: f64 = 1.0;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    filter: ScanFilter,
    sort_key: SortKey,
    sort_dir: SortDir,
}

#[derive(Debug, Default)]
pub struct VisibleRows {
    /// Indices into [`ScanModel::devices`], in display order.
    rows: Vec<usize>,
    key: Option<Key>,
    version: Option<u64>,
    layout: u64,
    sorted_at: f64,
    /// Display rank per device index at the last full sort (`u32::MAX` = not listed).
    rank: Vec<u32>,
    /// Number of listed devices at the last full sort.
    ranked: usize,
}

impl VisibleRows {
    /// Brings the list up to date; `now` in seconds (any monotonic clock). Returns true if it
    /// recomputed anything.
    pub fn update(&mut self, m: &ScanModel, now: f64) -> bool {
        let key = Key {
            filter: m.filter.clone(),
            sort_key: m.sort_key,
            sort_dir: m.sort_dir,
        };
        let same_key = self.key.as_ref() == Some(&key);
        if same_key && self.version == Some(m.version()) {
            return false;
        }
        let devices = m.devices();
        let matcher = DeviceFilter::new(&key.filter);
        self.rows.clear();
        self.rows
            .extend((0..devices.len()).filter(|&i| matcher.matches(&devices[i])));

        let same_set = same_key
            && self.layout == m.layout()
            && self.ranked == self.rows.len()
            && self
                .rows
                .iter()
                .all(|&i| self.rank.get(i).is_some_and(|&r| r != u32::MAX));
        if same_set && now - self.sorted_at < RESORT_S {
            let rank = &self.rank;
            self.rows.sort_unstable_by_key(|&i| rank[i]);
        } else {
            self.rows.sort_by(|&a, &b| {
                compare_devices(key.sort_key, key.sort_dir, &devices[a], &devices[b])
            });
            self.rank.clear();
            self.rank.resize(devices.len(), u32::MAX);
            for (pos, &i) in self.rows.iter().enumerate() {
                self.rank[i] = pos as u32;
            }
            self.ranked = self.rows.len();
            self.sorted_at = now;
            self.layout = m.layout();
        }
        self.key = Some(key);
        self.version = Some(m.version());
        true
    }

    pub fn rows(&self) -> &[usize] {
        &self.rows
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Position of `address` in the list.
    pub fn position(&self, m: &ScanModel, address: &str) -> Option<usize> {
        self.rows
            .iter()
            .position(|&i| m.device_at(i).is_some_and(|d| d.address == address))
    }
}

#[cfg(test)]
mod tests {
    use super::super::adv;
    use super::*;
    use ble_core::types::AdvReport;

    fn addrs(v: &VisibleRows, m: &ScanModel) -> Vec<String> {
        v.rows()
            .iter()
            .filter_map(|&i| m.device_at(i).map(|d| d.address.clone()))
            .collect()
    }

    fn rep(addr: &str, rssi: i16, ts: f64) -> AdvReport {
        AdvReport {
            rssi,
            ts_ms: ts,
            ..adv(addr)
        }
    }

    #[test]
    fn sorts_filters_and_throttles_reordering() {
        let mut m = ScanModel::default();
        m.apply_batch(vec![
            rep("A", -80, 0.0),
            rep("B", -40, 0.0),
            rep("C", -60, 0.0),
        ]);
        let mut v = VisibleRows::default();
        assert!(v.update(&m, 0.0));
        assert_eq!(addrs(&v, &m), ["B", "C", "A"]);
        assert!(!v.update(&m, 0.1), "nothing changed → no work");

        // A gets much stronger, but within the re-sort window the order stays.
        for _ in 0..30 {
            m.apply_batch(vec![rep("A", -20, 1.0)]);
        }
        assert!(v.update(&m, 0.5));
        assert_eq!(addrs(&v, &m), ["B", "C", "A"]);
        m.apply_batch(vec![rep("A", -20, 1.0)]);
        v.update(&m, 1.2);
        assert_eq!(addrs(&v, &m), ["A", "B", "C"], "re-sorted after the window");

        // A new device re-sorts at once.
        m.apply_batch(vec![rep("D", -10, 2.0)]);
        v.update(&m, 1.3);
        assert_eq!(addrs(&v, &m), ["D", "A", "B", "C"]);

        // Sort / filter changes apply immediately.
        m.toggle_sort(SortKey::Address);
        v.update(&m, 1.4);
        assert_eq!(addrs(&v, &m), ["A", "B", "C", "D"]);
        m.filter.text = "c".into();
        v.update(&m, 1.5);
        assert_eq!(addrs(&v, &m), ["C"]);
        assert_eq!(v.position(&m, "C"), Some(0));
        assert_eq!(v.position(&m, "A"), None);
        m.clear();
        v.update(&m, 1.6);
        assert!(v.is_empty());
    }
}
