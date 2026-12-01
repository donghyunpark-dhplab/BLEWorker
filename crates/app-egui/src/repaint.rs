//! Repaint coalescing for core events (docs/ARCHITECTURE.md §10).
//!
//! Events are always drained at the start of every frame; only *when a frame is requested* for
//! them changes. [`crate::bridge::UiSink`] reads a per-event-kind delay from [`Delays`]
//! (atomics, readable from any thread) and calls `request_repaint()` for 0 or
//! `request_repaint_after(delay)` otherwise. egui keeps the earliest deadline, so a running
//! animation tick (radar sweep, macro spinner) absorbs the repaints events would otherwise add
//! between its ticks.
//!
//! The UI recomputes the delays at the end of every frame from [`policy`]:
//!
//! - `log:batch` waits [`LOG_COALESCE_MS`] while the log dock is collapsed and the tab shows
//!   nothing derived from the log (the connections tab, macros and the peripheral live panel
//!   do: they stay immediate). A 1000/s notify stream otherwise repaints the whole window ~20×/s
//!   just for the status bar's log counter.
//! - every event waits [`ANIMATION_MS`] while an animation is running.
//! - otherwise events repaint at once.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use ble_core::CoreEvent;
use eframe::egui;

use crate::model::ui::Tab;

/// `log:batch` delay while nothing on screen shows log-derived state.
pub const LOG_COALESCE_MS: u32 = 250;
/// Any event's delay while an animation runs (≈ 30 fps, the animations' own tick).
pub const ANIMATION_MS: u32 = 33;

/// The event kinds, in [`CoreEvent`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    ScanBatch,
    ScanState,
    LogBatch,
    CentralConnection,
    PeripheralState,
    MacroProgress,
    AdapterState,
}

impl EventKind {
    pub const COUNT: usize = 7;

    pub fn of(ev: &CoreEvent) -> EventKind {
        match ev {
            CoreEvent::ScanBatch(_) => EventKind::ScanBatch,
            CoreEvent::ScanState(_) => EventKind::ScanState,
            CoreEvent::LogBatch(_) => EventKind::LogBatch,
            CoreEvent::CentralConnection(_) => EventKind::CentralConnection,
            CoreEvent::PeripheralState(_) => EventKind::PeripheralState,
            CoreEvent::MacroProgress(_) => EventKind::MacroProgress,
            CoreEvent::AdapterState(_) => EventKind::AdapterState,
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Repaint delay per event kind in milliseconds. Written by the UI thread every frame, read by
/// whichever thread emits an event.
#[derive(Debug, Default)]
pub struct Delays([AtomicU32; EventKind::COUNT]);

impl Delays {
    pub fn get(&self, kind: EventKind) -> Duration {
        Duration::from_millis(u64::from(self.0[kind.index()].load(Ordering::Relaxed)))
    }

    pub fn set(&self, ms: &[u32; EventKind::COUNT]) {
        for (slot, ms) in self.0.iter().zip(ms) {
            slot.store(*ms, Ordering::Relaxed);
        }
    }
}

/// What the policy looks at (all known at the end of a frame).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameState {
    pub tab: Tab,
    pub dock_collapsed: bool,
    /// An animation asked for a repaint tick this frame ([`tick`] / [`mark_animating`]).
    pub animating: bool,
}

/// Whether the tab draws state derived from `log:batch` (so a batch must repaint at once):
/// connection values (`ConnModel::ingest_log`), macro run results, the peripheral live panel.
pub fn tab_renders_log_state(tab: Tab) -> bool {
    matches!(tab, Tab::Gatt | Tab::Macros | Tab::Peripheral)
}

/// Delay in milliseconds per event kind (index = [`EventKind`]).
pub fn policy(s: &FrameState) -> [u32; EventKind::COUNT] {
    let mut ms = [if s.animating { ANIMATION_MS } else { 0 }; EventKind::COUNT];
    if s.dock_collapsed && !tab_renders_log_state(s.tab) {
        ms[EventKind::LogBatch.index()] = LOG_COALESCE_MS;
    }
    ms
}

/// Key type of the per-frame mark in egui's temp data (one value, so the id is [`egui::Id::NULL`]).
#[derive(Clone, Copy, Default)]
struct AnimatingMark;

/// Marks this frame as animated (events then coalesce into the animation's ticks) without
/// scheduling anything.
pub fn mark_animating(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, AnimatingMark));
}

/// Animation tick: `request_repaint_after(after)` and [`mark_animating`].
pub fn tick(ctx: &egui::Context, after: Duration) {
    ctx.request_repaint_after(after);
    mark_animating(ctx);
}

/// Whether the frame that just drew was animated; resets the mark for the next frame.
pub fn take_animating(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<AnimatingMark>(egui::Id::NULL))
        .is_some()
}

/// Repaint request for an event of `kind`: immediate for 0, else after the delay.
pub fn request(ctx: &egui::Context, delays: &Delays, kind: EventKind) {
    match delays.get(kind) {
        Duration::ZERO => ctx.request_repaint(),
        d => ctx.request_repaint_after(d),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::sync::Arc;

    const ALL_TABS: [Tab; 7] = [
        Tab::Scan,
        Tab::Radar,
        Tab::Gatt,
        Tab::Peripheral,
        Tab::Macros,
        Tab::Defs,
        Tab::Settings,
    ];

    fn state(tab: Tab, dock_collapsed: bool, animating: bool) -> FrameState {
        FrameState {
            tab,
            dock_collapsed,
            animating,
        }
    }

    fn log_ms(s: FrameState) -> u32 {
        policy(&s)[EventKind::LogBatch.index()]
    }

    #[test]
    fn log_batches_wait_only_when_nothing_shows_the_log() {
        for tab in ALL_TABS {
            // Dock open: the log table follows the stream.
            assert_eq!(log_ms(state(tab, false, false)), 0, "{tab:?} dock open");
            let collapsed = log_ms(state(tab, true, false));
            if matches!(tab, Tab::Gatt | Tab::Macros | Tab::Peripheral) {
                assert_eq!(collapsed, 0, "{tab:?} renders log-derived state");
            } else {
                assert_eq!(collapsed, LOG_COALESCE_MS, "{tab:?}");
            }
        }
    }

    #[test]
    fn other_events_are_immediate_unless_animating() {
        let idle = policy(&state(Tab::Settings, true, false));
        for kind in [
            EventKind::ScanBatch,
            EventKind::ScanState,
            EventKind::CentralConnection,
            EventKind::PeripheralState,
            EventKind::MacroProgress,
            EventKind::AdapterState,
        ] {
            assert_eq!(idle[kind.index()], 0, "{kind:?}");
        }
        let anim = policy(&state(Tab::Radar, false, true));
        assert!(anim.iter().all(|&ms| ms == ANIMATION_MS), "{anim:?}");
        // An animation does not make log batches wait longer than its own tick on a log tab,
        // and a collapsed dock on a non-log tab keeps the longer wait.
        assert_eq!(log_ms(state(Tab::Macros, true, true)), ANIMATION_MS);
        assert_eq!(log_ms(state(Tab::Radar, true, true)), LOG_COALESCE_MS);
    }

    #[test]
    fn event_kinds_cover_core_events_in_order() {
        use ble_core::types::{AdapterInfo, ScanStatePayload};
        let evs = [
            CoreEvent::ScanBatch(vec![]),
            CoreEvent::ScanState(ScanStatePayload {
                running: false,
                error: None,
            }),
            CoreEvent::LogBatch(vec![]),
            CoreEvent::AdapterState(AdapterInfo::unavailable()),
        ];
        let kinds: Vec<_> = evs.iter().map(EventKind::of).collect();
        assert_eq!(
            kinds,
            [
                EventKind::ScanBatch,
                EventKind::ScanState,
                EventKind::LogBatch,
                EventKind::AdapterState
            ]
        );
        assert_eq!(EventKind::MacroProgress.index() + 2, EventKind::COUNT);
    }

    #[test]
    fn request_uses_the_delay_of_the_kind() {
        let ctx = egui::Context::default();
        let seen: Arc<Mutex<Vec<Duration>>> = Arc::default();
        {
            let seen = seen.clone();
            ctx.set_request_repaint_callback(move |info| seen.lock().push(info.delay));
        }
        let delays = Delays::default();
        let mut ms = [0; EventKind::COUNT];
        ms[EventKind::LogBatch.index()] = LOG_COALESCE_MS;
        delays.set(&ms);

        request(&ctx, &delays, EventKind::ScanBatch);
        assert_eq!(seen.lock().as_slice(), [Duration::ZERO]);
        request(&ctx, &delays, EventKind::LogBatch);
        // The log batch asked for 250 ms, but an immediate repaint is already pending: egui
        // keeps the earliest deadline and does not even notify the backend again.
        assert_eq!(seen.lock().len(), 1);

        // Fresh context (nothing pending): the delayed request is passed on as such.
        let ctx = egui::Context::default();
        let seen: Arc<Mutex<Vec<Duration>>> = Arc::default();
        {
            let seen = seen.clone();
            ctx.set_request_repaint_callback(move |info| seen.lock().push(info.delay));
        }
        request(&ctx, &delays, EventKind::LogBatch);
        assert_eq!(seen.lock().as_slice(), [Duration::from_millis(250)]);
    }

    #[test]
    fn animation_mark_is_taken_once_per_frame() {
        let ctx = egui::Context::default();
        assert!(!take_animating(&ctx));
        mark_animating(&ctx);
        assert!(take_animating(&ctx));
        assert!(!take_animating(&ctx));
        tick(&ctx, Duration::from_millis(33));
        assert!(take_animating(&ctx));
    }
}
