//! Packet-log specific text helpers. Time and HEX
//! formatting shared with the scanner live in [`crate::model::fmt`]; the export/copy line
//! formats are ble-core's `export` module.

use chrono::{DateTime, Local};

/// Short form of a characteristic UUID for the table when it has no name: "2A19", or the
/// first 8 characters of a 128-bit UUID + "…".
pub fn short_char_label(uuid: &str) -> String {
    let s = crate::names::short_uuid(uuid);
    if s.chars().count() > 8 {
        let head: String = s.chars().take(8).collect();
        format!("{head}…")
    } else {
        s
    }
}

/// File-name stamp "YYYYMMDD-HHMMSS" (local time).
pub fn file_stamp(now: DateTime<Local>) -> String {
    now.format("%Y%m%d-%H%M%S").to_string()
}

/// File name part of a path.
pub fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn labels_and_file_names() {
        assert_eq!(
            short_char_label("00002a19-0000-1000-8000-00805f9b34fb"),
            "2A19"
        );
        assert_eq!(
            short_char_label("7e2a0004-5c3b-4f7e-9b1a-0d4c3e2f1a00"),
            "7e2a0004…"
        );
        assert_eq!(base_name("/tmp/x/log.csv"), "log.csv");
        assert_eq!(base_name(r"C:\Users\me\rec.jsonl"), "rec.jsonl");
        assert_eq!(base_name("plain"), "plain");
        let t = Local
            .with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
            .single()
            .expect("valid local time");
        assert_eq!(file_stamp(t), "20260102-030405");
    }
}
