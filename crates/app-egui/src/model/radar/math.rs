//! Radar geometry (ARCHITECTURE §6). Pure functions, unit tested.
//!
//! Only the radius is physical (estimated distance); the bearing is a stable hash of the
//! address so a device always appears in the same direction. It is NOT the real direction.

use std::f64::consts::{PI, TAU};

/// Ring distances in metres (log scale).
pub const RADAR_RINGS: [f64; 7] = [0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0];
/// Selectable maximum ranges (m).
pub const RADAR_RANGES: [u32; 5] = [2, 5, 10, 20, 50];
/// Distance mapped to the centre of the radar (m). Anything closer sits at the inner limit.
pub const RADAR_MIN_DISTANCE: f64 = 0.25;
/// Radius (fraction of R) used for the minimum distance.
pub const RADAR_INNER: f64 = 0.04;
/// Sweep period (ms).
pub const SWEEP_PERIOD_MS: f64 = 4000.0;

/// 32-bit FNV-1a hash over the UTF-16 code units of `s` (like JavaScript's `charCodeAt`).
pub fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for c in s.encode_utf16() {
        h ^= u32::from(c);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Stable bearing in [0, 2π) for an address. Case and separators are ignored, so
/// "aa:bb:…" and "AA-BB-…" map to the same angle. A final avalanche step spreads addresses that
/// differ only in the last byte across the circle.
pub fn address_angle(address: &str) -> f64 {
    let hex: String = address
        .chars()
        .map(|c| c.to_ascii_uppercase())
        .filter(char::is_ascii_hexdigit)
        .collect();
    let mut h = fnv1a(&hex);
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    f64::from(h) / 4_294_967_296.0 * TAU
}

/// Log-scale radius in px for a distance (with the default minimum distance
/// and inner fraction). Returns `(radius, out_of_range)`.
pub fn distance_to_radius(d: f64, max_range: f64, radius_px: f64) -> (f64, bool) {
    let lo = RADAR_MIN_DISTANCE.log10();
    let hi = max_range.max(RADAR_MIN_DISTANCE * 2.0).log10();
    if !d.is_finite() || d <= RADAR_MIN_DISTANCE {
        return (RADAR_INNER * radius_px, false);
    }
    let f = (d.log10() - lo) / (hi - lo);
    if f >= 1.0 {
        return (radius_px, d > max_range * 1.0001);
    }
    ((RADAR_INNER + (1.0 - RADAR_INNER) * f) * radius_px, false)
}

/// Rings to draw for a maximum range (always includes the max range itself).
pub fn rings_for(max_range: f64) -> Vec<f64> {
    let mut rings: Vec<f64> = RADAR_RINGS
        .iter()
        .copied()
        .filter(|&r| r < max_range)
        .collect();
    rings.push(max_range);
    rings
}

/// Blip radius (px) from RSSI: −100 dBm → 3 px, −35 dBm → 9 px.
pub fn blip_radius(rssi: f64) -> f64 {
    let f = ((rssi + 100.0) / 65.0).clamp(0.0, 1.0);
    3.0 + f * 6.0
}

/// Shortest signed angular difference a − b, in (−π, π].
pub fn angle_diff(a: f64, b: f64) -> f64 {
    let mut d = (a - b) % TAU;
    if d <= -PI {
        d += TAU;
    }
    if d > PI {
        d -= TAU;
    }
    d
}

// ───────────────────────────── label placement ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LabelRequest<K> {
    pub id: K,
    /// Blip centre.
    pub x: f32,
    pub y: f32,
    /// Blip radius (labels keep clear of it).
    pub r: f32,
    /// Label box size.
    pub w: f32,
    pub h: f32,
    /// Higher = placed first (selected, strong signal...).
    pub priority: f32,
}

pub fn rects_overlap(a: &Rect, b: &Rect, pad: f32) -> bool {
    a.x < b.x + b.w + pad && b.x < a.x + a.w + pad && a.y < b.y + b.h + pad && b.y < a.y + a.h + pad
}

/// Greedy label de-overlap: in priority order, tries right / left / above / below the blip
/// (then diagonals) and takes the first position that overlaps neither an already placed label
/// nor another blip and stays inside `bounds`. Labels that fit nowhere are omitted.
/// Returns `(index into items, label rect)` in placement order.
#[cfg(test)]
pub fn place_labels<K>(items: &[LabelRequest<K>], bounds: Rect, gap: f32) -> Vec<(usize, Rect)> {
    place_labels_avoiding(items, bounds, gap, &[])
}

/// [`place_labels`] that also keeps clear of `obstacles` (e.g. the centre mark and its "this PC"
/// text, which a label of a device near the middle used to overlap).
pub fn place_labels_avoiding<K>(
    items: &[LabelRequest<K>],
    bounds: Rect,
    gap: f32,
    obstacles: &[Rect],
) -> Vec<(usize, Rect)> {
    let mut placed: Vec<(usize, Rect)> = Vec::new();
    let blips: Vec<Rect> = items
        .iter()
        .map(|it| Rect {
            x: it.x - it.r,
            y: it.y - it.r,
            w: it.r * 2.0,
            h: it.r * 2.0,
        })
        .collect();
    let mut order: Vec<usize> = (0..items.len()).collect();
    // Stable, highest priority first (like `sort((a, b) => b.priority - a.priority)`).
    order.sort_by(|&a, &b| items[b].priority.total_cmp(&items[a].priority));
    for i in order {
        let it = &items[i];
        let g = it.r + gap;
        let (w, h) = (it.w, it.h);
        let candidates = [
            (it.x + g, it.y - h / 2.0),
            (it.x - g - w, it.y - h / 2.0),
            (it.x - w / 2.0, it.y - g - h),
            (it.x - w / 2.0, it.y + g),
            (it.x + g * 0.7, it.y - g * 0.7 - h),
            (it.x + g * 0.7, it.y + g * 0.7),
            (it.x - g * 0.7 - w, it.y - g * 0.7 - h),
            (it.x - g * 0.7 - w, it.y + g * 0.7),
        ];
        for (x, y) in candidates {
            let c = Rect { x, y, w, h };
            if c.x < bounds.x
                || c.y < bounds.y
                || c.x + c.w > bounds.x + bounds.w
                || c.y + c.h > bounds.y + bounds.h
            {
                continue;
            }
            if placed.iter().any(|(_, t)| rects_overlap(&c, t, 1.0))
                || obstacles.iter().any(|o| rects_overlap(&c, o, 1.0))
            {
                continue;
            }
            if blips
                .iter()
                .enumerate()
                .any(|(j, b)| j != i && rects_overlap(&c, b, 0.0))
            {
                continue;
            }
            placed.push((i, c));
            break;
        }
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, digits: i32) -> bool {
        // Approximate comparison to `digits` decimals: |a − b| < 10^−digits / 2
        (a - b).abs() < 10f64.powi(-digits) / 2.0
    }

    // ── addressAngle ──

    #[test]
    fn address_angle_is_stable_and_in_range() {
        let a = address_angle("AA:BB:CC:DD:EE:FF");
        assert_eq!(a, address_angle("AA:BB:CC:DD:EE:FF"));
        assert_eq!(a, address_angle("aa-bb-cc-dd-ee-ff"));
        assert!(a >= 0.0);
        assert!(a < TAU);
    }

    #[test]
    fn address_angle_spreads_sequential_addresses() {
        let mut quadrants = [0; 4];
        for i in 0..64 {
            let a = address_angle(&format!("AA:BB:CC:DD:EE:{i:02x}"));
            quadrants[(a / (PI / 2.0)).floor() as usize] += 1;
        }
        for q in quadrants {
            assert!(q > 6, "{quadrants:?}");
        }
    }

    #[test]
    fn fnv1a_known_vector() {
        assert_eq!(fnv1a(""), 0x811c_9dc5);
        assert_eq!(fnv1a("a"), 0xe40c_292c);
    }

    // ── distanceToRadius ──

    #[test]
    fn maps_log_scale_between_min_distance_and_max_range() {
        let r = 100.0;
        assert!(close(distance_to_radius(0.1, 10.0, r).0, 4.0, 2));
        assert_eq!(distance_to_radius(10.0, 10.0, r), (100.0, false));
        assert_eq!(distance_to_radius(30.0, 10.0, r), (100.0, true));
        let r1 = distance_to_radius(1.0, 10.0, r).0;
        let r2 = distance_to_radius(2.0, 10.0, r).0;
        let r5 = distance_to_radius(5.0, 10.0, r).0;
        assert!(r1 < r2);
        assert!(r2 < r5);
        // geometric midpoint of [0.25, 10] lands mid-way on the radius (after inner offset)
        assert!(close(
            distance_to_radius((0.25f64 * 10.0).sqrt(), 10.0, r).0,
            4.0 + 96.0 / 2.0,
            2
        ));
    }

    #[test]
    fn rings() {
        assert_eq!(rings_for(10.0), [0.5, 1.0, 2.0, 5.0, 10.0]);
        assert_eq!(rings_for(50.0), [0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0]);
        assert_eq!(rings_for(2.0), [0.5, 1.0, 2.0]);
    }

    #[test]
    fn blip_size_grows_with_rssi() {
        assert_eq!(blip_radius(-100.0), 3.0);
        assert_eq!(blip_radius(-35.0), 9.0);
        assert_eq!(blip_radius(-120.0), 3.0);
        assert!(blip_radius(-70.0) > blip_radius(-90.0));
    }

    #[test]
    fn angle_diff_wraps() {
        assert!(close(angle_diff(0.1, TAU - 0.1), 0.2, 2));
        assert!(close(angle_diff(TAU - 0.1, 0.1), -0.2, 2));
    }

    // ── placeLabels ──

    fn bounds() -> Rect {
        Rect {
            x: 0.0,
            y: 0.0,
            w: 400.0,
            h: 400.0,
        }
    }

    fn req(
        id: &'static str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        priority: f32,
    ) -> LabelRequest<&'static str> {
        LabelRequest {
            id,
            x,
            y,
            r: 4.0,
            w,
            h,
            priority,
        }
    }

    #[test]
    fn places_non_overlapping_labels() {
        let items: Vec<LabelRequest<usize>> = (0..12)
            .map(|i| LabelRequest {
                id: i,
                x: 200.0 + (i % 4) as f32 * 6.0,
                y: 200.0 + (i / 4) as f32 * 6.0,
                r: 4.0,
                w: 60.0,
                h: 14.0,
                priority: i as f32,
            })
            .collect();
        let placed: Vec<Rect> = place_labels(&items, bounds(), 3.0)
            .into_iter()
            .map(|(_, r)| r)
            .collect();
        assert!(placed.len() > 2);
        for i in 0..placed.len() {
            for j in i + 1..placed.len() {
                assert!(!rects_overlap(&placed[i], &placed[j], 0.0));
            }
        }
    }

    #[test]
    fn prefers_the_right_side_and_respects_priority_and_bounds() {
        let items = [req("a", 100.0, 100.0, 40.0, 12.0, 1.0)];
        let p = place_labels(&items, bounds(), 3.0);
        assert_eq!(
            p,
            vec![(
                0,
                Rect {
                    x: 107.0,
                    y: 94.0,
                    w: 40.0,
                    h: 12.0
                }
            )]
        );
        let edge = [req("e", 395.0, 100.0, 40.0, 12.0, 1.0)];
        let p = place_labels(&edge, bounds(), 3.0);
        assert!(p[0].1.x < 395.0);
        let two = [
            req("lo", 100.0, 100.0, 40.0, 12.0, 0.0),
            req("hi", 100.0, 100.0, 40.0, 12.0, 9.0),
        ];
        let p = place_labels(&two, bounds(), 3.0);
        let hi = p.iter().find(|(i, _)| two[*i].id == "hi").map(|(_, r)| r.x);
        assert_eq!(hi, Some(107.0));
    }

    /// N3: a label does not take the room of the centre mark and its "this PC" text.
    #[test]
    fn a_label_keeps_clear_of_the_obstacles() {
        let items = [req("a", 100.0, 100.0, 40.0, 12.0, 1.0)];
        // The right side (x 107..147) is taken, so the label goes to the next side that is free.
        let obstacle = Rect {
            x: 105.0,
            y: 90.0,
            w: 50.0,
            h: 30.0,
        };
        let p = place_labels_avoiding(&items, bounds(), 3.0, &[obstacle]);
        assert_eq!(p.len(), 1);
        assert!(!rects_overlap(&p[0].1, &obstacle, 1.0), "{:?}", p[0].1);
        assert_ne!(p[0].1.x, 107.0);
    }
}
