//! WinRT backend (Windows 10 2004+ / 11).
//!
//! Layout: each area keeps its own state struct and its `*_impl` methods in its own file;
//! this file only holds [`WinBackend`] and the `BleBackend` impl that delegates.
//!
//! # WinRT async with `windows` 0.62 (verified against windows-future 0.3.2 source)
//! - Async methods return `windows_future::IAsyncOperation<T>` / `IAsyncAction` /
//!   `...WithProgress`. With the crate's default `std` feature these implement
//!   `IntoFuture`, so `SomeApi::FooAsync()?.await?` works directly in async code.
//! - The future type (`windows_future::AsyncFuture<_>`) is `Send + Sync`, and the BLE runtime
//!   classes (`BluetoothLEDevice`, `GattSession`, `GattCharacteristic`,
//!   `BluetoothLEAdvertisementWatcher`, `GattServiceProvider`, ...) are `Send + Sync`
//!   (agile), so they may be held across `.await` inside `tokio::spawn`ed / `async_trait`
//!   futures. No `spawn_blocking` needed. (`.join()` blocks — never use it on a tokio
//!   worker.)
//! - Timeouts: wrap with `tokio::time::timeout(..)` (`util::timed`). Dropping an
//!   `AsyncFuture` does *not* cancel the operation, so every op is awaited through
//!   `util::wait`, which calls `.Cancel()` when its future is dropped unfinished.
//! - COM apartment: tokio worker threads are not COM-initialized; windows-core's factory
//!   cache handles `CO_E_NOTINITIALIZED` by calling `CoIncrementMTAUsage` and retrying, so
//!   WinRT calls from any thread run in the implicit MTA (ARCHITECTURE §3.2).
//! - Event handlers (`TypedEventHandler::new(move |sender, args| { ...; Ok(()) })`) run on
//!   arbitrary threads: only enqueue/emit/log and return.
//! - `windows::core::Error` converts into `CoreError` via `?` (see `error.rs`), but prefer
//!   explicit mapping of `GattCommunicationStatus` (ProtocolError → `CoreError::gatt(..,
//!   Some(code))`, Unreachable → `notConnected`, AccessDenied → `gattError`).
//!
//! # Layout of the implementation
//! - WinRT areas: `adapter`, `scan`, `central`, `peripheral`, `beacon`.
//! - `util`: shared WinRT glue (`wait` = await with cancel-on-drop, RAII [`util::EventToken`]
//!   for every handler registration, `IBuffer` conversions) + status → error mappings.
//! - Pure, radio-free logic with unit tests: `adv` (AD structures → `AdvReport`),
//!   `gatt_map` (handle map, property bits). The platform-neutral peripheral logic (value
//!   store, responders, log messages) is shared with the other backends in
//!   [`crate::peripheral_logic`].

mod adapter;
mod adv;
mod beacon;
mod central;
mod gatt_map;
mod peripheral;
mod scan;
mod util;

use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::addr::BtAddr;
use crate::backend::{BackendContext, BleBackend, Notification, NotificationHub};
use crate::error::CoreResult;
use crate::types::{
    AdapterInfo, ConnectOptions, ConnectionInfo, GattService, PeripheralProfile, PeripheralState,
    ScanOptions, SubscribeMode,
};

/// The WinRT implementation of [`BleBackend`].
pub struct WinBackend {
    /// Events + packet log.
    pub(crate) ctx: BackendContext,
    /// Incoming notifications for the macro engine (publish from `central.rs`).
    pub(crate) notifications: NotificationHub,
    pub(crate) adapter: adapter::AdapterArea,
    pub(crate) scan: scan::ScanArea,
    pub(crate) central: central::CentralArea,
    pub(crate) peripheral: peripheral::PeripheralArea,
    pub(crate) beacon: beacon::BeaconArea,
}

impl WinBackend {
    /// Must be called inside a tokio runtime context (areas may spawn tasks).
    pub fn new(ctx: BackendContext) -> Self {
        let notifications = NotificationHub::default();
        Self {
            adapter: adapter::AdapterArea::new(&ctx),
            scan: scan::ScanArea::new(&ctx),
            central: central::CentralArea::new(&ctx, notifications.clone()),
            peripheral: peripheral::PeripheralArea::new(&ctx),
            beacon: beacon::BeaconArea::new(&ctx),
            notifications,
            ctx,
        }
    }
}

#[async_trait]
impl BleBackend for WinBackend {
    fn name(&self) -> &'static str {
        "winrt"
    }

    // adapter
    async fn adapter_info(&self) -> CoreResult<AdapterInfo> {
        self.adapter_info_impl().await
    }

    // scan
    async fn scan_start(&self, options: ScanOptions) -> CoreResult<()> {
        self.scan_start_impl(options).await
    }
    async fn scan_stop(&self) -> CoreResult<()> {
        self.scan_stop_impl().await
    }
    async fn scan_is_running(&self) -> CoreResult<bool> {
        self.scan_is_running_impl().await
    }

    // central
    async fn central_connect(
        &self,
        address: BtAddr,
        options: ConnectOptions,
    ) -> CoreResult<ConnectionInfo> {
        self.central_connect_impl(address, options).await
    }
    async fn central_disconnect(&self, address: BtAddr) -> CoreResult<()> {
        self.central_disconnect_impl(address).await
    }
    async fn central_connections(&self) -> CoreResult<Vec<ConnectionInfo>> {
        self.central_connections_impl().await
    }
    async fn central_discover(
        &self,
        address: BtAddr,
        cached: bool,
    ) -> CoreResult<Vec<GattService>> {
        self.central_discover_impl(address, cached).await
    }
    async fn central_read(&self, address: BtAddr, handle: u16) -> CoreResult<Vec<u8>> {
        self.central_read_impl(address, handle).await
    }
    async fn central_write(
        &self,
        address: BtAddr,
        handle: u16,
        value: &[u8],
        with_response: bool,
    ) -> CoreResult<()> {
        self.central_write_impl(address, handle, value, with_response)
            .await
    }
    async fn central_subscribe(
        &self,
        address: BtAddr,
        handle: u16,
        mode: SubscribeMode,
    ) -> CoreResult<()> {
        self.central_subscribe_impl(address, handle, mode).await
    }
    async fn central_read_descriptor(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
    ) -> CoreResult<Vec<u8>> {
        self.central_read_descriptor_impl(address, char_handle, desc_handle)
            .await
    }
    async fn central_write_descriptor(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
        value: &[u8],
    ) -> CoreResult<()> {
        self.central_write_descriptor_impl(address, char_handle, desc_handle, value)
            .await
    }
    async fn central_pair(&self, address: BtAddr, pin: Option<String>) -> CoreResult<()> {
        self.central_pair_impl(address, pin).await
    }
    async fn central_unpair(&self, address: BtAddr) -> CoreResult<()> {
        self.central_unpair_impl(address).await
    }
    fn subscribe_notifications(&self) -> broadcast::Receiver<Notification> {
        self.notifications.subscribe()
    }

    // peripheral
    async fn peripheral_start(&self, profile: PeripheralProfile) -> CoreResult<()> {
        self.peripheral_start_impl(profile).await
    }
    async fn peripheral_stop(&self) -> CoreResult<()> {
        self.peripheral_stop_impl().await
    }
    async fn peripheral_state(&self) -> CoreResult<PeripheralState> {
        self.peripheral_state_impl().await
    }
    async fn peripheral_set_value(&self, char_uuid: &str, value: &[u8]) -> CoreResult<()> {
        self.peripheral_set_value_impl(char_uuid, value).await
    }
    async fn peripheral_notify(&self, char_uuid: &str, value: &[u8]) -> CoreResult<u32> {
        self.peripheral_notify_impl(char_uuid, value).await
    }

    // beacon
    async fn beacon_start(&self, company_id: u16, data: &[u8]) -> CoreResult<()> {
        self.beacon_start_impl(company_id, data).await
    }
    async fn beacon_stop(&self) -> CoreResult<()> {
        self.beacon_stop_impl().await
    }

    async fn shutdown(&self) {
        // Best effort, in dependency order. Errors are logged by each area.
        let _ = self.scan_stop_impl().await;
        let _ = self.beacon_stop_impl().await;
        let _ = self.peripheral_stop_impl().await;
        self.central_shutdown_impl().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet_log::NullPacketLog;
    use std::sync::Arc;

    fn assert_send<T: Send>(_: &T) {}

    /// Compile-time check (never executed) that WinRT async ops can be awaited inside `Send`
    /// futures with the pinned `windows` version.
    #[allow(dead_code)]
    async fn winrt_await_is_send_check() -> CoreResult<()> {
        use windows::Devices::Bluetooth::{BluetoothAdapter, BluetoothLEDevice};
        let fut = async {
            let adapter = BluetoothAdapter::GetDefaultAsync()?.await?;
            let dev =
                BluetoothLEDevice::FromBluetoothAddressAsync(adapter.BluetoothAddress()?)?.await?;
            let _name = dev.Name()?;
            Ok::<_, crate::error::CoreError>(())
        };
        assert_send(&fut);
        fut.await
    }

    /// Radio-free checks of the state machine edges (nothing here touches a device).
    #[tokio::test]
    async fn operations_without_connection_or_session() {
        use crate::events::CollectSink;
        use crate::types::ErrorCode;

        let sink = CollectSink::new();
        let be = WinBackend::new(BackendContext {
            events: sink.clone(),
            log: Arc::new(NullPacketLog),
        });
        assert_eq!(be.name(), "winrt");
        let a = BtAddr::default();
        assert_eq!(
            be.central_read(a, 1).await.unwrap_err().code,
            ErrorCode::NotConnected
        );
        assert_eq!(
            be.central_disconnect(a).await.unwrap_err().code,
            ErrorCode::NotConnected
        );
        assert_eq!(
            be.central_subscribe(a, 3, SubscribeMode::Notify)
                .await
                .unwrap_err()
                .code,
            ErrorCode::NotConnected
        );
        assert!(be.central_connections().await.unwrap().is_empty());
        // Idempotent stops; nothing running.
        be.scan_stop().await.unwrap();
        assert!(!be.scan_is_running().await.unwrap());
        be.beacon_stop().await.unwrap();
        be.peripheral_stop().await.unwrap();
        assert_eq!(
            be.peripheral_state().await.unwrap(),
            PeripheralState::stopped()
        );
        assert_eq!(
            be.peripheral_set_value("x", &[1]).await.unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            be.peripheral_notify("x", &[1]).await.unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        // Invalid beacon payload is rejected before touching the radio.
        assert_eq!(
            be.beacon_start(0xFFFF, &[0; 40]).await.unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        be.shutdown().await;
        // No events for no-op stops.
        assert!(
            sink.take()
                .iter()
                .all(|e| !matches!(e, crate::events::CoreEvent::ScanState(_)))
        );
    }
}
