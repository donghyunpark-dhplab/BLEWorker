//! Screen state and pure logic (docs/ARCHITECTURE.md §14): no egui types here, unit tested.
//!
//! [`Model::apply`] folds one backend event into the state; the app calls it for every event
//! drained at the start of a frame.

pub mod adapter;
pub mod color;
pub mod conn;
pub mod defs;
pub mod editor;
pub mod fmt;
pub mod log;
pub mod macros;
pub mod peripheral;
pub mod radar;
pub mod scan;
pub mod toast;
pub mod ui;

use ble_core::types::AdapterInfo;
use ble_core::{CoreEvent, CoreResult};

use self::log::LogModel;
use adapter::AdapterModel;
use conn::ConnModel;
use scan::ScanModel;
use toast::ToastModel;
use ui::UiModel;

#[derive(Debug, Default)]
pub struct Model {
    pub adapter: AdapterModel,
    pub scan: ScanModel,
    pub radar: radar::RadarModel,
    pub conn: ConnModel,
    pub log: LogModel,
    pub defs: defs::DefsModel,
    pub macros: macros::MacroModel,
    pub peripheral: peripheral::PeripheralModel,
    pub toasts: ToastModel,
    pub ui: UiModel,
}

impl Model {
    /// The one place adapter info enters the model (`adapter:state` events and the start-up /
    /// status-bar `adapter_info` refresh), so dependent models are synced however it arrived.
    pub fn apply_adapter_info(&mut self, info: AdapterInfo) {
        self.adapter.set_info(info);
        self.sync_adapter_capabilities();
    }

    /// Result of an `adapter_info` command (start-up, status bar click).
    pub fn apply_adapter_refresh(&mut self, result: CoreResult<AdapterInfo>) {
        self.adapter.refresh_finished(result);
        self.sync_adapter_capabilities();
    }

    /// Pushes adapter capabilities into the models that depend on them.
    fn sync_adapter_capabilities(&mut self) {
        self.scan
            .set_raw_advertising(self.adapter.raw_advertising_supported());
    }

    pub fn apply(&mut self, ev: CoreEvent) {
        match ev {
            CoreEvent::ScanBatch(batch) => self.scan.apply_batch(batch),
            CoreEvent::ScanState(s) => self.scan.apply_state(&s),
            CoreEvent::LogBatch(entries) => {
                self.conn.ingest_log(&entries);
                self.peripheral.ingest_log(&entries);
                self.log.ingest(entries);
            }
            CoreEvent::CentralConnection(info) => self.conn.apply(info),
            CoreEvent::AdapterState(info) => self.apply_adapter_info(info),
            CoreEvent::PeripheralState(state) => self.peripheral.apply_state(state),
            CoreEvent::MacroProgress(p) => self.macros.apply_progress(&p, fmt::now_ms()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::{AdapterInfo, ScanStatePayload};

    #[test]
    fn applies_events() {
        let mut m = Model::default();
        m.apply(CoreEvent::ScanBatch(vec![scan::adv("A"), scan::adv("B")]));
        m.apply(CoreEvent::ScanBatch(vec![scan::adv("A")]));
        assert_eq!(m.scan.device_count(), 2);
        m.scan.set_running(true);
        m.apply(CoreEvent::ScanState(ScanStatePayload {
            running: false,
            error: None,
        }));
        assert!(!m.scan.running);
        m.apply(CoreEvent::AdapterState(AdapterInfo::unavailable()));
        assert_eq!(m.adapter.status(), adapter::AdapterStatus::Unavailable);
        m.apply(CoreEvent::LogBatch(vec![]));
        assert_eq!(m.log.received, 0);
    }

    #[test]
    fn adapter_info_syncs_scan_capabilities_from_event_and_refresh() {
        let mut m = Model::default();
        m.scan.filter.connectable_only = true;
        let no_raw = AdapterInfo {
            available: true,
            raw_advertising_supported: false,
            ..AdapterInfo::unavailable()
        };
        // The start-up refresh is a command result, not an event: it must sync too.
        m.apply_adapter_refresh(Ok(no_raw.clone()));
        assert!(!m.scan.raw_advertising);
        assert!(!m.scan.filter.connectable_only, "stored filter cleared");
        m.apply(CoreEvent::AdapterState(AdapterInfo {
            raw_advertising_supported: true,
            ..no_raw.clone()
        }));
        assert!(m.scan.raw_advertising);
        m.apply_adapter_info(no_raw);
        assert!(!m.scan.raw_advertising);
        // A failed refresh keeps the last known capabilities.
        m.apply_adapter_refresh(Err(ble_core::CoreError::internal("x")));
        assert!(!m.scan.raw_advertising);
    }
}
