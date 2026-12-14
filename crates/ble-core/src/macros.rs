//! Macro engine (ARCHITECTURE §3.8).
//!
//! Runs a [`MacroDef`] against one device through [`CentralOps`] (not the backend directly)
//! so it can be unit-tested with a mock.
//!
//! Rules:
//! - A step's `charUuid` is resolved to a handle at run time from the run's service table
//!   (a per-run cache, empty when the run starts). While the cache is empty, the first
//!   resolution fills it: first from the services the backend already knows for the current
//!   connection ([`CentralOps::known_services`], i.e. the discovery the user did in the
//!   Connections tab or a previous run; no radio traffic), and only if the connection has no
//!   discovered services yet (`None`) by an over-the-air uncached discovery
//!   ([`CentralOps::discover`]). An explicit `discover` step always performs a real uncached
//!   discovery and refreshes the cache. `connect`/`disconnect` steps empty the cache (the
//!   backend's handle table is per connection), so the next resolution again asks the backend
//!   for known services before discovering. A UUID that is not in the cached table fails that
//!   step with `notFound` (the message hints at the `discover` step); the engine never
//!   rediscovers and retries on its own, so firmware problems stay visible and the run's
//!   timing is not distorted.
//! - `waitNotify`: the engine subscribes to [`CentralOps::notifications`] **when the run
//!   starts** and a pump task queues everything for the target address (up to
//!   [`NOTIFY_QUEUE_MAX`], oldest dropped), so values that arrive before the step (e.g. right
//!   after the preceding write) are not missed. The step consumes from that queue in arrival
//!   order: notifications of the step's characteristic that do not match the pattern are
//!   consumed and skipped, the first matching one completes the step; notifications of other
//!   characteristics stay queued. Times out after `timeoutMs` (0 = only what is queued).
//!   A notification belongs to the step's characteristic if its handle equals the resolved
//!   handle or its UUID equals the step's UUID.
//! - `repeat` iterations; a failed step → if `stopOnError` the run ends `failed`, else the rest
//!   of that iteration is skipped, the iteration counts as failed and the next one starts.
//! - `stop(runId)` wakes any pending wait or operation immediately → state `stopped`. An
//!   in-flight backend operation is not dropped mid-way: it runs to completion in the
//!   background (and is logged by the backend as usual); the macro just stops waiting for it.
//! - Progress events (`macro:progress`), per run:
//!   `running` (before each step, message = step description) → `stepOk` (message = value
//!   read/received, if any) | `stepFail` (message = error) → `iterationDone` after each
//!   completed iteration (message `"pass"`/`"fail"`) → finally exactly one of `done` (all
//!   iterations ran; failures possible when `stopOnError` is false), `failed` (a step failed
//!   with `stopOnError`), `stopped` (macro_stop). `stepIndex` is null for `iterationDone` and
//!   `done`, and the step index for `failed`/`stopped` (null if stopped between steps).
//! - Log: `system/info/macro` "started" entry at the beginning, and one summary entry at the
//!   end (`ok:false` + `dir:error` unless every iteration passed).

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::{Notify, broadcast, watch};
use tokio::time::Instant;

use crate::addr::BtAddr;
use crate::backend::{BleBackend, Notification};
use crate::error::{CoreError, CoreResult};
use crate::events::{CoreEvent, EventSink};
use crate::hex;
use crate::packet_log::{LogDraft, PacketLog, duration_ms};
use crate::parser::uuid_eq;
use crate::pattern::{self, BytePattern};
use crate::types::{
    ConnectOptions, GattService, LogDir, LogOp, LogOrigin, MacroDef, MacroProgress, MacroRunState,
    MacroStep, SubscribeMode,
};
use crate::uuid;

/// Longest `delay` / `waitNotify` timeout accepted (24 h).
pub const MAX_WAIT_MS: u64 = 24 * 60 * 60 * 1000;
/// Notifications kept per run before the oldest are dropped.
pub const NOTIFY_QUEUE_MAX: usize = 10_000;
/// How long [`MacroEngine::stop_all`] waits for runs to wind down.
const STOP_ALL_WAIT: Duration = Duration::from_secs(3);

/// The central operations the engine needs (ARCHITECTURE §3.8).
#[async_trait]
pub trait CentralOps: Send + Sync {
    /// Connect (no-op if already connected). Should not run discovery implicitly.
    async fn connect(&self, address: BtAddr) -> CoreResult<()>;
    async fn disconnect(&self, address: BtAddr) -> CoreResult<()>;
    /// Discover services (uncached).
    async fn discover(&self, address: BtAddr) -> CoreResult<Vec<GattService>>;
    /// Services the backend already knows for the current connection of `address` (no radio
    /// traffic). `None` if there is no such connection or it has not been discovered yet.
    async fn known_services(&self, address: BtAddr) -> CoreResult<Option<Vec<GattService>>>;
    async fn read(&self, address: BtAddr, handle: u16) -> CoreResult<Vec<u8>>;
    async fn write(
        &self,
        address: BtAddr,
        handle: u16,
        value: &[u8],
        with_response: bool,
    ) -> CoreResult<()>;
    async fn subscribe(&self, address: BtAddr, handle: u16, mode: SubscribeMode) -> CoreResult<()>;
    /// Stream of incoming notifications/indications (all addresses).
    fn notifications(&self) -> broadcast::Receiver<Notification>;
}

/// [`CentralOps`] over a [`BleBackend`] (what `BleCore` uses). Operations go through the
/// backend, so they are logged/emitted exactly like UI-initiated ones.
pub struct BackendOps(pub Arc<dyn BleBackend>);

#[async_trait]
impl CentralOps for BackendOps {
    async fn connect(&self, address: BtAddr) -> CoreResult<()> {
        let opts = ConnectOptions {
            timeout_ms: None,
            discover: Some(false),
        };
        self.0.central_connect(address, opts).await.map(|_| ())
    }
    async fn disconnect(&self, address: BtAddr) -> CoreResult<()> {
        self.0.central_disconnect(address).await
    }
    async fn discover(&self, address: BtAddr) -> CoreResult<Vec<GattService>> {
        self.0.central_discover(address, false).await
    }
    async fn known_services(&self, address: BtAddr) -> CoreResult<Option<Vec<GattService>>> {
        let conns = self.0.central_connections().await?;
        Ok(conns
            .into_iter()
            .find(|c| BtAddr::parse(&c.address).is_ok_and(|a| a == address))
            .and_then(|c| c.services))
    }
    async fn read(&self, address: BtAddr, handle: u16) -> CoreResult<Vec<u8>> {
        self.0.central_read(address, handle).await
    }
    async fn write(
        &self,
        address: BtAddr,
        handle: u16,
        value: &[u8],
        with_response: bool,
    ) -> CoreResult<()> {
        self.0
            .central_write(address, handle, value, with_response)
            .await
    }
    async fn subscribe(&self, address: BtAddr, handle: u16, mode: SubscribeMode) -> CoreResult<()> {
        self.0.central_subscribe(address, handle, mode).await
    }
    fn notifications(&self) -> broadcast::Receiver<Notification> {
        self.0.subscribe_notifications()
    }
}

// ───────────────────────────── validation ─────────────────────────────

fn blank_to_none(p: &mut Option<String>) {
    if p.as_deref().is_some_and(|s| s.trim().is_empty()) {
        *p = None;
    }
}

/// Validate and canonicalize a macro definition (used by `macros_save` and `macro_run`):
/// non-empty id, `repeat >= 1`, UUIDs canonical, write values canonical HEX, patterns valid
/// and canonical (a blank `expect`/`match` means "no check" and becomes `null`), delays and
/// timeouts at most [`MAX_WAIT_MS`]. Errors are `invalidArgument` naming the step.
pub fn validate(def: &mut MacroDef) -> CoreResult<()> {
    let id = def.id.trim();
    if id.is_empty() {
        return Err(CoreError::invalid_argument("macro id is empty"));
    }
    def.id = id.to_owned();
    let mctx = format!("macro {:?}", def.name);
    if def.repeat < 1 {
        return Err(CoreError::invalid_argument(format!(
            "{mctx}: repeat must be at least 1"
        )));
    }
    for (i, step) in def.steps.iter_mut().enumerate() {
        let ctx = format!("{mctx}, step {}", i + 1);
        let c = |e: CoreError| e.context(&ctx);
        let wait = |ms: u64, what: &str| {
            if ms > MAX_WAIT_MS {
                Err(CoreError::invalid_argument(format!(
                    "{ctx}: {what} {ms} ms exceeds {MAX_WAIT_MS} ms"
                )))
            } else {
                Ok(())
            }
        };
        match step {
            MacroStep::Connect
            | MacroStep::Disconnect
            | MacroStep::Discover
            | MacroStep::Comment { .. } => {}
            MacroStep::Write {
                char_uuid, value, ..
            } => {
                *char_uuid = uuid::normalize(char_uuid).map_err(c)?;
                *value = hex::normalize(value).map_err(c)?;
            }
            MacroStep::Read { char_uuid, expect } => {
                *char_uuid = uuid::normalize(char_uuid).map_err(c)?;
                blank_to_none(expect);
                if let Some(p) = expect {
                    *p = pattern::normalize(p).map_err(c)?;
                }
            }
            MacroStep::Subscribe { char_uuid, .. } => {
                *char_uuid = uuid::normalize(char_uuid).map_err(c)?;
            }
            MacroStep::WaitNotify {
                char_uuid,
                r#match,
                timeout_ms,
            } => {
                *char_uuid = uuid::normalize(char_uuid).map_err(c)?;
                blank_to_none(r#match);
                if let Some(p) = r#match {
                    *p = pattern::normalize(p).map_err(c)?;
                }
                wait(*timeout_ms, "timeout")?;
            }
            MacroStep::Delay { ms } => wait(*ms, "delay")?,
        }
    }
    Ok(())
}

/// Short human description of a step (progress `running` message, summary).
pub fn describe(step: &MacroStep) -> String {
    match step {
        MacroStep::Connect => "connect".into(),
        MacroStep::Disconnect => "disconnect".into(),
        MacroStep::Discover => "discover".into(),
        MacroStep::Write {
            char_uuid,
            value,
            with_response,
        } => format!(
            "write {char_uuid} = {}{}",
            if value.is_empty() { "(empty)" } else { value },
            if *with_response { "" } else { " (no response)" }
        ),
        MacroStep::Read { char_uuid, expect } => match expect {
            Some(p) => format!("read {char_uuid} expect {p}"),
            None => format!("read {char_uuid}"),
        },
        MacroStep::Subscribe { char_uuid, mode } => {
            let m = match mode {
                SubscribeMode::None => "none",
                SubscribeMode::Notify => "notify",
                SubscribeMode::Indicate => "indicate",
            };
            format!("subscribe {char_uuid} {m}")
        }
        MacroStep::WaitNotify {
            char_uuid,
            r#match,
            timeout_ms,
        } => match r#match {
            Some(p) => format!("wait notify {char_uuid} match {p} ({timeout_ms} ms)"),
            None => format!("wait notify {char_uuid} ({timeout_ms} ms)"),
        },
        MacroStep::Delay { ms } => format!("delay {ms} ms"),
        MacroStep::Comment { text } => format!("comment: {text}"),
    }
}

// ───────────────────────────── notification queue ─────────────────────────────

/// Per-run queue of notifications for the run's address, filled by a pump task.
struct NotifyQueue {
    q: Mutex<VecDeque<Notification>>,
    wake: Notify,
    lagged: AtomicU64,
    closed: AtomicBool,
}

impl NotifyQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            q: Mutex::new(VecDeque::new()),
            wake: Notify::new(),
            lagged: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        })
    }

    /// Spawn the pump: broadcast receiver (already subscribed) → queue.
    fn spawn_pump(
        self: &Arc<Self>,
        mut rx: broadcast::Receiver<Notification>,
        address: BtAddr,
    ) -> tokio::task::JoinHandle<()> {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(n) if n.address == address => {
                        {
                            let mut q = me.q.lock();
                            if q.len() >= NOTIFY_QUEUE_MAX {
                                q.pop_front();
                                me.lagged.fetch_add(1, Ordering::Relaxed);
                            }
                            q.push_back(n);
                        }
                        me.wake.notify_one();
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(k)) => {
                        me.lagged.fetch_add(k, Ordering::Relaxed);
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        me.closed.store(true, Ordering::Relaxed);
                        me.wake.notify_one();
                        break;
                    }
                }
            }
        })
    }

    /// Consume up to and including the first notification of the characteristic that
    /// matches `pat`; non-matching ones of that characteristic are consumed, others stay.
    fn take_match(
        &self,
        handle: u16,
        uuid: &str,
        pat: Option<&BytePattern>,
    ) -> Option<Notification> {
        let mut q = self.q.lock();
        let mut i = 0;
        while i < q.len() {
            if q[i].handle == handle || uuid_eq(&q[i].char_uuid, uuid) {
                let n = q.remove(i)?;
                if pat.is_none_or(|p| p.matches(&n.value)) {
                    return Some(n);
                }
            } else {
                i += 1;
            }
        }
        None
    }
}

// ───────────────────────────── engine ─────────────────────────────

struct RunEntry {
    address: BtAddr,
    cancel: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

struct Inner {
    ops: Arc<dyn CentralOps>,
    events: Arc<dyn EventSink>,
    log: Arc<dyn PacketLog>,
    runs: Mutex<HashMap<String, RunEntry>>,
    next_id: AtomicU64,
}

/// Runs macros; any number of concurrent runs (at most one per device).
pub struct MacroEngine {
    inner: Arc<Inner>,
}

/// Removes the run from the table and stops the pump when the run task ends (also on panic).
struct RunGuard {
    inner: Arc<Inner>,
    run_id: String,
    pump: tokio::task::JoinHandle<()>,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.pump.abort();
        self.inner.runs.lock().remove(&self.run_id);
    }
}

impl MacroEngine {
    pub fn new(
        ops: Arc<dyn CentralOps>,
        events: Arc<dyn EventSink>,
        log: Arc<dyn PacketLog>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                ops,
                events,
                log,
                runs: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
            }),
        }
    }

    /// Validate `def`, start a run in a background task, return its `runId` immediately.
    /// `invalidArgument` for an invalid definition (repeat 0, no steps, bad HEX/UUID/pattern);
    /// `busy` if a run is already active for `address`. Must be called inside a tokio runtime.
    pub async fn run(&self, def: MacroDef, address: BtAddr) -> CoreResult<String> {
        let mut def = def;
        validate(&mut def)?;
        if def.steps.is_empty() {
            return Err(CoreError::invalid_argument(format!(
                "macro {:?} has no steps",
                def.name
            )));
        }
        // Subscribe first: the queue covers everything from this moment on.
        let rx = self.inner.ops.notifications();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let run_id = {
            let mut runs = self.inner.runs.lock();
            if let Some((id, _)) = runs.iter().find(|(_, r)| r.address == address) {
                return Err(CoreError::busy(format!(
                    "macro run {id} is already active for {address}"
                )));
            }
            let run_id = format!("run-{}", self.inner.next_id.fetch_add(1, Ordering::Relaxed));
            runs.insert(
                run_id.clone(),
                RunEntry {
                    address,
                    cancel: cancel_tx,
                    task: None,
                },
            );
            run_id
        };
        let queue = NotifyQueue::new();
        let pump = queue.spawn_pump(rx, address);
        let guard = RunGuard {
            inner: self.inner.clone(),
            run_id: run_id.clone(),
            pump,
        };
        let mut runner = Runner {
            inner: self.inner.clone(),
            run_id: run_id.clone(),
            def,
            address,
            cancel: cancel_rx,
            queue,
            started: Instant::now(),
            services: None,
            passed: 0,
            failed: 0,
        };
        // The whole run is "from a macro": its own log lines carry the origin too.
        let task = tokio::spawn(
            crate::packet_log::ORIGIN.scope(LogOrigin::Macro, async move {
                let _guard = guard;
                runner.run().await;
            }),
        );
        if let Some(e) = self.inner.runs.lock().get_mut(&run_id) {
            e.task = Some(task);
        }
        Ok(run_id)
    }

    /// Cancel a run (wakes pending waits; final state `stopped`). `notFound` if unknown/finished.
    /// Returns immediately; the `stopped` event follows as soon as the run task observes it.
    pub async fn stop(&self, run_id: &str) -> CoreResult<()> {
        match self.inner.runs.lock().get(run_id) {
            Some(r) => {
                r.cancel.send_replace(true);
                Ok(())
            }
            None => Err(CoreError::not_found(format!(
                "macro run {run_id:?} is not active"
            ))),
        }
    }

    /// Run ids currently active.
    pub fn active_runs(&self) -> Vec<String> {
        self.inner.runs.lock().keys().cloned().collect()
    }

    /// Stop all runs (app exit) and wait (bounded) until they have finished.
    pub async fn stop_all(&self) {
        let tasks: Vec<_> = {
            let mut runs = self.inner.runs.lock();
            runs.values_mut()
                .filter_map(|r| {
                    r.cancel.send_replace(true);
                    r.task.take()
                })
                .collect()
        };
        let all = async {
            for t in tasks {
                let _ = t.await;
            }
        };
        let _ = tokio::time::timeout(STOP_ALL_WAIT, all).await;
    }
}

// ───────────────────────────── one run ─────────────────────────────

enum StepErr {
    Failed(String),
    Stopped,
}

impl From<CoreError> for StepErr {
    fn from(e: CoreError) -> Self {
        StepErr::Failed(e.to_string())
    }
}

/// Resolves when the run is cancelled (or the run table entry is gone).
async fn cancelled(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|c| *c).await;
}

struct Runner {
    inner: Arc<Inner>,
    run_id: String,
    def: MacroDef,
    address: BtAddr,
    cancel: watch::Receiver<bool>,
    queue: Arc<NotifyQueue>,
    started: Instant,
    /// Discovery result of this run (None = not discovered since the last (dis)connect).
    services: Option<Vec<GattService>>,
    passed: u32,
    failed: u32,
}

/// How a run ended.
enum End {
    Done,
    Failed {
        iteration: u32,
        step: usize,
        error: String,
    },
    Stopped {
        iteration: u32,
        step: Option<usize>,
    },
}

impl Runner {
    fn elapsed_ms(&self) -> f64 {
        duration_ms(self.started.elapsed())
    }

    fn emit(&self, state: MacroRunState, iteration: u32, step: Option<usize>, msg: Option<String>) {
        self.inner
            .events
            .emit(CoreEvent::MacroProgress(MacroProgress {
                run_id: self.run_id.clone(),
                macro_id: self.def.id.clone(),
                address: self.address.to_string(),
                state,
                iteration,
                step_index: step.map(|s| s as u32),
                message: msg,
                elapsed_ms: self.elapsed_ms(),
                passed_iterations: self.passed,
                failed_iterations: self.failed,
            }));
    }

    async fn run(&mut self) {
        self.inner.log.log(
            LogDraft::system(LogDir::Info, LogOp::Macro)
                .address(self.address)
                .message(format!(
                    "macro {:?} started ({}, repeat {}, {} steps)",
                    self.def.name,
                    self.run_id,
                    self.def.repeat,
                    self.def.steps.len()
                )),
        );
        let end = self.iterations().await;
        let (state, iteration, step, msg) = match &end {
            End::Done => (
                MacroRunState::Done,
                self.def.repeat.saturating_sub(1),
                None,
                None,
            ),
            End::Failed {
                iteration,
                step,
                error,
            } => (
                MacroRunState::Failed,
                *iteration,
                Some(*step),
                Some(error.clone()),
            ),
            End::Stopped { iteration, step } => (MacroRunState::Stopped, *iteration, *step, None),
        };
        self.emit(state, iteration, step, msg);
        self.log_summary(&end);
    }

    async fn iterations(&mut self) -> End {
        for it in 0..self.def.repeat {
            let mut iter_failed = false;
            for i in 0..self.def.steps.len() {
                if *self.cancel.borrow() {
                    return End::Stopped {
                        iteration: it,
                        step: Some(i),
                    };
                }
                let step = self.def.steps[i].clone();
                self.emit(MacroRunState::Running, it, Some(i), Some(describe(&step)));
                match self.exec(&step).await {
                    Ok(msg) => self.emit(MacroRunState::StepOk, it, Some(i), msg),
                    Err(StepErr::Stopped) => {
                        return End::Stopped {
                            iteration: it,
                            step: Some(i),
                        };
                    }
                    Err(StepErr::Failed(error)) => {
                        self.emit(MacroRunState::StepFail, it, Some(i), Some(error.clone()));
                        if self.def.stop_on_error {
                            self.failed += 1;
                            return End::Failed {
                                iteration: it,
                                step: i,
                                error,
                            };
                        }
                        iter_failed = true;
                        break;
                    }
                }
            }
            if iter_failed {
                self.failed += 1;
            } else {
                self.passed += 1;
            }
            let verdict = if iter_failed { "fail" } else { "pass" };
            self.emit(MacroRunState::IterationDone, it, None, Some(verdict.into()));
            if *self.cancel.borrow() && it + 1 < self.def.repeat {
                return End::Stopped {
                    iteration: it + 1,
                    step: None,
                };
            }
        }
        End::Done
    }

    fn log_summary(&self, end: &End) {
        let counts = format!("{} passed, {} failed", self.passed, self.failed);
        let (ok, what) = match end {
            End::Done => (
                self.failed == 0,
                format!("done ({counts} of {})", self.def.repeat),
            ),
            End::Failed {
                iteration,
                step,
                error,
            } => (
                false,
                format!(
                    "failed at iteration {}, step {} ({}): {error} ({counts})",
                    iteration + 1,
                    step + 1,
                    self.def.steps.get(*step).map(describe).unwrap_or_default()
                ),
            ),
            End::Stopped { iteration, step } => (
                false,
                match step {
                    Some(s) => format!(
                        "stopped at iteration {}, step {} ({counts})",
                        iteration + 1,
                        s + 1
                    ),
                    None => format!("stopped before iteration {} ({counts})", iteration + 1),
                },
            ),
        };
        let mut d = LogDraft::system(LogDir::Info, LogOp::Macro)
            .address(self.address)
            .duration_ms(self.elapsed_ms())
            .message(format!("macro {:?} {what}", self.def.name));
        if !ok {
            d = d.ok(false);
            d.dir = LogDir::Error;
        }
        self.inner.log.log(d);
    }

    /// Run a backend operation as its own task (so stopping never drops it half-way) and wait
    /// for it or for cancellation, whichever comes first.
    async fn op<T, F, Fut>(&mut self, f: F) -> Result<T, StepErr>
    where
        T: Send + 'static,
        F: FnOnce(Arc<dyn CentralOps>, BtAddr) -> Fut,
        Fut: Future<Output = CoreResult<T>> + Send + 'static,
    {
        let mut handle = tokio::spawn(
            crate::packet_log::ORIGIN
                .scope(LogOrigin::Macro, f(self.inner.ops.clone(), self.address)),
        );
        tokio::select! {
            biased;
            _ = cancelled(&mut self.cancel) => Err(StepErr::Stopped),
            r = &mut handle => match r {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(e.into()),
                Err(e) => Err(StepErr::Failed(format!("internal: operation failed: {e}"))),
            },
        }
    }

    /// charUuid → handle via this run's service table. If the table is empty, fill it from the
    /// backend's known services for the connection, discovering over the air only when there
    /// are none. A UUID missing from the table fails (no automatic rediscovery).
    async fn resolve(&mut self, char_uuid: &str) -> Result<u16, StepErr> {
        if self.services.is_none() {
            let known = self
                .op(|ops, a| async move { ops.known_services(a).await })
                .await?;
            let s = match known {
                Some(s) => s,
                None => {
                    self.op(|ops, a| async move { ops.discover(a).await })
                        .await?
                }
            };
            self.services = Some(s);
        }
        self.services
            .iter()
            .flatten()
            .flat_map(|s| &s.characteristics)
            .find(|c| uuid_eq(&c.uuid, char_uuid))
            .map(|c| c.handle)
            .ok_or_else(|| {
                StepErr::Failed(format!(
                    "notFound: characteristic {char_uuid} not found on {} \
                     (a discover step refreshes the service table)",
                    self.address
                ))
            })
    }

    async fn exec(&mut self, step: &MacroStep) -> Result<Option<String>, StepErr> {
        match step {
            MacroStep::Connect => {
                self.services = None;
                self.op(|ops, a| async move { ops.connect(a).await })
                    .await?;
                Ok(None)
            }
            MacroStep::Disconnect => {
                self.services = None;
                self.op(|ops, a| async move { ops.disconnect(a).await })
                    .await?;
                Ok(None)
            }
            MacroStep::Discover => {
                let s = self
                    .op(|ops, a| async move { ops.discover(a).await })
                    .await?;
                let chars: usize = s.iter().map(|x| x.characteristics.len()).sum();
                let msg = format!("{} services, {chars} characteristics", s.len());
                self.services = Some(s);
                Ok(Some(msg))
            }
            MacroStep::Write {
                char_uuid,
                value,
                with_response,
            } => {
                let bytes = hex::decode(value)?;
                let handle = self.resolve(char_uuid).await?;
                let wr = *with_response;
                self.op(move |ops, a| async move { ops.write(a, handle, &bytes, wr).await })
                    .await?;
                Ok(None)
            }
            MacroStep::Read { char_uuid, expect } => {
                let pat = expect.as_deref().map(BytePattern::parse).transpose()?;
                let handle = self.resolve(char_uuid).await?;
                let v = self
                    .op(move |ops, a| async move { ops.read(a, handle).await })
                    .await?;
                let shown = hex::encode(&v);
                if let Some(p) = pat
                    && !p.matches(&v)
                {
                    return Err(StepErr::Failed(format!(
                        "value {} does not match expected {p}",
                        if shown.is_empty() { "(empty)" } else { &shown }
                    )));
                }
                Ok(Some(shown))
            }
            MacroStep::Subscribe { char_uuid, mode } => {
                let handle = self.resolve(char_uuid).await?;
                let mode = *mode;
                self.op(move |ops, a| async move { ops.subscribe(a, handle, mode).await })
                    .await?;
                Ok(None)
            }
            MacroStep::WaitNotify {
                char_uuid,
                r#match,
                timeout_ms,
            } => {
                let pat = r#match.as_deref().map(BytePattern::parse).transpose()?;
                let handle = self.resolve(char_uuid).await?;
                self.wait_notify(handle, char_uuid, pat, *timeout_ms).await
            }
            MacroStep::Delay { ms } => {
                let sleep = tokio::time::sleep(Duration::from_millis(*ms));
                tokio::select! {
                    biased;
                    _ = cancelled(&mut self.cancel) => Err(StepErr::Stopped),
                    _ = sleep => Ok(None),
                }
            }
            MacroStep::Comment { .. } => Ok(None),
        }
    }

    async fn wait_notify(
        &mut self,
        handle: u16,
        char_uuid: &str,
        pat: Option<BytePattern>,
        timeout_ms: u64,
    ) -> Result<Option<String>, StepErr> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let found = |q: &NotifyQueue| {
            q.take_match(handle, char_uuid, pat.as_ref())
                .map(|n| Some(hex::encode(&n.value)))
        };
        loop {
            if let Some(v) = found(&self.queue) {
                return Ok(v);
            }
            if self.queue.closed.load(Ordering::Relaxed) {
                return Err(StepErr::Failed("notification stream closed".to_owned()));
            }
            let queue = self.queue.clone();
            tokio::select! {
                biased;
                _ = cancelled(&mut self.cancel) => return Err(StepErr::Stopped),
                _ = queue.wake.notified() => {}
                _ = tokio::time::sleep_until(deadline) => {
                    if let Some(v) = found(&self.queue) {
                        return Ok(v);
                    }
                    let lag = self.queue.lagged.load(Ordering::Relaxed);
                    return Err(StepErr::Failed(format!(
                        "timeout: no {}notification on {char_uuid} within {timeout_ms} ms{}",
                        if pat.is_some() { "matching " } else { "" },
                        if lag > 0 {
                            format!(" ({lag} notifications were dropped: too many queued)")
                        } else {
                            String::new()
                        }
                    )));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::NotificationHub;
    use crate::events::CollectSink;
    use crate::types::{CharProperty, ErrorCode, GattCharacteristic};
    use std::sync::atomic::AtomicUsize;

    const SVC: &str = "0000fff0-0000-1000-8000-00805f9b34fb";
    const TX: &str = "0000fff1-0000-1000-8000-00805f9b34fb"; // handle 3
    const RX: &str = "0000fff2-0000-1000-8000-00805f9b34fb"; // handle 5
    const RX_H: u16 = 5;

    fn addr() -> BtAddr {
        BtAddr::parse("AA:BB:CC:DD:EE:FF").unwrap()
    }
    fn other_addr() -> BtAddr {
        BtAddr::parse("11:22:33:44:55:66").unwrap()
    }

    /// Mock central: records calls; a write publishes `respond(value)` as a notification on
    /// RX *synchronously* (before the write returns), like a fast device.
    type Responder = Box<dyn Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync>;

    struct MockOps {
        hub: NotificationHub,
        calls: Mutex<Vec<String>>,
        read_values: Mutex<VecDeque<Vec<u8>>>,
        respond: Responder,
        connect_delay: Duration,
        fail_connect: AtomicBool,
        /// What `known_services` returns (None = connection not discovered yet).
        known: Mutex<Option<Vec<GattService>>>,
        /// Answers consumed first (one per `known_services` call) before falling back to `known`.
        known_seq: Mutex<VecDeque<Option<Vec<GattService>>>>,
        known_calls: AtomicUsize,
    }

    impl MockOps {
        fn new() -> Arc<Self> {
            Self::with(|v| Some(v.to_vec()), Duration::ZERO)
        }
        fn with(
            respond: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
            connect_delay: Duration,
        ) -> Arc<Self> {
            Arc::new(Self {
                hub: NotificationHub::new(64),
                calls: Mutex::new(vec![]),
                read_values: Mutex::new(VecDeque::new()),
                respond: Box::new(respond),
                connect_delay,
                fail_connect: AtomicBool::new(false),
                known: Mutex::new(None),
                known_seq: Mutex::new(VecDeque::new()),
                known_calls: AtomicUsize::new(0),
            })
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().clone()
        }
        fn discover_calls(&self) -> usize {
            self.calls
                .lock()
                .iter()
                .filter(|c| *c == "discover")
                .count()
        }
        fn known_calls(&self) -> usize {
            self.known_calls.load(Ordering::Relaxed)
        }
        fn notify(&self, address: BtAddr, handle: u16, uuid: &str, value: &[u8]) {
            self.hub.publish(Notification {
                address,
                handle,
                char_uuid: uuid.into(),
                value: value.to_vec(),
                is_indication: false,
                ts_ms: 0.0,
            });
        }
    }

    fn services() -> Vec<GattService> {
        let ch = |uuid: &str, handle| GattCharacteristic {
            uuid: uuid.into(),
            handle,
            properties: vec![
                CharProperty::Write,
                CharProperty::Notify,
                CharProperty::Read,
            ],
            descriptors: vec![],
            user_description: None,
        };
        vec![GattService {
            uuid: SVC.into(),
            handle: 1,
            characteristics: vec![ch(TX, 3), ch(RX, RX_H)],
        }]
    }

    #[async_trait]
    impl CentralOps for MockOps {
        async fn connect(&self, a: BtAddr) -> CoreResult<()> {
            self.calls.lock().push(format!("connect {a}"));
            tokio::time::sleep(self.connect_delay).await;
            if self.fail_connect.load(Ordering::Relaxed) {
                return Err(CoreError::timeout("connect timed out"));
            }
            self.calls.lock().push("connected".into());
            Ok(())
        }
        async fn disconnect(&self, a: BtAddr) -> CoreResult<()> {
            self.calls.lock().push(format!("disconnect {a}"));
            Ok(())
        }
        async fn discover(&self, _a: BtAddr) -> CoreResult<Vec<GattService>> {
            self.calls.lock().push("discover".into());
            Ok(services())
        }
        async fn known_services(&self, _a: BtAddr) -> CoreResult<Option<Vec<GattService>>> {
            // Not recorded in `calls` (those list radio/backend operations); counted apart.
            self.known_calls.fetch_add(1, Ordering::Relaxed);
            if let Some(r) = self.known_seq.lock().pop_front() {
                return Ok(r);
            }
            Ok(self.known.lock().clone())
        }
        async fn read(&self, _a: BtAddr, handle: u16) -> CoreResult<Vec<u8>> {
            self.calls.lock().push(format!("read {handle}"));
            Ok(self.read_values.lock().pop_front().unwrap_or_default())
        }
        async fn write(&self, a: BtAddr, handle: u16, value: &[u8], wr: bool) -> CoreResult<()> {
            self.calls
                .lock()
                .push(format!("write {handle} {} {wr}", hex::encode(value)));
            if let Some(v) = (self.respond)(value) {
                self.notify(a, RX_H, RX, &v);
            }
            Ok(())
        }
        async fn subscribe(&self, _a: BtAddr, handle: u16, mode: SubscribeMode) -> CoreResult<()> {
            self.calls
                .lock()
                .push(format!("subscribe {handle} {mode:?}"));
            Ok(())
        }
        fn notifications(&self) -> broadcast::Receiver<Notification> {
            self.hub.subscribe()
        }
    }

    #[derive(Default)]
    struct VecLog(Mutex<Vec<LogDraft>>);
    impl PacketLog for VecLog {
        fn log(&self, e: LogDraft) {
            self.0.lock().push(e);
        }
    }

    struct Fixture {
        ops: Arc<MockOps>,
        sink: Arc<CollectSink>,
        log: Arc<VecLog>,
        engine: MacroEngine,
    }

    fn fixture(ops: Arc<MockOps>) -> Fixture {
        let sink = CollectSink::new();
        let log = Arc::new(VecLog::default());
        let engine = MacroEngine::new(ops.clone(), sink.clone(), log.clone());
        Fixture {
            ops,
            sink,
            log,
            engine,
        }
    }

    fn mdef(repeat: u32, stop_on_error: bool, steps: Vec<MacroStep>) -> MacroDef {
        MacroDef {
            id: "m1".into(),
            name: "Ping".into(),
            description: String::new(),
            repeat,
            stop_on_error,
            steps,
        }
    }

    fn write(v: &str) -> MacroStep {
        MacroStep::Write {
            char_uuid: TX.into(),
            value: v.into(),
            with_response: true,
        }
    }
    fn wait(m: Option<&str>, timeout_ms: u64) -> MacroStep {
        MacroStep::WaitNotify {
            char_uuid: RX.into(),
            r#match: m.map(Into::into),
            timeout_ms,
        }
    }
    fn read(expect: Option<&str>) -> MacroStep {
        MacroStep::Read {
            char_uuid: RX.into(),
            expect: expect.map(Into::into),
        }
    }

    fn progress(sink: &CollectSink) -> Vec<MacroProgress> {
        sink.take()
            .into_iter()
            .filter_map(|e| match e {
                CoreEvent::MacroProgress(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    async fn wait_done(engine: &MacroEngine) {
        for _ in 0..10_000 {
            if engine.active_runs().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("macro did not finish");
    }

    fn states(p: &[MacroProgress]) -> Vec<MacroRunState> {
        p.iter().map(|x| x.state).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn happy_path_with_repeat() {
        let f = fixture(MockOps::new());
        f.ops
            .read_values
            .lock()
            .extend([vec![0x01, 0x02], vec![0x01, 0x03]]);
        let def = mdef(
            2,
            true,
            vec![
                MacroStep::Connect,
                MacroStep::Subscribe {
                    char_uuid: "FFF2".into(),
                    mode: SubscribeMode::Notify,
                },
                write("a1 b2"),
                // The notification was published during the write, before this step.
                wait(Some("A1*"), 1000),
                read(Some("01??")),
                MacroStep::Delay { ms: 250 },
                MacroStep::Comment { text: "end".into() },
            ],
        );
        let id = f.engine.run(def, addr()).await.unwrap();
        assert!(id.starts_with("run-"));
        assert_eq!(f.engine.active_runs(), vec![id.clone()]);
        wait_done(&f.engine).await;

        // Per iteration: the first handle lookup auto-discovers (then cached); the connect
        // step of the next iteration invalidates the cache, so it discovers again.
        let iteration = [
            "connect AA:BB:CC:DD:EE:FF",
            "connected",
            "discover",
            "subscribe 5 Notify",
            "write 3 A1B2 true",
            "read 5",
        ];
        assert_eq!(f.ops.calls(), [iteration, iteration].concat());

        let p = progress(&f.sink);
        let per_iter = [MacroRunState::Running, MacroRunState::StepOk].repeat(7);
        let mut expected = per_iter.clone();
        expected.push(MacroRunState::IterationDone);
        expected.extend(per_iter);
        expected.push(MacroRunState::IterationDone);
        expected.push(MacroRunState::Done);
        assert_eq!(states(&p), expected);
        assert!(p.iter().all(|x| x.run_id == id && x.macro_id == "m1"));
        assert!(p.iter().all(|x| x.address == "AA:BB:CC:DD:EE:FF"));
        // stepOk messages carry values.
        assert_eq!(p[7].message.as_deref(), Some("A1B2")); // waitNotify
        assert_eq!(p[9].message.as_deref(), Some("0102")); // read
        assert_eq!(
            p[2].message.as_deref().unwrap(),
            "subscribe 0000fff2-0000-1000-8000-00805f9b34fb notify"
        );
        let last = p.last().unwrap();
        assert_eq!((last.passed_iterations, last.failed_iterations), (2, 0));
        assert_eq!((last.iteration, last.step_index), (1, None));
        assert!(last.elapsed_ms >= 500.0, "{}", last.elapsed_ms);
        let iter_done: Vec<_> = p
            .iter()
            .filter(|x| x.state == MacroRunState::IterationDone)
            .map(|x| {
                (
                    x.iteration,
                    x.step_index,
                    x.message.clone(),
                    x.passed_iterations,
                )
            })
            .collect();
        assert_eq!(
            iter_done,
            [
                (0, None, Some("pass".into()), 1),
                (1, None, Some("pass".into()), 2)
            ]
        );

        let logs = f.log.0.lock().clone();
        assert_eq!(logs.len(), 2);
        assert!(
            logs.iter()
                .all(|d| d.op == LogOp::Macro && d.role == crate::types::LogRole::System)
        );
        assert!(logs[0].message.as_deref().unwrap().contains("started"));
        let s = &logs[1];
        assert!(s.ok && s.dir == LogDir::Info);
        assert_eq!(s.address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert!(
            s.message
                .as_deref()
                .unwrap()
                .contains("done (2 passed, 0 failed of 2)"),
            "{:?}",
            s.message
        );
        assert!(s.duration_ms.unwrap() >= 500.0);
        // Finished run: stop → notFound.
        assert_eq!(
            f.engine.stop(&id).await.unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unknown_char_fails_with_stop_on_error() {
        let f = fixture(MockOps::new());
        let def = mdef(
            3,
            true,
            vec![
                MacroStep::Discover,
                MacroStep::Read {
                    char_uuid: "1234".into(),
                    expect: None,
                },
                MacroStep::Comment {
                    text: "never".into(),
                },
            ],
        );
        f.engine.run(def, addr()).await.unwrap();
        wait_done(&f.engine).await;
        let p = progress(&f.sink);
        assert_eq!(
            states(&p),
            [
                MacroRunState::Running,
                MacroRunState::StepOk,
                MacroRunState::Running,
                MacroRunState::StepFail,
                MacroRunState::Failed
            ]
        );
        assert_eq!(
            p[1].message.as_deref(),
            Some("1 services, 2 characteristics")
        );
        assert!(p[3].message.as_deref().unwrap().contains("not found"));
        let fin = p.last().unwrap();
        assert_eq!((fin.iteration, fin.step_index), (0, Some(1)));
        assert_eq!((fin.passed_iterations, fin.failed_iterations), (0, 1));
        assert!(fin.message.as_deref().unwrap().contains("00001234-0000"));
        let logs = f.log.0.lock();
        let s = logs.last().unwrap();
        assert!(!s.ok && s.dir == LogDir::Error);
        assert!(
            s.message
                .as_deref()
                .unwrap()
                .contains("failed at iteration 1, step 2"),
            "{:?}",
            s.message
        );
        // Discovered once (explicit step), not again for the failing lookup.
        assert_eq!(f.ops.calls(), ["discover"]);
    }

    /// Run `steps` once (stopOnError) to the end and return the progress events.
    async fn run_once(f: &Fixture, steps: Vec<MacroStep>) -> Vec<MacroProgress> {
        f.engine.run(mdef(1, true, steps), addr()).await.unwrap();
        wait_done(&f.engine).await;
        progress(&f.sink)
    }

    #[tokio::test(start_paused = true)]
    async fn known_services_are_used_without_discovery() {
        let f = fixture(MockOps::new());
        *f.ops.known.lock() = Some(services());
        // Three separate runs, like pressing Run repeatedly: none of them rediscovers.
        for _ in 0..3 {
            let p = run_once(&f, vec![write("01"), wait(None, 1000)]).await;
            assert_eq!(p.last().unwrap().state, MacroRunState::Done);
        }
        assert_eq!(f.ops.discover_calls(), 0);
        assert_eq!(
            f.ops.known_calls(),
            3,
            "asked once per run, cached within it"
        );
        assert_eq!(f.ops.calls(), ["write 3 01 true"; 3]);
        // Within one run the table is cached: repeat 4 asks the backend only once.
        let before = f.ops.known_calls();
        f.engine
            .run(mdef(4, true, vec![write("02")]), addr())
            .await
            .unwrap();
        wait_done(&f.engine).await;
        assert_eq!(f.ops.known_calls() - before, 1);
        assert_eq!(f.ops.discover_calls(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn discovers_when_backend_knows_no_services() {
        let f = fixture(MockOps::new()); // known = None
        let p = run_once(&f, vec![write("01"), write("02")]).await;
        assert_eq!(p.last().unwrap().state, MacroRunState::Done);
        assert_eq!(f.ops.known_calls(), 1);
        assert_eq!(
            f.ops.calls(),
            ["discover", "write 3 01 true", "write 3 02 true"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn explicit_discover_step_discovers_and_refreshes_cache() {
        let f = fixture(MockOps::new());
        // The backend's table lacks TX; the explicit discover step's result has it.
        let mut stale = services();
        stale[0].characteristics.retain(|c| c.uuid == RX);
        *f.ops.known.lock() = Some(stale);
        let p = run_once(&f, vec![MacroStep::Discover, write("01")]).await;
        assert_eq!(p.last().unwrap().state, MacroRunState::Done);
        assert_eq!(f.ops.calls(), ["discover", "write 3 01 true"]);
        assert_eq!(f.ops.known_calls(), 0, "the discover step filled the cache");
        // Even though the backend knows services, the explicit step still goes over the air.
        *f.ops.known.lock() = Some(services());
        run_once(&f, vec![MacroStep::Discover]).await;
        assert_eq!(f.ops.discover_calls(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn connect_and_disconnect_invalidate_cache() {
        // Backend knows services: every invalidation leads to a new known_services query.
        let f = fixture(MockOps::new());
        *f.ops.known.lock() = Some(services());
        let p = run_once(
            &f,
            vec![
                write("01"),
                MacroStep::Connect,
                write("02"),
                write("03"), // cached again, no query
                MacroStep::Disconnect,
                write("04"),
            ],
        )
        .await;
        assert_eq!(p.last().unwrap().state, MacroRunState::Done);
        assert_eq!(f.ops.known_calls(), 3);
        assert_eq!(f.ops.discover_calls(), 0);

        // Nothing known: after connect the next resolution discovers again.
        let f = fixture(MockOps::new());
        let p = run_once(
            &f,
            vec![write("01"), MacroStep::Connect, write("02"), write("03")],
        )
        .await;
        assert_eq!(p.last().unwrap().state, MacroRunState::Done);
        assert_eq!(f.ops.known_calls(), 2);
        assert_eq!(f.ops.discover_calls(), 2);

        // After connect the backend's answer is consulted again, not the stale run cache.
        let f = fixture(MockOps::new());
        *f.ops.known.lock() = Some(services());
        let mut after = services();
        after[0].characteristics.retain(|c| c.uuid == RX);
        // First query: full table; the query after the connect step: a table without TX.
        f.ops
            .known_seq
            .lock()
            .extend([Some(services()), Some(after)]);
        let p = run_once(&f, vec![write("01"), MacroStep::Connect, write("02")]).await;
        assert_eq!(f.ops.known_calls(), 2);
        assert_eq!(f.ops.discover_calls(), 0);
        let fail = p
            .iter()
            .find(|x| x.state == MacroRunState::StepFail)
            .unwrap();
        assert_eq!(fail.step_index, Some(2));
        assert!(fail.message.as_deref().unwrap().starts_with("notFound"));
    }

    #[tokio::test(start_paused = true)]
    async fn not_found_in_known_services_does_not_discover() {
        let f = fixture(MockOps::new());
        let mut partial = services();
        partial[0].characteristics.retain(|c| c.uuid == RX);
        *f.ops.known.lock() = Some(partial);
        let p = run_once(
            &f,
            vec![write("01"), MacroStep::Comment { text: "x".into() }],
        )
        .await;
        let fail = p
            .iter()
            .find(|x| x.state == MacroRunState::StepFail)
            .unwrap();
        let msg = fail.message.as_deref().unwrap();
        assert!(msg.starts_with("notFound: characteristic"), "{msg}");
        assert!(msg.contains(TX), "{msg}");
        assert!(msg.contains("discover step"), "{msg}");
        assert_eq!(p.last().unwrap().state, MacroRunState::Failed);
        assert_eq!(f.ops.discover_calls(), 0);
        assert!(f.ops.calls().is_empty(), "no write was attempted");
        assert_eq!(f.ops.known_calls(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn without_stop_on_error_failed_iteration_continues() {
        let f = fixture(MockOps::new());
        // Iteration 2 reads a value that does not match the expectation.
        f.ops
            .read_values
            .lock()
            .extend([vec![0x01], vec![0x02], vec![0x01]]);
        let def = mdef(
            3,
            false,
            vec![
                read(Some("01")),
                MacroStep::Comment {
                    text: "after".into(),
                },
            ],
        );
        f.engine.run(def, addr()).await.unwrap();
        wait_done(&f.engine).await;
        let p = progress(&f.sink);
        use MacroRunState::*;
        assert_eq!(
            states(&p),
            [
                Running,
                StepOk,
                Running,
                StepOk,
                IterationDone, // it 0
                Running,
                StepFail,
                IterationDone, // it 1: rest skipped
                Running,
                StepOk,
                Running,
                StepOk,
                IterationDone, // it 2
                Done
            ]
        );
        assert_eq!(
            p[6].message.as_deref(),
            Some("value 02 does not match expected 01")
        );
        assert_eq!(p[7].message.as_deref(), Some("fail"));
        let fin = p.last().unwrap();
        assert_eq!((fin.passed_iterations, fin.failed_iterations), (2, 1));
        let s = f.log.0.lock().last().unwrap().clone();
        assert!(!s.ok, "a failed iteration makes the summary ok:false");
        assert!(
            s.message
                .unwrap()
                .contains("done (2 passed, 1 failed of 3)")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn wait_notify_timeout() {
        // The device never answers.
        let f = fixture(MockOps::with(|_| None, Duration::ZERO));
        let def = mdef(1, true, vec![write("01"), wait(None, 5000)]);
        let t0 = Instant::now();
        f.engine.run(def, addr()).await.unwrap();
        wait_done(&f.engine).await;
        let waited = t0.elapsed();
        assert!(
            waited >= Duration::from_millis(5000) && waited < Duration::from_millis(5100),
            "{waited:?}"
        );
        let p = progress(&f.sink);
        let fail = p
            .iter()
            .find(|x| x.state == MacroRunState::StepFail)
            .unwrap();
        assert_eq!(fail.step_index, Some(1));
        assert!(fail.message.as_deref().unwrap().contains("within 5000 ms"));
        assert_eq!(p.last().unwrap().state, MacroRunState::Failed);
    }

    #[tokio::test(start_paused = true)]
    async fn wait_notify_queue_semantics() {
        let f = fixture(MockOps::with(|_| None, Duration::ZERO));
        let def = mdef(
            1,
            true,
            vec![
                MacroStep::Delay { ms: 100 },
                wait(Some("02*"), 0),
                wait(None, 0),
                MacroStep::WaitNotify {
                    char_uuid: TX.into(),
                    r#match: None,
                    timeout_ms: 0,
                },
                wait(None, 1000),
            ],
        );
        // Published before the run → not queued.
        f.ops.notify(addr(), RX_H, RX, &[0xEE]);
        f.engine.run(def, addr()).await.unwrap();
        // Right after macro_run returns, before any step ran.
        f.ops.notify(addr(), RX_H, RX, &[0x01]); // skipped by "02*" (consumed)
        f.ops.notify(addr(), 3, TX, &[0x10]); // other characteristic: stays queued
        f.ops.notify(other_addr(), RX_H, RX, &[0x02]); // other device: ignored
        f.ops.notify(addr(), RX_H, RX, &[0x02, 0xAA]); // matches "02*"
        f.ops.notify(addr(), RX_H, RX, &[0x03]); // consumed by the next wait
        let ops = f.ops.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            ops.notify(addr(), RX_H, RX, &[0x04]); // arrives while the last step waits
        });
        wait_done(&f.engine).await;
        let ok: Vec<_> = progress(&f.sink)
            .into_iter()
            .filter(|x| x.state == MacroRunState::StepOk)
            .map(|x| (x.step_index.unwrap(), x.message))
            .collect();
        assert_eq!(
            ok,
            [
                (0, None),
                (1, Some("02AA".to_string())),
                (2, Some("03".to_string())),
                (3, Some("10".to_string())),
                (4, Some("04".to_string())),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stop_wakes_delay_immediately() {
        let f = fixture(MockOps::new());
        let def = mdef(5, true, vec![MacroStep::Delay { ms: 3_600_000 }]);
        let id = f.engine.run(def, addr()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        let t0 = Instant::now();
        f.engine.stop(&id).await.unwrap();
        wait_done(&f.engine).await;
        assert!(t0.elapsed() < Duration::from_millis(50));
        let p = progress(&f.sink);
        let fin = p.last().unwrap();
        assert_eq!(fin.state, MacroRunState::Stopped);
        assert_eq!((fin.iteration, fin.step_index), (0, Some(0)));
        assert!(fin.elapsed_ms < 100.0);
        let s = f.log.0.lock().last().unwrap().clone();
        assert!(!s.ok);
        assert!(
            s.message
                .unwrap()
                .contains("stopped at iteration 1, step 1")
        );
        assert_eq!(
            f.engine.stop(&id).await.unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stop_wakes_wait_notify_and_slow_operation() {
        let f = fixture(MockOps::with(|_| None, Duration::from_secs(3600)));
        let id = f
            .engine
            .run(mdef(1, true, vec![MacroStep::Connect]), addr())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        f.engine.stop(&id).await.unwrap();
        wait_done(&f.engine).await;
        assert_eq!(
            progress(&f.sink).last().unwrap().state,
            MacroRunState::Stopped
        );
        // The detached connect keeps running in the background and completes.
        assert_eq!(f.ops.calls(), ["connect AA:BB:CC:DD:EE:FF"]);
        tokio::time::sleep(Duration::from_secs(3601)).await;
        assert_eq!(f.ops.calls().last().unwrap(), "connected");

        let id = f
            .engine
            .run(mdef(1, true, vec![wait(None, 60_000)]), addr())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let t0 = Instant::now();
        f.engine.stop(&id).await.unwrap();
        wait_done(&f.engine).await;
        assert!(t0.elapsed() < Duration::from_millis(50));
        let p = progress(&f.sink);
        assert_eq!(p.last().unwrap().state, MacroRunState::Stopped);
    }

    #[tokio::test(start_paused = true)]
    async fn busy_per_address_and_stop_all() {
        let f = fixture(MockOps::new());
        let long = || mdef(1, true, vec![MacroStep::Delay { ms: 10_000 }]);
        let a = f.engine.run(long(), addr()).await.unwrap();
        let e = f.engine.run(long(), addr()).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Busy);
        assert!(e.message.contains(&a));
        let b = f.engine.run(long(), other_addr()).await.unwrap();
        assert_ne!(a, b);
        let mut active = f.engine.active_runs();
        active.sort();
        let mut want = vec![a, b];
        want.sort();
        assert_eq!(active, want);
        f.engine.stop_all().await;
        assert!(f.engine.active_runs().is_empty());
        let stopped = progress(&f.sink)
            .iter()
            .filter(|p| p.state == MacroRunState::Stopped)
            .count();
        assert_eq!(stopped, 2);
        // The address is free again.
        f.engine.run(long(), addr()).await.unwrap();
        assert_eq!(
            f.engine.stop("run-999").await.unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[tokio::test(start_paused = true)]
    async fn operation_error_is_step_failure() {
        let f = fixture(MockOps::new());
        f.ops.fail_connect.store(true, Ordering::Relaxed);
        f.engine
            .run(mdef(2, false, vec![MacroStep::Connect]), addr())
            .await
            .unwrap();
        wait_done(&f.engine).await;
        let p = progress(&f.sink);
        let fails: Vec<_> = p
            .iter()
            .filter(|x| x.state == MacroRunState::StepFail)
            .map(|x| x.message.clone().unwrap())
            .collect();
        assert_eq!(fails, ["timeout: connect timed out"; 2]);
        let fin = p.last().unwrap();
        assert_eq!(fin.state, MacroRunState::Done);
        assert_eq!((fin.passed_iterations, fin.failed_iterations), (0, 2));
    }

    #[tokio::test]
    async fn run_validates_definition() {
        let f = fixture(MockOps::new());
        let bad = |steps: Vec<MacroStep>, repeat: u32| mdef(repeat, true, steps);
        for (def, needle) in [
            (bad(vec![MacroStep::Connect], 0), "repeat"),
            (bad(vec![], 1), "no steps"),
            (bad(vec![write("0")], 1), "step 1"),
            (
                bad(
                    vec![
                        MacroStep::Connect,
                        MacroStep::Read {
                            char_uuid: "nope".into(),
                            expect: None,
                        },
                    ],
                    1,
                ),
                "step 2",
            ),
            (bad(vec![read(Some("0?"))], 1), "invalid pattern"),
            (bad(vec![wait(Some("*0"), 10)], 1), "invalid pattern"),
            (bad(vec![wait(None, MAX_WAIT_MS + 1)], 1), "timeout"),
            (bad(vec![MacroStep::Delay { ms: u64::MAX }], 1), "delay"),
        ] {
            let e = f.engine.run(def, addr()).await.unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidArgument, "{needle}");
            assert!(e.message.contains(needle), "{} !~ {needle}", e.message);
        }
        let mut d = mdef(1, true, vec![]);
        d.id = "  ".into();
        assert!(validate(&mut d).is_err());
        assert!(f.engine.active_runs().is_empty());
    }

    #[test]
    fn validate_normalizes() {
        let mut d = mdef(
            1,
            false,
            vec![
                MacroStep::Write {
                    char_uuid: "FFF1".into(),
                    value: "0a 0b".into(),
                    with_response: false,
                },
                MacroStep::Read {
                    char_uuid: "{0000FFF2-0000-1000-8000-00805F9B34FB}".into(),
                    expect: Some(" ".into()),
                },
                MacroStep::WaitNotify {
                    char_uuid: "fff2".into(),
                    r#match: Some("0a ?? *".into()),
                    timeout_ms: 0,
                },
            ],
        );
        d.id = " m ".into();
        validate(&mut d).unwrap();
        assert_eq!(d.id, "m");
        assert_eq!(
            d.steps,
            vec![
                MacroStep::Write {
                    char_uuid: TX.into(),
                    value: "0A0B".into(),
                    with_response: false,
                },
                MacroStep::Read {
                    char_uuid: RX.into(),
                    expect: None,
                },
                MacroStep::WaitNotify {
                    char_uuid: RX.into(),
                    r#match: Some("0A??*".into()),
                    timeout_ms: 0,
                },
            ]
        );
        assert_eq!(
            describe(&d.steps[0]),
            "write 0000fff1-0000-1000-8000-00805f9b34fb = 0A0B (no response)"
        );
    }
}
