//! Simulated scanning, with the semantics of `win/scan.rs`: reports go through a
//! [`Batcher`] (100 ms) as `scan:batch`; start/stop log `system/info/scan` and emit
//! `scan:state`; restarting with other options does not announce `running:false` in between;
//! stopping flushes the pending batch and nothing is emitted after `scan:state {running:false}`.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::backend::BackendContext;
use crate::events::{Batcher, CoreEvent};
use crate::packet_log::LogDraft;
use crate::types::{AdvReport, AdvType, LogDir, LogOp, ScanOptions, ScanStatePayload};

use super::adv::{ReportMeta, build_report};
use super::devices::DeviceDef;
use super::rng::{Rng, SimClock};

/// `scan:batch` period (ARCHITECTURE §3.3).
const BATCH_INTERVAL: Duration = Duration::from_millis(100);
/// Advertising events are generated in steps of this size.
const GEN_TICK: Duration = Duration::from_millis(20);
/// A device whose schedule fell further behind than this skips ahead (no burst catch-up).
const MAX_BACKLOG: Duration = Duration::from_secs(2);

pub(crate) struct ScanArea {
    ctx: BackendContext,
    catalog: Arc<[DeviceDef]>,
    clock: SimClock,
    rng: Mutex<Rng>,
    /// Serializes start/stop (never held by the generator).
    session: tokio::sync::Mutex<Option<ScanSession>>,
}

struct ScanSession {
    options: ScanOptions,
    shared: Arc<ScanShared>,
    task: JoinHandle<()>,
}

struct ScanShared {
    batcher: Batcher<AdvReport>,
    /// The generator only pushes while holding this lock and seeing `active`, so a stop
    /// (which clears `active` under the lock before the final flush) is never followed by
    /// another batch.
    gen_state: Mutex<GenState>,
}

struct GenState {
    active: bool,
    rng: Rng,
    devices: Vec<DevState>,
}

struct DevState {
    next: Instant,
    count: u32,
    /// Slow fading component (dB), random walk.
    fade: f64,
}

fn mode_text(o: ScanOptions) -> String {
    // The simulated adapter supports extended advertising.
    let mode = if o.active { "active" } else { "passive" };
    if o.extended {
        format!("{mode}, extended")
    } else {
        mode.to_owned()
    }
}

fn teardown(s: ScanSession) {
    s.shared.gen_state.lock().active = false;
    s.task.abort();
    s.shared.batcher.flush_now();
    // Dropping the batcher (last Arc once the task is gone) stops its timer.
}

impl ScanArea {
    pub(crate) fn new(
        ctx: &BackendContext,
        catalog: Arc<[DeviceDef]>,
        clock: SimClock,
        rng: Rng,
    ) -> Self {
        Self {
            ctx: ctx.clone(),
            catalog,
            clock,
            rng: Mutex::new(rng),
            session: tokio::sync::Mutex::new(None),
        }
    }

    pub(crate) async fn start(&self, options: ScanOptions) {
        let mut guard = self.session.lock().await;
        if guard.as_ref().is_some_and(|s| s.options == options) {
            return;
        }
        if let Some(old) = guard.take() {
            teardown(old);
        }
        *guard = Some(self.spawn_session(options));
        self.ctx.log.log(
            LogDraft::system(LogDir::Info, LogOp::Scan)
                .message(format!("scan started ({})", mode_text(options))),
        );
        self.ctx.events.emit(CoreEvent::ScanState(ScanStatePayload {
            running: true,
            error: None,
        }));
    }

    fn spawn_session(&self, options: ScanOptions) -> ScanSession {
        let mut rng = self.rng.lock().fork(0x5CA7);
        let now = Instant::now();
        let devices = self
            .catalog
            .iter()
            .map(|d| DevState {
                next: now + Duration::from_secs_f64(rng.f64() * d.interval_ms / 1000.0),
                count: 0,
                fade: 0.0,
            })
            .collect();
        let events = self.ctx.events.clone();
        let shared = Arc::new(ScanShared {
            batcher: Batcher::spawn(BATCH_INTERVAL, move |items| {
                events.emit(CoreEvent::ScanBatch(items));
            }),
            gen_state: Mutex::new(GenState {
                active: true,
                rng,
                devices,
            }),
        });
        let task = tokio::spawn(generator(
            shared.clone(),
            self.catalog.clone(),
            self.clock,
            options,
        ));
        ScanSession {
            options,
            shared,
            task,
        }
    }

    /// Idempotent (no log entry or event when not running).
    pub(crate) async fn stop(&self) {
        let Some(session) = self.session.lock().await.take() else {
            return;
        };
        teardown(session);
        self.ctx
            .log
            .log(LogDraft::system(LogDir::Info, LogOp::Scan).message("scan stopped"));
        self.ctx.events.emit(CoreEvent::ScanState(ScanStatePayload {
            running: false,
            error: None,
        }));
    }

    pub(crate) async fn is_running(&self) -> bool {
        self.session.lock().await.is_some()
    }
}

impl Drop for ScanArea {
    fn drop(&mut self) {
        if let Some(s) = self.session.get_mut().take() {
            teardown(s);
        }
    }
}

async fn generator(
    shared: Arc<ScanShared>,
    catalog: Arc<[DeviceDef]>,
    clock: SimClock,
    options: ScanOptions,
) {
    let mut tick = tokio::time::interval(GEN_TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let mut st = shared.gen_state.lock();
        if !st.active {
            break;
        }
        let batch = generate(&mut st, &catalog, clock, options, Instant::now());
        shared.batcher.extend(batch);
    }
}

fn rssi_for(d: &DeviceDef, s: &mut DevState, rng: &mut Rng, t_s: f64) -> i16 {
    let dist = d.motion.distance_at(t_s);
    s.fade = (s.fade * 0.97 + rng.gauss() * 0.8).clamp(-10.0, 4.0);
    let v = d.p_ref - 10.0 * d.n * dist.log10() + rng.gauss() * 2.2 + s.fade;
    v.clamp(-104.0, -20.0).round() as i16
}

/// All advertising events due up to `now`, sorted by time.
fn generate(
    st: &mut GenState,
    catalog: &[DeviceDef],
    clock: SimClock,
    options: ScanOptions,
    now: Instant,
) -> Vec<AdvReport> {
    let GenState { rng, devices, .. } = st;
    let mut batch = Vec::new();
    for (d, s) in catalog.iter().zip(devices.iter_mut()) {
        // Legacy scans do not receive extended advertisers.
        if d.adv_type == AdvType::Extended && !options.extended {
            s.next = now;
            continue;
        }
        if now.saturating_duration_since(s.next) > MAX_BACKLOG {
            s.next = now;
        }
        while s.next <= now {
            let at = s.next;
            s.next += Duration::from_secs_f64((d.interval_ms + rng.f64() * 10.0) / 1000.0);
            let t_s = clock.elapsed_s(at);
            if !d.visible(t_s) {
                continue;
            }
            let rssi = rssi_for(d, s, rng, t_s);
            // Weak signals lose more packets.
            let loss = if rssi < -95 {
                0.6
            } else if rssi < -88 {
                0.3
            } else {
                0.08
            };
            if rng.chance(loss) {
                continue;
            }
            let ts = clock.wall_ms(at);
            let sections = d.advert(t_s, s.count);
            s.count = s.count.wrapping_add(1);
            let address = d.address.to_string();
            batch.push(build_report(
                ReportMeta {
                    address: address.clone(),
                    address_type: d.address_type,
                    adv_type: d.adv_type,
                    connectable: d.connectable,
                    rssi,
                    ts_ms: ts + rng.f64() * 0.5,
                },
                sections,
            ));
            let scannable = d.connectable || d.adv_type == AdvType::ScannableUndirected;
            if let (true, Some(rsp), true) = (options.active, d.rsp, scannable)
                && rng.chance(0.85)
            {
                batch.push(build_report(
                    ReportMeta {
                        address,
                        address_type: d.address_type,
                        adv_type: AdvType::ScanResponse,
                        connectable: d.connectable,
                        rssi: rssi.saturating_add(rng.gauss().round() as i16),
                        ts_ms: ts + 0.4 + rng.f64(),
                    },
                    rsp(t_s),
                ));
            }
        }
    }
    batch.sort_by(|a, b| a.ts_ms.total_cmp(&b.ts_ms));
    batch
}
