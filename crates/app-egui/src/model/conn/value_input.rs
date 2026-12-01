//! Parsing of user-entered characteristic / descriptor values
//! (the Connections tab write editor).
//!
//! Formats:
//!  - [`ValueFormat::Hex`]: tolerant HEX ("0A 1B ff", "0x0A,0x1B", "0a:1b") → canonical HEX.
//!  - [`ValueFormat::Ascii`]: text, encoded as UTF-8. Escapes: `\\` `\n` `\r` `\t` `\0` `\xHH`.
//!  - [`ValueFormat::Dec`]: decimal byte values 0..255 separated by spaces, commas or `;`.
//!
//! Errors are structured (no strings) so the UI can translate them.

/// ATT maximum attribute value length.
pub const MAX_ATTRIBUTE_LENGTH: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueFormat {
    Hex,
    Ascii,
    Dec,
}

impl ValueFormat {
    pub const ALL: [ValueFormat; 3] = [ValueFormat::Hex, ValueFormat::Ascii, ValueFormat::Dec];

    /// Id used in i18n keys (`gatt.format.{id}`, `gatt.formatHint.{id}`, ...).
    pub fn id(self) -> &'static str {
        match self {
            ValueFormat::Hex => "hex",
            ValueFormat::Ascii => "ascii",
            ValueFormat::Dec => "dec",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueParseError {
    Empty,
    HexChar { ch: String },
    HexOdd,
    DecToken { token: String },
    DecRange { token: String },
    Escape { seq: String },
    TooLong { length: usize, max: usize },
}

/// A parsed value: canonical HEX and its byte count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedValue {
    pub hex: String,
    pub length: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseValueOptions {
    /// Accept an empty value (zero-length write).
    pub allow_empty: bool,
    pub max_bytes: usize,
}

impl Default for ParseValueOptions {
    fn default() -> Self {
        ParseValueOptions {
            allow_empty: false,
            max_bytes: MAX_ATTRIBUTE_LENGTH,
        }
    }
}

/// Removes `0x` prefixes and separators (whitespace `: , - _`), uppercases.
fn strip_hex(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '0' && matches!(chars.peek(), Some('x' | 'X')) {
            chars.next();
            continue;
        }
        if c.is_whitespace() || matches!(c, ':' | ',' | '-' | '_') {
            continue;
        }
        out.extend(c.to_uppercase());
    }
    out
}

fn parse_hex_input(text: &str) -> Result<Vec<u8>, ValueParseError> {
    let s = strip_hex(text);
    if let Some(bad) = s.chars().find(|c| !c.is_ascii_hexdigit()) {
        return Err(ValueParseError::HexChar {
            ch: bad.to_string(),
        });
    }
    if !s.len().is_multiple_of(2) {
        return Err(ValueParseError::HexOdd);
    }
    // All ASCII hex digits, even length.
    Ok(s.as_bytes()
        .chunks(2)
        .map(|p| {
            let hi = (p[0] as char).to_digit(16).unwrap_or(0);
            let lo = (p[1] as char).to_digit(16).unwrap_or(0);
            (hi * 16 + lo) as u8
        })
        .collect())
}

fn parse_dec_input(text: &str) -> Result<Vec<u8>, ValueParseError> {
    text.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|t| !t.is_empty())
        .map(|tok| {
            if !tok.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ValueParseError::DecToken { token: tok.into() });
            }
            let digits = tok.trim_start_matches('0');
            match digits.parse::<u16>() {
                _ if digits.is_empty() => Ok(0),
                Ok(n) if n <= 255 => Ok(n as u8),
                _ => Err(ValueParseError::DecRange { token: tok.into() }),
            }
        })
        .collect()
}

fn parse_ascii_input(text: &str) -> Result<Vec<u8>, ValueParseError> {
    let chars: Vec<char> = text.chars().collect();
    let mut bytes = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != '\\' {
            let mut buf = [0u8; 4];
            bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            i += 1;
            continue;
        }
        let simple = match chars.get(i + 1) {
            Some('\\') => Some(0x5c),
            Some('n') => Some(0x0a),
            Some('r') => Some(0x0d),
            Some('t') => Some(0x09),
            Some('0') => Some(0x00),
            _ => None,
        };
        if let Some(b) = simple {
            bytes.push(b);
            i += 2;
            continue;
        }
        let seq = |n: usize| {
            chars[i..(i + n).min(chars.len())]
                .iter()
                .collect::<String>()
        };
        if chars.get(i + 1) == Some(&'x') {
            let hh: String = chars
                .get(i + 2..i + 4)
                .map(|s| s.iter().collect())
                .unwrap_or_default();
            match u8::from_str_radix(&hh, 16) {
                Ok(b) if hh.len() == 2 && hh.chars().all(|c| c.is_ascii_hexdigit()) => {
                    bytes.push(b);
                    i += 4;
                    continue;
                }
                _ => return Err(ValueParseError::Escape { seq: seq(4) }),
            }
        }
        return Err(ValueParseError::Escape { seq: seq(2) });
    }
    Ok(bytes)
}

/// Parses `text` in `format` into canonical HEX.
pub fn parse_value_input(
    text: &str,
    format: ValueFormat,
    opts: ParseValueOptions,
) -> Result<ParsedValue, ValueParseError> {
    let bytes = match format {
        ValueFormat::Hex => parse_hex_input(text)?,
        ValueFormat::Dec => parse_dec_input(text)?,
        ValueFormat::Ascii => parse_ascii_input(text)?,
    };
    if bytes.is_empty() && !opts.allow_empty {
        return Err(ValueParseError::Empty);
    }
    if bytes.len() > opts.max_bytes {
        return Err(ValueParseError::TooLong {
            length: bytes.len(),
            max: opts.max_bytes,
        });
    }
    Ok(ParsedValue {
        hex: ble_core::hex::encode(&bytes),
        length: bytes.len(),
    })
}

/// Renders canonical HEX in `format` so the editor can switch formats without losing the value.
/// ASCII output escapes non-printable bytes (`\xHH`, `\n`, ...) so it parses
/// back to the same bytes. Invalid HEX renders as nothing.
pub fn format_value_as(hex: &str, format: ValueFormat) -> String {
    let bytes = ble_core::hex::decode(hex).unwrap_or_default();
    match format {
        ValueFormat::Hex => bytes
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" "),
        ValueFormat::Dec => bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(" "),
        ValueFormat::Ascii => {
            let mut s = String::with_capacity(bytes.len());
            for &b in &bytes {
                match b {
                    0x5c => s.push_str("\\\\"),
                    0x0a => s.push_str("\\n"),
                    0x0d => s.push_str("\\r"),
                    0x09 => s.push_str("\\t"),
                    0x20..=0x7e => s.push(b as char),
                    _ => s.push_str(&format!("\\x{b:02X}")),
                }
            }
            s
        }
    }
}

#[cfg(test)]
mod tests {
    //! Parsing of each value format: valid, invalid and edge inputs.
    use super::*;
    use ValueFormat::*;

    fn ok(hex: &str, length: usize) -> Result<ParsedValue, ValueParseError> {
        Ok(ParsedValue {
            hex: hex.into(),
            length,
        })
    }

    fn parse(text: &str, f: ValueFormat) -> Result<ParsedValue, ValueParseError> {
        parse_value_input(text, f, ParseValueOptions::default())
    }

    #[test]
    fn hex_accepts_tolerant_hex() {
        assert_eq!(parse("0a 1b FF", Hex), ok("0A1BFF", 3));
        assert_eq!(parse("0x01,0x02", Hex), ok("0102", 2));
    }

    #[test]
    fn hex_reports_bad_characters_and_odd_length() {
        assert_eq!(
            parse("0G", Hex),
            Err(ValueParseError::HexChar { ch: "G".into() })
        );
        assert_eq!(parse("ABC", Hex), Err(ValueParseError::HexOdd));
    }

    #[test]
    fn hex_rejects_empty_unless_allowed() {
        assert_eq!(parse("  ", Hex), Err(ValueParseError::Empty));
        let allow = ParseValueOptions {
            allow_empty: true,
            ..Default::default()
        };
        assert_eq!(parse_value_input("", Hex, allow), ok("", 0));
    }

    #[test]
    fn hex_enforces_the_maximum_length() {
        let opts = ParseValueOptions {
            max_bytes: 2,
            ..Default::default()
        };
        assert_eq!(
            parse_value_input("010203", Hex, opts),
            Err(ValueParseError::TooLong { length: 3, max: 2 })
        );
    }

    #[test]
    fn dec_parses_byte_lists() {
        assert_eq!(parse("1 2, 255", Dec), ok("0102FF", 3));
        assert_eq!(parse("007;0", Dec), ok("0700", 2));
    }

    #[test]
    fn dec_rejects_out_of_range_and_non_numeric_tokens() {
        assert_eq!(
            parse("256", Dec),
            Err(ValueParseError::DecRange {
                token: "256".into()
            })
        );
        assert_eq!(
            parse("99999999999999999999", Dec),
            Err(ValueParseError::DecRange {
                token: "99999999999999999999".into()
            })
        );
        assert_eq!(
            parse("1 x", Dec),
            Err(ValueParseError::DecToken { token: "x".into() })
        );
        assert_eq!(
            parse("-1", Dec),
            Err(ValueParseError::DecToken { token: "-1".into() })
        );
    }

    #[test]
    fn ascii_encodes_text_as_utf8_with_escapes() {
        assert_eq!(parse("Hi", Ascii), ok("4869", 2));
        assert_eq!(parse("A\\r\\n", Ascii), ok("410D0A", 3));
        assert_eq!(parse("\\x00\\xff\\\\", Ascii), ok("00FF5C", 3));
        assert_eq!(parse("가", Ascii), ok("EAB080", 3));
    }

    #[test]
    fn ascii_rejects_unknown_escapes() {
        let esc = |s: &str| Err(ValueParseError::Escape { seq: s.into() });
        assert_eq!(parse("\\q", Ascii), esc("\\q"));
        assert_eq!(parse("\\xZ1", Ascii), esc("\\xZ1"));
        assert_eq!(parse("end\\", Ascii), esc("\\"));
        assert_eq!(parse("\\x4", Ascii), esc("\\x4"));
    }

    #[test]
    fn format_value_as_renders_each_format_and_round_trips() {
        let hex = "48690D0A005C7F";
        assert_eq!(format_value_as(hex, Hex), "48 69 0D 0A 00 5C 7F");
        assert_eq!(format_value_as(hex, Dec), "72 105 13 10 0 92 127");
        assert_eq!(format_value_as(hex, Ascii), "Hi\\r\\n\\x00\\\\\\x7F");
        for f in ValueFormat::ALL {
            assert_eq!(parse(&format_value_as(hex, f), f), ok(hex, 7), "{f:?}");
        }
    }
}
