//! Beacon advertising (ARCHITECTURE §3.5).
//!
//! `BluetoothLEAdvertisementPublisher` with one `BluetoothLEManufacturerData` section.
//! Independent of the GATT server. Status changes after the start (e.g. aborted because the
//! radio went off) are written to the packet log.

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementPublisher, BluetoothLEAdvertisementPublisherStatus,
    BluetoothLEAdvertisementPublisherStatusChangedEventArgs, BluetoothLEManufacturerData,
};
use windows::Foundation::TypedEventHandler;

use crate::backend::BackendContext;
use crate::error::{CoreError, CoreResult};
use crate::packet_log::LogDraft;
use crate::peripheral_logic::check_beacon_data;
use crate::types::{LogDir, LogOp};

use super::WinBackend;
use super::adapter::{require_adapter, require_radio_on};
use super::util::{EventToken, bluetooth_error, vec_to_buffer};

/// How long `beacon_start` waits for the publisher to report started/aborted.
const START_SETTLE: Duration = Duration::from_millis(1000);

/// Beacon-area state. The tokio mutex serializes start/stop.
pub(crate) struct BeaconArea {
    inner: tokio::sync::Mutex<Option<BeaconSession>>,
}

struct BeaconSession {
    publisher: BluetoothLEAdvertisementPublisher,
    _status: EventToken,
}

impl BeaconArea {
    pub(crate) fn new(_ctx: &BackendContext) -> Self {
        Self {
            inner: tokio::sync::Mutex::new(None),
        }
    }
}

impl Drop for BeaconArea {
    fn drop(&mut self) {
        if let Some(s) = self.inner.get_mut().take() {
            stop_session(s);
        }
    }
}

fn publisher_status_name(s: BluetoothLEAdvertisementPublisherStatus) -> &'static str {
    match s.0 {
        0 => "created",
        1 => "waiting",
        2 => "started",
        3 => "stopping",
        4 => "stopped",
        5 => "aborted",
        _ => "unknown",
    }
}

fn stop_session(s: BeaconSession) {
    if let Err(e) = s.publisher.Stop() {
        tracing::debug!(error = %e, "publisher.Stop failed");
    }
}

impl WinBackend {
    pub(crate) async fn beacon_start_impl(&self, company_id: u16, data: &[u8]) -> CoreResult<()> {
        let mut guard = self.beacon.inner.lock().await;
        if let Some(old) = guard.take() {
            stop_session(old);
        }
        self.ctx.log.log(
            LogDraft::peripheral(LogDir::Tx, LogOp::AdvStart)
                .value_bytes(data)
                .message(format!("beacon, company 0x{company_id:04X}")),
        );
        let t0 = Instant::now();
        let r = self.beacon_start_steps(company_id, data).await;
        let done = LogDraft::peripheral(LogDir::Info, LogOp::AdvStart)
            .value_bytes(data)
            .duration(t0.elapsed());
        match r {
            Ok((session, status)) => {
                *guard = Some(session);
                self.ctx.log.log(done.message(format!("beacon {status}")));
                Ok(())
            }
            Err(e) => {
                self.ctx.log.log(done.failed(&e));
                Err(e)
            }
        }
    }

    async fn beacon_start_steps(
        &self,
        company_id: u16,
        data: &[u8],
    ) -> CoreResult<(BeaconSession, &'static str)> {
        check_beacon_data(data)?;
        let adapter = require_adapter().await?;
        require_radio_on(&adapter).await?;

        let publisher = BluetoothLEAdvertisementPublisher::new()?;
        let md = BluetoothLEManufacturerData::Create(company_id, &vec_to_buffer(data)?)?;
        publisher.Advertisement()?.ManufacturerData()?.Append(&md)?;

        // Last error reported by the status handler (for a clear start failure).
        let last_error = Arc::new(Mutex::new(0i32));
        let le = last_error.clone();
        let log = self.ctx.log.clone();
        let tok = publisher.StatusChanged(&TypedEventHandler::<
            BluetoothLEAdvertisementPublisher,
            BluetoothLEAdvertisementPublisherStatusChangedEventArgs,
        >::new(move |_, args| {
            let Some(args) = args.as_ref() else {
                return Ok(());
            };
            let status = args.Status()?;
            let err = args.Error().map(|e| e.0).unwrap_or(0);
            if err != 0 {
                *le.lock() = err;
            }
            if status == BluetoothLEAdvertisementPublisherStatus::Aborted || err != 0 {
                let what = format!("beacon {}", publisher_status_name(status));
                let d = LogDraft::peripheral(LogDir::Info, LogOp::AdvStart);
                log.log(match bluetooth_error(err, &what) {
                    Some(e) => d.failed(&e),
                    None => d.ok(false).message(what),
                });
            }
            Ok(())
        }))?;
        let p = publisher.clone();
        let session = BeaconSession {
            publisher: publisher.clone(),
            _status: EventToken::new("Publisher.StatusChanged", move || {
                p.RemoveStatusChanged(tok)
            }),
        };

        if let Err(e) = publisher.Start() {
            stop_session(session);
            return Err(CoreError::from(e).context("starting the beacon"));
        }
        let deadline = Instant::now() + START_SETTLE;
        let status = loop {
            let s = publisher.Status()?;
            let done = s == BluetoothLEAdvertisementPublisherStatus::Started
                || s == BluetoothLEAdvertisementPublisherStatus::Aborted
                || s == BluetoothLEAdvertisementPublisherStatus::Stopped;
            if done || Instant::now() >= deadline {
                break s;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        if status == BluetoothLEAdvertisementPublisherStatus::Aborted
            || status == BluetoothLEAdvertisementPublisherStatus::Stopped
        {
            stop_session(session);
            let err = *last_error.lock();
            return Err(bluetooth_error(err, "beacon aborted")
                .unwrap_or_else(|| CoreError::internal("beacon aborted by the system")));
        }
        Ok((session, publisher_status_name(status)))
    }

    pub(crate) async fn beacon_stop_impl(&self) -> CoreResult<()> {
        let Some(session) = self.beacon.inner.lock().await.take() else {
            return Ok(());
        };
        stop_session(session);
        self.ctx
            .log
            .log(LogDraft::peripheral(LogDir::Tx, LogOp::AdvStop).message("beacon stopped"));
        Ok(())
    }
}
