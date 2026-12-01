//! Colour helpers for theme tokens.
//! Tokens are written as `#rrggbb` or `rgba(r, g, b, a)`.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    /// 0..=1
    pub a: f32,
}

impl Rgba {
    #[cfg(test)]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
        Rgba {
            r: r as f32,
            g: g as f32,
            b: b as f32,
            a: 1.0,
        }
    }

    /// Channels rounded and clamped to 0..=255 (alpha scaled to 0..=255).
    pub fn to_u8(self) -> [u8; 4] {
        let c = |v: f32| v.round().clamp(0.0, 255.0) as u8;
        [c(self.r), c(self.g), c(self.b), c(self.a * 255.0)]
    }
}

fn hex_byte(s: &str) -> Option<f32> {
    u8::from_str_radix(s, 16).ok().map(f32::from)
}

/// Parses `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(...)` and `rgba(...)`. `None` if unrecognized.
pub fn parse_color(input: &str) -> Option<Rgba> {
    let s = input.trim().to_ascii_lowercase();
    if let Some(h) = s.strip_prefix('#') {
        if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return match h.len() {
            3 => {
                let d = |i: usize| hex_byte(&h[i..i + 1].repeat(2));
                Some(Rgba {
                    r: d(0)?,
                    g: d(1)?,
                    b: d(2)?,
                    a: 1.0,
                })
            }
            6 | 8 => Some(Rgba {
                r: hex_byte(&h[0..2])?,
                g: hex_byte(&h[2..4])?,
                b: hex_byte(&h[4..6])?,
                a: if h.len() == 8 {
                    hex_byte(&h[6..8])? / 255.0
                } else {
                    1.0
                },
            }),
            _ => None,
        };
    }
    let body = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<&str> = body
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() != 3 && parts.len() != 4 {
        return None;
    }
    let num = |p: &str| -> Option<f32> {
        if p.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            p.parse().ok()
        } else {
            None
        }
    };
    let a = match parts.get(3) {
        None => 1.0,
        Some(p) => match p.strip_suffix('%') {
            Some(pct) => num(pct)? / 100.0,
            None => num(p)?,
        },
    };
    Some(Rgba {
        r: num(parts[0])?,
        g: num(parts[1])?,
        b: num(parts[2])?,
        a,
    })
}

/// The colour with its alpha multiplied by `alpha` (clamped to 0..=1).
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "canvas drawing (radar, stage 3)")
)]
pub fn with_alpha(c: Rgba, alpha: f32) -> Rgba {
    Rgba {
        a: (c.a * alpha).clamp(0.0, 1.0),
        ..c
    }
}

/// Linear mix of two colours (`t = 0` → `a`, `1` → `b`).
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "canvas drawing (radar, stage 3)")
)]
pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let k = t.clamp(0.0, 1.0);
    Rgba {
        r: a.r + (b.r - a.r) * k,
        g: a.g + (b.g - a.g) * k,
        b: a.b + (b.b - a.b) * k,
        a: a.a + (b.a - a.a) * k,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_forms() {
        assert_eq!(parse_color("#0e1116"), Some(Rgba::rgb(14, 17, 22)));
        assert_eq!(parse_color(" #FFF "), Some(Rgba::rgb(255, 255, 255)));
        let c = parse_color("#3fb5a380").expect("8-digit hex");
        assert_eq!(c.to_u8(), [63, 181, 163, 128]);
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("#ggg"), None);
    }

    #[test]
    fn parses_rgb_and_rgba() {
        let c = parse_color("rgba(63, 181, 163, 0.14)").expect("rgba");
        assert_eq!((c.r, c.g, c.b), (63.0, 181.0, 163.0));
        assert!((c.a - 0.14).abs() < 1e-6);
        assert_eq!(parse_color("rgb(1 2 3)"), Some(Rgba::rgb(1, 2, 3)));
        let p = parse_color("rgb(1 2 3 / 50%)").expect("percent alpha");
        assert!((p.a - 0.5).abs() < 1e-6);
        assert_eq!(parse_color("rgba(1, 2)"), None);
        assert_eq!(parse_color("hsl(1, 2%, 3%)"), None);
        assert_eq!(parse_color("rgb(a, b, c)"), None);
    }

    #[test]
    fn alpha_and_mix() {
        let c = with_alpha(Rgba::rgb(10, 20, 30), 0.5);
        assert_eq!(c.to_u8(), [10, 20, 30, 128]);
        assert_eq!(with_alpha(c, 5.0).a, 1.0);
        let m = mix(Rgba::rgb(0, 0, 0), Rgba::rgb(200, 100, 50), 0.5);
        assert_eq!(m.to_u8(), [100, 50, 25, 255]);
        assert_eq!(
            mix(Rgba::rgb(0, 0, 0), Rgba::rgb(9, 9, 9), 7.0).to_u8(),
            [9, 9, 9, 255]
        );
    }
}
