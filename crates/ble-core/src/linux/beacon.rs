//! Beacon advertising over BlueZ (ARCHITECTURE §3.5), with the log semantics of `win/beacon.rs`: a
//! `broadcast` `LEAdvertisement1` with one Manufacturer Data entry, independent of the GATT
//! server. Starting while a beacon runs replaces it (silently, as on Windows). BlueZ sends
//! non-connectable advertising from a non-resolvable random address, which is logged. If the
//! advertisement ends by itself (adapter gone, bluetoothd stopped, BlueZ released it), a failed
//! `peripheral/info/advStart` "beacon aborted" entry is written (WinRT's aborted status); the
//! session stays until `beacon_stop`.

use std::sync::Arc;
use std::sync::Weak;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use tokio::time::Instant;

use crate::backend::BackendContext;
use crate::error::{CoreError, CoreResult};
use crate::packet_log::LogDraft;
use crate::peripheral_logic::check_beacon_data;
use crate::types::{LogDir, LogOp};

use super::advert::{self, AdvNotes, AdvSpec, Advertisement};
use super::bus::{Bus, LinkObserver, LinkSignal};
use super::server;

/// Beacon-area state. The tokio mutex serializes start/stop.
pub(crate) struct BeaconArea {
    sh: Arc<BeaconShared>,
    inner: tokio::sync::Mutex<Option<BeaconSession>>,
}

struct BeaconSession {
    adv: Advertisement,
}

struct BeaconShared {
    ctx: BackendContext,
    bus: Arc<Bus>,
    notes: Arc<AdvNotes>,
    next_epoch: AtomicU64,
    /// The running beacon: (epoch, adapter path, aborted).
    current: Mutex<Option<(u64, String, bool)>>,
}

impl BeaconShared {
    /// The running beacon `epoch` (any if `None`) on `adapter` (any if `None`) ended by itself.
    fn aborted(&self, epoch: Option<u64>, adapter: Option<&str>, reason: &str) {
        let hit = {
            let mut c = self.current.lock();
            match c.as_mut() {
                Some((e, a, aborted))
                    if !*aborted
                        && epoch.is_none_or(|x| x == *e)
                        && adapter.is_none_or(|x| x == a) =>
                {
                    *aborted = true;
                    true
                }
                _ => false,
            }
        };
        if hit {
            self.ctx
                .log
                .log(LogDraft::peripheral(LogDir::Info, LogOp::AdvStart).failed(
                    &CoreError::adapter_unavailable(format!("beacon aborted ({reason})")),
                ));
        }
    }
}

impl LinkObserver for BeaconShared {
    fn on_link(&self, signal: LinkSignal) {
        if let LinkSignal::AdapterGone { adapter, reason } = signal {
            self.aborted(None, adapter.as_deref(), &reason);
        }
    }
}

impl BeaconArea {
    pub(crate) fn new(ctx: &BackendContext, bus: Arc<Bus>, notes: Arc<AdvNotes>) -> Self {
        let sh = Arc::new(BeaconShared {
            ctx: ctx.clone(),
            bus: bus.clone(),
            notes,
            next_epoch: AtomicU64::new(1),
            current: Mutex::new(None),
        });
        let weak: Weak<dyn LinkObserver> = Arc::downgrade(&sh) as Weak<dyn LinkObserver>;
        bus.add_link_observer(weak);
        Self {
            sh,
            inner: tokio::sync::Mutex::new(None),
        }
    }

    pub(crate) async fn start(&self, company_id: u16, data: &[u8]) -> CoreResult<()> {
        let mut guard = self.inner.lock().await;
        if let Some(old) = guard.take() {
            *self.sh.current.lock() = None;
            old.adv.unregister(self.sh.bus.generation()).await;
        }
        let log = &self.sh.ctx.log;
        log.log(
            LogDraft::peripheral(LogDir::Tx, LogOp::AdvStart)
                .value_bytes(data)
                .message(format!("beacon, company 0x{company_id:04X}")),
        );
        let t0 = Instant::now();
        let r = self.start_steps(company_id, data).await;
        let done = LogDraft::peripheral(LogDir::Info, LogOp::AdvStart)
            .value_bytes(data)
            .duration(t0.elapsed());
        match r {
            Ok(session) => {
                *guard = Some(session);
                log.log(done.message("beacon started"));
                Ok(())
            }
            Err(e) => {
                *self.sh.current.lock() = None;
                log.log(done.failed(&e));
                Err(e)
            }
        }
    }

    async fn start_steps(&self, company_id: u16, data: &[u8]) -> CoreResult<BeaconSession> {
        let sh = &self.sh;
        check_beacon_data(data)?;
        let (target, caps) = sh.bus.advertising_target()?;
        let epoch = sh.next_epoch.fetch_add(1, Ordering::Relaxed);
        let generation = sh.bus.generation();
        let spec = AdvSpec {
            connectable: false,
            discoverable: false,
            service_uuids: Vec::new(),
            local_name: None,
            manufacturer: Some((company_id, data.to_vec())),
            interval: sh.notes.interval(caps, sh.ctx.log.as_ref()),
        };
        *sh.current.lock() = Some((epoch, target.path.clone(), false));
        let weak = Arc::downgrade(sh);
        let on_release = Box::new(move || {
            if let Some(sh) = weak.upgrade() {
                sh.aborted(Some(epoch), None, "BlueZ released the advertisement");
            }
        });
        let adv = Advertisement::register(
            &target,
            generation,
            format!("{}/beacon{epoch}", server::ROOT),
            advert::adv_props(&spec),
            on_release,
        )
        .await?;
        sh.ctx.log.log(
            LogDraft::peripheral(LogDir::Info, LogOp::AdvStart)
                .message(advert::RANDOM_ADDRESS_NOTE),
        );
        Ok(BeaconSession { adv })
    }

    pub(crate) async fn stop(&self) -> CoreResult<()> {
        let Some(session) = self.inner.lock().await.take() else {
            return Ok(());
        };
        *self.sh.current.lock() = None;
        session.adv.unregister(self.sh.bus.generation()).await;
        self.sh
            .ctx
            .log
            .log(LogDraft::peripheral(LogDir::Tx, LogOp::AdvStop).message("beacon stopped"));
        Ok(())
    }
}
