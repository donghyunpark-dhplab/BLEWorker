//! Backend → UI events. [`CoreEvent`] is 1:1 with the events of the contract; each has the
//! name [`CoreEvent::name`] and the variant's payload (the enum serializes *untagged*, i.e. as
//! the bare payload). The UI receives them through an [`EventSink`].
//!
//! Also provides [`Batcher`], the periodic batch sender used for `scan:batch` (100 ms) and
//! `log:batch` (50 ms).

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;

use crate::types::{
    AdapterInfo, AdvReport, ConnectionInfo, LogEntry, MacroProgress, PeripheralState,
    ScanStatePayload,
};

pub const EV_SCAN_BATCH: &str = "scan:batch";
pub const EV_SCAN_STATE: &str = "scan:state";
pub const EV_LOG_BATCH: &str = "log:batch";
pub const EV_CENTRAL_CONNECTION: &str = "central:connection";
pub const EV_PERIPHERAL_STATE: &str = "peripheral:state";
pub const EV_MACRO_PROGRESS: &str = "macro:progress";
pub const EV_ADAPTER_STATE: &str = "adapter:state";

/// One backend event. Serializes as its payload only.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum CoreEvent {
    /// `scan:batch` — ~100 ms batches, never empty.
    ScanBatch(Vec<AdvReport>),
    /// `scan:state` — scan stopped by an external cause (radio off, ...) → running=false.
    ScanState(ScanStatePayload),
    /// `log:batch` — ~50 ms batches, seq ascending. Notify/Indicate values travel only here.
    LogBatch(Vec<LogEntry>),
    /// `central:connection`
    CentralConnection(ConnectionInfo),
    /// `peripheral:state`
    PeripheralState(PeripheralState),
    /// `macro:progress`
    MacroProgress(MacroProgress),
    /// `adapter:state`
    AdapterState(AdapterInfo),
}

impl CoreEvent {
    /// Event name, exactly as in the contract's event table.
    pub fn name(&self) -> &'static str {
        match self {
            CoreEvent::ScanBatch(_) => EV_SCAN_BATCH,
            CoreEvent::ScanState(_) => EV_SCAN_STATE,
            CoreEvent::LogBatch(_) => EV_LOG_BATCH,
            CoreEvent::CentralConnection(_) => EV_CENTRAL_CONNECTION,
            CoreEvent::PeripheralState(_) => EV_PERIPHERAL_STATE,
            CoreEvent::MacroProgress(_) => EV_MACRO_PROGRESS,
            CoreEvent::AdapterState(_) => EV_ADAPTER_STATE,
        }
    }

    /// All event names (for tests / tooling).
    pub const NAMES: [&'static str; 7] = [
        EV_SCAN_BATCH,
        EV_SCAN_STATE,
        EV_LOG_BATCH,
        EV_CENTRAL_CONNECTION,
        EV_PERIPHERAL_STATE,
        EV_MACRO_PROGRESS,
        EV_ADAPTER_STATE,
    ];
}

/// Where ble-core delivers events. Must not block: implementations forward and return.
/// Called from arbitrary threads (tokio workers, WinRT callback threads).
pub trait EventSink: Send + Sync {
    fn emit(&self, ev: CoreEvent);
}

/// Discards everything.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullSink;

impl EventSink for NullSink {
    fn emit(&self, _ev: CoreEvent) {}
}

/// Adapts a closure into an [`EventSink`].
pub struct FnSink<F>(pub F);

impl<F> EventSink for FnSink<F>
where
    F: Fn(CoreEvent) + Send + Sync,
{
    fn emit(&self, ev: CoreEvent) {
        (self.0)(ev)
    }
}

/// Collects events in memory (tests).
#[derive(Default)]
pub struct CollectSink {
    events: Mutex<Vec<CoreEvent>>,
}

impl CollectSink {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    /// Removes and returns everything collected so far.
    pub fn take(&self) -> Vec<CoreEvent> {
        std::mem::take(&mut *self.events.lock())
    }
}

impl EventSink for CollectSink {
    fn emit(&self, ev: CoreEvent) {
        self.events.lock().push(ev);
    }
}

/// Periodic batch sender: `push` items from any thread; every `interval` a tokio task drains
/// the buffer and calls `flush(items)` if it is non-empty. Dropping the `Batcher` stops the
/// task (pending items are flushed one last time).
///
/// Batches are delivered in push order even when the timer and [`Batcher::flush_now`] race
/// (flushes are serialized). `flush` must therefore not call back into the same batcher's
/// `flush_now` (it may `push`).
///
/// Must be created inside a tokio runtime context.
pub struct Batcher<T: Send + 'static> {
    shared: Arc<BatcherShared<T>>,
    task: tokio::task::JoinHandle<()>,
}

type FlushFn<T> = Box<dyn Fn(Vec<T>) + Send + Sync>;

struct BatcherShared<T> {
    buf: Mutex<Vec<T>>,
    /// Held across drain + `flush` so that concurrent drains (timer task, `flush_now`, drop)
    /// emit their batches in the order they were taken. `flush` is synchronous, so this is
    /// never held across an `.await`. Lock order: `emit` before `buf`.
    emit: Mutex<()>,
    flush: FlushFn<T>,
}

impl<T: Send + 'static> BatcherShared<T> {
    fn drain(&self) {
        let _ordered = self.emit.lock();
        let items = std::mem::take(&mut *self.buf.lock());
        if !items.is_empty() {
            (self.flush)(items);
        }
    }
}

impl<T: Send + 'static> Batcher<T> {
    pub fn spawn<F>(interval: Duration, flush: F) -> Self
    where
        F: Fn(Vec<T>) + Send + Sync + 'static,
    {
        let shared = Arc::new(BatcherShared {
            buf: Mutex::new(Vec::new()),
            emit: Mutex::new(()),
            flush: Box::new(flush),
        });
        let weak = Arc::downgrade(&shared);
        let task = tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                match weak.upgrade() {
                    Some(s) => s.drain(),
                    None => break,
                }
            }
        });
        Self { shared, task }
    }

    pub fn push(&self, item: T) {
        self.shared.buf.lock().push(item);
    }

    pub fn extend<I: IntoIterator<Item = T>>(&self, items: I) {
        self.shared.buf.lock().extend(items);
    }

    /// Flush now on the calling thread (e.g. before stopping).
    pub fn flush_now(&self) {
        self.shared.drain();
    }

    /// Number of items waiting for the next flush.
    pub fn pending(&self) -> usize {
        self.shared.buf.lock().len()
    }
}

impl<T: Send + 'static> Drop for Batcher<T> {
    fn drop(&mut self) {
        self.task.abort();
        self.shared.drain();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ScanStatePayload;

    #[test]
    fn names_and_untagged_payload() {
        let ev = CoreEvent::ScanState(ScanStatePayload {
            running: false,
            error: None,
        });
        assert_eq!(ev.name(), "scan:state");
        assert_eq!(
            serde_json::to_value(&ev).unwrap(),
            serde_json::json!({ "running": false, "error": null })
        );
        assert_eq!(CoreEvent::ScanBatch(vec![]).name(), "scan:batch");
        assert_eq!(CoreEvent::LogBatch(vec![]).name(), "log:batch");
        assert_eq!(
            CoreEvent::AdapterState(AdapterInfo::unavailable()).name(),
            "adapter:state"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn batcher_flushes_non_empty_batches() {
        let out = Arc::new(Mutex::new(Vec::<Vec<u32>>::new()));
        let o = out.clone();
        let b = Batcher::spawn(Duration::from_millis(50), move |v| o.lock().push(v));
        tokio::time::sleep(Duration::from_millis(120)).await; // empty ticks: nothing flushed
        assert!(out.lock().is_empty());
        b.push(1);
        b.extend([2, 3]);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(*out.lock(), vec![vec![1, 2, 3]]);
        b.push(4);
        drop(b); // final flush on drop
        assert_eq!(out.lock().last(), Some(&vec![4]));
    }

    /// Timer task + concurrent `flush_now` callers must never emit batches out of order.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn batcher_emits_in_push_order_under_concurrent_flushes() {
        use std::sync::atomic::{AtomicBool, Ordering};

        const PUSHERS: u64 = 4;
        const PER_PUSHER: u64 = 5_000;
        const FLUSHERS: usize = 3;

        let out = Arc::new(Mutex::new(Vec::<u64>::new()));
        let o = out.clone();
        let b = Batcher::spawn(Duration::from_millis(1), move |v: Vec<u64>| {
            // Widen the window between drain and emit so a missing ordering guarantee shows.
            std::thread::yield_now();
            o.lock().extend(v);
        });
        // Sequence numbers are assigned and pushed under one lock (like the logbook), so the
        // buffer itself is always in order; only drain/emit can reorder.
        let seq = Mutex::new(0u64);
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let pushers: Vec<_> = (0..PUSHERS)
                .map(|_| {
                    s.spawn(|| {
                        for _ in 0..PER_PUSHER {
                            let mut n = seq.lock();
                            b.push(*n);
                            *n += 1;
                        }
                    })
                })
                .collect();
            for _ in 0..FLUSHERS {
                s.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        b.flush_now();
                    }
                });
            }
            for p in pushers {
                p.join().unwrap();
            }
            stop.store(true, Ordering::Relaxed);
        });
        b.flush_now();
        drop(b);

        let got = out.lock();
        assert_eq!(
            got.len() as u64,
            PUSHERS * PER_PUSHER,
            "items lost or duplicated"
        );
        if let Some(i) = got.windows(2).position(|w| w[0] >= w[1]) {
            panic!(
                "emitted out of order at index {i}: {} then {}",
                got[i],
                got[i + 1]
            );
        }
    }
}
