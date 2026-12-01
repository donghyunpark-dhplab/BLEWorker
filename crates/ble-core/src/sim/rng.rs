//! Small deterministic PRNG (xorshift64*) and the simulation clock. No dependencies.

use std::time::Duration;

use tokio::time::Instant;

use crate::packet_log::now_ms;

/// xorshift64* seeded through splitmix64 (so nearby seeds give unrelated streams).
#[derive(Debug, Clone)]
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        // xorshift must not start at 0.
        Self(if z == 0 { 0x2545_F491_4F6C_DD1D } else { z })
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in `[0, 1)`.
    pub(crate) fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `[lo, hi)`.
    pub(crate) fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + self.f64() * (hi - lo)
    }

    /// Uniform in `0..n` (`0` when `n == 0`).
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next_u64() % n }
    }

    pub(crate) fn chance(&mut self, p: f64) -> bool {
        self.f64() < p
    }

    /// Standard normal (Box–Muller).
    pub(crate) fn gauss(&mut self) -> f64 {
        let u = 1.0 - self.f64(); // (0, 1]
        let v = self.f64();
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }

    /// Random duration in `[lo_ms, hi_ms)`.
    pub(crate) fn millis(&mut self, lo_ms: f64, hi_ms: f64) -> Duration {
        Duration::from_secs_f64(self.range(lo_ms, hi_ms).max(0.0) / 1000.0)
    }

    /// Independent child generator.
    pub(crate) fn fork(&mut self, salt: u64) -> Rng {
        Rng::new(self.next_u64() ^ salt)
    }
}

/// FNV-1a over a string (per-address seeds that do not depend on the backend seed).
pub(crate) fn fnv1a(s: &str) -> u64 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    u64::from(h)
}

/// Seed for [`super::SimBackend::new`]: wall-clock nanoseconds.
pub(crate) fn time_seed() -> u64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as u64 ^ 0x5DEE_CE66_D1CE_4E5B,
        Err(_) => 0x5DEE_CE66_D1CE_4E5B,
    }
}

/// Simulation time: tokio's clock (so tests can pause it) anchored to the wall clock at
/// creation. In a normal run `wall_ms(Instant::now())` equals [`now_ms`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct SimClock {
    t0: Instant,
    wall0: f64,
}

impl SimClock {
    pub(crate) fn new() -> Self {
        Self {
            t0: Instant::now(),
            wall0: now_ms(),
        }
    }

    /// Seconds since creation.
    pub(crate) fn elapsed_s(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.t0).as_secs_f64()
    }

    /// Unix ms of `at`.
    pub(crate) fn wall_ms(&self, at: Instant) -> f64 {
        self.wall0 + self.elapsed_s(at) * 1000.0
    }

    pub(crate) fn now_s(&self) -> f64 {
        self.elapsed_s(Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_and_in_range() {
        let mut a = Rng::new(42);
        let mut b = Rng::new(42);
        for _ in 0..1000 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        let mut r = Rng::new(0);
        for _ in 0..10_000 {
            let x = r.f64();
            assert!((0.0..1.0).contains(&x));
            assert!(r.below(7) < 7);
            assert!(r.gauss().is_finite());
        }
        assert_ne!(Rng::new(1).next_u64(), Rng::new(2).next_u64());
        assert_eq!(fnv1a("a"), fnv1a("a"));
        assert_ne!(fnv1a("a"), fnv1a("b"));
    }
}
