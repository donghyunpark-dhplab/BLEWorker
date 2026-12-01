//! Screen ↔ `BleCore` (docs/ARCHITECTURE.md §10).
//!
//! - A tokio multi-thread runtime owns all core work; [`BleCore`] is built inside it.
//! - Events: [`UiSink`] forwards every [`CoreEvent`] into an unbounded channel and requests a
//!   repaint (never blocks; called from arbitrary threads) after the delay the UI set for that
//!   kind of event ([`crate::repaint`]). The app drains the channel at the start of each frame
//!   ([`Bridge::drain_events`]), whatever the delay.
//! - Commands: [`Bridge::call`] spawns the async call on the runtime and returns a [`Pending`]
//!   the UI polls once per frame; completion requests a repaint. The UI thread never blocks on
//!   a command.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use ble_core::events::{CoreEvent, EventSink};
use ble_core::{BleCore, CoreError, CoreResult};
use eframe::egui;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::repaint::{self, Delays, EventKind};

/// Which BLE backend to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// `BleCore::new`: WinRT on Windows, `NullBackend` elsewhere.
    Platform,
    /// Fake devices (`ble_core::sim`, feature `sim`). `stress` = extra load-test devices
    /// (`--sim-stress <N>`); `None` = plain `--sim`.
    #[cfg(feature = "sim")]
    Sim { stress: Option<u32> },
    /// `--sim-no-peripheral`: the simulator on an adapter without the peripheral role
    /// (`SimOptions::no_peripheral`).
    #[cfg(feature = "sim")]
    SimNoPeripheral { stress: Option<u32> },
    /// Always-unavailable backend (tests).
    #[cfg(test)]
    Null,
}

/// Forwards core events to the UI thread.
struct UiSink {
    tx: mpsc::Sender<CoreEvent>,
    ctx: egui::Context,
    delays: Arc<Delays>,
}

impl EventSink for UiSink {
    fn emit(&self, ev: CoreEvent) {
        // Fails only after the app (receiver) is gone, i.e. during shutdown.
        let kind = EventKind::of(&ev);
        if self.tx.send(ev).is_ok() {
            repaint::request(&self.ctx, &self.delays, kind);
        }
    }
}

/// Result of a command that may still be running. Poll it once per frame.
#[must_use = "a Pending does nothing unless polled"]
pub struct Pending<T> {
    rx: Option<oneshot::Receiver<CoreResult<T>>>,
}

impl<T> Pending<T> {
    fn new(rx: oneshot::Receiver<CoreResult<T>>) -> Self {
        Pending { rx: Some(rx) }
    }

    /// `Some(result)` exactly once when the command has finished, `None` before and after.
    pub fn poll(&mut self) -> Option<CoreResult<T>> {
        let rx = self.rx.as_mut()?;
        let out = match rx.try_recv() {
            Ok(r) => r,
            Err(oneshot::error::TryRecvError::Empty) => return None,
            // The task ended without sending: it panicked (logged by the panic hook) or the
            // runtime is shutting down.
            Err(oneshot::error::TryRecvError::Closed) => {
                Err(CoreError::internal("command task ended without a result"))
            }
        };
        self.rx = None;
        Some(out)
    }
}

/// Polls an optional in-flight command; clears the slot when it finishes.
pub fn poll_slot<T>(slot: &mut Option<Pending<T>>) -> Option<CoreResult<T>> {
    let out = slot.as_mut()?.poll();
    if out.is_some() {
        *slot = None;
    }
    out
}

pub struct Bridge {
    rt: Option<Runtime>,
    core: Arc<BleCore>,
    events: mpsc::Receiver<CoreEvent>,
    ctx: egui::Context,
    delays: Arc<Delays>,
}

impl Bridge {
    /// Starts the runtime and the core. `ctx` is the context eframe will use (repaint target).
    pub fn start(data_dir: PathBuf, ctx: egui::Context, backend: Backend) -> std::io::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("ble-core")
            .build()?;
        let (tx, events) = mpsc::channel();
        let delays = Arc::new(Delays::default());
        let sink: Arc<dyn EventSink> = Arc::new(UiSink {
            tx,
            ctx: ctx.clone(),
            delays: delays.clone(),
        });
        // BleCore spawns background tasks, so it must be built inside the runtime.
        let core = {
            let _guard = rt.enter();
            match backend {
                Backend::Platform => BleCore::new(data_dir, sink),
                #[cfg(feature = "sim")]
                Backend::Sim { stress } => BleCore::with_backend(data_dir, sink, move |ctx| {
                    Arc::new(match stress {
                        None => ble_core::sim::SimBackend::new(ctx),
                        Some(n) => ble_core::sim::SimBackend::with_options(
                            ctx,
                            ble_core::sim::SimOptions {
                                seed: None,
                                stress_devices: n,
                                no_peripheral: false,
                            },
                        ),
                    })
                }),
                #[cfg(feature = "sim")]
                Backend::SimNoPeripheral { stress } => {
                    BleCore::with_backend(data_dir, sink, move |ctx| {
                        Arc::new(ble_core::sim::SimBackend::with_options(
                            ctx,
                            ble_core::sim::SimOptions {
                                seed: None,
                                stress_devices: stress.unwrap_or(0),
                                no_peripheral: true,
                            },
                        ))
                    })
                }
                #[cfg(test)]
                Backend::Null => BleCore::with_backend(data_dir, sink, |ctx| {
                    Arc::new(ble_core::NullBackend::new(ctx))
                }),
            }
        };
        Ok(Bridge {
            rt: Some(rt),
            core,
            events,
            ctx,
            delays,
        })
    }

    /// Per-event-kind repaint delays; the app updates them at the end of every frame.
    pub fn repaint_delays(&self) -> &Delays {
        &self.delays
    }

    pub fn backend_name(&self) -> &'static str {
        self.core.backend().name()
    }

    /// Events received since the last call (non-blocking).
    pub fn drain_events(&self) -> mpsc::TryIter<'_, CoreEvent> {
        self.events.try_iter()
    }

    /// Runs `f(core)` on the runtime. The returned [`Pending`] resolves once it finishes.
    ///
    /// ```ignore
    /// let p = bridge.call(|c| async move { c.scan_start(opts).await });
    /// ```
    pub fn call<T, F, Fut>(&self, f: F) -> Pending<T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<BleCore>) -> Fut,
        Fut: Future<Output = CoreResult<T>> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let ctx = self.ctx.clone();
        let fut = f(self.core.clone());
        match &self.rt {
            Some(rt) => {
                rt.spawn(async move {
                    let r = fut.await;
                    // The receiver may be gone (screen closed); nothing to report then.
                    let _ = tx.send(r);
                    ctx.request_repaint();
                });
            }
            None => {
                let _ = tx.send(Err(CoreError::internal("runtime already shut down")));
            }
        }
        Pending::new(rx)
    }

    /// Runs blocking work (small file writes) on the runtime's blocking pool, fire-and-forget.
    pub fn spawn_blocking(&self, f: impl FnOnce() + Send + 'static) {
        match &self.rt {
            Some(rt) => {
                rt.spawn_blocking(f);
            }
            None => f(),
        }
    }

    /// Best-effort cleanup at exit (stop scan/macros, flush the log), bounded by `timeout`.
    /// Blocks the calling thread — only for `on_exit`.
    pub fn shutdown(&mut self, timeout: Duration) {
        let Some(rt) = self.rt.take() else { return };
        let core = self.core.clone();
        let done = rt.block_on(async move { tokio::time::timeout(timeout, core.shutdown()).await });
        if done.is_err() {
            tracing::warn!("core shutdown timed out after {timeout:?}");
        }
        rt.shutdown_timeout(Duration::from_millis(500));
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_millis(500));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::{ErrorCode, ScanOptions};
    use std::time::Instant;

    #[test]
    fn pending_yields_once() {
        let (tx, rx) = oneshot::channel::<CoreResult<u32>>();
        let mut p = Pending::new(rx);
        assert!(p.poll().is_none());
        tx.send(Ok(7)).expect("send");
        assert_eq!(p.poll(), Some(Ok(7)));
        assert_eq!(p.poll(), None, "yields only once");

        let (tx, rx) = oneshot::channel::<CoreResult<u32>>();
        let mut slot = Some(Pending::new(rx));
        drop(tx);
        let r = poll_slot(&mut slot).expect("closed → result");
        assert_eq!(r.map_err(|e| e.code), Err(ErrorCode::Internal));
        assert!(slot.is_none());
        assert!(poll_slot::<u32>(&mut None).is_none());
    }

    fn wait<T>(p: &mut Pending<T>) -> CoreResult<T> {
        let t0 = Instant::now();
        loop {
            if let Some(r) = p.poll() {
                return r;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "command did not finish"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn commands_run_on_the_runtime() {
        let dir = std::env::temp_dir().join(format!("app-egui-bridge-test-{}", std::process::id()));
        let ctx = egui::Context::default();
        let mut bridge = Bridge::start(dir.clone(), ctx, Backend::Null).expect("start");
        assert_eq!(bridge.backend_name(), "null");

        let info = wait(&mut bridge.call(|c| async move { c.adapter_info().await })).expect("info");
        assert!(!info.available);
        let err = wait(&mut bridge.call(|c| async move {
            c.scan_start(ScanOptions {
                active: true,
                extended: false,
            })
            .await
        }))
        .expect_err("null backend cannot scan");
        assert_eq!(err.code, ErrorCode::AdapterUnavailable);

        // A note produces a log entry → `log:batch` arrives through the sink.
        wait(&mut bridge.call(|c| async move { c.log_note("hello".into()).await })).expect("note");
        let t0 = Instant::now();
        let mut got = Vec::new();
        while got.is_empty() && t0.elapsed() < Duration::from_secs(5) {
            got.extend(bridge.drain_events());
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            got.iter()
                .any(|e| matches!(e, CoreEvent::LogBatch(v) if !v.is_empty())),
            "expected a log batch, got {got:?}"
        );

        bridge.shutdown(Duration::from_secs(2));
        let late = wait(&mut bridge.call(|c| async move { c.adapter_info().await }));
        assert!(
            late.is_err(),
            "calls after shutdown fail instead of hanging"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
