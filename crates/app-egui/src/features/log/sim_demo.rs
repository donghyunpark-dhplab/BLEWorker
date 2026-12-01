//! Debug-only start-up hook for the log dock (feature `sim`): fills the packet log from a
//! simulated connection without any scanner/connection UI, for screenshots and the
//! `log:batch` stress test. Off unless `BLEWORKER_SIM_LOG_DEMO` is set and the sim backend runs:
//!
//! - `connect`: scan for a moment, connect the sim "UART" device, read the battery level,
//!   subscribe to its TX characteristic and send "Hello" (echoed back as a notification).
//! - `stream`: like `connect`, then write `AA02` to UART RX → 1000 notifications/s on TX.

use std::time::Duration;

use ble_core::types::{GattService, ScanOptions, SubscribeMode};

use crate::bridge::{Bridge, Pending};

pub const ENV: &str = "BLEWORKER_SIM_LOG_DEMO";
/// The sim device with the UART service (`crates/ble-core/tests/sim.rs` `NUS`).
pub const UART_DEVICE: &str = "00:00:5E:00:53:01";
pub const UART_RX: &str = "7e2a0002-5c3b-4f7e-9b1a-0d4c3e2f1a00";
pub const UART_TX: &str = "7e2a0003-5c3b-4f7e-9b1a-0d4c3e2f1a00";
const BATTERY_LEVEL: &str = "00002a19-0000-1000-8000-00805f9b34fb";

pub fn handle_of(services: &[GattService], uuid: &str) -> Option<u16> {
    services
        .iter()
        .flat_map(|s| &s.characteristics)
        .find(|c| c.uuid == uuid)
        .map(|c| c.handle)
}

/// Starts the demo if requested (see the module docs).
pub fn start(bridge: &Bridge) -> Option<Pending<()>> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let mode = std::env::var(ENV).ok()?;
    if bridge.backend_name() != "sim" {
        tracing::warn!("{ENV} ignored: not running the sim backend");
        return None;
    }
    let stream = match mode.as_str() {
        "connect" => false,
        "stream" => true,
        other => {
            tracing::warn!("{ENV}={other:?} ignored (use connect or stream)");
            return None;
        }
    };
    tracing::info!(stream, "sim log demo starting");
    Some(bridge.call(move |c| async move {
        c.scan_start(ScanOptions {
            active: true,
            extended: false,
        })
        .await?;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        c.scan_stop().await?;
        let info = c.central_connect(UART_DEVICE.into(), None).await?;
        let services = info.services.unwrap_or_default();
        let missing = || ble_core::CoreError::internal("sim UART characteristics missing");
        let tx = handle_of(&services, UART_TX).ok_or_else(missing)?;
        let rx = handle_of(&services, UART_RX).ok_or_else(missing)?;
        if let Some(b) = handle_of(&services, BATTERY_LEVEL) {
            c.central_read(UART_DEVICE.into(), b).await?;
        }
        c.central_subscribe(UART_DEVICE.into(), tx, SubscribeMode::Notify)
            .await?;
        c.central_write(UART_DEVICE.into(), rx, "48656C6C6F".into(), true)
            .await?;
        c.log_note("sim log demo".into()).await?;
        if stream {
            c.central_write(UART_DEVICE.into(), rx, "AA02".into(), false)
                .await?;
        }
        Ok(())
    }))
}
