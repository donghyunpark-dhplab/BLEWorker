//! Adapter state: filled by `adapter_info` at startup
//! and kept current by `adapter:state`.

use ble_core::CoreError;
use ble_core::types::{AdapterInfo, BackendKind, ErrorCode};

#[derive(Debug, Default)]
pub struct AdapterModel {
    pub info: Option<AdapterInfo>,
    pub loading: bool,
    /// Last `adapter_info` error (cleared by a successful refresh or event).
    pub error: Option<CoreError>,
}

/// Coarse status for the status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterStatus {
    Loading,
    Ready,
    RadioOff,
    Unavailable,
    Error,
}

impl AdapterStatus {
    pub fn label_key(self) -> &'static str {
        match self {
            AdapterStatus::Loading => "status.adapterLoading",
            AdapterStatus::Ready => "status.adapterReady",
            AdapterStatus::RadioOff => "status.adapterRadioOff",
            AdapterStatus::Unavailable => "status.adapterUnavailable",
            AdapterStatus::Error => "status.adapterError",
        }
    }
}

impl AdapterModel {
    pub fn refresh_started(&mut self) {
        self.loading = true;
    }

    pub fn refresh_finished(&mut self, result: Result<AdapterInfo, CoreError>) {
        self.loading = false;
        match result {
            Ok(info) => {
                self.info = Some(info);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// `adapter:state`
    pub fn set_info(&mut self, info: AdapterInfo) {
        self.info = Some(info);
        self.error = None;
    }

    pub fn status(&self) -> AdapterStatus {
        if let Some(info) = &self.info {
            if !info.available {
                return AdapterStatus::Unavailable;
            }
            if !info.radio_on {
                return AdapterStatus::RadioOff;
            }
            return AdapterStatus::Ready;
        }
        match &self.error {
            Some(e) if e.code == ErrorCode::AdapterUnavailable => AdapterStatus::Unavailable,
            Some(_) => AdapterStatus::Error,
            None => AdapterStatus::Loading,
        }
    }

    /// Whether Passive scan can be requested. Until the first `adapter_info` it is `true`;
    /// a backend that cannot scan passively reports `false`.
    pub fn passive_scan_supported(&self) -> bool {
        self.info.as_ref().is_none_or(|i| i.passive_scan_supported)
    }

    /// Whether adverts carry raw PDU data (AD bytes, adv type, connectable, scan response). When
    /// `false` the UI shows "–" for adv type / connectable and a platform notice.
    pub fn raw_advertising_supported(&self) -> bool {
        self.info
            .as_ref()
            .is_none_or(|i| i.raw_advertising_supported)
    }

    /// `"BlueZ 5.85"`, `"WinRT"`, `"Simulated"` (`status.backendSim`); `None` before the first info or for `none`.
    pub fn backend_label(&self) -> Option<String> {
        let info = self.info.as_ref()?;
        let name = match info.backend {
            BackendKind::Winrt => "WinRT",
            BackendKind::Bluez => "BlueZ",
            // G-58: in Korean, the Korean word for "simulation".
            BackendKind::Sim => return Some(crate::i18n::t("status.backendSim").into_owned()),
            BackendKind::None => return None,
        };
        Some(match info.backend_version.as_deref() {
            // The simulated backend reports "sim" as its version: no need to say it twice.
            Some(v) if !v.is_empty() && info.backend != BackendKind::Sim => format!("{name} {v}"),
            _ => name.to_owned(),
        })
    }

    /// Tooltip: `"name · address"`, `None` when neither is known.
    pub fn title(&self) -> Option<String> {
        let info = self.info.as_ref()?;
        let parts: Vec<&str> = [info.name.as_deref(), info.address.as_deref()]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> AdapterInfo {
        AdapterInfo {
            available: true,
            radio_on: true,
            address: Some("AA:BB:CC:DD:EE:FF".into()),
            name: Some("hci0".into()),
            central_supported: true,
            peripheral_supported: false,
            extended_advertising_supported: false,
            backend: BackendKind::Bluez,
            backend_version: Some("5.85".into()),
            passive_scan_supported: false,
            raw_advertising_supported: false,
        }
    }

    #[test]
    fn status_follows_info_and_errors() {
        let mut m = AdapterModel::default();
        assert_eq!(m.status(), AdapterStatus::Loading);
        m.refresh_started();
        m.refresh_finished(Err(CoreError::internal("boom")));
        assert!(!m.loading);
        assert_eq!(m.status(), AdapterStatus::Error);
        m.refresh_finished(Err(CoreError::adapter_unavailable("none")));
        assert_eq!(m.status(), AdapterStatus::Unavailable);
        m.refresh_finished(Ok(ready()));
        assert_eq!(m.status(), AdapterStatus::Ready);
        assert!(m.error.is_none());
        assert_eq!(m.title().as_deref(), Some("hci0 · AA:BB:CC:DD:EE:FF"));
        m.set_info(AdapterInfo {
            radio_on: false,
            ..ready()
        });
        assert_eq!(m.status(), AdapterStatus::RadioOff);
        m.set_info(AdapterInfo::unavailable());
        assert_eq!(m.status(), AdapterStatus::Unavailable);
        assert_eq!(m.title(), None);
    }

    #[test]
    fn capabilities_and_backend_label() {
        let mut m = AdapterModel::default();
        // Unknown yet: do not disable anything.
        assert!(m.passive_scan_supported() && m.raw_advertising_supported());
        assert_eq!(m.backend_label(), None);
        m.set_info(ready());
        assert!(!m.passive_scan_supported() && !m.raw_advertising_supported());
        assert_eq!(m.backend_label().as_deref(), Some("BlueZ 5.85"));
        m.set_info(AdapterInfo {
            backend_version: None,
            ..ready()
        });
        assert_eq!(m.backend_label().as_deref(), Some("BlueZ"));
        m.set_info(AdapterInfo {
            backend: BackendKind::Sim,
            backend_version: Some("sim".into()),
            passive_scan_supported: true,
            raw_advertising_supported: true,
            ..ready()
        });
        // Locale-free (other tests change the locale): either dictionary's word.
        let sim = m.backend_label().expect("a label");
        assert!(
            crate::i18n::Locale::ALL
                .iter()
                .any(|l| sim == crate::i18n::t_in(*l, "status.backendSim")),
            "{sim}"
        );
        assert!(m.passive_scan_supported() && m.raw_advertising_supported());
        m.set_info(AdapterInfo::unavailable());
        assert_eq!(m.backend_label(), None);
    }
}
