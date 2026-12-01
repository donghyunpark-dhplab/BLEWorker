//! Simulated BLE backend (feature `"sim"`, docs/ARCHITECTURE.md §11): a healthy adapter, 18 virtual
//! advertisers with moving RSSI, and a virtual GATT server behind every connectable one.
//! Used by the egui app's `--sim` mode (Linux development, demos) and by integration tests
//! that need a backend without radio hardware (ARCHITECTURE §9.2).
//!
//! Content (devices, adverts, GATT, notifications) is synthetic; events,
//! their order, packet-log entries and error codes follow the WinRT backend (`win/scan.rs`,
//! `win/central.rs`). The peripheral role (GATT server with virtual Centrals, beacon) follows
//! the semantics of `win/peripheral.rs` /
//! `win/beacon.rs`; [`SimOptions::no_peripheral`] simulates an adapter without that role.
//! [`SimOptions::stress_devices`] adds load-test advertisers (performance measurements).
//!
//! Randomness comes from a small xorshift generator: [`SimBackend::with_seed`] gives
//! reproducible behaviour (per-address GATT databases are always the same, independent of
//! the seed); [`SimBackend::new`] seeds from the clock. All timing uses tokio's clock, so
//! tests can run with paused time.
//!
//! Layout: `devices` (catalog, load-test devices), `adv` (AD structures → reports), `scan`,
//! `gatt` (virtual databases), `central` (connections, GATT operations, notifications),
//! `peripheral` (GATT server, virtual Centrals, beacon), `rng`.

mod adv;
mod central;
mod devices;
mod gatt;
mod peripheral;
mod rng;
mod scan;

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::addr::BtAddr;
use crate::backend::{BackendContext, BleBackend, Notification, NotificationHub};
use crate::error::CoreResult;
use crate::types::{
    AdapterInfo, BackendKind, ConnectOptions, ConnectionInfo, GattService, PeripheralProfile,
    PeripheralState, ScanOptions, SubscribeMode,
};

use rng::{Rng, SimClock};

/// Address reported for the simulated adapter.
const ADAPTER_ADDRESS: &str = "00:00:5E:00:53:03";

/// Construction options of [`SimBackend`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimOptions {
    /// `None`: seeded from the clock.
    pub seed: Option<u64>,
    /// Load-test advertisers added after the catalog (200 give roughly 500 received adverts/s in
    /// total). At most 1000.
    pub stress_devices: u32,
    /// Simulate an adapter without the peripheral role: `peripheralSupported:false`, and the
    /// GATT server commands answer like the WinRT backend on such an adapter. The beacon still
    /// works (it only needs the advertisement publisher).
    pub no_peripheral: bool,
}

/// The simulated implementation of [`BleBackend`]. Create inside a tokio runtime context
/// (it spawns tasks while scanning and connected); every task stops on [`BleBackend::shutdown`]
/// or when the backend is dropped.
pub struct SimBackend {
    hub: NotificationHub,
    peripheral: peripheral::PeripheralArea,
    scan: scan::ScanArea,
    central: central::CentralArea,
}

impl SimBackend {
    /// Seeded from the clock (behaviour differs from run to run).
    pub fn new(ctx: BackendContext) -> Self {
        Self::with_options(ctx, SimOptions::default())
    }

    /// Reproducible: the same seed gives the same random choices (RSSI noise, latencies,
    /// packet loss, values).
    pub fn with_seed(ctx: BackendContext, seed: u64) -> Self {
        Self::with_options(
            ctx,
            SimOptions {
                seed: Some(seed),
                ..SimOptions::default()
            },
        )
    }

    /// Full control: seed (or clock-seeded), load-test devices, peripheral role.
    pub fn with_options(ctx: BackendContext, options: SimOptions) -> Self {
        let mut root = Rng::new(options.seed.unwrap_or_else(rng::time_seed));
        let mut all = devices::catalog();
        all.extend(devices::stress(options.stress_devices));
        let catalog: Arc<[devices::DeviceDef]> = all.into();
        let clock = SimClock::new();
        let hub = NotificationHub::default();
        Self {
            scan: scan::ScanArea::new(&ctx, catalog.clone(), clock, root.fork(1)),
            central: central::CentralArea::new(&ctx, hub.clone(), catalog, clock, root.fork(2)),
            peripheral: peripheral::PeripheralArea::new(&ctx, !options.no_peripheral, root.fork(3)),
            hub,
        }
    }
}

#[async_trait]
impl BleBackend for SimBackend {
    fn name(&self) -> &'static str {
        "sim"
    }

    async fn adapter_info(&self) -> CoreResult<AdapterInfo> {
        Ok(AdapterInfo {
            available: true,
            radio_on: true,
            address: Some(ADAPTER_ADDRESS.to_owned()),
            name: Some("Simulated adapter".to_owned()),
            central_supported: true,
            peripheral_supported: self.peripheral.supported(),
            extended_advertising_supported: true,
            backend: BackendKind::Sim,
            backend_version: Some("sim".to_owned()),
            passive_scan_supported: true,
            raw_advertising_supported: true,
        })
    }

    async fn scan_start(&self, options: ScanOptions) -> CoreResult<()> {
        // The simulated adapter is always present, powered and supports extended scans.
        self.scan.start(options).await;
        Ok(())
    }
    async fn scan_stop(&self) -> CoreResult<()> {
        self.scan.stop().await;
        Ok(())
    }
    async fn scan_is_running(&self) -> CoreResult<bool> {
        Ok(self.scan.is_running().await)
    }

    async fn central_connect(
        &self,
        address: BtAddr,
        options: ConnectOptions,
    ) -> CoreResult<ConnectionInfo> {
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
        self.central.pair(address, pin).await
    }
    async fn central_unpair(&self, address: BtAddr) -> CoreResult<()> {
        self.central.unpair(address).await
    }
    fn subscribe_notifications(&self) -> broadcast::Receiver<Notification> {
        self.hub.subscribe()
    }

    async fn peripheral_start(&self, profile: PeripheralProfile) -> CoreResult<()> {
        self.peripheral.start(profile).await
    }
    async fn peripheral_stop(&self) -> CoreResult<()> {
        self.peripheral.stop().await
    }
    async fn peripheral_state(&self) -> CoreResult<PeripheralState> {
        Ok(self.peripheral.state())
    }
    async fn peripheral_set_value(&self, char_uuid: &str, value: &[u8]) -> CoreResult<()> {
        self.peripheral.set_value(char_uuid, value)
    }
    async fn peripheral_notify(&self, char_uuid: &str, value: &[u8]) -> CoreResult<u32> {
        self.peripheral.notify(char_uuid, value).await
    }
    async fn beacon_start(&self, company_id: u16, data: &[u8]) -> CoreResult<()> {
        self.peripheral.beacon_start(company_id, data).await
    }
    async fn beacon_stop(&self) -> CoreResult<()> {
        self.peripheral.beacon_stop().await
    }

    async fn shutdown(&self) {
        // Same order as the WinRT backend.
        self.scan.stop().await;
        let _ = self.peripheral.beacon_stop().await;
        let _ = self.peripheral.stop().await;
        self.central.shutdown().await;
    }
}
