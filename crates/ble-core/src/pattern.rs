//! Byte patterns (ARCHITECTURE §3.7).
//!
//! Syntax (contract type `BytePattern`): HEX bytes, `"??"` = any single byte, a trailing `"*"` =
//! any number (0+) of further bytes (prefix match). Whitespace allowed, case-insensitive.
//! Without `*` the value length must equal the pattern length.
//! Examples: `"01??FF*"` matches `[01 xx FF ...]` (≥ 3 bytes); `"0102"` matches exactly
//! `[01 02]`; `"*"` matches anything (including empty); `""` matches only the empty value.
//! Invalid patterns → `invalidArgument`.

use std::fmt;
use std::str::FromStr;

use crate::error::{CoreError, CoreResult};

/// One position of a pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternByte {
    Exact(u8),
    Any,
}

/// A parsed [`crate::types::BytePattern`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BytePattern {
    pub bytes: Vec<PatternByte>,
    /// Trailing `*`: further bytes allowed.
    pub prefix: bool,
}

impl BytePattern {
    /// Parse the textual form. Errors with `invalidArgument`.
    pub fn parse(s: &str) -> CoreResult<Self> {
        let err = |why: &str| CoreError::invalid_argument(format!("invalid pattern {s:?}: {why}"));
        let mut chars: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
        let prefix = chars.last() == Some(&'*');
        if prefix {
            chars.pop();
        }
        if chars.contains(&'*') {
            return Err(err("'*' is only allowed once, at the end"));
        }
        if !chars.len().is_multiple_of(2) {
            return Err(err("odd number of digits"));
        }
        let mut bytes = Vec::with_capacity(chars.len() / 2);
        for pair in chars.as_chunks::<2>().0 {
            let b = match (pair[0], pair[1]) {
                ('?', '?') => PatternByte::Any,
                ('?', _) | (_, '?') => {
                    return Err(err("'?' must come in pairs (\"??\" = one byte)"));
                }
                // `char::to_digit` only accepts ASCII digits/letters, so full-width or other
                // Unicode digits are rejected here.
                (h, l) => match (h.to_digit(16), l.to_digit(16)) {
                    (Some(h), Some(l)) => PatternByte::Exact(((h << 4) | l) as u8),
                    _ => return Err(err("unexpected character")),
                },
            };
            bytes.push(b);
        }
        Ok(Self { bytes, prefix })
    }

    /// Does `value` match?
    pub fn matches(&self, value: &[u8]) -> bool {
        let len_ok = if self.prefix {
            value.len() >= self.bytes.len()
        } else {
            value.len() == self.bytes.len()
        };
        len_ok
            && self.bytes.iter().zip(value).all(|(p, v)| match p {
                PatternByte::Exact(b) => b == v,
                PatternByte::Any => true,
            })
    }

    /// Minimum value length that can match.
    pub fn min_len(&self) -> usize {
        self.bytes.len()
    }
}

impl FromStr for BytePattern {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for BytePattern {
    /// Canonical text: uppercase, no spaces, `??` for wildcards, trailing `*` if prefix.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.bytes {
            match b {
                PatternByte::Exact(v) => write!(f, "{v:02X}")?,
                PatternByte::Any => f.write_str("??")?,
            }
        }
        if self.prefix {
            f.write_str("*")?;
        }
        Ok(())
    }
}

/// Convenience: `None` pattern matches everything; otherwise parse + match.
pub fn matches_opt(pattern: Option<&str>, value: &[u8]) -> CoreResult<bool> {
    match pattern {
        None => Ok(true),
        Some(p) => Ok(BytePattern::parse(p)?.matches(value)),
    }
}

/// Validate an optional pattern string without matching anything.
pub fn validate_opt(pattern: Option<&str>) -> CoreResult<()> {
    match pattern {
        None => Ok(()),
        Some(p) => BytePattern::parse(p).map(|_| ()),
    }
}

/// Canonical text of a pattern (`" 0a ?? *"` → `"0A??*"`); `invalidArgument` if invalid.
pub fn normalize(pattern: &str) -> CoreResult<String> {
    BytePattern::parse(pattern).map(|p| p.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ErrorCode;

    fn p(s: &str) -> BytePattern {
        BytePattern::parse(s).unwrap()
    }

    #[test]
    fn parses_contract_example() {
        let pat = p("01??FF*");
        assert_eq!(
            pat.bytes,
            vec![
                PatternByte::Exact(0x01),
                PatternByte::Any,
                PatternByte::Exact(0xFF)
            ]
        );
        assert!(pat.prefix);
        assert_eq!(pat.min_len(), 3);
        assert!(pat.matches(&[0x01, 0x77, 0xFF]));
        assert!(pat.matches(&[0x01, 0x00, 0xFF, 0xAA, 0xBB]));
        assert!(!pat.matches(&[0x01, 0x00]));
        assert!(!pat.matches(&[0x02, 0x00, 0xFF]));
        assert!(!pat.matches(&[0x01, 0x00, 0xFE]));
        assert!(!pat.matches(&[]));
    }

    #[test]
    fn exact_length_without_star() {
        let pat = p("0102");
        assert!(!pat.prefix);
        assert!(pat.matches(&[1, 2]));
        assert!(!pat.matches(&[1, 2, 3]));
        assert!(!pat.matches(&[1]));
        let any2 = p("????");
        assert!(any2.matches(&[9, 9]));
        assert!(!any2.matches(&[9]));
        assert!(!any2.matches(&[9, 9, 9]));
    }

    #[test]
    fn star_and_empty() {
        assert!(p("*").matches(&[]));
        assert!(p("*").matches(&[1, 2, 3]));
        assert!(p(" * ").matches(&[1]));
        // Empty pattern = exactly the empty value.
        assert!(p("").matches(&[]));
        assert!(!p("").matches(&[0]));
        assert!(p("  ").matches(&[]));
    }

    #[test]
    fn whitespace_and_case() {
        let pat = p(" 0a ?? fF\t* ");
        assert_eq!(pat, p("0A??FF*"));
        assert_eq!(pat.to_string(), "0A??FF*");
        assert_eq!("ab cd".parse::<BytePattern>().unwrap().to_string(), "ABCD");
        // Display round-trips.
        for s in ["", "*", "00", "??*", "01??FF"] {
            assert_eq!(p(s).to_string(), s);
            assert_eq!(p(&p(s).to_string()), p(s));
        }
    }

    #[test]
    fn rejects_invalid() {
        for bad in [
            "0", "0?", "?0", "?", "0G", "*01", "01*02", "01**", "**", "0x01", "01,02", "é", "éé",
            "０１",
        ] {
            let e = BytePattern::parse(bad).expect_err(bad);
            assert_eq!(e.code, ErrorCode::InvalidArgument, "{bad}");
        }
    }

    #[test]
    fn opt_helpers() {
        assert!(matches_opt(None, &[1, 2]).unwrap());
        assert!(matches_opt(Some("01*"), &[1, 2]).unwrap());
        assert!(!matches_opt(Some("02*"), &[1, 2]).unwrap());
        assert_eq!(
            matches_opt(Some("zz"), &[1]).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert!(validate_opt(None).is_ok());
        assert!(validate_opt(Some("??*")).is_ok());
        assert!(validate_opt(Some("?")).is_err());
        assert_eq!(normalize(" 0a ?? *").unwrap(), "0A??*");
        assert!(normalize("0").is_err());
    }

    #[test]
    fn wildcard_only_positions_and_all_bytes() {
        let pat = p("??00??");
        assert!(pat.matches(&[0xFF, 0x00, 0xEE]));
        assert!(!pat.matches(&[0xFF, 0x01, 0xEE]));
        // Every byte value parses and matches itself only.
        for b in 0..=255u8 {
            let s = format!("{b:02x}");
            let pb = p(&s);
            assert_eq!(pb.bytes, vec![PatternByte::Exact(b)]);
            assert!(pb.matches(&[b]));
            assert!(!pb.matches(&[b.wrapping_add(1)]));
        }
    }

    #[test]
    fn error_message_names_the_pattern() {
        let e = BytePattern::parse("0G").unwrap_err();
        assert!(e.message.contains("\"0G\""), "{}", e.message);
    }
}
