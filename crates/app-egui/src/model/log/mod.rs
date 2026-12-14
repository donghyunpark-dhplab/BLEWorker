//! Packet-log UI buffer (ARCHITECTURE §3.6).
//!
//! - `entries`: the most recent entries (at most [`ui_capacity`] of the backend capacity,
//!   default 50,000; oldest dropped first), seq ascending. Filled by an initial `log_query` and
//!   then `log:batch` ([`LogModel::ingest`]); entries already held (seq ≤ last seen) are skipped.
//! - The view (what the table shows) is `entries` filtered by `filter`. Without a filter it *is*
//!   `entries` (no copy); with one it is a list of logical positions maintained incrementally:
//!   a batch filters only its new entries, front eviction drops the head. Only a filter change
//!   rescans the buffer. Every per-frame accessor is O(1) / O(log n).
//! - Selection (by seq), auto-scroll flag, recording path, distinct addresses (for the address
//!   filter) and the backend ring-buffer capacity (persisted in `ui-settings.json`) live here.

pub mod filter;
pub mod format;

use std::collections::{BTreeSet, VecDeque};

use ble_core::types::{LogEntry, LogFilter};

use ble_core::logbook::CompiledFilter;
use filter::{is_active, lower_bound_seq};

/// The UI keeps at most this many entries.
pub const UI_LOG_MAX: usize = 50_000;
/// Backend default (ARCHITECTURE §3.6).
pub const BACKEND_LOG_DEFAULT_CAPACITY: u32 = 500_000;
/// Choices offered by the settings screen (`BACKEND_LOG_CAPACITY_OPTIONS`).
pub const BACKEND_LOG_CAPACITY_OPTIONS: [u32; 6] =
    [50_000, 100_000, 250_000, 500_000, 1_000_000, 2_000_000];

/// UI buffer size: never more than the backend keeps, never more than [`UI_LOG_MAX`].
pub fn ui_capacity(backend_capacity: u32) -> usize {
    usize::try_from(backend_capacity)
        .unwrap_or(usize::MAX)
        .clamp(1, UI_LOG_MAX)
}

/// A stored capacity if the core accepts it (`1..=logbook::MAX_CAPACITY`: a positive
/// integer up to the core's upper bound).
pub fn clean_capacity(n: u64) -> Option<u32> {
    let max = ble_core::logbook::MAX_CAPACITY as u64;
    (1..=max)
        .contains(&n)
        .then(|| u32::try_from(n).ok())
        .flatten()
}

/// Keyboard navigation in the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    Home,
    End,
}

#[derive(Debug)]
pub struct LogModel {
    entries: VecDeque<LogEntry>,
    /// Logical position of `entries[0]` (grows with every eviction).
    base: u64,
    /// `None` = no filter (view = entries); else logical positions of matching entries.
    view: Option<VecDeque<u64>>,
    filter: LogFilter,
    /// `None` while the filter matches everything.
    compiled: Option<CompiledFilter>,
    /// Entries received since start (including ones dropped from the UI buffer or cleared).
    pub received: u64,
    addresses: BTreeSet<String>,
    selected: Option<u64>,
    autoscroll: bool,
    /// JSONL recording file, `None` when not recording.
    pub recording_path: Option<String>,
    capacity: u32,
    last_seq: u64,
    /// While the initial `log_query` runs, batches are parked in `early`.
    loading: bool,
    early: Vec<LogEntry>,
    /// View rows dropped from the front since the last [`LogModel::take_view_trimmed`].
    view_trimmed: usize,
}

impl Default for LogModel {
    fn default() -> Self {
        LogModel::new(BACKEND_LOG_DEFAULT_CAPACITY)
    }
}

impl LogModel {
    pub fn new(capacity: u32) -> LogModel {
        LogModel {
            entries: VecDeque::new(),
            base: 0,
            view: None,
            filter: LogFilter::default(),
            compiled: None,
            received: 0,
            addresses: BTreeSet::new(),
            selected: None,
            autoscroll: true,
            recording_path: None,
            capacity: capacity.max(1),
            last_seq: 0,
            loading: false,
            early: Vec::new(),
            view_trimmed: 0,
        }
    }

    // ───────────────────────── ingest ─────────────────────────

    /// The initial `log_query` was sent: park batches until [`Self::finish_initial_load`].
    pub fn begin_initial_load(&mut self) {
        self.loading = true;
    }

    /// Applies the initial query result (if it succeeded), then the batches that arrived
    /// meanwhile (overlap is de-duplicated by seq).
    pub fn finish_initial_load(&mut self, initial: Option<Vec<LogEntry>>) {
        self.loading = false;
        if let Some(initial) = initial {
            self.ingest(initial);
        }
        let mut early = std::mem::take(&mut self.early);
        early.sort_by_key(|e| e.seq);
        self.ingest(early);
    }

    /// `log:batch`: appends entries newer than what is held, trims the front, updates the view
    /// incrementally. Cost is O(batch), independent of the buffer size.
    pub fn ingest(&mut self, batch: Vec<LogEntry>) {
        if self.loading {
            self.early.extend(batch);
            return;
        }
        let max = ui_capacity(self.capacity);
        let fresh: Vec<LogEntry> = batch
            .into_iter()
            .filter(|e| {
                if e.seq <= self.last_seq {
                    return false;
                }
                self.last_seq = e.seq;
                true
            })
            .collect();
        if fresh.is_empty() {
            return;
        }
        self.received += fresh.len() as u64;
        for e in &fresh {
            if let Some(a) = &e.address
                && !self.addresses.contains(a)
            {
                self.addresses.insert(a.clone());
            }
        }
        // Entries that would be evicted within this batch anyway are skipped.
        let skip = fresh.len().saturating_sub(max);
        if skip > 0 {
            self.evict(self.entries.len());
            self.base += skip as u64;
            if self.view.is_none() {
                self.view_trimmed += skip;
            }
        }
        for e in fresh.into_iter().skip(skip) {
            let pos = self.base + self.entries.len() as u64;
            if let (Some(view), Some(c)) = (self.view.as_mut(), self.compiled.as_ref())
                && c.matches(&e)
            {
                view.push_back(pos);
            }
            self.entries.push_back(e);
        }
        let over = self.entries.len().saturating_sub(max);
        self.evict(over);
    }

    /// Drops `n` entries from the front and the view rows that pointed at them.
    fn evict(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        self.entries.drain(..n);
        self.base += n as u64;
        match self.view.as_mut() {
            None => self.view_trimmed += n,
            Some(view) => {
                let k = view.partition_point(|p| *p < self.base);
                view.drain(..k);
                self.view_trimmed += k;
            }
        }
        // The selected entry left the buffer: close the detail (LogDetail's effect).
        if let Some(s) = self.selected
            && self.entries.front().is_none_or(|f| s < f.seq)
        {
            self.selected = None;
        }
    }

    /// Clears the buffer after a successful `log_clear` (seq keeps counting in the core).
    pub fn clear(&mut self) {
        self.early.clear();
        let n = self.entries.len();
        self.base += n as u64;
        self.entries.clear();
        if let Some(v) = self.view.as_mut() {
            v.clear();
        }
        self.addresses.clear();
        self.selected = None;
        self.autoscroll = true;
        self.view_trimmed = 0;
    }

    // ───────────────────────── capacity ─────────────────────────

    /// Highest seq ingested so far.
    #[cfg(all(test, feature = "sim"))]
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    /// After `log_set_capacity` succeeded (or at start-up): shrinks the UI buffer if needed.
    pub fn set_capacity(&mut self, capacity: u32) {
        self.capacity = capacity.max(1);
        let over = self
            .entries
            .len()
            .saturating_sub(ui_capacity(self.capacity));
        self.evict(over);
    }

    // ───────────────────────── view ─────────────────────────

    /// Rows in the view.
    pub fn view_len(&self) -> usize {
        match &self.view {
            None => self.entries.len(),
            Some(v) => v.len(),
        }
    }

    /// Entries in the UI buffer (status bar, count title).
    pub fn total(&self) -> usize {
        self.entries.len()
    }

    /// Row `i` of the view.
    pub fn row(&self, i: usize) -> Option<&LogEntry> {
        match &self.view {
            None => self.entries.get(i),
            Some(v) => {
                let pos = *v.get(i)?;
                self.entries.get(usize::try_from(pos - self.base).ok()?)
            }
        }
    }

    fn view_seq(&self, i: usize) -> u64 {
        self.row(i).map_or(u64::MAX, |e| e.seq)
    }

    /// View index of the entry with `seq`, if it is in the view.
    pub fn view_index_of(&self, seq: u64) -> Option<usize> {
        let i = lower_bound_seq(self.view_len(), |i| self.view_seq(i), seq);
        (self.row(i)?.seq == seq).then_some(i)
    }

    /// How many view rows were dropped from the front since the last call (scroll
    /// compensation while auto-scroll is paused).
    pub fn take_view_trimmed(&mut self) -> usize {
        std::mem::take(&mut self.view_trimmed)
    }

    /// Distinct addresses seen (sorted), for the address filter.
    pub fn addresses(&self) -> impl Iterator<Item = &str> {
        self.addresses.iter().map(String::as_str)
    }

    // ───────────────────────── filter ─────────────────────────

    pub fn filter(&self) -> &LogFilter {
        &self.filter
    }

    pub fn filter_active(&self) -> bool {
        self.compiled.is_some()
    }

    /// Replaces the filter and rebuilds the view (one O(buffer) scan per change).
    pub fn set_filter(&mut self, f: LogFilter) {
        if f == self.filter {
            return;
        }
        self.filter = f;
        self.compiled = is_active(&self.filter).then(|| CompiledFilter::new(&self.filter));
        self.view = self.compiled.as_ref().map(|c| {
            self.entries
                .iter()
                .enumerate()
                .filter(|(_, e)| c.matches(e))
                .map(|(i, _)| self.base + i as u64)
                .collect()
        });
        self.view_trimmed = 0;
    }

    /// Edits a copy of the filter and applies it.
    pub fn update_filter(&mut self, edit: impl FnOnce(&mut LogFilter)) {
        let mut f = self.filter.clone();
        edit(&mut f);
        self.set_filter(f);
    }

    pub fn reset_filter(&mut self) {
        self.set_filter(LogFilter::default());
    }

    // ───────────────────────── selection / scrolling ─────────────────────────

    pub fn selected(&self) -> Option<u64> {
        self.selected
    }

    pub fn select(&mut self, seq: Option<u64>) {
        self.selected = seq;
    }

    /// Row click: select and pause following so the row stays in view.
    pub fn select_row(&mut self, seq: u64) {
        self.selected = Some(seq);
        self.autoscroll = false;
    }

    /// The selected entry (searched in the whole buffer, not only the view).
    pub fn selected_entry(&self) -> Option<&LogEntry> {
        let seq = self.selected?;
        let i = lower_bound_seq(self.entries.len(), |i| self.entries[i].seq, seq);
        self.entries.get(i).filter(|e| e.seq == seq)
    }

    pub fn autoscroll(&self) -> bool {
        self.autoscroll
    }

    pub fn set_autoscroll(&mut self, on: bool) {
        self.autoscroll = on;
    }

    /// Arrow/Home/End: selects the target row, pauses following (End resumes it) and returns
    /// the view index to scroll to. `None` for an empty view.
    pub fn navigate(&mut self, nav: Nav) -> Option<usize> {
        let n = self.view_len();
        let last = n.checked_sub(1)?;
        let cur = self.selected.and_then(|s| self.view_index_of(s));
        let target = match (nav, cur) {
            (Nav::Down | Nav::Up, None) => last,
            (Nav::Down, Some(i)) => (i + 1).min(last),
            (Nav::Up, Some(i)) => i.saturating_sub(1),
            (Nav::Home, _) => 0,
            (Nav::End, _) => last,
        };
        let seq = self.row(target)?.seq;
        self.select_row(seq);
        if nav == Nav::End {
            self.autoscroll = true;
        }
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::{LogDir, LogOp, LogRole};

    /// Test log entry: seq increments per call.
    struct Gen(u64);

    impl Gen {
        fn entry(&mut self, dir: LogDir) -> LogEntry {
            self.0 += 1;
            LogEntry {
                seq: self.0,
                ts_ms: 1000.0 + self.0 as f64,
                role: LogRole::Central,
                dir,
                op: LogOp::Read,
                address: Some("AA:BB:CC:DD:EE:FF".into()),
                service_uuid: None,
                char_uuid: None,
                handle: Some(3),
                value: None,
                ok: true,
                message: None,
                duration_ms: None,
                decoded: None,
                origin: None,
            }
        }
    }

    fn view_seqs(m: &LogModel) -> Vec<u64> {
        (0..m.view_len())
            .filter_map(|i| m.row(i))
            .map(|e| e.seq)
            .collect()
    }

    /// Model with a UI buffer of `max` entries.
    fn model(max: u32) -> LogModel {
        LogModel::new(max)
    }

    #[test]
    fn appends_and_trims_from_the_front_unfiltered_view_is_the_buffer() {
        let mut g = Gen(0);
        let mut m = model(5);
        let a: Vec<_> = (0..3).map(|_| g.entry(LogDir::Tx)).collect();
        m.ingest(a.clone());
        assert_eq!(m.total(), 3);
        assert_eq!(m.view_len(), 3);
        assert!(m.view.is_none(), "no copy without a filter");
        let b: Vec<_> = (0..3).map(|_| g.entry(LogDir::Tx)).collect();
        m.ingest(b.clone());
        let want: Vec<u64> = a[1..].iter().chain(&b).map(|e| e.seq).collect();
        assert_eq!(view_seqs(&m), want);
        assert_eq!(m.take_view_trimmed(), 1);
        assert_eq!(m.take_view_trimmed(), 0);
        assert_eq!(m.received, 6);
    }

    #[test]
    fn maintains_the_filtered_view_incrementally() {
        let mut g = Gen(0);
        let mut m = model(4);
        m.set_filter(LogFilter {
            dirs: Some(vec![LogDir::Rx]),
            ..LogFilter::default()
        });
        let a = vec![
            g.entry(LogDir::Rx),
            g.entry(LogDir::Tx),
            g.entry(LogDir::Rx),
        ];
        m.ingest(a.clone());
        assert_eq!(view_seqs(&m), [a[0].seq, a[2].seq]);
        // Trim drops a[0] (and a[1]); the view must drop a[0] too.
        let b = vec![
            g.entry(LogDir::Tx),
            g.entry(LogDir::Rx),
            g.entry(LogDir::Tx),
        ];
        m.ingest(b.clone());
        assert_eq!(m.total(), 4);
        assert_eq!(view_seqs(&m), [a[2].seq, b[1].seq]);
        assert_eq!(m.take_view_trimmed(), 1);
        // Nothing new → nothing changes.
        m.ingest(vec![]);
        assert_eq!(view_seqs(&m), [a[2].seq, b[1].seq]);
        assert_eq!(m.take_view_trimmed(), 0);
        // Filter change rescans; reset shows everything again.
        m.reset_filter();
        assert_eq!(m.view_len(), 4);
        assert!(!m.filter_active());
    }

    #[test]
    fn caps_the_ui_buffer() {
        assert_eq!(ui_capacity(500_000), 50_000);
        assert_eq!(ui_capacity(10_000), 10_000);
        assert_eq!(ui_capacity(0), 1);
        assert_eq!(clean_capacity(0), None);
        assert_eq!(clean_capacity(250_000), Some(250_000));
        assert_eq!(clean_capacity(5_000_001), None);
    }

    #[test]
    fn skips_duplicates_and_parks_batches_during_the_initial_load() {
        let mut g = Gen(0);
        let all: Vec<_> = (0..6).map(|_| g.entry(LogDir::Rx)).collect();
        let mut m = model(100);
        m.begin_initial_load();
        // A live batch overlapping the query result arrives first.
        m.ingest(all[3..].to_vec());
        assert_eq!(m.total(), 0);
        m.finish_initial_load(Some(all[..5].to_vec()));
        assert_eq!(view_seqs(&m), [1, 2, 3, 4, 5, 6]);
        assert_eq!(m.received, 6);
        m.ingest(all[4..].to_vec());
        assert_eq!(m.total(), 6, "already held entries are ignored");
        // A failed query still applies the parked batches.
        let mut m = model(100);
        m.begin_initial_load();
        m.ingest(all[..2].to_vec());
        m.finish_initial_load(None);
        assert_eq!(m.total(), 2);
    }

    #[test]
    fn huge_batches_keep_only_the_tail() {
        let mut g = Gen(0);
        let mut m = model(3);
        m.ingest(vec![g.entry(LogDir::Tx)]);
        m.select_row(1);
        let big: Vec<_> = (0..10).map(|_| g.entry(LogDir::Rx)).collect();
        m.ingest(big);
        assert_eq!(view_seqs(&m), [9, 10, 11]);
        assert_eq!(m.received, 11);
        assert_eq!(m.selected(), None, "evicted selection closes the detail");
        assert_eq!(m.take_view_trimmed(), 8);
        assert_eq!(m.row(0).map(|e| e.seq), Some(9));
        assert_eq!(m.view_index_of(10), Some(1));
        assert_eq!(m.view_index_of(2), None);
    }

    #[test]
    fn addresses_clear_and_capacity() {
        let mut g = Gen(0);
        let mut m = model(10);
        let mut e1 = g.entry(LogDir::Tx);
        e1.address = Some("11:22:33:44:55:66".into());
        let mut e2 = g.entry(LogDir::Tx);
        e2.address = None;
        let e3 = g.entry(LogDir::Rx);
        m.ingest(vec![e1, e2, e3]);
        assert_eq!(
            m.addresses().collect::<Vec<_>>(),
            ["11:22:33:44:55:66", "AA:BB:CC:DD:EE:FF"]
        );
        m.select_row(3);
        assert!(!m.autoscroll());
        assert_eq!(m.selected_entry().map(|e| e.seq), Some(3));
        m.set_capacity(2);
        assert_eq!(view_seqs(&m), [2, 3]);
        assert_eq!(m.capacity(), 2);
        m.clear();
        assert_eq!((m.total(), m.view_len()), (0, 0));
        assert_eq!(m.addresses().count(), 0);
        assert_eq!(m.selected(), None);
        assert!(m.autoscroll());
        assert_eq!(m.received, 3, "received counts since start");
        m.ingest(vec![g.entry(LogDir::Rx)]);
        assert_eq!(view_seqs(&m), [4]);
    }

    #[test]
    fn filtered_selection_and_keyboard_navigation() {
        let mut g = Gen(0);
        let mut m = model(100);
        let batch: Vec<_> = (0..6)
            .map(|i| g.entry(if i % 2 == 0 { LogDir::Rx } else { LogDir::Tx }))
            .collect();
        m.ingest(batch);
        m.update_filter(|f| f.dirs = Some(vec![LogDir::Rx]));
        assert_eq!(view_seqs(&m), [1, 3, 5]);
        assert_eq!(
            m.navigate(Nav::Down),
            Some(2),
            "nothing selected → last row"
        );
        assert_eq!(m.selected(), Some(5));
        assert!(!m.autoscroll());
        assert_eq!(m.navigate(Nav::Down), Some(2), "clamped at the end");
        assert_eq!(m.navigate(Nav::Up), Some(1));
        assert_eq!(m.navigate(Nav::Home), Some(0));
        assert_eq!(m.navigate(Nav::Up), Some(0));
        assert_eq!(m.navigate(Nav::End), Some(2));
        assert!(m.autoscroll(), "End resumes following");
        // A selection outside the view (filtered out) still shows its detail.
        m.select(Some(2));
        assert_eq!(m.selected_entry().map(|e| e.seq), Some(2));
        assert_eq!(m.navigate(Nav::Up), Some(2), "not in view → last row");
        assert_eq!(model(5).navigate(Nav::Down), None);
    }
}
