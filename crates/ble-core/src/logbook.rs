//! Packet log store (ARCHITECTURE §3.6).
//!
//! - Ring buffer (default [`DEFAULT_CAPACITY`] entries), `seq` assigned here (starts at 1,
//!   monotonic for the app run; `clear` does not reset it).
//! - New entries go out as `log:batch` every [`BATCH_INTERVAL`] (seq ascending).
//! - Only raw values are stored; `decoded` is computed with the *current* definitions at
//!   emit / query / export / record time, so parser edits apply immediately to later reads.
//! - Live recording: JSONL append via a buffered writer on a dedicated thread, flushed every
//!   [`RECORDING_FLUSH_INTERVAL`] and on stop.
//!
//! # Concurrency
//! [`PacketLog::log`] is called from OS callback threads, so [`Logbook::push`] only takes the
//! ring lock briefly (no I/O, no decoding): entries are stored as `Arc<LogEntry>`, the batcher
//! and the recorder receive `Arc` clones. Decoding happens on the batch task / recorder
//! thread / caller of `query`/`export`. Queries and exports scan the ring in chunks of
//! [`SCAN_CHUNK`] entries, so the lock is never held for a whole 500k-entry scan.
//! The recorder channel is bounded ([`RECORDING_QUEUE`]); if the disk cannot keep up,
//! entries are dropped from the *recording only* (never blocking the caller), counted, and
//! reported as a log entry when recording stops.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};

use crate::addr::BtAddr;
use crate::error::{CoreError, CoreResult};
use crate::events::{Batcher, CoreEvent, EventSink};
use crate::export::{self, ExportWriter};
use crate::packet_log::{LogDraft, PacketLog};
use crate::parser;
use crate::types::{
    DecodedField, Definitions, LogDir, LogEntry, LogExportFormat, LogFilter, LogOp, LogOrigin,
    LogRole,
};
use crate::uuid;

pub use crate::packet_log::NullPacketLog;

/// Default ring-buffer capacity.
pub const DEFAULT_CAPACITY: usize = 500_000;
/// Largest capacity accepted by `log_set_capacity`.
pub const MAX_CAPACITY: usize = 5_000_000;
/// `log:batch` period.
pub const BATCH_INTERVAL: Duration = Duration::from_millis(50);
/// Live-recording flush period.
pub const RECORDING_FLUSH_INTERVAL: Duration = Duration::from_secs(1);
/// Entries the recorder thread may lag behind before entries are dropped from the recording.
pub const RECORDING_QUEUE: usize = 65_536;
/// Entries copied out of the ring per lock acquisition when scanning.
pub const SCAN_CHUNK: usize = 4096;
/// How long [`Logbook::flush`] waits for the recorder thread.
const FLUSH_WAIT: Duration = Duration::from_secs(2);

type SharedDefs = Arc<RwLock<Arc<Definitions>>>;

enum RecMsg {
    Entry(Arc<LogEntry>),
    Flush(mpsc::Sender<()>),
    Stop,
}

/// The part of the recorder the hot path sees (inside the ring lock).
struct RecTap {
    tx: SyncSender<RecMsg>,
    dropped: Arc<AtomicU64>,
}

struct Ring {
    entries: VecDeque<Arc<LogEntry>>,
    capacity: usize,
    next_seq: u64,
    rec: Option<RecTap>,
}

/// Control handle of an active recording.
struct Recorder {
    path: PathBuf,
    tx: SyncSender<RecMsg>,
    thread: std::thread::JoinHandle<CoreResult<()>>,
    dropped: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
}

pub struct Logbook {
    ring: Mutex<Ring>,
    defs: SharedDefs,
    batcher: Batcher<Arc<LogEntry>>,
    recording: Mutex<Option<Recorder>>,
    me: Weak<Logbook>,
}

impl Logbook {
    /// Create the logbook and its `log:batch` sender. Must be called inside a tokio runtime.
    pub fn new(events: Arc<dyn EventSink>, capacity: usize) -> Arc<Self> {
        let defs: SharedDefs = Arc::new(RwLock::new(Arc::new(Definitions::default())));
        let batch_defs = defs.clone();
        let batcher = Batcher::spawn(BATCH_INTERVAL, move |batch: Vec<Arc<LogEntry>>| {
            let d = batch_defs.read().clone();
            let out: Vec<LogEntry> = batch.iter().map(|e| with_decoded(e, &d)).collect();
            events.emit(CoreEvent::LogBatch(out));
        });
        Arc::new_cyclic(|me| Logbook {
            ring: Mutex::new(Ring {
                entries: VecDeque::new(),
                capacity: capacity.clamp(1, MAX_CAPACITY),
                next_seq: 1,
                rec: None,
            }),
            defs,
            batcher,
            recording: Mutex::new(None),
            me: me.clone(),
        })
    }

    /// Store an entry; returns its `seq`. Never blocks on I/O.
    pub fn push(&self, draft: LogDraft) -> u64 {
        let mut ring = self.ring.lock();
        let seq = ring.next_seq;
        ring.next_seq += 1;
        let entry = Arc::new(draft.into_entry(seq));
        if ring.entries.len() >= ring.capacity {
            ring.entries.pop_front();
        }
        ring.entries.push_back(entry.clone());
        // Both pushed while holding the ring lock so batches / the recording stay seq-ascending.
        if let Some(tap) = &ring.rec {
            match tap.tx.try_send(RecMsg::Entry(entry.clone())) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                    tap.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.batcher.push(entry);
        seq
    }

    /// Copy up to `max` entries with `seq > after` (ascending) out of the ring.
    fn chunk_after(&self, after: u64, max: usize) -> Vec<Arc<LogEntry>> {
        let ring = self.ring.lock();
        let start = ring.entries.partition_point(|e| e.seq <= after);
        ring.entries.range(start..).take(max).cloned().collect()
    }

    /// Copy up to `max` entries with `seq < before` (the newest ones, ascending).
    fn chunk_before(&self, before: u64, max: usize) -> Vec<Arc<LogEntry>> {
        let ring = self.ring.lock();
        let end = ring.entries.partition_point(|e| e.seq < before);
        let start = end.saturating_sub(max);
        ring.entries.range(start..end).cloned().collect()
    }

    /// Entries matching `filter` (None/empty = all), seq ascending, with `decoded` filled.
    /// - `after_seq = Some(s)`: the first `limit` matching entries with `seq > s`.
    /// - `after_seq = None`: the **last** `limit` matching entries (initial load of the view).
    pub fn query(
        &self,
        after_seq: Option<u64>,
        limit: usize,
        filter: Option<&LogFilter>,
    ) -> CoreResult<Vec<LogEntry>> {
        let mut out = Vec::new();
        if limit == 0 {
            return Ok(out);
        }
        let defs = self.definitions();
        let cf = filter.filter(|f| !f.is_empty()).map(CompiledFilter::new);
        // Without a filter every scanned entry is taken: copy exactly what is needed.
        let chunk = |remaining: usize| {
            if cf.is_some() {
                SCAN_CHUNK
            } else {
                remaining.min(SCAN_CHUNK)
            }
        };
        match after_seq {
            Some(s) => {
                let mut cursor = s;
                'scan: loop {
                    let batch = self.chunk_after(cursor, chunk(limit - out.len()));
                    if batch.is_empty() {
                        break;
                    }
                    for e in batch {
                        cursor = e.seq;
                        if let Some(x) = accept(cf.as_ref(), &e, &defs) {
                            out.push(x);
                            if out.len() >= limit {
                                break 'scan;
                            }
                        }
                    }
                }
            }
            None => {
                let mut cursor = u64::MAX;
                'scan: loop {
                    let batch = self.chunk_before(cursor, chunk(limit - out.len()));
                    if batch.is_empty() {
                        break;
                    }
                    for e in batch.iter().rev() {
                        cursor = e.seq;
                        if let Some(x) = accept(cf.as_ref(), e, &defs) {
                            out.push(x);
                            if out.len() >= limit {
                                break 'scan;
                            }
                        }
                    }
                }
                out.reverse();
            }
        }
        Ok(out)
    }

    /// Drop all stored entries (seq keeps counting).
    pub fn clear(&self) {
        // Entries are freed after the lock is released (can be 500k allocations).
        let old = std::mem::take(&mut self.ring.lock().entries);
        drop(old);
    }

    /// User note: `system/info/note` with `message = text`.
    pub fn note(&self, text: &str) -> u64 {
        self.push(LogDraft::system(LogDir::Info, LogOp::Note).message(text))
    }

    /// Export matching entries to `path` (blocking file IO: call from `spawn_blocking`).
    /// Returns the number of entries written. Entries logged while the export runs are not
    /// included (the export covers the log as it was when it started).
    pub fn export(
        &self,
        path: &Path,
        format: LogExportFormat,
        filter: Option<&LogFilter>,
    ) -> CoreResult<u64> {
        let ctx = |e: CoreError| e.context(format!("export {}", path.display()));
        let end_seq = self.ring.lock().next_seq.saturating_sub(1);
        let defs = self.definitions();
        let cf = filter.filter(|f| !f.is_empty()).map(CompiledFilter::new);
        let file = File::create(path).map_err(|e| ctx(export::open_err(e)))?;
        let mut w =
            ExportWriter::new(BufWriter::with_capacity(256 * 1024, file), format).map_err(ctx)?;
        let mut cursor = 0u64;
        'scan: loop {
            let batch = self.chunk_after(cursor, SCAN_CHUNK);
            if batch.is_empty() {
                break;
            }
            for e in batch {
                if e.seq > end_seq {
                    break 'scan;
                }
                cursor = e.seq;
                if let Some(x) = accept(cf.as_ref(), &e, &defs) {
                    w.write(&x).map_err(ctx)?;
                }
            }
        }
        let (n, _) = w.finish().map_err(ctx)?;
        Ok(n)
    }

    /// Start (`Some(path)`, JSONL append, file created if missing) or stop (`None`, flush +
    /// close) live recording. Only entries logged after the call are recorded. Switching to
    /// another path is seamless (no entry lost or duplicated). Stopping returns the I/O error
    /// that interrupted the recording, if any (it was also logged when it happened).
    /// Blocking (file open / thread join): call from `spawn_blocking`.
    pub fn set_recording(&self, path: Option<PathBuf>) -> CoreResult<()> {
        let mut rec = self.recording.lock();
        let Some(path) = path else {
            let old = rec.take();
            drop(rec);
            return match old {
                Some(r) => self.finish_recorder(r),
                None => Ok(()),
            };
        };
        if let Some(cur) = rec.as_ref()
            && cur.path == path
            && !cur.failed.load(Ordering::Relaxed)
        {
            return Ok(());
        }
        let new = self.start_recorder(path)?;
        // Switch the hot-path tap atomically with respect to `push`.
        self.ring.lock().rec = Some(RecTap {
            tx: new.tx.clone(),
            dropped: new.dropped.clone(),
        });
        let old = rec.replace(new);
        drop(rec);
        if let Some(r) = old {
            // The new recording is running; a failure of the old one was already logged when
            // it happened, so it does not fail this call.
            if let Err(e) = self.finish_recorder(r) {
                tracing::warn!("previous recording ended with an error: {e}");
            }
        }
        Ok(())
    }

    fn start_recorder(&self, path: PathBuf) -> CoreResult<Recorder> {
        let ctx = |e: CoreError| e.context(format!("recording {}", path.display()));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| ctx(export::open_err(e)))?;
        let (tx, rx) = mpsc::sync_channel(RECORDING_QUEUE);
        let dropped = Arc::new(AtomicU64::new(0));
        let failed = Arc::new(AtomicBool::new(false));
        let defs = self.defs.clone();
        let me = self.me.clone();
        let f2 = failed.clone();
        let p2 = path.clone();
        let thread = std::thread::Builder::new()
            .name("ble-log-recorder".into())
            .spawn(move || {
                recorder_thread(file, rx, defs, move |err: &CoreError| {
                    f2.store(true, Ordering::Relaxed);
                    tracing::error!(path = %p2.display(), "log recording failed: {err}");
                    if let Some(lb) = me.upgrade() {
                        lb.push(
                            LogDraft::system(LogDir::Error, LogOp::Note)
                                .ok(false)
                                .message(format!("recording to {} stopped: {err}", p2.display())),
                        );
                    }
                })
            })
            .map_err(|e| ctx(CoreError::internal(format!("spawn recorder thread: {e}"))))?;
        Ok(Recorder {
            path,
            tx,
            thread,
            dropped,
            failed,
        })
    }

    /// Detach `r` from the hot path (if it is still the active tap), stop its thread and
    /// report its outcome.
    fn finish_recorder(&self, r: Recorder) -> CoreResult<()> {
        {
            let mut ring = self.ring.lock();
            if ring
                .rec
                .as_ref()
                .is_some_and(|t| Arc::ptr_eq(&t.dropped, &r.dropped))
            {
                ring.rec = None;
            }
        }
        // Blocking send: the thread is draining; Err only if it already exited.
        let _ = r.tx.send(RecMsg::Stop);
        let result = r
            .thread
            .join()
            .unwrap_or_else(|_| Err(CoreError::internal("recorder thread panicked")));
        let dropped = r.dropped.load(Ordering::Relaxed);
        if dropped > 0 {
            tracing::warn!(path = %r.path.display(), dropped, "recording dropped entries");
            self.push(
                LogDraft::system(LogDir::Error, LogOp::Note)
                    .ok(false)
                    .message(format!(
                        "recording to {}: {dropped} entries were not recorded (disk too slow)",
                        r.path.display()
                    )),
            );
        }
        result.map_err(|e| e.context(format!("recording {}", r.path.display())))
    }

    /// Current recording file, if recording (and the recording has not failed).
    pub fn recording_path(&self) -> Option<PathBuf> {
        self.recording
            .lock()
            .as_ref()
            .filter(|r| !r.failed.load(Ordering::Relaxed))
            .map(|r| r.path.clone())
    }

    /// Replace the definitions used for `decoded`.
    pub fn set_definitions(&self, defs: Arc<Definitions>) {
        *self.defs.write() = defs;
    }

    pub fn definitions(&self) -> Arc<Definitions> {
        self.defs.read().clone()
    }

    pub fn len(&self) -> usize {
        self.ring.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn capacity(&self) -> usize {
        self.ring.lock().capacity
    }

    /// Change capacity (clamped to `1..=MAX_CAPACITY`; drops oldest entries if needed).
    pub fn set_capacity(&self, capacity: usize) {
        let dropped: Vec<Arc<LogEntry>> = {
            let mut ring = self.ring.lock();
            ring.capacity = capacity.clamp(1, MAX_CAPACITY);
            let excess = ring.entries.len().saturating_sub(ring.capacity);
            let dropped = ring.entries.drain(..excess).collect();
            if excess > 0 {
                let cap = ring.capacity;
                ring.entries.shrink_to(cap);
            }
            dropped
        };
        // Freed outside the lock.
        drop(dropped);
    }

    /// Emit pending `log:batch` now and flush the recording file to the OS (app exit). Waits
    /// at most ~2 s for the recorder.
    pub fn flush(&self) {
        self.batcher.flush_now();
        let tx = self.recording.lock().as_ref().map(|r| r.tx.clone());
        if let Some(tx) = tx {
            let (ack_tx, ack_rx) = mpsc::channel();
            if tx.try_send(RecMsg::Flush(ack_tx)).is_ok() {
                let _ = ack_rx.recv_timeout(FLUSH_WAIT);
            }
        }
    }
}

impl PacketLog for Logbook {
    fn log(&self, entry: LogDraft) {
        self.push(entry);
    }
}

/// Clone of `e` with `decoded` computed from `defs`.
fn with_decoded(e: &LogEntry, defs: &Definitions) -> LogEntry {
    let mut x = e.clone();
    x.decoded = parser::decode_entry(defs, e);
    x
}

/// Filter + decode one stored entry: `Some(entry with decoded)` if it matches.
fn accept(cf: Option<&CompiledFilter>, e: &LogEntry, defs: &Definitions) -> Option<LogEntry> {
    let Some(cf) = cf else {
        return Some(with_decoded(e, defs));
    };
    if !cf.matches_meta(e) {
        return None;
    }
    let decoded = parser::decode_entry(defs, e);
    if !cf.matches_text(e, decoded.as_deref()) {
        return None;
    }
    let mut x = e.clone();
    x.decoded = decoded;
    Some(x)
}

/// The recorder thread: JSONL lines (with `decoded`) into a buffered writer, flushed every
/// [`RECORDING_FLUSH_INTERVAL`], on `Flush` and at the end. After an I/O error it reports once
/// via `on_error`, keeps draining (discarding) and returns the error at the end.
fn recorder_thread(
    file: File,
    rx: Receiver<RecMsg>,
    defs: SharedDefs,
    on_error: impl Fn(&CoreError),
) -> CoreResult<()> {
    let mut w = BufWriter::with_capacity(64 * 1024, file);
    let mut failed: Option<CoreError> = None;
    let mut dirty = false;
    let mut last_flush = Instant::now();
    let fail = |failed: &mut Option<CoreError>, e: std::io::Error| {
        let err = CoreError::io(format!("write failed: {e}"));
        on_error(&err);
        *failed = Some(err);
    };
    loop {
        let wait = RECORDING_FLUSH_INTERVAL.saturating_sub(last_flush.elapsed());
        match rx.recv_timeout(wait) {
            Ok(RecMsg::Entry(e)) => {
                if failed.is_none() {
                    let d = defs.read().clone();
                    let x = with_decoded(&e, &d);
                    let r = serde_json::to_writer(&mut w, &x)
                        .map_err(std::io::Error::other)
                        .and_then(|()| w.write_all(b"\n"));
                    match r {
                        Ok(()) => dirty = true,
                        Err(e) => fail(&mut failed, e),
                    }
                }
            }
            Ok(RecMsg::Flush(ack)) => {
                if failed.is_none() && dirty {
                    match w.flush() {
                        Ok(()) => dirty = false,
                        Err(e) => fail(&mut failed, e),
                    }
                }
                let _ = ack.send(());
            }
            Ok(RecMsg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if last_flush.elapsed() >= RECORDING_FLUSH_INTERVAL {
            if failed.is_none() && dirty {
                match w.flush() {
                    Ok(()) => dirty = false,
                    Err(e) => fail(&mut failed, e),
                }
            }
            last_flush = Instant::now();
        }
    }
    if failed.is_none()
        && let Err(e) = w.flush()
    {
        fail(&mut failed, e);
    }
    match failed {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// How a string criterion compares.
#[derive(Debug)]
enum StrMatch {
    /// Canonical value, compared case-insensitively for equality.
    Exact(String),
    /// Lowercase needle for a substring search (input that is not a full address/UUID, e.g.
    /// a partial address typed into the filter box).
    Contains(String),
}

impl StrMatch {
    fn matches(&self, v: Option<&str>) -> bool {
        let Some(v) = v else { return false };
        match self {
            StrMatch::Exact(x) => v.eq_ignore_ascii_case(x),
            StrMatch::Contains(n) => v.to_lowercase().contains(n.as_str()),
        }
    }
}

/// A [`LogFilter`] prepared for repeated matching: the single implementation of the filter rules,
/// used by `log_query`, `log_export` and [`matches_filter`], and by UIs that filter an already
/// received list so that the view equals what an export with the same filter writes.
///
/// Rules: empty lists / blank strings are "not set" (an all-unset filter matches everything);
/// `address` / `charUuid` compare canonically and case-insensitively, or as a substring when the
/// value is not a complete address / UUID; `text` is a case-insensitive substring of the message,
/// the value as HEX (separators and `0x` in the query ignored) or the decoded fields; time bounds
/// are inclusive.
#[derive(Debug)]
pub struct CompiledFilter {
    origins: Option<Vec<LogOrigin>>,
    roles: Option<Vec<LogRole>>,
    dirs: Option<Vec<LogDir>>,
    ops: Option<Vec<LogOp>>,
    address: Option<StrMatch>,
    char_uuid: Option<StrMatch>,
    /// Lowercase text needle (message / decoded).
    text: Option<String>,
    /// HEX digits of the text (separators removed), for the value column.
    hex: Option<String>,
    from: Option<f64>,
    to: Option<f64>,
}

impl CompiledFilter {
    /// Prepares `f` (parses addresses / UUIDs, lowercases the text) once for many entries.
    pub fn new(f: &LogFilter) -> Self {
        fn set<T: Clone>(v: &Option<Vec<T>>) -> Option<Vec<T>> {
            v.clone().filter(|v| !v.is_empty())
        }
        let nonblank = |s: &Option<String>| {
            s.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let address = nonblank(&f.address).map(|a| match BtAddr::parse(&a) {
            Ok(addr) => StrMatch::Exact(addr.to_string()),
            Err(_) => StrMatch::Contains(a.to_lowercase()),
        });
        let char_uuid = nonblank(&f.char_uuid).map(|u| match uuid::normalize(&u) {
            Ok(c) => StrMatch::Exact(c),
            Err(_) => StrMatch::Contains(u.to_lowercase()),
        });
        let text = nonblank(&f.text).map(|t| t.to_lowercase());
        let hex = text.as_deref().and_then(|t| {
            let digits: String = t
                .split(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | '-' | '_'))
                .map(|tok| tok.strip_prefix("0x").unwrap_or(tok))
                .collect();
            (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| digits.to_ascii_uppercase())
        });
        Self {
            origins: set(&f.origins),
            roles: set(&f.roles),
            dirs: set(&f.dirs),
            ops: set(&f.ops),
            address,
            char_uuid,
            text,
            hex,
            from: f.from_ts_ms,
            to: f.to_ts_ms,
        }
    }

    /// Does `entry` match? The text search covers `entry.decoded` (as filled in by the core's
    /// decoder); entries without it are searched by message and value only.
    pub fn matches(&self, entry: &LogEntry) -> bool {
        self.matches_meta(entry) && self.matches_text(entry, entry.decoded.as_deref())
    }

    /// Everything except the text search.
    fn matches_meta(&self, e: &LogEntry) -> bool {
        self.origins
            .as_ref()
            .is_none_or(|o| o.contains(&e.origin.unwrap_or(LogOrigin::User)))
            && self.roles.as_ref().is_none_or(|r| r.contains(&e.role))
            && self.dirs.as_ref().is_none_or(|d| d.contains(&e.dir))
            && self.ops.as_ref().is_none_or(|o| o.contains(&e.op))
            && self.from.is_none_or(|t| e.ts_ms >= t)
            && self.to.is_none_or(|t| e.ts_ms <= t)
            && self
                .address
                .as_ref()
                .is_none_or(|m| m.matches(e.address.as_deref()))
            && self
                .char_uuid
                .as_ref()
                .is_none_or(|m| m.matches(e.char_uuid.as_deref()))
    }

    /// Case-insensitive substring over message / value (HEX, separators ignored) / decoded.
    fn matches_text(&self, e: &LogEntry, decoded: Option<&[DecodedField]>) -> bool {
        let Some(t) = &self.text else { return true };
        if e.message
            .as_deref()
            .is_some_and(|m| m.to_lowercase().contains(t.as_str()))
        {
            return true;
        }
        if let (Some(h), Some(v)) = (&self.hex, e.value.as_deref())
            && v.to_ascii_uppercase().contains(h.as_str())
        {
            return true;
        }
        decoded.is_some_and(|fields| {
            fields.iter().any(|f| {
                [
                    Some(f.name.as_str()),
                    Some(f.value.as_str()),
                    f.unit.as_deref(),
                    f.error.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|s| s.to_lowercase().contains(t.as_str()))
            })
        })
    }
}

/// Does `entry` match `filter`? (`text` searches message / value HEX / `entry.decoded`, case-
/// insensitive; `address`/`charUuid` compare canonically, or as a substring when the filter
/// value is not a complete address/UUID; time bounds are inclusive; empty arrays/strings are
/// "not set".)
pub fn matches_filter(entry: &LogEntry, filter: &LogFilter) -> bool {
    if filter.is_empty() {
        return true;
    }
    CompiledFilter::new(filter).matches(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::CollectSink;
    use crate::types::{Endian, FieldType, ParserDef, ParserField};

    const CHAR: &str = "0000fff1-0000-1000-8000-00805f9b34fb";
    const ADDR: &str = "AA:BB:CC:DD:EE:FF";

    fn seqs(v: &[LogEntry]) -> Vec<u64> {
        v.iter().map(|e| e.seq).collect()
    }

    fn batch_seqs(evs: &[CoreEvent]) -> Vec<u64> {
        evs.iter()
            .flat_map(|e| match e {
                CoreEvent::LogBatch(b) => b.iter().map(|x| x.seq).collect::<Vec<_>>(),
                _ => vec![],
            })
            .collect()
    }

    fn temp_dir(name: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!(
            "ble-logbook-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn u8_parser(ops: Vec<LogOp>) -> Arc<Definitions> {
        Arc::new(Definitions {
            uuid_names: vec![],
            parsers: vec![ParserDef {
                id: "p".into(),
                name: "p".into(),
                char_uuid: CHAR.into(),
                ops,
                endian: Endian::Le,
                fields: vec![ParserField {
                    name: "level".into(),
                    field_type: FieldType::U8,
                    at: None,
                    length: None,
                    endian: None,
                    mask: None,
                    shift: None,
                    scale: None,
                    offset: None,
                    unit: Some("pct".into()),
                    enum_map: None,
                }],
            }],
        })
    }

    #[tokio::test(start_paused = true)]
    async fn seq_ring_batch_query() {
        let sink = CollectSink::new();
        let lb = Logbook::new(sink.clone(), 3);
        for i in 0..5u8 {
            lb.push(LogDraft::central(LogDir::Tx, LogOp::Write).value_bytes(&[i]));
        }
        assert_eq!(lb.len(), 3);
        let all = lb.query(None, 10, None).unwrap();
        assert_eq!(seqs(&all), vec![3, 4, 5]);
        let after = lb.query(Some(3), 1, None).unwrap();
        assert_eq!(seqs(&after), vec![4]);
        let last2 = lb.query(None, 2, None).unwrap();
        assert_eq!(seqs(&last2), vec![4, 5]);
        assert_eq!(seqs(&lb.query(Some(0), 10, None).unwrap()), vec![3, 4, 5]);
        assert!(lb.query(Some(5), 10, None).unwrap().is_empty());
        assert!(lb.query(None, 0, None).unwrap().is_empty());

        tokio::time::sleep(BATCH_INTERVAL * 2).await;
        assert_eq!(batch_seqs(&sink.take()), vec![1, 2, 3, 4, 5]);
        // No empty batches.
        tokio::time::sleep(BATCH_INTERVAL * 4).await;
        assert!(sink.take().is_empty());

        lb.clear();
        assert!(lb.is_empty());
        assert_eq!(lb.note("hi"), 6);
        let q = lb.query(None, 10, None).unwrap();
        assert_eq!(q[0].message.as_deref(), Some("hi"));
        assert_eq!((q[0].role, q[0].op), (LogRole::System, LogOp::Note));
    }

    #[tokio::test(start_paused = true)]
    async fn decoded_uses_current_definitions() {
        let sink = CollectSink::new();
        let lb = Logbook::new(sink.clone(), 100);
        let draft = || {
            LogDraft::central(LogDir::Rx, LogOp::Notify)
                .char_uuid(CHAR)
                .value_hex("2A")
        };
        lb.push(draft());
        // Stored raw only: no parser yet.
        assert!(lb.query(None, 1, None).unwrap()[0].decoded.is_none());
        lb.set_definitions(u8_parser(vec![]));
        let q = lb.query(None, 1, None).unwrap();
        let d = q[0].decoded.as_ref().unwrap();
        assert_eq!(
            (d[0].value.as_str(), d[0].unit.as_deref()),
            ("42", Some("pct"))
        );
        // The batch emitted after the change is decoded too.
        tokio::time::sleep(BATCH_INTERVAL * 2).await;
        let evs = sink.take();
        let CoreEvent::LogBatch(b) = &evs[0] else {
            panic!("expected log batch")
        };
        assert_eq!(b[0].decoded.as_ref().unwrap()[0].value, "42");
        // Parser restricted to other ops → no longer applies.
        lb.set_definitions(u8_parser(vec![LogOp::Read]));
        assert!(lb.query(None, 1, None).unwrap()[0].decoded.is_none());
    }

    fn filter_fixture(lb: &Logbook) {
        lb.push(
            LogDraft::central(LogDir::Tx, LogOp::Write)
                .address_str(ADDR)
                .char_uuid(CHAR)
                .value_hex("0A1BFF")
                .ts(1000.0),
        ); // 1
        lb.push(
            LogDraft::central(LogDir::Rx, LogOp::Notify)
                .address_str("11:22:33:44:55:66")
                .char_uuid("00002a37-0000-1000-8000-00805f9b34fb")
                .value_hex("2A")
                .ts(2000.0),
        ); // 2
        lb.push(
            LogDraft::peripheral(LogDir::Error, LogOp::WriteRequest)
                .ok(false)
                .message("Write Not Permitted 한글")
                .ts(3000.0),
        ); // 3
        lb.push(
            LogDraft::central(LogDir::Rx, LogOp::Notify)
                .address_str(ADDR)
                .char_uuid(CHAR)
                .value_hex("07")
                .ts(4000.0),
        ); // 4
        lb.push(
            LogDraft::system(LogDir::Info, LogOp::Note)
                .message("hello")
                .ts(5000.0),
        ); // 5
    }

    fn q(lb: &Logbook, f: LogFilter) -> Vec<u64> {
        seqs(&lb.query(None, 100, Some(&f)).unwrap())
    }

    #[tokio::test(start_paused = true)]
    async fn filters() {
        let lb = Logbook::new(CollectSink::new(), 100);
        filter_fixture(&lb);
        lb.set_definitions(u8_parser(vec![]));
        let f = LogFilter::default;
        assert_eq!(q(&lb, f()), vec![1, 2, 3, 4, 5]);
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    roles: Some(vec![LogRole::Peripheral, LogRole::System]),
                    ..f()
                }
            ),
            vec![3, 5]
        );
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    roles: Some(vec![]),
                    ..f()
                }
            ),
            vec![1, 2, 3, 4, 5]
        );
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    dirs: Some(vec![LogDir::Rx]),
                    ..f()
                }
            ),
            vec![2, 4]
        );
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    ops: Some(vec![LogOp::Write, LogOp::Note]),
                    ..f()
                }
            ),
            vec![1, 5]
        );
        // Address: canonical compare (lowercase / dashes accepted) or substring.
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    address: Some("aa-bb-cc-dd-ee-ff".into()),
                    ..f()
                }
            ),
            vec![1, 4]
        );
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    address: Some("55:6".into()),
                    ..f()
                }
            ),
            vec![2]
        );
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    address: Some(" ".into()),
                    ..f()
                }
            ),
            vec![1, 2, 3, 4, 5]
        );
        // charUuid: short form expands.
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    char_uuid: Some("2A37".into()),
                    ..f()
                }
            ),
            vec![2]
        );
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    char_uuid: Some(CHAR.into()),
                    ..f()
                }
            ),
            vec![1, 4]
        );
        // Time bounds inclusive.
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    from_ts_ms: Some(2000.0),
                    to_ts_ms: Some(4000.0),
                    ..f()
                }
            ),
            vec![2, 3, 4]
        );
        // Text: message (case-insensitive, Unicode), value HEX (separators ignored), decoded.
        let text = |t: &str| {
            q(
                &lb,
                LogFilter {
                    text: Some(t.into()),
                    ..f()
                },
            )
        };
        assert_eq!(text("not permitted"), vec![3]);
        assert_eq!(text("한글"), vec![3]);
        assert_eq!(text("1bff"), vec![1]);
        assert_eq!(text("0a 1b"), vec![1]);
        assert_eq!(text("0x2a"), vec![2]);
        assert_eq!(text("level"), vec![1, 4]); // decoded field name (parser on CHAR)
        assert_eq!(text("pct"), vec![1, 4]); // unit
        assert_eq!(text("HELLO"), vec![5]);
        assert!(text("zzz").is_empty());
        // Combined criteria are ANDed.
        assert_eq!(
            q(
                &lb,
                LogFilter {
                    address: Some(ADDR.into()),
                    dirs: Some(vec![LogDir::Rx]),
                    ..f()
                }
            ),
            vec![4]
        );
        // afterSeq + filter: first `limit` matches after seq; null: last `limit` matches.
        let rx = LogFilter {
            dirs: Some(vec![LogDir::Rx, LogDir::Info]),
            ..f()
        };
        assert_eq!(seqs(&lb.query(Some(2), 1, Some(&rx)).unwrap()), vec![4]);
        assert_eq!(seqs(&lb.query(None, 2, Some(&rx)).unwrap()), vec![4, 5]);
        assert_eq!(seqs(&lb.query(Some(0), 2, Some(&rx)).unwrap()), vec![2, 4]);
    }

    #[test]
    fn matches_filter_standalone() {
        let mut e = LogDraft::central(LogDir::Rx, LogOp::Read)
            .address_str(ADDR)
            .value_hex("BEEF")
            .into_entry(1);
        assert!(matches_filter(&e, &LogFilter::default()));
        let t = |s: &str| LogFilter {
            text: Some(s.into()),
            ..LogFilter::default()
        };
        assert!(matches_filter(&e, &t("be ef")));
        assert!(!matches_filter(&e, &t("temp")));
        e.decoded = Some(vec![DecodedField {
            name: "Temp".into(),
            value: "21.5".into(),
            raw: "BEEF".into(),
            unit: None,
            error: None,
        }]);
        assert!(matches_filter(&e, &t("temp")));
        assert!(matches_filter(&e, &t("21.5")));
    }

    #[tokio::test(start_paused = true)]
    async fn large_ring_chunked_scans() {
        let lb = Logbook::new(CollectSink::new(), 20_000);
        for i in 0..25_000u32 {
            let d = if i % 1000 == 0 {
                LogDraft::system(LogDir::Info, LogOp::Note).message(format!("mark {i}"))
            } else {
                LogDraft::central(LogDir::Tx, LogOp::Write).value_bytes(&i.to_le_bytes())
            };
            lb.push(d);
        }
        assert_eq!(lb.len(), 20_000);
        let notes = LogFilter {
            ops: Some(vec![LogOp::Note]),
            ..LogFilter::default()
        };
        // Oldest surviving seq is 5001; notes at seq 1+1000k.
        let all = lb.query(Some(0), 1000, Some(&notes)).unwrap();
        assert_eq!(all.len(), 20);
        assert_eq!(all[0].seq, 5001);
        assert_eq!(all[19].seq, 24_001);
        let last3 = lb.query(None, 3, Some(&notes)).unwrap();
        assert_eq!(seqs(&last3), vec![22_001, 23_001, 24_001]);
        let page = lb.query(Some(10_000), 5000, None).unwrap();
        assert_eq!(page.len(), 5000);
        assert_eq!((page[0].seq, page[4999].seq), (10_001, 15_000));
        let tail = lb.query(None, 6000, None).unwrap();
        assert_eq!((tail[0].seq, tail[5999].seq), (19_001, 25_000));
    }

    #[tokio::test(start_paused = true)]
    async fn capacity_change() {
        let lb = Logbook::new(CollectSink::new(), 10);
        for _ in 0..10 {
            lb.note("x");
        }
        lb.set_capacity(4);
        assert_eq!(lb.capacity(), 4);
        assert_eq!(seqs(&lb.query(None, 100, None).unwrap()), vec![7, 8, 9, 10]);
        lb.note("y");
        assert_eq!(
            seqs(&lb.query(None, 100, None).unwrap()),
            vec![8, 9, 10, 11]
        );
        lb.set_capacity(100);
        for _ in 0..3 {
            lb.note("z");
        }
        assert_eq!(lb.len(), 7);
        lb.set_capacity(0);
        assert_eq!(lb.capacity(), 1);
        assert_eq!(seqs(&lb.query(None, 100, None).unwrap()), vec![14]);
        lb.set_capacity(usize::MAX);
        assert_eq!(lb.capacity(), MAX_CAPACITY);
    }

    #[tokio::test(start_paused = true)]
    async fn export_respects_filter_and_decodes() {
        let lb = Logbook::new(CollectSink::new(), 100);
        filter_fixture(&lb);
        lb.set_definitions(u8_parser(vec![]));
        let dir = temp_dir("export");
        let p = dir.join("log.jsonl");
        let notify = LogFilter {
            ops: Some(vec![LogOp::Notify]),
            ..LogFilter::default()
        };
        assert_eq!(
            lb.export(&p, LogExportFormat::Jsonl, Some(&notify))
                .unwrap(),
            2
        );
        let lines: Vec<LogEntry> = std::fs::read_to_string(&p)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(seqs(&lines), vec![2, 4]);
        assert!(lines[0].decoded.is_none()); // other characteristic
        assert_eq!(lines[1].decoded.as_ref().unwrap()[0].value, "7");

        let csv = dir.join("log.csv");
        assert_eq!(lb.export(&csv, LogExportFormat::Csv, None).unwrap(), 5);
        let text = std::fs::read_to_string(&csv).unwrap();
        assert!(text.starts_with('\u{FEFF}'));
        assert_eq!(text.lines().count(), 6);
        let txt = dir.join("log.txt");
        assert_eq!(lb.export(&txt, LogExportFormat::Txt, None).unwrap(), 5);

        let err = lb
            .export(&dir.join("nope").join("x.csv"), LogExportFormat::Csv, None)
            .unwrap_err();
        assert_eq!(err.code, crate::types::ErrorCode::NotFound);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn read_jsonl(p: &Path) -> Vec<LogEntry> {
        std::fs::read_to_string(p)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn recording_appends_jsonl_and_flushes_on_stop() {
        let lb = Logbook::new(CollectSink::new(), 100);
        lb.set_definitions(u8_parser(vec![]));
        let dir = temp_dir("rec");
        let p = dir.join("rec.jsonl");
        std::fs::write(&p, "").unwrap();
        lb.note("before"); // not recorded
        lb.set_recording(Some(p.clone())).unwrap();
        assert_eq!(lb.recording_path(), Some(p.clone()));
        // Same path again is a no-op.
        lb.set_recording(Some(p.clone())).unwrap();
        lb.push(
            LogDraft::central(LogDir::Rx, LogOp::Notify)
                .char_uuid(CHAR)
                .value_hex("05"),
        );
        lb.note("after");
        lb.flush();
        let got = read_jsonl(&p);
        assert_eq!(seqs(&got), vec![2, 3]);
        assert_eq!(got[0].decoded.as_ref().unwrap()[0].value, "5");
        for _ in 0..1000 {
            lb.note("burst");
        }
        lb.set_recording(None).unwrap();
        assert_eq!(lb.recording_path(), None);
        assert_eq!(read_jsonl(&p).len(), 1002);
        lb.note("not recorded");
        assert_eq!(read_jsonl(&p).len(), 1002);
        // Stopping twice is fine.
        lb.set_recording(None).unwrap();
        // Restart appends to the existing file.
        lb.set_recording(Some(p.clone())).unwrap();
        lb.note("again");
        lb.set_recording(None).unwrap();
        let all = read_jsonl(&p);
        assert_eq!(all.len(), 1003);
        assert_eq!(all.last().unwrap().message.as_deref(), Some("again"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn recording_switch_path_loses_nothing() {
        let lb = Logbook::new(CollectSink::new(), 100_000);
        let dir = temp_dir("switch");
        let (a, b) = (dir.join("a.jsonl"), dir.join("b.jsonl"));
        lb.set_recording(Some(a.clone())).unwrap();
        let lb2 = lb.clone();
        let writer = std::thread::spawn(move || {
            for _ in 0..20_000 {
                lb2.note("n");
            }
        });
        std::thread::sleep(Duration::from_millis(5));
        lb.set_recording(Some(b.clone())).unwrap();
        writer.join().unwrap();
        lb.set_recording(None).unwrap();
        let mut all: Vec<u64> = read_jsonl(&a).iter().map(|e| e.seq).collect();
        let bs: Vec<u64> = read_jsonl(&b).iter().map(|e| e.seq).collect();
        all.extend(&bs);
        // Every entry exactly once, in order (unless the recorder dropped some under load,
        // which is then reported as a log entry).
        let dropped_note = lb.query(None, 10, None).unwrap().iter().any(|e| {
            e.message
                .as_deref()
                .is_some_and(|m| m.contains("not recorded"))
        });
        if !dropped_note {
            assert_eq!(all, (1..=20_000).collect::<Vec<u64>>());
        }
        assert!(all.windows(2).all(|w| w[0] < w[1]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn recording_open_errors() {
        let lb = Logbook::new(CollectSink::new(), 10);
        let dir = temp_dir("recerr");
        let e = lb
            .set_recording(Some(dir.join("missing").join("x.jsonl")))
            .unwrap_err();
        assert_eq!(e.code, crate::types::ErrorCode::NotFound);
        assert!(e.message.starts_with("recording "), "{}", e.message);
        assert_eq!(lb.recording_path(), None);
        // A directory cannot be opened as a file.
        assert!(lb.set_recording(Some(dir.clone())).is_err());
        // A failed switch keeps the current recording running.
        let ok = dir.join("ok.jsonl");
        lb.set_recording(Some(ok.clone())).unwrap();
        assert!(
            lb.set_recording(Some(dir.join("missing").join("y")))
                .is_err()
        );
        assert_eq!(lb.recording_path(), Some(ok.clone()));
        lb.note("still recording");
        lb.set_recording(None).unwrap();
        assert_eq!(read_jsonl(&ok).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recorder_thread_periodic_flush_and_error() {
        let dir = temp_dir("thread");
        let p = dir.join("t.jsonl");
        let file = File::create(&p).unwrap();
        let (tx, rx) = mpsc::sync_channel(16);
        let defs: SharedDefs = Arc::new(RwLock::new(Arc::new(Definitions::default())));
        let h = std::thread::spawn(move || recorder_thread(file, rx, defs, |_| {}));
        let e = Arc::new(LogDraft::system(LogDir::Info, LogOp::Note).into_entry(1));
        tx.send(RecMsg::Entry(e)).unwrap();
        // Flushed by the 1 s timer without any further message.
        let deadline = Instant::now() + Duration::from_secs(5);
        while read_jsonl(&p).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(read_jsonl(&p).len(), 1);
        drop(tx); // disconnect = stop
        h.join().unwrap().unwrap();

        // A read-only handle makes every write fail: reported once, returned at the end.
        let ro = File::open(&p).unwrap();
        let (tx, rx) = mpsc::sync_channel(16);
        let defs: SharedDefs = Arc::new(RwLock::new(Arc::new(Definitions::default())));
        let errors = Arc::new(AtomicU64::new(0));
        let e2 = errors.clone();
        let h = std::thread::spawn(move || {
            recorder_thread(ro, rx, defs, move |_| {
                e2.fetch_add(1, Ordering::Relaxed);
            })
        });
        for i in 0..3 {
            // Each entry is bigger than the 64 KiB buffer so the write reaches the OS.
            let big = LogDraft::system(LogDir::Info, LogOp::Note)
                .message("x".repeat(70_000))
                .into_entry(i);
            tx.send(RecMsg::Entry(Arc::new(big))).unwrap();
        }
        tx.send(RecMsg::Stop).unwrap();
        let r = h.join().unwrap();
        assert_eq!(r.unwrap_err().code, crate::types::ErrorCode::Io);
        assert_eq!(errors.load(Ordering::Relaxed), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_pushes_keep_seq_order() {
        let sink = CollectSink::new();
        let lb = Logbook::new(sink.clone(), 1_000_000);
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let lb = lb.clone();
                std::thread::spawn(move || {
                    for _ in 0..5000 {
                        lb.push(LogDraft::central(LogDir::Rx, LogOp::Notify).value_hex("00"));
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        // Let the batch task drain (only it emits, so batches arrive in order).
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got = Vec::new();
        while got.len() < 40_000 && Instant::now() < deadline {
            tokio::time::sleep(BATCH_INTERVAL).await;
            got.extend(batch_seqs(&sink.take()));
        }
        assert_eq!(got, (1..=40_000).collect::<Vec<u64>>());
        assert_eq!(lb.len(), 40_000);
    }
}
