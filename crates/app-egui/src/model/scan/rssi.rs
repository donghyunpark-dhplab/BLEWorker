//! RSSI processing (ARCHITECTURE §6):
//! - [`RssiSmoother`]: median of the last 5 raw samples → EMA (α = 0.25).
//! - [`RssiHistory`]: fixed-capacity ring buffer of (time, raw, smoothed) samples, allocated
//!   once, no per-sample allocation. Default capacity 600.

use std::collections::VecDeque;

pub const MEDIAN_WINDOW: usize = 5;
pub const EMA_ALPHA: f64 = 0.25;
pub const HISTORY_CAPACITY: usize = 600;

/// Median of a small slice (not mutated). `NaN` when empty.
pub fn median(values: &[f64]) -> f64 {
    let n = values.len();
    if n == 0 {
        return f64::NAN;
    }
    // Small windows (smoother 5, interval estimate 16) sort a stack copy: no allocation.
    let mut stack = [0.0; 32];
    let mut heap = Vec::new();
    let a: &mut [f64] = if n <= stack.len() {
        stack[..n].copy_from_slice(values);
        &mut stack[..n]
    } else {
        heap.extend_from_slice(values);
        &mut heap
    };
    a.sort_unstable_by(f64::total_cmp);
    let mid = n / 2;
    if n % 2 == 1 {
        a[mid]
    } else {
        (a[mid - 1] + a[mid]) / 2.0
    }
}

#[derive(Debug, Clone)]
pub struct RssiSmoother {
    window: VecDeque<f64>,
    ema: Option<f64>,
    alpha: f64,
}

impl Default for RssiSmoother {
    fn default() -> Self {
        RssiSmoother {
            window: VecDeque::with_capacity(MEDIAN_WINDOW + 1),
            ema: None,
            alpha: EMA_ALPHA,
        }
    }
}

impl RssiSmoother {
    /// Adds a raw sample and returns the new smoothed value.
    pub fn push(&mut self, rssi: f64) -> f64 {
        self.window.push_back(rssi);
        if self.window.len() > MEDIAN_WINDOW {
            self.window.pop_front();
        }
        // The window never exceeds MEDIAN_WINDOW: median on a stack copy, no allocation.
        let mut buf = [0.0; MEDIAN_WINDOW];
        let n = self.window.len().min(MEDIAN_WINDOW);
        for (dst, src) in buf.iter_mut().zip(&self.window) {
            *dst = *src;
        }
        let m = median(&buf[..n]);
        let next = match self.ema {
            None => m,
            Some(e) => e + self.alpha * (m - e),
        };
        self.ema = Some(next);
        next
    }

    /// Current smoothed value, `None` before the first sample.
    #[cfg_attr(not(test), allow(dead_code, reason = "radar finder (stage 3)"))]
    pub fn value(&self) -> Option<f64> {
        self.ema
    }

    #[cfg_attr(not(test), allow(dead_code, reason = "radar finder (stage 3)"))]
    pub fn reset(&mut self) {
        self.window.clear();
        self.ema = None;
    }
}

/// One history sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RssiSample {
    pub ts_ms: f64,
    pub raw: f32,
    pub smooth: f32,
}

/// Ring buffer of RSSI samples; the oldest is overwritten when full.
#[derive(Debug, Clone)]
pub struct RssiHistory {
    buf: Vec<RssiSample>,
    capacity: usize,
    start: usize,
}

impl Default for RssiHistory {
    fn default() -> Self {
        RssiHistory::new(HISTORY_CAPACITY)
    }
}

impl RssiHistory {
    pub fn new(capacity: usize) -> RssiHistory {
        let capacity = capacity.max(1);
        RssiHistory {
            buf: Vec::with_capacity(capacity),
            capacity,
            start: 0,
        }
    }

    #[cfg_attr(not(test), allow(dead_code, reason = "used by tests"))]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    #[cfg_attr(not(test), allow(dead_code, reason = "used by tests"))]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn push(&mut self, ts_ms: f64, raw: f64, smooth: f64) {
        let s = RssiSample {
            ts_ms,
            raw: raw as f32,
            smooth: smooth as f32,
        };
        if self.buf.len() < self.capacity {
            self.buf.push(s);
        } else {
            self.buf[self.start] = s;
            self.start = (self.start + 1) % self.capacity;
        }
    }

    #[cfg_attr(not(test), allow(dead_code, reason = "radar finder (stage 3)"))]
    pub fn clear(&mut self) {
        self.buf.clear();
        self.start = 0;
    }

    /// Sample `i` (0 = oldest).
    #[cfg_attr(not(test), allow(dead_code, reason = "radar finder (stage 3)"))]
    pub fn at(&self, i: usize) -> Option<RssiSample> {
        if i >= self.buf.len() {
            return None;
        }
        Some(self.buf[(self.start + i) % self.buf.len()])
    }

    /// Samples oldest first.
    pub fn iter(&self) -> impl Iterator<Item = RssiSample> + '_ {
        let (head, tail) = self.buf.split_at(self.start);
        tail.iter().chain(head.iter()).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_odd_even_empty() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]), 2.5);
        assert!(median(&[]).is_nan());
    }

    #[test]
    fn smoother_starts_at_first_sample() {
        let mut s = RssiSmoother::default();
        assert_eq!(s.value(), None);
        assert_eq!(s.push(-60.0), -60.0);
    }

    #[test]
    fn smoother_rejects_single_outliers() {
        let mut s = RssiSmoother::default();
        for _ in 0..5 {
            s.push(-60.0);
        }
        assert_eq!(s.push(-95.0), -60.0);
    }

    #[test]
    fn smoother_applies_ema_on_median() {
        let mut s = RssiSmoother::default();
        s.push(-60.0);
        assert!((s.push(-80.0) - -62.5).abs() < 1e-9);
        assert!((s.push(-80.0) - -66.875).abs() < 1e-9);
    }

    #[test]
    fn smoother_converges_and_resets() {
        let mut s = RssiSmoother::default();
        for _ in 0..10 {
            s.push(-50.0);
        }
        let mut v = 0.0;
        for _ in 0..40 {
            v = s.push(-80.0);
        }
        assert!((v - -80.0).abs() < 0.05);
        s.reset();
        assert_eq!(s.value(), None);
    }

    #[test]
    fn history_keeps_newest_in_order() {
        let mut h = RssiHistory::new(3);
        for i in 1..=5 {
            let i = f64::from(i);
            h.push(i * 1000.0, -i, -i - 0.5);
        }
        assert_eq!(h.len(), 3);
        assert_eq!(
            h.at(0),
            Some(RssiSample {
                ts_ms: 3000.0,
                raw: -3.0,
                smooth: -3.5
            })
        );
        assert_eq!(h.at(3), None);
        let t: Vec<f64> = h.iter().map(|s| s.ts_ms / 1000.0).collect();
        assert_eq!(t, [3.0, 4.0, 5.0]);
        let raw: Vec<f32> = h.iter().map(|s| s.raw).collect();
        assert_eq!(raw, [-3.0, -4.0, -5.0]);
        h.clear();
        assert!(h.is_empty());
    }

    #[test]
    fn history_defaults_to_600() {
        let mut h = RssiHistory::default();
        for i in 0..700 {
            h.push(f64::from(i), -50.0, -50.0);
        }
        assert_eq!(h.capacity(), 600);
        assert_eq!(h.len(), 600);
        assert_eq!(h.at(0).map(|s| s.ts_ms), Some(100.0));
    }
}
