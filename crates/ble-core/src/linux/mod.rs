//! BlueZ backend (Linux; docs/ARCHITECTURE.md §12, decisions in §12.1). Talks to bluetoothd over the system
//! D-Bus with `zbus` (pure Rust on tokio; no libdbus, no root, no raw HCI sockets).
//!
//! Covers the adapter and scan, the central role, and the peripheral role (GATT server, beacon,
//! one pairing agent).
//!
//! Layout:
//! - `bus`: the connection, the router task (signals → mirror → events/reports/link signals),
//!   adapter choice.
//! - `scan`: scan sessions (`SetDiscoveryFilter` + `StartDiscovery`), batching, stops.
//! - `central`: connections, GATT operations, link loss, pairing; `notify` (notification
//!   sockets / `StartNotify` fallback).
//! - `peripheral`: the GATT server (our exported application, requests, notifications);
//!   `beacon`; `advert` (our `LEAdvertisement1` objects); `server` (serving our D-Bus objects
//!   by hand); `agent` (our one `org.bluez.Agent1`: `central_pair`, and the default agent
//!   while the peripheral runs).
//! - Pure, bus-free logic with unit tests: `props` (variant accessors), `adv` (Device1 →
//!   `AdvReport`), `adapter` (choice, `AdapterInfo`), `error_map` (D-Bus errors → contract),
//!   `gatt` (GATT objects → tree and handles, GATT errors).
//!
//! Events, their order, packet-log entries and error codes follow `win/` (and `sim/`).

mod adapter;
mod adv;
mod advert;
mod agent;
mod beacon;
mod bus;
mod central;
mod error_map;
mod gatt;
mod notify;
mod peripheral;
mod props;
mod scan;
mod server;

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::addr::BtAddr;
use crate::backend::{BackendContext, BleBackend, Notification, NotificationHub};
use crate::error::CoreResult;
use crate::types::{
    AdapterInfo, ConnectOptions, ConnectionInfo, GattService, PeripheralProfile, PeripheralState,
    ScanOptions, SubscribeMode,
};

/// Construction options of [`LinuxBackend`] (the environment gives the defaults).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxOptions {
    /// Adapter to use (`hci1` or `/org/bluez/hci1`); `None` = automatic choice
    /// (`BLEWORKER_ADAPTER`).
    pub adapter: Option<String>,
    /// Become the default pairing agent while the GATT server runs. **Off by default and in
    /// [`LinuxOptions::from_env`]** (docs/ARCHITECTURE.md §12.1): incoming pairing stays with
    /// the desktop's agent. Even when on, our agent rejects every request that is not part of
    /// a `central_pair` it started; the path exists for a later UI confirmation.
    pub default_agent: bool,
}

impl LinuxOptions {
    /// From `BLEWORKER_ADAPTER`; `default_agent` off.
    pub fn from_env() -> Self {
        Self {
            adapter: std::env::var(adapter::ADAPTER_ENV).ok(),
            default_agent: false,
        }
    }
}

/// The BlueZ implementation of [`BleBackend`].
pub struct LinuxBackend {
    bus: Arc<bus::Bus>,
    /// The router task (started on construction, or on first use if constructed outside a
    /// tokio runtime). Aborted on drop.
    router: Mutex<Option<JoinHandle<()>>>,
    scan: scan::ScanArea,
    central: central::CentralArea,
    peripheral: peripheral::PeripheralArea,
    beacon: beacon::BeaconArea,
    agent: Arc<agent::AgentService>,
    hub: NotificationHub,
}

impl LinuxBackend {
    /// Like `NullBackend::new`. Should be called inside a tokio runtime context (the router
    /// task is spawned here; otherwise on the first call). Never fails: a missing bus,
    /// bluetoothd or adapter is reported as `available:false`.
    pub fn new(ctx: BackendContext) -> Self {
        Self::with_options(ctx, LinuxOptions::from_env())
    }

    /// Like [`LinuxBackend::new`] with explicit options.
    pub fn with_options(ctx: BackendContext, options: LinuxOptions) -> Self {
        let wanted = adapter::wanted_path(options.adapter.as_deref());
        if let Some(w) = &wanted {
            tracing::info!(adapter = adapter::adapter_name(w), "adapter chosen");
        }
        if options.default_agent {
            tracing::info!("becoming the default pairing agent while the GATT server runs");
        }
        let bus = Arc::new(bus::Bus::new(ctx.events.clone(), wanted));
        let hub = NotificationHub::default();
        let agent = Arc::new(agent::AgentService::new(bus.clone(), ctx.log.clone()));
        let notes = Arc::new(advert::AdvNotes::default());
        let backend = Self {
            scan: scan::ScanArea::new(&ctx, bus.clone()),
            central: central::CentralArea::new(&ctx, bus.clone(), hub.clone(), agent.clone()),
            peripheral: peripheral::PeripheralArea::new(
                &ctx,
                bus.clone(),
                agent.clone(),
                notes.clone(),
                options.default_agent,
            ),
            beacon: beacon::BeaconArea::new(&ctx, bus.clone(), notes),
            agent,
            bus,
            router: Mutex::new(None),
            hub,
        };
        backend.ensure_router();
        backend
    }

    fn ensure_router(&self) {
        let mut r = self.router.lock();
        if r.is_some() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            tracing::debug!("BlueZ router deferred: no tokio runtime yet");
            return;
        };
        *r = Some(rt.spawn(self.bus.clone().run()));
    }
}

impl Drop for LinuxBackend {
    fn drop(&mut self) {
        if let Some(t) = self.router.lock().take() {
            t.abort();
        }
    }
}

#[async_trait]
impl BleBackend for LinuxBackend {
    fn name(&self) -> &'static str {
        "bluez"
    }

    async fn adapter_info(&self) -> CoreResult<AdapterInfo> {
        self.ensure_router();
        self.bus.wait_synced().await;
        Ok(self.bus.adapter_info())
    }

    async fn scan_start(&self, options: ScanOptions) -> CoreResult<()> {
        self.ensure_router();
        self.scan.start(options).await
    }
    async fn scan_stop(&self) -> CoreResult<()> {
        self.scan.stop().await
    }
    async fn scan_is_running(&self) -> CoreResult<bool> {
        Ok(self.scan.is_running().await)
    }

    async fn central_connect(
        &self,
        address: BtAddr,
        options: ConnectOptions,
    ) -> CoreResult<ConnectionInfo> {
        self.ensure_router();
        self.bus.wait_synced().await;
        self.central.connect(address, options).await
    }
    async fn central_disconnect(&self, address: BtAddr) -> CoreResult<()> {
        self.central.disconnect(address).await
    }
    async fn central_connections(&self) -> CoreResult<Vec<ConnectionInfo>> {
        Ok(self.central.connections())
    }
    async fn central_discover(
        &self,
        address: BtAddr,
        cached: bool,
    ) -> CoreResult<Vec<GattService>> {
        self.central.discover(address, cached).await
    }
    async fn central_read(&self, address: BtAddr, handle: u16) -> CoreResult<Vec<u8>> {
        self.central.read(address, handle).await
    }
    async fn central_write(
        &self,
        address: BtAddr,
        handle: u16,
        value: &[u8],
        with_response: bool,
    ) -> CoreResult<()> {
        self.central
            .write(address, handle, value, with_response)
            .await
    }
    async fn central_subscribe(
        &self,
        address: BtAddr,
        handle: u16,
        mode: SubscribeMode,
    ) -> CoreResult<()> {
        self.central.subscribe(address, handle, mode).await
    }
    async fn central_read_descriptor(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
    ) -> CoreResult<Vec<u8>> {
        self.central
            .read_descriptor(address, char_handle, desc_handle)
            .await
    }
    async fn central_write_descriptor(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
        value: &[u8],
    ) -> CoreResult<()> {
        self.central
            .write_descriptor(address, char_handle, desc_handle, value)
            .await
    }
    async fn central_pair(&self, address: BtAddr, pin: Option<String>) -> CoreResult<()> {
        self.ensure_router();
        self.bus.wait_synced().await;
        self.central.pair(address, pin).await
    }
    async fn central_unpair(&self, address: BtAddr) -> CoreResult<()> {
        self.ensure_router();
        self.bus.wait_synced().await;
        self.central.unpair(address).await
    }
    fn subscribe_notifications(&self) -> broadcast::Receiver<Notification> {
        self.hub.subscribe()
    }

    async fn peripheral_start(&self, profile: PeripheralProfile) -> CoreResult<()> {
        self.ensure_router();
        self.bus.wait_synced().await;
        self.peripheral.start(profile).await
    }
    async fn peripheral_stop(&self) -> CoreResult<()> {
        self.peripheral.stop().await
    }
    async fn peripheral_state(&self) -> CoreResult<PeripheralState> {
        Ok(self.peripheral.state())
    }
    /// The contract writes no log entry for this command.
    async fn peripheral_set_value(&self, char_uuid: &str, value: &[u8]) -> CoreResult<()> {
        self.peripheral.set_value(char_uuid, value)
    }
    async fn peripheral_notify(&self, char_uuid: &str, value: &[u8]) -> CoreResult<u32> {
        self.peripheral.notify(char_uuid, value).await
    }
    async fn beacon_start(&self, company_id: u16, data: &[u8]) -> CoreResult<()> {
        self.ensure_router();
        self.bus.wait_synced().await;
        self.beacon.start(company_id, data).await
    }
    async fn beacon_stop(&self) -> CoreResult<()> {
        self.beacon.stop().await
    }

    /// Same order as `win/` and `sim/`: scan, beacon, peripheral, connections; then the
    /// pairing agent. Nothing we registered with BlueZ is left behind.
    async fn shutdown(&self) {
        if let Err(e) = self.scan.stop().await {
            tracing::warn!(error = %e, "scan stop on shutdown failed");
        }
        if let Err(e) = self.beacon.stop().await {
            tracing::warn!(error = %e, "beacon stop on shutdown failed");
        }
        if let Err(e) = self.peripheral.stop().await {
            tracing::warn!(error = %e, "peripheral stop on shutdown failed");
        }
        self.central.shutdown().await;
        self.agent.shutdown().await;
    }
}
