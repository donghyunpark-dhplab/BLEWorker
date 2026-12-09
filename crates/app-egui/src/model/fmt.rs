//! Shared display formatting (time, HEX and HEX dump), used by the scanner and the packet log. Contract timestamps are
//! Unix epoch milliseconds (may carry a fractional part); formatting is in LOCAL time with
//! millisecond precision. HEX parsing itself is ble-core's (`ble_core::hex`).

use chrono::{DateTime, Local, TimeZone};

use crate::i18n::{Locale, interpolate, locale, t_in};

/// Shown for values that cannot be formatted (non-finite / out-of-range input).
const NONE: &str = "–";

/// Wall clock in epoch ms (the clock `AdvReport.ts_ms` and log entries use).
pub fn now_ms() -> f64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64() * 1000.0,
        Err(_) => 0.0,
    }
}

/// Local date-time of a Unix-ms timestamp (fraction below 1 ms truncated, like `new Date(floor)`).
fn local(ts_ms: f64) -> Option<DateTime<Local>> {
    if !ts_ms.is_finite() {
        return None;
    }
    Local.timestamp_millis_opt(ts_ms.floor() as i64).single()
}

/// "HH:MM:SS.mmm" (local). Non-finite / out-of-range input gives "–".
pub fn format_time(ts_ms: f64) -> String {
    local(ts_ms).map_or_else(|| NONE.to_owned(), |d| d.format("%H:%M:%S%.3f").to_string())
}

/// "YYYY-MM-DD HH:MM:SS.mmm" (local). Non-finite / out-of-range input gives "–".
pub fn format_date_time(ts_ms: f64) -> String {
    local(ts_ms).map_or_else(
        || NONE.to_owned(),
        |d| d.format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
    )
}

/// `time.<key>` of `locale` with its placeholders filled (GM-54: Korean takes the Korean units,
/// English "s").
fn unit(locale: Locale, key: &str, params: &[(&str, &str)]) -> String {
    interpolate(&t_in(locale, &format!("time.{key}")), params)
}

/// Seconds with a unit: "1.24 s" (Korean: the Korean unit).
pub fn format_seconds(secs: f64, decimals: usize) -> String {
    format_seconds_in(locale(), secs, decimals)
}

fn format_seconds_in(locale: Locale, secs: f64, decimals: usize) -> String {
    unit(locale, "sec", &[("n", &format!("{secs:.decimals$}"))])
}

/// Duration for display: "850 µs", "12.3 ms", "1.24 s", "2m 03s", "1h 02m" (Korean: the Korean
/// units).
pub fn format_duration(ms: f64) -> String {
    format_duration_in(locale(), ms)
}

fn format_duration_in(locale: Locale, ms: f64) -> String {
    if !ms.is_finite() {
        return NONE.to_owned();
    }
    let a = ms.abs();
    let s = if a < 1.0 {
        format!("{} µs", (a * 1000.0).round())
    } else if a < 100.0 {
        format!("{a:.1} ms")
    } else if a < 1000.0 {
        format!("{} ms", a.round())
    } else if a < 60_000.0 {
        format_seconds_in(locale, a / 1000.0, 2)
    } else if a < 3_600_000.0 {
        let m = (a / 60_000.0).floor();
        let s = format!("{:02}", ((a % 60_000.0) / 1000.0).floor());
        unit(locale, "minSec", &[("m", &m.to_string()), ("s", &s)])
    } else {
        let h = (a / 3_600_000.0).floor();
        let m = format!("{:02}", ((a % 3_600_000.0) / 60_000.0).floor());
        unit(locale, "hourMin", &[("h", &h.to_string()), ("m", &m)])
    };
    if ms < 0.0 { format!("-{s}") } else { s }
}

/// Compact age since `ts_ms`: "0s", "42s", "5m", "3h", "2d" (Korean: the Korean units).
pub fn format_age(ts_ms: f64, now_ms: f64) -> String {
    format_age_in(locale(), ts_ms, now_ms)
}

fn format_age_in(locale: Locale, ts_ms: f64, now_ms: f64) -> String {
    let sec = ((now_ms - ts_ms) / 1000.0).floor().max(0.0) as u64;
    let (key, n) = if sec < 60 {
        ("ageS", sec)
    } else if sec < 3600 {
        ("ageM", sec / 60)
    } else if sec < 86_400 {
        ("ageH", sec / 3600)
    } else {
        ("ageD", sec / 86_400)
    };
    unit(locale, key, &[("n", &n.to_string())])
}

/// "0x0012".
pub fn format_handle(h: u16) -> String {
    format!("0x{h:04X}")
}

/// Canonical (or tolerant) HEX → "0A 1B FF"; at most `max_bytes` bytes, then " …". Invalid
/// input is returned unchanged.
pub fn format_hex(hex: &str, max_bytes: Option<usize>) -> String {
    format_hex_with(hex, 1, " ", max_bytes)
}

/// HEX formatting with options: `group` bytes per group (0 = no grouping), `separator`.
pub fn format_hex_with(
    hex: &str,
    group: usize,
    separator: &str,
    max_bytes: Option<usize>,
) -> String {
    // Log values are already canonical (uppercase, even length): skip the re-encode then.
    let canonical =
        hex.len().is_multiple_of(2) && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'));
    let s: std::borrow::Cow<'_, str> = if canonical {
        hex.into()
    } else {
        match ble_core::hex::normalize(hex) {
            Ok(s) => s.into(),
            Err(_) => return hex.to_owned(),
        }
    };
    let (digits, truncated) = match max_bytes {
        Some(m) if s.len() > m * 2 => (&s[..m * 2], true),
        _ => (&s[..], false),
    };
    let mut out = if group > 0 {
        let step = group * 2;
        let mut out = String::with_capacity(digits.len() * 3 / 2);
        for (i, chunk) in digits.as_bytes().chunks(step).enumerate() {
            if i > 0 {
                out.push_str(separator);
            }
            // Chunks of ASCII hex digits are valid UTF-8.
            out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        }
        out
    } else {
        digits.to_owned()
    };
    if truncated {
        out.push_str(separator);
        out.push('…');
    }
    out
}

/// One row of a HEX dump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexDumpRow {
    pub offset: usize,
    /// 4 (or more) uppercase hex digits: "0000", "0010".
    pub offset_text: String,
    /// Uppercase byte pairs of this row.
    pub bytes: Vec<String>,
    /// Printable ASCII; other bytes are ".".
    pub ascii: String,
}

impl HexDumpRow {
    /// Byte column padded to the full row width (`width * 3 - 1` characters).
    pub fn bytes_padded(&self, width: usize) -> String {
        let s = self.bytes.join(" ");
        format!("{s:<w$}", w = width.max(1) * 3 - 1)
    }
}

/// Rows of `width` bytes. Empty or invalid value → no rows.
pub fn hex_dump(hex: &str, width: usize) -> Vec<HexDumpRow> {
    let w = width.max(1);
    let bytes = ble_core::hex::decode(hex).unwrap_or_default();
    let digits = format!("{:x}", bytes.len().saturating_sub(1)).len().max(4);
    bytes
        .chunks(w)
        .enumerate()
        .map(|(i, row)| HexDumpRow {
            offset: i * w,
            offset_text: format!("{:0digits$X}", i * w),
            bytes: row.iter().map(|b| format!("{b:02X}")).collect(),
            ascii: row
                .iter()
                .map(|&b| {
                    if (0x20..=0x7e).contains(&b) {
                        b as char
                    } else {
                        '.'
                    }
                })
                .collect(),
        })
        .collect()
}

/// Plain-text dump, one row per line: `0000  48 69 FF ...  |Hi.|`.
pub fn hex_dump_text(hex: &str, width: usize) -> String {
    let w = width.max(1);
    hex_dump(hex, w)
        .iter()
        .map(|r| format!("{}  {}  |{}|", r.offset_text, r.bytes_padded(w), r.ascii))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Byte count of a canonical HEX value.
pub fn hex_byte_length(hex: &str) -> usize {
    hex.len() / 2
}

/// The scanner's `HexText`: "0A 1B FF" when `grouped`, else the digits as they are.
pub fn format_hex_grouped(hex: &str, grouped: bool) -> String {
    if grouped {
        format_hex(hex, None)
    } else {
        hex.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-27 09:05:01.007 in local time.
    fn ts() -> f64 {
        Local
            .with_ymd_and_hms(2026, 11, 27, 9, 5, 1)
            .single()
            .expect("valid local time")
            .timestamp_millis() as f64
            + 7.0
    }

    #[test]
    fn formats_local_time_with_ms() {
        assert_eq!(format_time(ts()), "09:05:01.007");
        assert_eq!(
            format_time(ts() + 0.999),
            "09:05:01.007",
            "µs fraction truncated"
        );
        assert_eq!(format_date_time(ts()), "2026-11-27 09:05:01.007");
        assert_eq!(format_time(f64::NAN), "–");
        assert_eq!(format_date_time(f64::INFINITY), "–");
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration_in(Locale::En, 0.85), "850 µs");
        assert_eq!(format_duration_in(Locale::En, 12.34), "12.3 ms");
        assert_eq!(format_duration_in(Locale::En, 250.0), "250 ms");
        assert_eq!(format_duration_in(Locale::En, 1240.0), "1.24 s");
        assert_eq!(format_duration_in(Locale::En, 123_000.0), "2m 03s");
        assert_eq!(format_duration_in(Locale::En, 3_720_000.0), "1h 02m");
        assert_eq!(format_duration_in(Locale::En, -5.0), "-5.0 ms");
        assert_eq!(format_duration_in(Locale::En, f64::NAN), "–");
    }

    #[test]
    fn formats_ages() {
        assert_eq!(format_age_in(Locale::En, 1000.0, 1500.0), "0s");
        assert_eq!(format_age_in(Locale::En, 0.0, 42_000.0), "42s");
        assert_eq!(format_age_in(Locale::En, 0.0, 5.0 * 60_000.0), "5m");
        assert_eq!(format_age_in(Locale::En, 0.0, 3.0 * 3_600_000.0), "3h");
        assert_eq!(format_age_in(Locale::En, 0.0, 2.0 * 86_400_000.0), "2d");
        assert_eq!(format_age_in(Locale::En, 5000.0, 1000.0), "0s");
    }

    /// GM-54: Korean takes the Korean units for seconds, minutes, hours and days; the number is
    /// the same.
    #[test]
    fn korean_times_use_korean_units() {
        let ko = Locale::Ko;
        assert_eq!(format_duration_in(ko, 1240.0), "1.24초");
        assert_eq!(format_duration_in(ko, 123_000.0), "2분 03초");
        assert_eq!(format_duration_in(ko, 3_720_000.0), "1시간 02분");
        assert_eq!(format_duration_in(ko, 12.34), "12.3 ms");
        assert_eq!(format_age_in(ko, 0.0, 42_000.0), "42초");
        assert_eq!(format_age_in(ko, 0.0, 5.0 * 60_000.0), "5분");
        assert_eq!(format_age_in(ko, 0.0, 3.0 * 3_600_000.0), "3시간");
        assert_eq!(format_age_in(ko, 0.0, 2.0 * 86_400_000.0), "2일");
        assert_eq!(format_seconds_in(ko, 0.24, 1), "0.2초");
        assert_eq!(format_seconds_in(Locale::En, 0.24, 1), "0.2 s");
    }

    #[test]
    fn format_hex_groups_and_truncates() {
        assert_eq!(format_hex("0A1BFF", None), "0A 1B FF");
        assert_eq!(format_hex_with("0A1BFF00", 2, " ", None), "0A1B FF00");
        assert_eq!(format_hex_with("0A1BFF", 0, " ", None), "0A1BFF");
        assert_eq!(format_hex_with("0A1BFF", 1, ":", None), "0A:1B:FF");
        assert_eq!(format_hex("0102030405", Some(2)), "01 02 …");
        assert_eq!(format_hex("zz", None), "zz");
        assert_eq!(format_handle(18), "0x0012");
    }

    #[test]
    fn format_hex_grouped_or_plain() {
        assert_eq!(format_hex_grouped("0A1BFF", true), "0A 1B FF");
        assert_eq!(format_hex_grouped("0A1BFF", false), "0A1BFF");
        assert_eq!(format_hex_grouped("zz", true), "zz");
    }

    #[test]
    fn hex_dump_returns_no_rows_for_an_empty_value() {
        assert_eq!(hex_dump("", 16), vec![]);
        assert_eq!(hex_dump_text("", 16), "");
    }

    #[test]
    fn hex_dump_splits_into_rows_with_offsets_and_ascii() {
        let hex = format!("48656C6C6F00FF{}", "41".repeat(12)); // 19 bytes
        let rows = hex_dump(&hex, 16);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].offset, 0);
        assert_eq!(rows[0].offset_text, "0000");
        assert_eq!(rows[0].ascii, "Hello..AAAAAAAAA");
        assert_eq!(&rows[0].bytes[..3], ["48", "65", "6C"]);
        assert_eq!(rows[1].offset, 16);
        assert_eq!(rows[1].offset_text, "0010");
        assert_eq!(rows[1].bytes, ["41", "41", "41"]);
        assert_eq!(rows[1].ascii, "AAA");
    }

    #[test]
    fn hex_dump_widens_offsets_for_long_values() {
        let rows = hex_dump(&"00".repeat(0x10001), 8);
        assert_eq!(rows.last().map(|r| r.offset_text.as_str()), Some("10000"));
        assert_eq!(rows[0].offset_text, "00000");
    }

    #[test]
    fn hex_dump_text_pads_the_hex_column() {
        assert_eq!(hex_dump_text("4869", 4), "0000  48 69        |Hi|");
        assert_eq!(
            hex_dump_text("0102030405", 4)
                .split('\n')
                .collect::<Vec<_>>(),
            ["0000  01 02 03 04  |....|", "0004  05           |.|"]
        );
    }

    #[test]
    fn hex_byte_lengths() {
        assert_eq!(hex_byte_length("0A1B"), 2);
    }
}
