//! Radar drawing with the egui painter (ARCHITECTURE §6):
//! log-scale rings, rotating sweep (4 s) with afterglow, blips with flash-on-advert and sweep
//! glow, age fading, out-of-range markers, de-overlapped labels. The radius is animated towards
//! the target so RSSI noise doesn't make blips jitter.
//!
//! Colours come from the theme palette every frame (theme changes apply at once).

use std::collections::{HashMap, HashSet};
use std::f32::consts::{PI, TAU};

use eframe::egui::{
    Align2, Color32, CornerRadius, FontId, Mesh, Painter, Pos2, Rect, Shape, Stroke, TextStyle,
    pos2, vec2,
};

use crate::model::radar::blips::{Blip, RadarClass};
use crate::model::radar::math::{
    LabelRequest, Rect as LRect, SWEEP_PERIOD_MS, angle_diff, blip_radius, distance_to_radius,
    place_labels_avoiding, rings_for,
};
use crate::theme::Palette;

const FLASH_MS: f64 = 700.0;
const SWEEP_GLOW_MS: f64 = 1400.0;
const AFTERGLOW_RAD: f32 = PI / 2.6;
const MAX_LABELS: usize = 80;
const MARGIN: f32 = 26.0;

/// The small text size (TXT-1) for what the radar paints itself.
fn small_font(painter: &Painter) -> FontId {
    TextStyle::Small.resolve(&painter.ctx().global_style())
}

pub fn class_color(p: &Palette, cls: RadarClass) -> Color32 {
    match cls {
        RadarClass::Connected => p.ok,
        RadarClass::Connectable => p.info,
        RadarClass::Beacon => p.warn,
        RadarClass::Other | RadarClass::Device => p.fg_muted,
        RadarClass::Pinned => p.err,
    }
}

/// `color` with opacity `a` (0…1).
fn alpha(color: Color32, a: f32) -> Color32 {
    color.gamma_multiply(a.clamp(0.0, 1.0))
}

/// sRGB mix of two opaque colours (`mix`).
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

#[derive(Debug, Clone, Copy)]
struct Anim {
    /// Displayed radius as a fraction of R.
    f: f64,
    last_count: u64,
    flash_at: f64,
    sweep_at: f64,
    seen_at: f64,
}

#[derive(Debug, Clone)]
struct Drawn {
    address: String,
    pos: Pos2,
    r: f32,
}

/// One frame's input.
pub struct Frame<'a> {
    /// Wall clock (epoch ms) of the data; frozen while paused.
    pub now: f64,
    pub blips: &'a [Blip],
    pub range: f64,
    pub show_labels: bool,
    pub selected: Option<&'a str>,
    pub hovered: Option<&'a str>,
    /// Paused frames keep the sweep still and don't animate.
    pub paused: bool,
    /// The sweep rotates (scanning). Stopped scan: still sweep, blips keep easing/fading.
    pub sweeping: bool,
    pub me_label: &'a str,
}

/// Renderer state that lives across frames (animation, last positions for hit tests).
#[derive(Default)]
pub struct Renderer {
    anim: HashMap<String, Anim>,
    drawn: Vec<Drawn>,
    last_now: Option<f64>,
    last_sweep: f64,
}

impl Renderer {
    /// Topmost blip within 5 px of `pos` (the closest one), or `None`.
    pub fn hit_test(&self, pos: Pos2) -> Option<&str> {
        let mut best: Option<(&str, f32)> = None;
        for b in self.drawn.iter().rev() {
            let d = b.pos.distance(pos);
            if d <= b.r + 5.0 && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((&b.address, d));
            }
        }
        best.map(|(a, _)| a)
    }

    /// Draws one frame. Returns whether something is still moving (radius easing, advert
    /// flash, sweep glow) so the caller keeps repainting.
    pub fn draw(&mut self, painter: &Painter, rect: Rect, p: &Palette, f: &Frame<'_>) -> bool {
        let (w, h) = (rect.width(), rect.height());
        if w <= 0.0 || h <= 0.0 {
            return false;
        }
        let still = f.paused || !f.sweeping;
        let mut animating = false;
        let c = rect.center();
        let r_px = (w.min(h) / 2.0 - MARGIN).max(10.0);
        let dt = self
            .last_now
            .map_or(0.0, |last| (f.now - last).clamp(0.0, 250.0));
        self.last_now = Some(f.now);

        // ── background disc (radial gradient: a hint of accent in the middle)
        let inner = mix(p.surface, p.accent, 0.06);
        let mut mesh = Mesh::default();
        mesh.colored_vertex(c, inner);
        const SEG: u32 = 96;
        for i in 0..=SEG {
            let a = i as f32 / SEG as f32 * TAU;
            mesh.colored_vertex(c + vec2(a.cos(), a.sin()) * r_px, p.surface);
        }
        for i in 1..=SEG {
            mesh.add_triangle(0, i, i + 1);
        }
        painter.add(Shape::mesh(mesh));

        // ── crosshair + bearing ticks (decorative, no degree labels: bearing is not physical)
        let line = Stroke::new(1.0, alpha(p.line, 0.8));
        painter.line_segment([c - vec2(r_px, 0.0), c + vec2(r_px, 0.0)], line);
        painter.line_segment([c - vec2(0.0, r_px), c + vec2(0.0, r_px)], line);
        let tick = Stroke::new(1.0, alpha(p.line_strong, 0.8));
        for i in 0..72 {
            let a = i as f32 / 72.0 * TAU;
            let len = if i % 6 == 0 { 7.0 } else { 3.0 };
            let dir = vec2(a.sin(), -a.cos());
            painter.line_segment([c + dir * r_px, c + dir * (r_px - len)], tick);
        }

        // ── log-scale rings
        for m in rings_for(f.range) {
            let (r, _) = distance_to_radius(m, f.range, f64::from(r_px));
            let r = r as f32;
            let outer = m == f.range;
            if outer {
                painter.circle_stroke(c, r, Stroke::new(1.0, p.line_strong));
            } else {
                let pts: Vec<Pos2> = (0..=128)
                    .map(|i| {
                        let a = i as f32 / 128.0 * TAU;
                        c + vec2(a.cos(), a.sin()) * r
                    })
                    .collect();
                painter.extend(Shape::dashed_line(
                    &pts,
                    Stroke::new(1.0, alpha(p.line, 0.95)),
                    3.0,
                    4.0,
                ));
            }
            painter.text(
                pos2(c.x + 4.0, c.y - r - 1.0),
                Align2::LEFT_BOTTOM,
                format!("{m} m"),
                small_font(painter),
                p.fg_faint,
            );
        }

        // ── sweep + afterglow
        let sweep = if still {
            self.last_sweep
        } else {
            (f.now % SWEEP_PERIOD_MS) / SWEEP_PERIOD_MS * std::f64::consts::TAU
        };
        let prev_sweep = self.last_sweep;
        self.last_sweep = sweep;
        let ca = sweep as f32 - PI / 2.0; // screen angle (0 = +x, clockwise since y is down)
        let mut glow = Mesh::default();
        const GLOW_SEG: u32 = 40;
        for i in 0..GLOW_SEG {
            let t0 = i as f32 / GLOW_SEG as f32;
            let t1 = (i + 1) as f32 / GLOW_SEG as f32;
            let a0 = ca - AFTERGLOW_RAD * (1.0 - t0);
            let a1 = ca - AFTERGLOW_RAD * (1.0 - t1);
            let col0 = alpha(p.accent, 0.16 * t0);
            let col1 = alpha(p.accent, 0.16 * t1);
            let base = glow.vertices.len() as u32;
            glow.colored_vertex(c, alpha(p.accent, 0.16 * (t0 + t1) / 2.0));
            glow.colored_vertex(c + vec2(a0.cos(), a0.sin()) * r_px, col0);
            glow.colored_vertex(c + vec2(a1.cos(), a1.sin()) * r_px, col1);
            glow.add_triangle(base, base + 1, base + 2);
        }
        painter.add(Shape::mesh(glow));
        painter.line_segment(
            [c, c + vec2(ca.cos(), ca.sin()) * r_px],
            Stroke::new(1.5, alpha(p.accent, 0.85)),
        );

        // ── blips
        let mut drawn = Vec::with_capacity(f.blips.len());
        let mut labels: Vec<LabelRequest<usize>> = Vec::new();
        let swept = if still {
            0.0
        } else {
            angle_diff(sweep, prev_sweep)
        };
        let mut live: HashSet<&str> = HashSet::with_capacity(f.blips.len());
        let font = small_font(painter);
        for (bi, b) in f.blips.iter().enumerate() {
            live.insert(&b.address);
            let (target_r, out_of_range) = distance_to_radius(b.distance, f.range, f64::from(r_px));
            let target_f = target_r / f64::from(r_px);
            if !self.anim.contains_key(&b.address) {
                self.anim.insert(
                    b.address.clone(),
                    Anim {
                        f: target_f,
                        last_count: b.adv_count,
                        flash_at: f.now,
                        sweep_at: f64::NEG_INFINITY,
                        seen_at: f.now,
                    },
                );
            }
            let Some(a) = self.anim.get_mut(&b.address) else {
                continue;
            };
            if !f.paused {
                a.f += (target_f - a.f) * (dt / 350.0).min(1.0);
                if b.adv_count != a.last_count {
                    a.last_count = b.adv_count;
                    a.flash_at = f.now;
                }
            }
            a.seen_at = f.now;
            // the sweep just passed over this bearing
            if swept > 0.0 {
                let d = angle_diff(sweep, b.angle);
                if d >= 0.0 && d <= swept + 1e-6 {
                    a.sweep_at = f.now;
                }
            }
            let rr = (a.f * f64::from(r_px)) as f32;
            let ang = b.angle as f32;
            let pos = c + vec2(ang.sin(), -ang.cos()) * rr;
            let size = blip_radius(b.rssi) as f32;
            let flash = (1.0 - (f.now - a.flash_at) / FLASH_MS).max(0.0) as f32;
            let sglow = (1.0 - (f.now - a.sweep_at) / SWEEP_GLOW_MS).max(0.0) as f32;
            let col = class_color(p, b.cls);
            let fill_a = b.alpha * (0.62 + 0.38 * flash.max(sglow));
            if !f.paused && (flash > 0.0 || sglow > 0.0 || (target_f - a.f).abs() > 1e-3) {
                animating = true;
            }
            let selected = f.selected == Some(b.address.as_str());
            let hovered = f.hovered == Some(b.address.as_str());

            if out_of_range {
                // out of range: small hollow marker on the outer ring
                painter.circle_stroke(pos, 3.0, Stroke::new(1.2, alpha(col, b.alpha * 0.8)));
                drawn.push(Drawn {
                    address: b.address.clone(),
                    pos,
                    r: 3.0,
                });
            } else {
                if flash > 0.0 || sglow > 0.0 {
                    let halo = size + 3.0 + 6.0 * flash.max(sglow * 0.6);
                    painter.circle_filled(pos, halo, alpha(col, 0.22 * flash.max(sglow) * b.alpha));
                }
                if b.pinned {
                    let s = size * 1.25;
                    painter.add(Shape::convex_polygon(
                        vec![
                            pos + vec2(0.0, -s),
                            pos + vec2(s, 0.0),
                            pos + vec2(0.0, s),
                            pos + vec2(-s, 0.0),
                        ],
                        alpha(col, fill_a),
                        Stroke::NONE,
                    ));
                } else {
                    painter.circle_filled(pos, size, alpha(col, fill_a));
                }
                if b.cls == RadarClass::Connected {
                    painter.circle_stroke(pos, size + 2.5, Stroke::new(1.0, alpha(col, b.alpha)));
                }
                drawn.push(Drawn {
                    address: b.address.clone(),
                    pos,
                    r: size,
                });
            }
            if selected || hovered {
                let (a, w, extra) = if selected {
                    (0.95, 1.6, 5.0)
                } else {
                    (0.6, 1.0, 4.0)
                };
                painter.circle_stroke(pos, size + extra, Stroke::new(w, alpha(p.fg, a)));
            }
            if f.show_labels || selected || hovered {
                let width = painter
                    .layout_no_wrap(b.label.clone(), font.clone(), p.fg)
                    .size()
                    .x;
                labels.push(LabelRequest {
                    id: bi,
                    x: pos.x,
                    y: pos.y,
                    r: size + if selected { 5.0 } else { 2.0 },
                    w: width + 8.0,
                    h: 15.0,
                    priority: if selected { 1000.0 } else { 0.0 }
                        + if hovered { 500.0 } else { 0.0 }
                        + b.alpha * 100.0
                        + (b.rssi as f32 + 120.0) / 10.0,
                });
            }
        }
        // forget animation state for blips gone for a while
        if self.anim.len() > live.len() + 64 {
            let now = f.now;
            self.anim
                .retain(|k, a| live.contains(k.as_str()) || now - a.seen_at <= 60_000.0);
        }
        self.drawn = drawn;

        // ── labels (de-overlapped)
        if !labels.is_empty() {
            if labels.len() > MAX_LABELS {
                labels.sort_by(|a, b| b.priority.total_cmp(&a.priority));
                labels.truncate(MAX_LABELS);
            }
            let bounds = LRect {
                x: rect.left() + 2.0,
                y: rect.top() + 2.0,
                w: w - 4.0,
                h: h - 4.0,
            };
            // The centre mark and its "this PC" text are not free room for a label.
            let me = painter
                .layout_no_wrap(f.me_label.to_owned(), small_font(painter), p.fg_muted)
                .size();
            let keep_clear = [
                LRect {
                    x: c.x - 8.0,
                    y: c.y - 8.0,
                    w: 16.0,
                    h: 16.0,
                },
                LRect {
                    x: c.x - me.x / 2.0 - 2.0,
                    y: c.y + 8.0,
                    w: me.x + 4.0,
                    h: me.y + 4.0,
                },
            ];
            for (li, lr) in place_labels_avoiding(&labels, bounds, 3.0, &keep_clear) {
                let b = &f.blips[labels[li].id];
                let emphasized =
                    f.selected == Some(b.address.as_str()) || f.hovered == Some(b.address.as_str());
                let box_rect = Rect::from_min_size(pos2(lr.x, lr.y), vec2(lr.w, lr.h));
                let bg = if emphasized { 0.88 } else { 0.66 * b.alpha };
                painter.rect_filled(box_rect, CornerRadius::same(3), alpha(p.bg, bg));
                let (color, a) = if emphasized {
                    (p.fg, 1.0)
                } else {
                    (p.fg_muted, b.alpha.max(0.45))
                };
                painter.text(
                    pos2(box_rect.left() + 4.0, box_rect.center().y + 0.5),
                    Align2::LEFT_CENTER,
                    &b.label,
                    font.clone(),
                    alpha(color, a),
                );
            }
        }

        // ── centre: this computer
        painter.circle_filled(c, 3.5, p.accent);
        painter.circle_stroke(c, 7.0, Stroke::new(1.0, alpha(p.accent, 0.5)));
        painter.text(
            c + vec2(0.0, 10.0),
            Align2::CENTER_TOP,
            f.me_label,
            small_font(painter),
            p.fg_muted,
        );
        animating
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_and_alpha() {
        let m = mix(
            Color32::from_rgb(0, 0, 0),
            Color32::from_rgb(100, 200, 50),
            0.5,
        );
        assert_eq!(m, Color32::from_rgb(50, 100, 25));
        assert_eq!(alpha(Color32::WHITE, 2.0), Color32::WHITE);
        assert_eq!(alpha(Color32::WHITE, 0.0), Color32::TRANSPARENT);
    }

    #[test]
    fn hit_test_picks_the_closest_blip_within_reach() {
        let mut r = Renderer::default();
        r.drawn = vec![
            Drawn {
                address: "A".into(),
                pos: pos2(10.0, 10.0),
                r: 4.0,
            },
            Drawn {
                address: "B".into(),
                pos: pos2(16.0, 10.0),
                r: 4.0,
            },
        ];
        assert_eq!(r.hit_test(pos2(11.0, 10.0)), Some("A"));
        assert_eq!(r.hit_test(pos2(15.0, 10.0)), Some("B"));
        assert_eq!(r.hit_test(pos2(40.0, 10.0)), None);
    }
}
