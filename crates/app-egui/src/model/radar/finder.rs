//! Device finder logic (ARCHITECTURE §6.1). Pure, unit tested.
//!
//! BLE gives RSSI only — no angle — so the finder never claims a direction. What RSSI can
//! honestly say is whether the signal is getting stronger or weaker while the user moves:
//!
//! - Trend: a least-squares line is fitted to the SMOOTHED RSSI over the last `window_ms` of
//!   time (timestamps, not sample counts: advertising intervals vary from 20 ms to seconds).
//!   The slope (dB/s) is classified with hysteresis: ≥ +1.0 closer, ≤ −1.0 farther, within
//!   ±0.5 steady, in between the previous label is kept while the sign agrees. Fewer than 4
//!   samples or a span under 1.5 s → unknown.
//! - Signal lost: no advertisement for more than 3 s.
//! - Audio cue: beep interval shrinks geometrically from 2 s at −95 dBm to 125 ms at −40 dBm;
//!   slightly higher pitch while "closer"; silent when lost.

use crate::model::scan::ScanDevice;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FinderTrend {
    Closer,
    Farther,
    Steady,
    Unknown,
}

impl FinderTrend {
    pub fn label_key(self) -> &'static str {
        match self {
            FinderTrend::Closer => "radar.finder.closer",
            FinderTrend::Farther => "radar.finder.farther",
            FinderTrend::Steady => "radar.finder.steady",
            FinderTrend::Unknown => "radar.finder.unknown",
        }
    }
}

/// Trend window choices (user setting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TrendWindow {
    Short,
    #[default]
    Normal,
    Long,
}

impl TrendWindow {
    pub const ALL: [TrendWindow; 3] = [TrendWindow::Short, TrendWindow::Normal, TrendWindow::Long];

    pub fn ms(self) -> f64 {
        match self {
            TrendWindow::Short => 2000.0,
            TrendWindow::Normal => 4000.0,
            TrendWindow::Long => 8000.0,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            TrendWindow::Short => "short",
            TrendWindow::Normal => "normal",
            TrendWindow::Long => "long",
        }
    }

    pub fn parse(s: &str) -> Option<TrendWindow> {
        TrendWindow::ALL.into_iter().find(|w| w.id() == s)
    }

    pub fn label_key(self) -> &'static str {
        match self {
            TrendWindow::Short => "radar.finder.windowShort",
            TrendWindow::Normal => "radar.finder.windowNormal",
            TrendWindow::Long => "radar.finder.windowLong",
        }
    }
}

/// |slope| (dB/s) at or above which the trend becomes closer / farther.
pub const TREND_ENTER_DB_PER_S: f64 = 1.0;
/// |slope| (dB/s) at or below which the trend becomes steady.
pub const TREND_STEADY_DB_PER_S: f64 = 0.5;
/// Minimum samples inside the window for a trend.
pub const TREND_MIN_SAMPLES: usize = 4;
/// Minimum time between the oldest and newest sample inside the window (ms).
pub const TREND_MIN_SPAN_MS: f64 = 1500.0;
/// No advertisement for longer than this (ms) = signal lost.
pub const SIGNAL_LOST_MS: f64 = 3000.0;
/// Time span of the finder's RSSI chart (ms).
pub const FINDER_CHART_MS: f64 = 60_000.0;

/// Signal bar scale (dBm).
pub const BAR_MIN_DBM: f64 = -100.0;
pub const BAR_MAX_DBM: f64 = -30.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlopeFit {
    /// Least-squares slope, dB per second.
    pub slope: f64,
    /// Samples used.
    pub samples: usize,
    /// Newest − oldest sample time inside the window (ms).
    pub span_ms: f64,
}

/// Least-squares slope of `v` over time for samples with `end_ms − window_ms ≤ t ≤ end_ms`.
/// Samples need not be sorted or evenly spaced; non-finite values are skipped. `None` when the
/// window holds no usable spread of timestamps.
pub fn window_slope(t: &[f64], v: &[f64], end_ms: f64, window_ms: f64) -> Option<SlopeFit> {
    let from = end_ms - window_ms;
    let used = || {
        t.iter()
            .zip(v)
            .filter(move |(ti, vi)| **ti >= from && **ti <= end_ms && vi.is_finite())
    };
    let (mut count, mut sx, mut sy) = (0usize, 0.0, 0.0);
    let (mut t_min, mut t_max) = (f64::INFINITY, f64::NEG_INFINITY);
    // Pass 1: means. x is seconds relative to end_ms (small numbers → stable sums).
    for (&ti, &vi) in used() {
        count += 1;
        sx += (ti - end_ms) / 1000.0;
        sy += vi;
        t_min = t_min.min(ti);
        t_max = t_max.max(ti);
    }
    if count < 2 {
        return None;
    }
    let mx = sx / count as f64;
    let my = sy / count as f64;
    // Pass 2: centred sums.
    let (mut sxx, mut sxy) = (0.0, 0.0);
    for (&ti, &vi) in used() {
        let dx = (ti - end_ms) / 1000.0 - mx;
        sxx += dx * dx;
        sxy += dx * (vi - my);
    }
    if sxx.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return None; // all timestamps identical
    }
    Some(SlopeFit {
        slope: sxy / sxx,
        samples: count,
        span_ms: t_max - t_min,
    })
}

/// Hysteresis classification of a slope (dB/s). `prev` is the label shown so far.
pub fn classify_trend(slope: Option<f64>, prev: FinderTrend) -> FinderTrend {
    let Some(slope) = slope.filter(|s| s.is_finite()) else {
        return FinderTrend::Unknown;
    };
    if slope >= TREND_ENTER_DB_PER_S {
        return FinderTrend::Closer;
    }
    if slope <= -TREND_ENTER_DB_PER_S {
        return FinderTrend::Farther;
    }
    if slope.abs() <= TREND_STEADY_DB_PER_S {
        return FinderTrend::Steady;
    }
    // Dead band: keep "closer"/"farther" while the slope still points the same way.
    match prev {
        FinderTrend::Closer if slope > 0.0 => FinderTrend::Closer,
        FinderTrend::Farther if slope < 0.0 => FinderTrend::Farther,
        _ => FinderTrend::Steady,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrendResult {
    pub trend: FinderTrend,
    /// dB/s, `None` when unknown.
    pub slope: Option<f64>,
    pub samples: usize,
}

/// Trend of a smoothed RSSI series (`t` in ms, `v` in dBm) over the window ending at `end_ms`
/// (normally the newest sample's time). Applies the minimum sample / span rules, then hysteresis.
pub fn compute_trend(
    t: &[f64],
    v: &[f64],
    end_ms: f64,
    window_ms: f64,
    prev: FinderTrend,
) -> TrendResult {
    match window_slope(t, v, end_ms, window_ms) {
        Some(fit) if fit.samples >= TREND_MIN_SAMPLES && fit.span_ms >= TREND_MIN_SPAN_MS => {
            TrendResult {
                trend: classify_trend(Some(fit.slope), prev),
                slope: Some(fit.slope),
                samples: fit.samples,
            }
        }
        fit => TrendResult {
            trend: FinderTrend::Unknown,
            slope: None,
            samples: fit.map_or(0, |f| f.samples),
        },
    }
}

/// True when the last advertisement is older than [`SIGNAL_LOST_MS`].
pub fn is_signal_lost(last_seen_ms: f64, now_ms: f64) -> bool {
    now_ms - last_seen_ms > SIGNAL_LOST_MS
}

/// Peak hold: the strongest value among samples newer than `after_ms`, combined with `peak`.
/// Returns the new peak and the newest timestamp seen (pass it back as `after_ms` next time).
pub fn update_peak(peak: Option<f64>, t: &[f64], v: &[f64], after_ms: f64) -> (Option<f64>, f64) {
    let mut p = peak;
    let mut last = after_ms;
    for (&ti, &vi) in t.iter().zip(v) {
        if ti.partial_cmp(&after_ms) != Some(std::cmp::Ordering::Greater) || !vi.is_finite() {
            continue;
        }
        if p.is_none_or(|p| vi > p) {
            p = Some(vi);
        }
        if ti > last {
            last = ti;
        }
    }
    (p, last)
}

/// Position of an RSSI value on the signal bar, 0 … 1.
pub fn bar_fraction(rssi: f64) -> f64 {
    if !rssi.is_finite() {
        return 0.0;
    }
    ((rssi - BAR_MIN_DBM) / (BAR_MAX_DBM - BAR_MIN_DBM)).clamp(0.0, 1.0)
}

// ───────────────────────────── audio cue ─────────────────────────────

pub const BEEP_RSSI_WEAK: f64 = -95.0;
pub const BEEP_RSSI_STRONG: f64 = -40.0;
/// Interval between beeps at (and below) BEEP_RSSI_WEAK: 1 beep per 2 s.
pub const BEEP_SLOW_MS: f64 = 2000.0;
/// Interval at (and above) BEEP_RSSI_STRONG: 8 beeps per second.
pub const BEEP_FAST_MS: f64 = 125.0;
pub const BEEP_BASE_HZ: f64 = 880.0;
/// Pitch factor while "closer" (≈ +3 semitones).
pub const BEEP_CLOSER_FACTOR: f64 = 1.19;
/// Length of one beep (ms).
pub const BEEP_LENGTH_MS: f64 = 45.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FinderVolume {
    Low,
    #[default]
    Medium,
    High,
}

impl FinderVolume {
    pub const ALL: [FinderVolume; 3] =
        [FinderVolume::Low, FinderVolume::Medium, FinderVolume::High];

    /// Peak gain of a beep (`BEEP_GAIN`).
    pub fn gain(self) -> f64 {
        match self {
            FinderVolume::Low => 0.04,
            FinderVolume::Medium => 0.1,
            FinderVolume::High => 0.22,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            FinderVolume::Low => "low",
            FinderVolume::Medium => "medium",
            FinderVolume::High => "high",
        }
    }

    pub fn parse(s: &str) -> Option<FinderVolume> {
        FinderVolume::ALL.into_iter().find(|v| v.id() == s)
    }

    pub fn label_key(self) -> &'static str {
        match self {
            FinderVolume::Low => "radar.finder.volumeLow",
            FinderVolume::Medium => "radar.finder.volumeMedium",
            FinderVolume::High => "radar.finder.volumeHigh",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeepParams {
    pub interval_ms: f64,
    pub freq_hz: f64,
}

/// What the next beep should be for the current reading, or `None` for silence (signal lost or
/// no reading). The interval is geometric in dBm, so every few dB feel like the same step.
pub fn beep_params(rssi: Option<f64>, trend: FinderTrend, lost: bool) -> Option<BeepParams> {
    let rssi = rssi.filter(|r| r.is_finite())?;
    if lost {
        return None;
    }
    let k = ((rssi - BEEP_RSSI_WEAK) / (BEEP_RSSI_STRONG - BEEP_RSSI_WEAK)).clamp(0.0, 1.0);
    let interval_ms = BEEP_SLOW_MS * (BEEP_FAST_MS / BEEP_SLOW_MS).powf(k);
    let freq_hz = if trend == FinderTrend::Closer {
        BEEP_BASE_HZ * BEEP_CLOSER_FACTOR
    } else {
        BEEP_BASE_HZ
    };
    Some(BeepParams {
        interval_ms,
        freq_hz,
    })
}

// ───────────────────────────── tracker (data part) ─────────────────────────────

/// Series for the finder chart: x in seconds relative to now (−60 … 0).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FinderSeries {
    pub x: Vec<f64>,
    pub raw: Vec<f64>,
    pub smooth: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FinderSnapshot {
    pub now: f64,
    /// A record exists for the target.
    pub present: bool,
    pub lost: bool,
    pub trend: FinderTrend,
    pub slope: Option<f64>,
    pub peak: Option<f64>,
    pub series: FinderSeries,
}

/// Running state of one finder session: hysteresis memory and peak hold.
#[derive(Debug, Clone, PartialEq)]
pub struct FinderTracker {
    pub address: String,
    prev: FinderTrend,
    peak: Option<f64>,
    /// Newest sample time already folded into `peak`.
    peak_ts: f64,
}

impl FinderTracker {
    /// The peak starts at the reading when the finder opens; later samples can only raise it.
    pub fn new(address: &str, d: Option<&ScanDevice>) -> FinderTracker {
        FinderTracker {
            address: address.to_owned(),
            prev: FinderTrend::Unknown,
            peak: d.map(|d| d.rssi_smooth),
            peak_ts: d.map_or(f64::NEG_INFINITY, |d| d.last_seen),
        }
    }

    /// "Reset peak": back to the current reading.
    pub fn reset_peak(&mut self, d: Option<&ScanDevice>) {
        self.peak = d.map(|d| d.rssi_smooth);
        self.peak_ts = d.map_or(f64::NEG_INFINITY, |d| d.last_seen);
    }

    pub fn snapshot(&mut self, d: Option<&ScanDevice>, now: f64, window_ms: f64) -> FinderSnapshot {
        let Some(d) = d else {
            self.prev = FinderTrend::Unknown;
            return FinderSnapshot {
                now,
                present: false,
                lost: true,
                trend: FinderTrend::Unknown,
                slope: None,
                peak: self.peak,
                series: FinderSeries::default(),
            };
        };
        let n = d.history.len();
        let (mut t, mut raw, mut smooth) = (
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
        );
        for s in d.history.iter() {
            t.push(s.ts_ms);
            raw.push(f64::from(s.raw));
            smooth.push(f64::from(s.smooth));
        }
        (self.peak, self.peak_ts) = update_peak(self.peak, &t, &smooth, self.peak_ts);
        let lost = is_signal_lost(d.last_seen, now);
        let (trend, slope) = if lost {
            (FinderTrend::Unknown, None)
        } else {
            let r = compute_trend(&t, &smooth, d.last_seen, window_ms, self.prev);
            (r.trend, r.slope)
        };
        self.prev = trend;
        let from = now - FINDER_CHART_MS;
        let mut series = FinderSeries::default();
        for i in 0..t.len() {
            if t[i] < from {
                continue;
            }
            series.x.push((t[i] - now) / 1000.0);
            series.raw.push(raw[i]);
            series.smooth.push(smooth[i]);
        }
        FinderSnapshot {
            now,
            present: true,
            lost,
            trend,
            slope,
            peak: self.peak,
            series,
        }
    }
}

/// "+1.3" / "−0.8" / "±0.0" / "—".
pub fn format_rate(slope: Option<f64>) -> String {
    let Some(s) = slope else {
        return "—".to_owned();
    };
    let v = if s.abs() < 0.05 { 0.0 } else { s };
    let sign = if v > 0.0 {
        "+"
    } else if v < 0.0 {
        "−"
    } else {
        "±"
    };
    format!("{sign}{:.1}", v.abs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::scan::rssi::RssiSmoother;

    /// Deterministic PRNG (mulberry32).
    struct Rng(u32);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x6d2b_79f5);
            let mut t = self.0;
            t = (t ^ (t >> 15)).wrapping_mul(t | 1);
            t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
            f64::from(t ^ (t >> 14)) / 4_294_967_296.0
        }
        fn gauss(&mut self) -> f64 {
            (-2.0 * (1.0 - self.next()).ln()).sqrt()
                * (2.0 * std::f64::consts::PI * self.next()).cos()
        }
    }

    /// Samples of a linear signal v = v0 + slope·t at the given times (ms).
    fn linear(times: &[f64], v0: f64, slope: f64) -> (Vec<f64>, Vec<f64>) {
        let t0 = times.iter().copied().fold(f64::INFINITY, f64::min);
        (
            times.to_vec(),
            times
                .iter()
                .map(|ms| v0 + slope * (ms - t0) / 1000.0)
                .collect(),
        )
    }

    fn every(from: f64, to: f64, step: f64) -> Vec<f64> {
        let mut out = Vec::new();
        let mut x = from;
        while x <= to + 1e-9 {
            out.push(x);
            x += step;
        }
        out
    }

    fn close(a: f64, b: f64, digits: i32) -> bool {
        (a - b).abs() < 10f64.powi(-digits) / 2.0
    }

    /// JavaScript `Math.round` (halves toward +∞).
    fn js_round(x: f64) -> f64 {
        (x + 0.5).floor()
    }

    // ── windowSlope ──

    #[test]
    fn recovers_a_linear_slope_from_evenly_spaced_samples() {
        let (t, v) = linear(&every(0.0, 4000.0, 100.0), -70.0, 2.0);
        let fit = window_slope(&t, &v, 4000.0, 4000.0).expect("fit");
        assert!(close(fit.slope, 2.0, 6));
        assert_eq!(fit.samples, 41);
        assert!(close(fit.span_ms, 4000.0, 6));
    }

    #[test]
    fn is_time_based_irregular_spacing_gives_the_same_slope() {
        let mut r = Rng(7);
        let mut times = Vec::new();
        let mut ts = 1_700_000_000_000.0; // realistic epoch ms
        for _ in 0..60 {
            ts += if r.next() < 0.7 {
                20.0 + r.next() * 30.0
            } else {
                500.0 + r.next() * 2500.0
            };
            times.push(ts);
        }
        let (t, v) = linear(&times, -80.0, -1.7);
        let end = *times.last().expect("samples");
        let fit = window_slope(&t, &v, end, 8000.0).expect("fit");
        assert!(close(fit.slope, -1.7, 6), "{}", fit.slope);
    }

    #[test]
    fn handles_duplicate_timestamps() {
        let times: Vec<f64> = every(0.0, 3000.0, 500.0)
            .into_iter()
            .flat_map(|x| [x, x, x])
            .collect();
        let (t, v) = linear(&times, -60.0, 1.25);
        let fit = window_slope(&t, &v, 3000.0, 4000.0).expect("fit");
        assert!(close(fit.slope, 1.25, 6));
        // all at one instant → no slope
        assert_eq!(
            window_slope(&[1000.0; 4], &[-60.0, -61.0, -59.0, -60.0], 1000.0, 4000.0),
            None
        );
    }

    #[test]
    fn only_uses_samples_inside_the_window_and_skips_non_finite_values() {
        let t = [0.0, 1000.0, 5000.0, 6000.0, 7000.0, 8000.0, 9000.0, 20000.0];
        let v = [-20.0, -20.0, -70.0, -69.0, f64::NAN, -67.0, -66.0, -20.0];
        let fit = window_slope(&t, &v, 9000.0, 4000.0).expect("fit");
        assert_eq!(fit.samples, 4);
        assert!(close(fit.slope, 1.0, 6));
    }

    #[test]
    fn does_not_need_sorted_input() {
        let (t, v) = linear(&[3000.0, 0.0, 2000.0, 1000.0, 4000.0], -70.0, -2.0);
        let fit = window_slope(&t, &v, 4000.0, 4000.0).expect("fit");
        assert!(close(fit.slope, -2.0, 6));
    }

    // ── classifyTrend (hysteresis) ──

    #[test]
    fn enters_closer_farther_at_one_and_steady_inside_half() {
        use FinderTrend::*;
        assert_eq!(classify_trend(Some(1.0), Steady), Closer);
        assert_eq!(classify_trend(Some(-1.0), Steady), Farther);
        assert_eq!(classify_trend(Some(0.5), Closer), Steady);
        assert_eq!(classify_trend(Some(-0.2), Farther), Steady);
        assert_eq!(classify_trend(None, Closer), Unknown);
    }

    #[test]
    fn keeps_the_previous_label_in_the_band_while_the_sign_agrees() {
        use FinderTrend::*;
        assert_eq!(classify_trend(Some(0.8), Closer), Closer);
        assert_eq!(classify_trend(Some(-0.8), Farther), Farther);
        assert_eq!(classify_trend(Some(0.8), Steady), Steady);
        assert_eq!(classify_trend(Some(-0.8), Steady), Steady);
        // band with the opposite sign or no history → steady, never a reversed label
        assert_eq!(classify_trend(Some(-0.8), Closer), Steady);
        assert_eq!(classify_trend(Some(0.8), Farther), Steady);
        assert_eq!(classify_trend(Some(0.8), Unknown), Steady);
    }

    // ── computeTrend ──

    #[test]
    fn needs_four_samples_spanning_one_and_a_half_seconds() {
        let (t, v) = linear(&[0.0, 1000.0, 2000.0], -70.0, 3.0);
        assert_eq!(
            compute_trend(&t, &v, 2000.0, 4000.0, FinderTrend::Steady).trend,
            FinderTrend::Unknown
        );
        let (t, v) = linear(&every(0.0, 1400.0, 100.0), -70.0, 3.0);
        assert_eq!(
            compute_trend(&t, &v, 1400.0, 4000.0, FinderTrend::Steady).trend,
            FinderTrend::Unknown
        );
        let (t, v) = linear(&every(0.0, 1500.0, 500.0), -70.0, 3.0);
        let r = compute_trend(&t, &v, 1500.0, 4000.0, FinderTrend::Steady);
        assert_eq!(r.trend, FinderTrend::Closer);
        assert!(close(r.slope.expect("slope"), 3.0, 6));
    }

    #[test]
    fn works_for_a_slow_one_second_advertiser() {
        let (t, v) = linear(&every(0.0, 10_000.0, 1000.0), -60.0, -1.5);
        assert_eq!(
            compute_trend(
                &t,
                &v,
                10_000.0,
                TrendWindow::Normal.ms(),
                FinderTrend::Unknown
            )
            .trend,
            FinderTrend::Farther
        );
    }

    #[test]
    fn classifies_a_noisy_flat_signal_as_steady() {
        let mut r = Rng(3);
        let mut sm = RssiSmoother::default();
        let (mut t, mut v) = (Vec::new(), Vec::new());
        let mut ms = 0.0;
        while ms <= 20_000.0 {
            t.push(ms);
            v.push(sm.push(js_round(-70.0 + r.gauss() * 2.5)));
            ms += 100.0;
        }
        let mut prev = FinderTrend::Unknown;
        let mut seen = std::collections::HashSet::new();
        let mut end = 6000.0;
        while end <= 20_000.0 {
            prev = compute_trend(&t, &v, end, TrendWindow::Normal.ms(), prev).trend;
            seen.insert(prev);
            end += 200.0;
        }
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), [FinderTrend::Steady]);
    }

    /// Simulation of the simulator's "Walker" device: 0.5 m → 15 m → 0.5 m over
    /// 50 s, 200 ms advertising, path loss n = 2.4, 2.2 dB Gaussian noise + slow fading random
    /// walk, packet loss, and a scan response (same RSSI ± 1 dB, ~1 ms later) for 85 % of
    /// adverts. The finder must show all three states within a minute, without flickering.
    fn simulate(seed: u32) -> Vec<FinderTrend> {
        let mut r = Rng(seed);
        let mut sm = RssiSmoother::default();
        let (mut t, mut v) = (Vec::new(), Vec::new());
        let mut fade: f64 = 0.0;
        let mut ms = 0.0;
        while ms <= 60_000.0 {
            let dist = (7.75
                + 7.25
                    * (2.0 * std::f64::consts::PI * ms / 1000.0 / 50.0
                        - std::f64::consts::PI / 2.0)
                        .sin())
            .max(0.1);
            fade = (fade * 0.97 + r.gauss() * 0.8).clamp(-10.0, 4.0);
            let rssi = js_round(
                (-59.0 - 24.0 * dist.log10() + r.gauss() * 2.2 + fade).clamp(-104.0, -20.0),
            );
            let loss = if rssi < -95.0 {
                0.6
            } else if rssi < -88.0 {
                0.3
            } else {
                0.08
            };
            if r.next() >= loss {
                t.push(ms);
                v.push(sm.push(rssi));
                if r.next() < 0.85 {
                    t.push(ms + 1.0);
                    v.push(sm.push(rssi + js_round(r.gauss())));
                }
            }
            ms += 200.0 + r.next() * 10.0;
        }
        let mut timeline = Vec::new();
        let mut prev = FinderTrend::Unknown;
        let mut now = 0.0;
        while now <= 60_000.0 {
            // window ends at the newest sample received by `now`
            let end = t
                .iter()
                .copied()
                .filter(|&x| x <= now)
                .fold(f64::NEG_INFINITY, f64::max);
            prev = compute_trend(&t, &v, end, TrendWindow::Normal.ms(), prev).trend;
            timeline.push(prev);
            now += 200.0;
        }
        timeline
    }

    #[test]
    fn walking_device_shows_closer_farther_and_steady() {
        for seed in 1..=5 {
            let tl = simulate(seed);
            let count =
                |s: FinderTrend, part: &[FinderTrend]| part.iter().filter(|&&x| x == s).count();
            assert!(count(FinderTrend::Closer, &tl) > 10, "seed {seed}");
            assert!(count(FinderTrend::Farther, &tl) > 10, "seed {seed}");
            assert!(count(FinderTrend::Steady, &tl) > 5, "seed {seed}");
            // walking away (0–25 s) is mostly "farther", walking back (25–50 s) mostly "closer"
            let away = &tl[15..110];
            let back = &tl[140..235];
            assert!(
                count(FinderTrend::Farther, away) > count(FinderTrend::Closer, away) * 3,
                "seed {seed}"
            );
            assert!(
                count(FinderTrend::Closer, back) > count(FinderTrend::Farther, back) * 3,
                "seed {seed}"
            );
        }
    }

    // ── helpers ──

    #[test]
    fn signal_lost_after_three_seconds() {
        assert!(!is_signal_lost(10_000.0, 13_000.0));
        assert!(is_signal_lost(10_000.0, 13_001.0));
    }

    #[test]
    fn peak_hold_takes_the_strongest_new_sample() {
        let r = update_peak(None, &[1.0, 2.0, 3.0], &[-70.0, -60.0, -65.0], 0.0);
        assert_eq!(r, (Some(-60.0), 3.0));
        let r = update_peak(
            r.0,
            &[1.0, 2.0, 3.0, 4.0],
            &[-40.0, -60.0, -65.0, -62.0],
            r.1,
        ); // -40 is old
        assert_eq!(r, (Some(-60.0), 4.0));
        let r = update_peak(r.0, &[4.0, 5.0], &[-62.0, -55.0], r.1);
        assert_eq!(r.0, Some(-55.0));
    }

    #[test]
    fn bar_fraction_is_clamped() {
        assert_eq!(bar_fraction(-100.0), 0.0);
        assert_eq!(bar_fraction(-30.0), 1.0);
        assert!(close(bar_fraction(-65.0), 0.5, 2));
        assert_eq!(bar_fraction(-120.0), 0.0);
        assert_eq!(bar_fraction(-10.0), 1.0);
        assert_eq!(bar_fraction(f64::NAN), 0.0);
    }

    // ── beepParams ──

    #[test]
    fn beep_is_silent_when_lost_or_unknown() {
        assert_eq!(beep_params(Some(-60.0), FinderTrend::Steady, true), None);
        assert_eq!(beep_params(None, FinderTrend::Steady, false), None);
    }

    #[test]
    fn beep_interval_from_two_seconds_to_125_ms_monotonic_clamped() {
        let iv = |rssi: f64, tr| {
            beep_params(Some(rssi), tr, false)
                .expect("params")
                .interval_ms
        };
        assert!(close(iv(-95.0, FinderTrend::Steady), BEEP_SLOW_MS, 2));
        assert!(close(iv(-40.0, FinderTrend::Steady), BEEP_FAST_MS, 2));
        assert!(close(iv(-110.0, FinderTrend::Steady), BEEP_SLOW_MS, 2));
        assert!(close(iv(-25.0, FinderTrend::Steady), BEEP_FAST_MS, 2));
        assert_eq!(BEEP_FAST_MS, 125.0);
        let mut last = f64::INFINITY;
        let mut rssi = -95.0;
        while rssi <= -40.0 {
            let x = iv(rssi, FinderTrend::Farther);
            assert!(x < last);
            last = x;
            rssi += 5.0;
        }
        // geometric: the midpoint is the geometric mean (500 ms)
        assert!(close(iv(-67.5, FinderTrend::Steady), 500.0, 2));
    }

    #[test]
    fn beep_pitch_is_slightly_higher_only_while_closer() {
        let f = |tr| beep_params(Some(-60.0), tr, false).expect("params").freq_hz;
        assert_eq!(f(FinderTrend::Steady), BEEP_BASE_HZ);
        assert_eq!(f(FinderTrend::Farther), BEEP_BASE_HZ);
        assert!(close(
            f(FinderTrend::Closer),
            BEEP_BASE_HZ * BEEP_CLOSER_FACTOR,
            2
        ));
    }

    // ── tracker (snapshot) ──

    fn device_with(samples: &[(f64, i16)]) -> ScanDevice {
        let mut it = samples.iter();
        let &(ts, rssi) = it.next().expect("one sample");
        let mut d = ScanDevice::new(ble_core::types::AdvReport {
            ts_ms: ts,
            rssi,
            ..crate::model::scan::adv("AA:BB:CC:DD:EE:01")
        });
        for &(ts, rssi) in it {
            d.apply(ble_core::types::AdvReport {
                ts_ms: ts,
                rssi,
                ..crate::model::scan::adv("AA:BB:CC:DD:EE:01")
            });
        }
        d
    }

    #[test]
    fn tracker_reports_trend_peak_series_and_loss() {
        // −80 dBm rising 2 dB/s, a sample every 250 ms for 6 s.
        let samples: Vec<(f64, i16)> = (0..=24)
            .map(|i| {
                (
                    100_000.0 + f64::from(i) * 250.0,
                    (-80.0 + f64::from(i) * 0.5) as i16,
                )
            })
            .collect();
        let d = device_with(&samples[..1]);
        let mut tr = FinderTracker::new(&d.address, Some(&d));
        assert_eq!(tr.peak, Some(-80.0));
        let d = device_with(&samples);
        let snap = tr.snapshot(Some(&d), 106_100.0, TrendWindow::Normal.ms());
        assert!(snap.present && !snap.lost);
        assert_eq!(snap.trend, FinderTrend::Closer);
        assert!(snap.peak.expect("peak") > -80.0);
        assert_eq!(snap.series.x.len(), d.history.len());
        assert!(snap.series.x.iter().all(|&x| (-60.0..=0.0).contains(&x)));
        // 3 s later without adverts: lost, trend unknown, peak kept.
        let lost = tr.snapshot(Some(&d), 109_200.0, TrendWindow::Normal.ms());
        assert!(lost.lost);
        assert_eq!(lost.trend, FinderTrend::Unknown);
        assert_eq!(lost.peak, snap.peak);
        tr.reset_peak(Some(&d));
        assert_eq!(tr.peak, Some(d.rssi_smooth));
        // Record gone (list cleared).
        let gone = tr.snapshot(None, 110_000.0, TrendWindow::Normal.ms());
        assert!(!gone.present && gone.lost);
        assert!(gone.series.x.is_empty());
    }

    #[test]
    fn rate_format() {
        assert_eq!(format_rate(None), "—");
        assert_eq!(format_rate(Some(1.26)), "+1.3");
        assert_eq!(format_rate(Some(-0.84)), "−0.8");
        assert_eq!(format_rate(Some(0.04)), "±0.0");
    }
}
