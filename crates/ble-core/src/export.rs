//! Log export formats (ARCHITECTURE §3.6).
//!
//! - CSV: UTF-8 **with BOM**; columns `seq, time, role, dir, op, address, service, char,
//!   handle, hex, ascii, ok, durationMs, message, decoded`; `time` = ISO-8601 *local* time
//!   with milliseconds; `ascii` = `hex::to_ascii_preview`; `handle` decimal; `decoded` = human
//!   summary (`name=value unit; ...`); RFC 4180 quoting, CRLF line ends. Free-text columns
//!   (`ascii`, `message`, `decoded`) that start with `= + - @` (or tab/CR) get a leading `'` so
//!   spreadsheet apps do not evaluate device-controlled text as a formula.
//! - JSONL: one `LogEntry` JSON per line (exactly the wire shape, `decoded` included).
//! - TXT: one human-readable line per entry (control characters escaped, so always one line).
//!
//! Entries passed here already have `decoded` filled in by the logbook. [`ExportWriter`]
//! streams entries one by one so the logbook never has to materialize a whole export.

use std::fmt::Write as _;
use std::io::{BufWriter, Write};
use std::path::Path;

use crate::error::{CoreError, CoreResult};
use crate::hex;
use crate::types::{DecodedField, LogEntry, LogExportFormat};

/// UTF-8 byte order mark written at the start of CSV files (Excel needs it to detect UTF-8).
pub const UTF8_BOM: &str = "\u{FEFF}";

/// CSV header row (no BOM, no trailing newline).
pub const CSV_HEADER: &str = "seq,time,role,dir,op,address,service,char,handle,hex,ascii,ok,durationMs,message,decoded,origin";

fn io_err(e: std::io::Error) -> CoreError {
    CoreError::io(format!("write failed: {e}"))
}

/// Streaming exporter: [`ExportWriter::new`] writes the preamble (CSV BOM + header),
/// [`ExportWriter::write`] one entry, [`ExportWriter::finish`] flushes.
pub struct ExportWriter<W: Write> {
    w: W,
    format: LogExportFormat,
    count: u64,
    line: String,
}

impl<W: Write> ExportWriter<W> {
    pub fn new(mut w: W, format: LogExportFormat) -> CoreResult<Self> {
        if format == LogExportFormat::Csv {
            w.write_all(UTF8_BOM.as_bytes()).map_err(io_err)?;
            w.write_all(CSV_HEADER.as_bytes()).map_err(io_err)?;
            w.write_all(b"\r\n").map_err(io_err)?;
        }
        Ok(Self {
            w,
            format,
            count: 0,
            line: String::new(),
        })
    }

    pub fn write(&mut self, entry: &LogEntry) -> CoreResult<()> {
        self.line.clear();
        match self.format {
            LogExportFormat::Csv => {
                self.line.push_str(&csv_row(entry));
                self.line.push_str("\r\n");
            }
            LogExportFormat::Jsonl => {
                self.line.push_str(&jsonl_line(entry)?);
                self.line.push('\n');
            }
            LogExportFormat::Txt => {
                self.line.push_str(&txt_line(entry));
                self.line.push('\n');
            }
        }
        self.w.write_all(self.line.as_bytes()).map_err(io_err)?;
        self.count += 1;
        Ok(())
    }

    /// Entries written so far.
    pub fn count(&self) -> u64 {
        self.count
    }

    /// Flush and return (count, writer).
    pub fn finish(mut self) -> CoreResult<(u64, W)> {
        self.w.flush().map_err(io_err)?;
        Ok((self.count, self.w))
    }
}

/// Write `entries` to `path` (create/truncate) in `format`. Returns the number of entries
/// written. Uses a buffered writer; IO failures → `io` (naming the path).
pub fn export_to_path<'a, I>(path: &Path, format: LogExportFormat, entries: I) -> CoreResult<u64>
where
    I: IntoIterator<Item = &'a LogEntry>,
{
    let ctx = |e: CoreError| e.context(format!("export {}", path.display()));
    let file = std::fs::File::create(path).map_err(|e| ctx(open_err(e)))?;
    let n = write_entries(&mut BufWriter::new(file), format, entries).map_err(ctx)?;
    Ok(n)
}

/// `File::create` error → `CoreError` (`notFound` for a missing directory, else `io`).
pub(crate) fn open_err(e: std::io::Error) -> CoreError {
    match e.kind() {
        std::io::ErrorKind::NotFound => CoreError::not_found(format!("cannot create file: {e}")),
        _ => CoreError::io(format!("cannot create file: {e}")),
    }
}

/// Write `entries` to any writer. Returns the count written. CSV writes BOM + header first.
pub fn write_entries<'a, W, I>(w: &mut W, format: LogExportFormat, entries: I) -> CoreResult<u64>
where
    W: Write,
    I: IntoIterator<Item = &'a LogEntry>,
{
    let mut ew = ExportWriter::new(w, format)?;
    for e in entries {
        ew.write(e)?;
    }
    ew.finish().map(|(n, _)| n)
}

/// One JSONL line (no trailing newline). Also used by live recording.
pub fn jsonl_line(entry: &LogEntry) -> CoreResult<String> {
    serde_json::to_string(entry)
        .map_err(|e| CoreError::internal(format!("serialize log entry: {e}")))
}

/// `durationMs` / small numbers: up to 3 decimals, trailing zeros removed.
fn fmt_ms(ms: f64) -> String {
    let s = format!("{ms:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

/// Human summary of decoded fields: `name=value unit; name2=<error: ...>`.
pub fn decoded_summary(fields: &[DecodedField]) -> String {
    let mut s = String::new();
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            s.push_str("; ");
        }
        s.push_str(&f.name);
        s.push('=');
        match &f.error {
            Some(err) => {
                let _ = write!(s, "<error: {err}>");
            }
            None => {
                s.push_str(&f.value);
                if let Some(u) = f.unit.as_deref().filter(|u| !u.is_empty()) {
                    s.push(' ');
                    s.push_str(u);
                }
            }
        }
    }
    s
}

/// Escape control characters so the text stays on one line (`\n`, `\r`, `\t`, `\u{..}`).
fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// One TXT line (no trailing newline), e.g.
/// `2026-11-27T14:03:05.123+09:00 #42 central rx notify AA:BB:CC:DD:EE:FF char=… handle=0x0012
/// value=0A1BFF (12.5 ms) msg: … | decoded: bpm=72 bpm`.
pub fn txt_line(entry: &LogEntry) -> String {
    let mut s = String::with_capacity(128);
    let _ = write!(
        s,
        "{} #{} {} {} {}",
        format_local_iso_ms(entry.ts_ms),
        entry.seq,
        entry.role.as_str(),
        entry.dir.as_str(),
        entry.op.as_str()
    );
    if entry.origin == Some(crate::types::LogOrigin::Macro) {
        s.push_str(" [macro]");
    }
    if let Some(a) = &entry.address {
        let _ = write!(s, " {a}");
    }
    if let Some(u) = &entry.service_uuid {
        let _ = write!(s, " svc={u}");
    }
    if let Some(u) = &entry.char_uuid {
        let _ = write!(s, " char={u}");
    }
    if let Some(h) = entry.handle {
        let _ = write!(s, " handle=0x{h:04X}");
    }
    if let Some(v) = &entry.value {
        let _ = write!(s, " value={}", if v.is_empty() { "(empty)" } else { v });
    }
    if let Some(d) = entry.duration_ms {
        let _ = write!(s, " ({} ms)", fmt_ms(d));
    }
    if !entry.ok {
        s.push_str(" FAILED");
    }
    if let Some(m) = &entry.message {
        let _ = write!(s, " msg: {}", one_line(m));
    }
    if let Some(d) = entry.decoded.as_deref().filter(|d| !d.is_empty()) {
        let _ = write!(s, " | decoded: {}", one_line(&decoded_summary(d)));
    }
    s
}

/// RFC 4180 field quoting.
fn csv_field(out: &mut String, v: &str) {
    if v.contains([',', '"', '\r', '\n']) || v.starts_with(' ') || v.ends_with(' ') {
        out.push('"');
        out.push_str(&v.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(v);
    }
}

/// [`csv_field`] for free text: neutralize spreadsheet formula prefixes first.
fn csv_text(out: &mut String, v: &str) {
    if v.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        csv_field(out, &format!("'{v}"));
    } else {
        csv_field(out, v);
    }
}

/// One CSV row (no trailing newline), properly quoted.
pub fn csv_row(entry: &LogEntry) -> String {
    let mut s = String::with_capacity(160);
    let opt = |o: &Option<String>| o.clone().unwrap_or_default();
    let bytes = entry
        .value
        .as_deref()
        .and_then(|v| hex::decode(v).ok())
        .unwrap_or_default();
    let cols_plain: [String; 10] = [
        entry.seq.to_string(),
        format_local_iso_ms(entry.ts_ms),
        entry.role.as_str().to_owned(),
        entry.dir.as_str().to_owned(),
        entry.op.as_str().to_owned(),
        opt(&entry.address),
        opt(&entry.service_uuid),
        opt(&entry.char_uuid),
        entry.handle.map(|h| h.to_string()).unwrap_or_default(),
        opt(&entry.value),
    ];
    for c in &cols_plain {
        csv_field(&mut s, c);
        s.push(',');
    }
    let ascii = if entry.value.is_some() {
        hex::to_ascii_preview(&bytes)
    } else {
        String::new()
    };
    csv_text(&mut s, &ascii);
    s.push(',');
    s.push_str(if entry.ok { "true" } else { "false" });
    s.push(',');
    if let Some(d) = entry.duration_ms {
        s.push_str(&fmt_ms(d));
    }
    s.push(',');
    csv_text(&mut s, entry.message.as_deref().unwrap_or(""));
    s.push(',');
    let decoded = entry
        .decoded
        .as_deref()
        .map(decoded_summary)
        .unwrap_or_default();
    csv_text(&mut s, &decoded);
    // "macro" for entries a macro run caused, empty for the user's.
    s.push(',');
    if let Some(o) = entry.origin {
        s.push_str(o.as_str());
    }
    s
}

/// ISO-8601 local time with milliseconds for a Unix-ms timestamp
/// (e.g. `2026-11-27T14:03:05.123+09:00`).
pub fn format_local_iso_ms(ts_ms: f64) -> String {
    use chrono::{Local, TimeZone};
    if !ts_ms.is_finite() {
        return String::new();
    }
    let ms = ts_ms.floor() as i64;
    match Local.timestamp_millis_opt(ms).single() {
        Some(t) => t.format("%Y-%m-%dT%H:%M:%S%.3f%:z").to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet_log::LogDraft;
    use crate::types::{LogDir, LogOp};

    #[test]
    fn iso_time_has_ms() {
        let s = format_local_iso_ms(1_700_000_000_123.9);
        assert!(s.contains(".123"), "{s}");
        assert_eq!(s.len(), "2023-11-14T22:13:20.123+00:00".len());
        assert_eq!(format_local_iso_ms(f64::NAN), "");
    }

    fn sample() -> LogEntry {
        let mut e = LogDraft::central(LogDir::Rx, LogOp::Notify)
            .ts(1_700_000_000_123.0)
            .address_str("AA:BB:CC:DD:EE:FF")
            .service("0000180d-0000-1000-8000-00805f9b34fb")
            .char_uuid("00002a37-0000-1000-8000-00805f9b34fb")
            .handle(18)
            .value_hex("48692C")
            .duration_ms(12.5)
            .message("say \"hi\", ok\nnext")
            .into_entry(42);
        e.decoded = Some(vec![
            DecodedField {
                name: "bpm".into(),
                value: "72".into(),
                raw: "48".into(),
                unit: Some("bpm".into()),
                error: None,
            },
            DecodedField {
                name: "x".into(),
                value: "".into(),
                raw: "".into(),
                unit: None,
                error: Some("needs 2 byte(s)".into()),
            },
        ]);
        e
    }

    /// Minimal RFC 4180 parser for the tests.
    fn parse_csv_row(s: &str) -> Vec<String> {
        let mut out = vec![];
        let mut cur = String::new();
        let mut q = false;
        let mut it = s.chars().peekable();
        while let Some(c) = it.next() {
            match (q, c) {
                (true, '"') if it.peek() == Some(&'"') => {
                    cur.push('"');
                    it.next();
                }
                (true, '"') => q = false,
                (false, '"') => q = true,
                (false, ',') => out.push(std::mem::take(&mut cur)),
                (_, c) => cur.push(c),
            }
        }
        out.push(cur);
        out
    }

    #[test]
    fn csv_has_bom_header_and_quoting() {
        let e = sample();
        let mut buf = Vec::new();
        let n = write_entries(&mut buf, LogExportFormat::Csv, [&e, &e]).unwrap();
        assert_eq!(n, 2);
        let text = String::from_utf8(buf).unwrap();
        assert!(text.starts_with("\u{FEFF}seq,time,role,dir,op,address,service,char,handle,hex,ascii,ok,durationMs,message,decoded,origin\r\n"));
        let body = text.strip_prefix(UTF8_BOM).unwrap();
        // Two rows + header; the embedded newline is inside quotes.
        let row = csv_row(&e);
        assert_eq!(body.matches(&row).count(), 2);
        let cols = parse_csv_row(&row);
        assert_eq!(cols.len(), 16, "{cols:?}");
        assert_eq!(cols[0], "42");
        assert_eq!(cols[1], format_local_iso_ms(e.ts_ms));
        assert_eq!(&cols[2..5], ["central", "rx", "notify"]);
        assert_eq!(cols[5], "AA:BB:CC:DD:EE:FF");
        assert_eq!(cols[6], "0000180d-0000-1000-8000-00805f9b34fb");
        assert_eq!(cols[7], "00002a37-0000-1000-8000-00805f9b34fb");
        assert_eq!(cols[8], "18");
        assert_eq!(cols[9], "48692C");
        assert_eq!(cols[10], "Hi,");
        assert_eq!(cols[11], "true");
        assert_eq!(cols[12], "12.5");
        assert_eq!(cols[13], "say \"hi\", ok\nnext");
        assert_eq!(cols[14], "bpm=72 bpm; x=<error: needs 2 byte(s)>");
        assert_eq!(cols[15], "", "a user's entry has no origin");
    }

    /// #23: the origin is the last CSV column, "[macro]" in the TXT line and an optional
    /// `origin` in JSONL; a file written before the field existed reads back as "no origin".
    #[test]
    fn origin_in_csv_txt_and_jsonl_round_trips() {
        let mut e = sample();
        e.origin = Some(crate::types::LogOrigin::Macro);
        let cols = parse_csv_row(&csv_row(&e));
        assert_eq!(cols.len(), 16);
        assert_eq!(cols[15], "macro");
        // The columns before it did not move.
        assert_eq!(cols[14], "bpm=72 bpm; x=<error: needs 2 byte(s)>");
        assert!(txt_line(&e).contains(" notify [macro] AA:BB:CC:DD:EE:FF"));
        assert!(!txt_line(&sample()).contains("[macro]"));
        let line = jsonl_line(&e).unwrap();
        assert!(line.contains("\"origin\":\"macro\""), "{line}");
        let back: LogEntry = serde_json::from_str(&line).unwrap();
        assert_eq!(back.origin, Some(crate::types::LogOrigin::Macro));
        // Without an origin the key is not written at all, and an old line has none.
        let plain = jsonl_line(&sample()).unwrap();
        assert!(!plain.contains("origin"), "{plain}");
        let old: LogEntry = serde_json::from_str(&plain).unwrap();
        assert_eq!(old.origin, None);
        assert_eq!(old, sample());
    }

    #[test]
    fn csv_empty_fields_and_formula_guard() {
        let mut e = LogDraft::system(LogDir::Info, LogOp::Note)
            .message("=HYPERLINK(\"x\")")
            .into_entry(1);
        let cols = parse_csv_row(&csv_row(&e));
        assert_eq!(cols.len(), 16);
        assert!(cols[5..11].iter().all(String::is_empty), "{cols:?}");
        assert_eq!(cols[12], "");
        assert_eq!(cols[13], "'=HYPERLINK(\"x\")");
        assert_eq!(cols[14], "");
        e.message = Some("-5 dB".into());
        e.ok = false;
        let cols = parse_csv_row(&csv_row(&e));
        assert_eq!(cols[11], "false");
        assert_eq!(cols[13], "'-5 dB");
        // Value present but empty → empty ascii, not omitted columns.
        e.value = Some(String::new());
        assert_eq!(parse_csv_row(&csv_row(&e)).len(), 16);
    }

    #[test]
    fn jsonl_is_wire_shape() {
        let e = sample();
        let mut buf = Vec::new();
        write_entries(&mut buf, LogExportFormat::Jsonl, [&e]).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.ends_with('\n'));
        assert_eq!(text.lines().count(), 1);
        let back: LogEntry = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(back, e);
        let v: serde_json::Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(v["decoded"][0]["name"], "bpm");
        assert_eq!(v["durationMs"], 12.5);
    }

    #[test]
    fn txt_is_one_line_per_entry() {
        let e = sample();
        let line = txt_line(&e);
        assert!(!line.contains('\n'), "{line}");
        assert!(line.starts_with(&format_local_iso_ms(e.ts_ms)));
        for needle in [
            " #42 central rx notify AA:BB:CC:DD:EE:FF",
            "char=00002a37-0000-1000-8000-00805f9b34fb",
            "handle=0x0012",
            "value=48692C",
            "(12.5 ms)",
            "msg: say \"hi\", ok\\nnext",
            "| decoded: bpm=72 bpm; x=<error",
        ] {
            assert!(line.contains(needle), "{line} !~ {needle}");
        }
        assert!(!line.contains("FAILED"));
        let mut f = LogDraft::system(LogDir::Error, LogOp::Scan)
            .ok(false)
            .into_entry(2);
        f.value = Some(String::new());
        let l = txt_line(&f);
        assert!(
            l.ends_with("#2 system error scan value=(empty) FAILED"),
            "{l}"
        );
        let mut buf = Vec::new();
        assert_eq!(
            write_entries(&mut buf, LogExportFormat::Txt, [&e, &f]).unwrap(),
            2
        );
        assert_eq!(String::from_utf8(buf).unwrap().lines().count(), 2);
    }

    #[test]
    fn export_to_path_and_errors() {
        let dir = std::env::temp_dir().join(format!("ble-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("out.txt");
        let e = sample();
        assert_eq!(export_to_path(&p, LogExportFormat::Txt, [&e]).unwrap(), 1);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), txt_line(&e) + "\n");
        // Truncates on re-export.
        assert_eq!(
            export_to_path(&p, LogExportFormat::Jsonl, std::iter::empty()).unwrap(),
            0
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "");
        let err = export_to_path(
            &dir.join("missing").join("x.csv"),
            LogExportFormat::Csv,
            [&e],
        )
        .unwrap_err();
        assert_eq!(err.code, crate::types::ErrorCode::NotFound);
        assert!(err.message.contains("missing"), "{}", err.message);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn small_helpers() {
        assert_eq!(fmt_ms(12.0), "12");
        assert_eq!(fmt_ms(0.0004), "0");
        assert_eq!(fmt_ms(1.23456), "1.235");
        assert_eq!(one_line("a\tb\u{1}"), "a\\tb\\u{1}");
        assert_eq!(decoded_summary(&[]), "");
    }
}
