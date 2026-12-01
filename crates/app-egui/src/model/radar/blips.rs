//! Radar blip model: turns live scan records into what
//! one radar frame draws (ARCHITECTURE §6). Values are copied, so a frozen (paused) frame stays
//! unchanged while records keep updating.

use std::collections::HashMap;

use super::math::address_angle;
use crate::model::scan::ScanDevice;
use crate::model::scan::device::{DeviceFilter, DeviceKind, ScanFilter};
use crate::model::scan::distance::{RefPowerSource, estimate_distance};

/// Minimum opacity of a faded blip.
pub const FADED_ALPHA: f32 = 0.22;
const MAX_LABEL: usize = 18;

/// Display class of a blip / legend entry (`DisplayClass`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RadarClass {
    Connected,
    Connectable,
    Beacon,
    Other,
    Pinned,
    /// Not a beacon, connectability unknown: the backend reports no raw advertising data
    /// (BlueZ), so `connectable` is only a placeholder and Connectable/Other cannot be told apart.
    Device,
}

impl RadarClass {
    /// Legend order (`raw` = the backend reports raw advertising data, i.e. connectability).
    pub fn legend(raw: bool) -> &'static [RadarClass] {
        const RAW: [RadarClass; 5] = [
            RadarClass::Connected,
            RadarClass::Connectable,
            RadarClass::Beacon,
            RadarClass::Other,
            RadarClass::Pinned,
        ];
        const NO_RAW: [RadarClass; 4] = [
            RadarClass::Connected,
            RadarClass::Device,
            RadarClass::Beacon,
            RadarClass::Pinned,
        ];
        if raw { &RAW } else { &NO_RAW }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            RadarClass::Connected => "radar.legend.connected",
            RadarClass::Connectable => "radar.legend.connectable",
            RadarClass::Beacon => "radar.legend.beacon",
            RadarClass::Other => "radar.legend.other",
            RadarClass::Pinned => "radar.legend.pinned",
            RadarClass::Device => "radar.legend.device",
        }
    }

    pub fn of(d: &ScanDevice, connected: bool, pinned: bool, raw: bool) -> RadarClass {
        if connected {
            RadarClass::Connected
        } else if pinned {
            RadarClass::Pinned
        } else {
            match d.kind() {
                DeviceKind::Beacon => RadarClass::Beacon,
                _ if !raw => RadarClass::Device,
                DeviceKind::Connectable => RadarClass::Connectable,
                DeviceKind::Other => RadarClass::Other,
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Blip {
    pub address: String,
    pub label: String,
    pub rssi: f64,
    pub distance: f64,
    /// Bearing in [0, 2π), 0 = up, clockwise. Placement only, NOT real direction.
    pub angle: f64,
    pub cls: RadarClass,
    pub pinned: bool,
    /// Age-based opacity in (0, 1].
    pub alpha: f32,
    /// Packets received so far (a change triggers a flash).
    pub adv_count: u64,
}

pub struct BlipOptions<'a> {
    /// Wall clock, epoch ms.
    pub now: f64,
    pub path_loss: f64,
    /// P_ref for devices without calibration.
    pub default_ref_power: f64,
    pub fade_after_ms: f64,
    pub remove_after_ms: f64,
    pub pinned: &'a [String],
    pub is_connected: &'a dyn Fn(&str) -> bool,
    /// The backend reports raw advertising data (`ScanModel::raw_advertising`).
    pub raw_advertising: bool,
    pub filter: &'a ScanFilter,
}

/// Age → opacity: 1 until `fade`, then linear down to [`FADED_ALPHA`] at `remove`.
pub fn age_alpha(age_ms: f64, fade_after_ms: f64, remove_after_ms: f64) -> f32 {
    if age_ms <= fade_after_ms {
        return 1.0;
    }
    if age_ms >= remove_after_ms {
        return FADED_ALPHA;
    }
    let f = (age_ms - fade_after_ms) / (remove_after_ms - fade_after_ms);
    1.0 - (1.0 - FADED_ALPHA) * f as f32
}

/// Name or the last two address bytes, cut to 18 characters with an ellipsis.
pub fn blip_label(d: &ScanDevice) -> String {
    let name = match &d.name {
        Some(n) => n.as_str(),
        None => {
            let a = d.address.as_str();
            // `address.slice(-5)`: the address is ASCII.
            a.get(a.len().saturating_sub(5)..).unwrap_or(a)
        }
    };
    if name.chars().count() > MAX_LABEL {
        let mut s: String = name.chars().take(MAX_LABEL - 1).collect();
        s.push('…');
        s
    } else {
        name.to_owned()
    }
}

/// Bearing per address, cached (the hash is cheap, but the frame loop runs 30×/s).
#[derive(Debug, Default)]
pub struct AngleCache(HashMap<String, f64>);

impl AngleCache {
    pub fn get(&mut self, address: &str) -> f64 {
        if let Some(&a) = self.0.get(address) {
            return a;
        }
        if self.0.len() > 5000 {
            self.0.clear();
        }
        let a = address_angle(address);
        self.0.insert(address.to_owned(), a);
        a
    }
}

pub fn build_blips<'d>(
    devices: impl IntoIterator<Item = &'d ScanDevice>,
    o: &BlipOptions<'_>,
    angles: &mut AngleCache,
) -> Vec<Blip> {
    let matcher = DeviceFilter::new(o.filter);
    let mut out = Vec::new();
    for d in devices {
        let pinned = o.pinned.contains(&d.address);
        let age = (o.now - d.last_seen).max(0.0);
        if age > o.remove_after_ms && !pinned {
            continue;
        }
        if !pinned && !matcher.matches(d) {
            continue;
        }
        let p_ref = if d.ref_power.source == RefPowerSource::Default {
            o.default_ref_power
        } else {
            d.ref_power.dbm
        };
        let connected = (o.is_connected)(&d.address);
        out.push(Blip {
            address: d.address.clone(),
            label: blip_label(d),
            rssi: d.rssi_smooth,
            distance: estimate_distance(d.rssi_smooth, p_ref, o.path_loss),
            angle: angles.get(&d.address),
            cls: RadarClass::of(d, connected, pinned, o.raw_advertising),
            pinned,
            alpha: age_alpha(age, o.fade_after_ms, o.remove_after_ms),
            adv_count: d.adv_count,
        });
    }
    // Draw faded/weak first so strong, fresh blips end up on top.
    out.sort_by(|a, b| a.alpha.total_cmp(&b.alpha).then(a.rssi.total_cmp(&b.rssi)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::AdvReport;

    fn dev(address: &str, name: Option<&str>, rssi: i16, ts: f64) -> ScanDevice {
        let mut r = AdvReport {
            ts_ms: ts,
            rssi,
            ..crate::model::scan::adv(address)
        };
        r.local_name = name.map(str::to_owned);
        ScanDevice::new(r)
    }

    #[test]
    fn age_alpha_fades_linearly() {
        assert_eq!(age_alpha(0.0, 10_000.0, 30_000.0), 1.0);
        assert_eq!(age_alpha(10_000.0, 10_000.0, 30_000.0), 1.0);
        assert!((age_alpha(20_000.0, 10_000.0, 30_000.0) - 0.61).abs() < 1e-6);
        assert_eq!(age_alpha(40_000.0, 10_000.0, 30_000.0), FADED_ALPHA);
    }

    #[test]
    fn labels_use_name_or_address_tail() {
        let d = dev("AA:BB:CC:DD:EE:FF", None, -60, 0.0);
        assert_eq!(blip_label(&d), "EE:FF");
        let d = dev(
            "AA:BB:CC:DD:EE:FF",
            Some("A very long device name"),
            -60,
            0.0,
        );
        assert_eq!(blip_label(&d), "A very long devic…");
        assert_eq!(blip_label(&d).chars().count(), 18);
    }

    #[test]
    fn builds_filtered_sorted_blips_and_keeps_pinned() {
        let now = 100_000.0;
        let devices = [
            dev("AA:00:00:00:00:01", Some("near"), -50, now),
            dev("AA:00:00:00:00:02", Some("weak"), -90, now),
            dev("AA:00:00:00:00:03", Some("old"), -60, now - 60_000.0),
            dev("AA:00:00:00:00:04", Some("pinned-old"), -60, now - 60_000.0),
            dev("AA:00:00:00:00:05", Some("faded"), -40, now - 20_000.0),
        ];
        let pinned = vec!["AA:00:00:00:00:04".to_owned()];
        let filter = ScanFilter {
            min_rssi: Some(-95),
            ..ScanFilter::default()
        };
        let connected = |a: &str| a == "AA:00:00:00:00:01";
        let opts = BlipOptions {
            now,
            path_loss: 2.5,
            default_ref_power: -59.0,
            fade_after_ms: 10_000.0,
            remove_after_ms: 30_000.0,
            pinned: &pinned,
            is_connected: &connected,
            raw_advertising: true,
            filter: &filter,
        };
        let mut angles = AngleCache::default();
        let blips = build_blips(&devices, &opts, &mut angles);
        let names: Vec<&str> = blips.iter().map(|b| b.label.as_str()).collect();
        // old removed; pinned-old kept (faded); order = alpha asc, then rssi asc
        assert_eq!(names, ["pinned-old", "faded", "weak", "near"]);
        assert_eq!(blips[0].cls, RadarClass::Pinned);
        assert!(blips[0].pinned);
        assert_eq!(blips[0].alpha, FADED_ALPHA);
        assert_eq!(blips[3].cls, RadarClass::Connected);
        assert!((blips[3].distance - estimate_distance(-50.0, -59.0, 2.5)).abs() < 1e-9);
        assert_eq!(blips[3].angle, address_angle("AA:00:00:00:00:01"));

        // The filter hides weak devices but never pinned ones.
        let strict = ScanFilter {
            min_rssi: Some(-55),
            ..ScanFilter::default()
        };
        let opts = BlipOptions {
            filter: &strict,
            ..opts
        };
        let names: Vec<String> = build_blips(&devices, &opts, &mut angles)
            .into_iter()
            .map(|b| b.label)
            .collect();
        assert_eq!(names, ["pinned-old", "faded", "near"]);

        // Without raw advertising data (BlueZ) connectable is unknown: one "device" class.
        let opts = BlipOptions {
            raw_advertising: false,
            ..opts
        };
        let blips = build_blips(&devices, &opts, &mut angles);
        let classes: Vec<RadarClass> = blips.iter().map(|b| b.cls).collect();
        assert_eq!(
            classes,
            [
                RadarClass::Pinned,
                RadarClass::Device,
                RadarClass::Connected
            ]
        );
        assert!(!RadarClass::legend(false).contains(&RadarClass::Connectable));
        assert!(!RadarClass::legend(false).contains(&RadarClass::Other));
        assert!(RadarClass::legend(true).contains(&RadarClass::Other));
    }
}
