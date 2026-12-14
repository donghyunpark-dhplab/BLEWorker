//! RSSI → distance estimate (ARCHITECTURE §6), log-distance model:
//!
//! `d = 10 ^ ((P_ref − RSSI_smooth) / (10 · n))` [m]
//!
//! - P_ref (RSSI at 1 m): beacon calibration if present, else advertised Tx Power − 41, else
//!   the default −59 dBm.
//! - n (path loss exponent): default 2.5, user-adjustable 2.0 … 4.0.
//!
//! Rough estimate only (multipath, body shadowing and antenna patterns dominate indoors).

pub const DEFAULT_REF_POWER: f64 = -59.0;
pub const TX_POWER_TO_1M: f64 = 41.0;
pub const DEFAULT_PATH_LOSS: f64 = 2.5;
pub const PATH_LOSS_MIN: f64 = 2.0;
pub const PATH_LOSS_MAX: f64 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefPowerSource {
    IBeacon,
    AltBeacon,
    Eddystone,
    TxPower,
    Default,
}

impl RefPowerSource {
    pub fn label_key(self) -> &'static str {
        match self {
            RefPowerSource::IBeacon => "scan.detail.refIBeacon",
            RefPowerSource::AltBeacon => "scan.detail.refAltBeacon",
            RefPowerSource::Eddystone => "scan.detail.refEddystone",
            RefPowerSource::TxPower => "scan.detail.refTxPower",
            RefPowerSource::Default => "scan.detail.refDefault",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RefPower {
    pub dbm: f64,
    pub source: RefPowerSource,
}

/// Picks P_ref by the priority above.
///
/// `beacon_ref`: the beacon's own 1 m value and which beacon it came from.
pub fn reference_power(
    beacon_ref: Option<(f64, RefPowerSource)>,
    tx_power: Option<f64>,
    fallback: f64,
) -> RefPower {
    if let Some((dbm, source)) = beacon_ref.filter(|(v, _)| v.is_finite()) {
        return RefPower { dbm, source };
    }
    if let Some(tx) = tx_power.filter(|v| v.is_finite()) {
        return RefPower {
            dbm: tx - TX_POWER_TO_1M,
            source: RefPowerSource::TxPower,
        };
    }
    RefPower {
        dbm: fallback,
        source: RefPowerSource::Default,
    }
}

pub fn clamp_path_loss(n: f64) -> f64 {
    if !n.is_finite() {
        return DEFAULT_PATH_LOSS;
    }
    n.clamp(PATH_LOSS_MIN, PATH_LOSS_MAX)
}

/// Estimated distance in metres.
pub fn estimate_distance(rssi: f64, ref_power: f64, n: f64) -> f64 {
    10f64.powf((ref_power - rssi) / (10.0 * clamp_path_loss(n)))
}

/// "0.42 m", "3.1 m", "27 m"; "–" when not finite.
pub fn format_distance(m: f64) -> String {
    if !m.is_finite() {
        "–".to_owned()
    } else if m < 1.0 {
        format!("{m:.2} m")
    } else if m < 10.0 {
        format!("{m:.1} m")
    } else {
        format!("{} m", m.round())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn one_metre_at_reference() {
        assert!(close(estimate_distance(-59.0, -59.0, 2.5), 1.0));
    }

    #[test]
    fn log_distance_model() {
        assert!(close(estimate_distance(-84.0, -59.0, 2.5), 10.0));
        assert!(close(estimate_distance(-79.0, -59.0, 2.0), 10.0));
        assert!(close(
            estimate_distance(-49.0, -59.0, 2.0),
            10f64.powf(-0.5)
        ));
    }

    #[test]
    fn clamps_n() {
        assert_eq!(clamp_path_loss(1.0), 2.0);
        assert_eq!(clamp_path_loss(9.0), 4.0);
        assert_eq!(clamp_path_loss(f64::NAN), 2.5);
    }

    /// The source of P_ref is named (iBeacon, AltBeacon, Eddystone, Tx Power AD, default) in the
    /// reference RSSI's tooltip: every source has a dictionary entry of its own.
    #[test]
    fn every_reference_source_has_a_name() {
        let all = [
            RefPowerSource::IBeacon,
            RefPowerSource::AltBeacon,
            RefPowerSource::Eddystone,
            RefPowerSource::TxPower,
            RefPowerSource::Default,
        ];
        let names: Vec<String> = all
            .iter()
            .map(|s| crate::i18n::t(s.label_key()).into_owned())
            .collect();
        for (s, n) in all.iter().zip(&names) {
            assert_ne!(n, s.label_key(), "no dictionary entry for {s:?}");
        }
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "{names:?}");
    }

    #[test]
    fn reference_power_priority() {
        let r = |b, tx, f| reference_power(b, tx, f);
        assert_eq!(
            r(
                Some((-62.0, RefPowerSource::AltBeacon)),
                Some(4.0),
                DEFAULT_REF_POWER
            ),
            RefPower {
                dbm: -62.0,
                source: RefPowerSource::AltBeacon
            }
        );
        assert_eq!(
            r(None, Some(4.0), DEFAULT_REF_POWER),
            RefPower {
                dbm: -37.0,
                source: RefPowerSource::TxPower
            }
        );
        assert_eq!(
            r(None, None, DEFAULT_REF_POWER),
            RefPower {
                dbm: -59.0,
                source: RefPowerSource::Default
            }
        );
        assert_eq!(r(None, None, -65.0).dbm, -65.0);
    }

    #[test]
    fn formats() {
        assert_eq!(format_distance(0.423), "0.42 m");
        assert_eq!(format_distance(3.12), "3.1 m");
        assert_eq!(format_distance(27.4), "27 m");
        assert_eq!(format_distance(f64::INFINITY), "–");
    }
}
