//! HEX ↔ bytes, following the contract: output is uppercase without separators (`"0A1BFF"`,
//! empty = `""`). Input is tolerant: lowercase, whitespace, `,` `:` `-` `_` separators and
//! `0x`/`0X` prefixes (per token or once) are accepted, e.g. `"0x0a 1b-ff"` → `[0x0A,0x1B,0xFF]`.
//! The total digit count must be even.

use crate::error::{CoreError, CoreResult};

const DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// Bytes → uppercase HEX, no separators.
pub fn encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 0x0F) as usize] as char);
    }
    s
}

/// Bytes → uppercase HEX with `sep` between bytes (display helper, e.g. `"0A 1B FF"`).
pub fn encode_with_sep(bytes: &[u8], sep: &str) -> String {
    let mut s = String::with_capacity(bytes.len() * (2 + sep.len()));
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 {
            s.push_str(sep);
        }
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 0x0F) as usize] as char);
    }
    s
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn is_sep(c: char) -> bool {
    c.is_whitespace() || matches!(c, ',' | ':' | '-' | '_')
}

/// Strip separators and `0x` prefixes; returns the bare digit string (not yet validated).
fn digits_of(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for tok in s.split(is_sep).filter(|t| !t.is_empty()) {
        let tok = tok
            .strip_prefix("0x")
            .or_else(|| tok.strip_prefix("0X"))
            .unwrap_or(tok);
        out.push_str(tok);
    }
    out
}

/// Tolerant HEX → bytes. Errors (`invalidArgument`) on non-hex characters or odd digit count.
pub fn decode(s: &str) -> CoreResult<Vec<u8>> {
    let digits = digits_of(s);
    let raw = digits.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return Err(CoreError::invalid_argument(format!(
            "invalid hex {s:?}: odd number of digits ({})",
            raw.len()
        )));
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    for pair in raw.as_chunks::<2>().0 {
        match (nibble(pair[0]), nibble(pair[1])) {
            (Some(h), Some(l)) => out.push((h << 4) | l),
            _ => {
                return Err(CoreError::invalid_argument(format!(
                    "invalid hex {s:?}: unexpected character in {:?}",
                    String::from_utf8_lossy(pair)
                )));
            }
        }
    }
    Ok(out)
}

/// Canonical form (uppercase, no separators) of a tolerant HEX input.
pub fn normalize(s: &str) -> CoreResult<String> {
    decode(s).map(|b| encode(&b))
}

pub fn is_valid(s: &str) -> bool {
    decode(s).is_ok()
}

/// Printable-ASCII preview: bytes 0x20..=0x7E as characters, everything else as `.`.
pub fn to_ascii_preview(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| {
            if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_uppercase_no_sep() {
        assert_eq!(encode(&[]), "");
        assert_eq!(encode(&[0x0A, 0x1B, 0xFF]), "0A1BFF");
        assert_eq!(encode_with_sep(&[0x0A, 0x1B], " "), "0A 1B");
        assert_eq!(encode_with_sep(&[], " "), "");
    }

    #[test]
    fn decode_tolerant() {
        assert_eq!(decode("").unwrap(), Vec::<u8>::new());
        assert_eq!(decode("   ").unwrap(), Vec::<u8>::new());
        assert_eq!(decode("0A1BFF").unwrap(), vec![0x0A, 0x1B, 0xFF]);
        assert_eq!(decode("0a1bff").unwrap(), vec![0x0A, 0x1B, 0xFF]);
        assert_eq!(decode("0a 1b ff").unwrap(), vec![0x0A, 0x1B, 0xFF]);
        assert_eq!(decode("0x0A1BFF").unwrap(), vec![0x0A, 0x1B, 0xFF]);
        assert_eq!(decode("0x0a 0X1b 0xff").unwrap(), vec![0x0A, 0x1B, 0xFF]);
        assert_eq!(
            decode("0A:1B-FF,00_11").unwrap(),
            vec![0x0A, 0x1B, 0xFF, 0x00, 0x11]
        );
        assert_eq!(decode("\t0A\n1B\r\n").unwrap(), vec![0x0A, 0x1B]);
    }

    #[test]
    fn decode_rejects() {
        for bad in ["0", "ABC", "0G", "zz", "0x", "01 2", "é1", "0A1BF"] {
            let r = decode(bad);
            if bad == "0x" {
                // "0x" alone strips to nothing → empty value, which is valid.
                assert_eq!(r.unwrap(), Vec::<u8>::new());
                continue;
            }
            let e = r.expect_err(bad);
            assert_eq!(e.code, crate::types::ErrorCode::InvalidArgument, "{bad}");
        }
    }

    #[test]
    fn round_trip_all_bytes() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(decode(&encode(&all)).unwrap(), all);
        assert_eq!(normalize("de ad be ef").unwrap(), "DEADBEEF");
        assert!(is_valid("00"));
        assert!(!is_valid("0"));
    }

    #[test]
    fn ascii_preview() {
        assert_eq!(to_ascii_preview(b"Hi!\x00\x7F~"), "Hi!..~");
    }
}
