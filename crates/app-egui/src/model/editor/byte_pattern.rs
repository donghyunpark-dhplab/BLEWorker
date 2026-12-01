//! Byte patterns in the editors (ARCHITECTURE §3.7). Parsing and matching
//! are ble-core's `pattern::BytePattern`; this adds the error *code* the issue texts are keyed
//! by (`starNotAtEnd`, …), which ble-core only reports as prose.

use ble_core::pattern::BytePattern;
#[cfg(test)]
use ble_core::pattern::PatternByte;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternErrorCode {
    StarNotAtEnd,
    OddDigits,
    UnpairedWildcard,
    BadCharacter,
}

impl PatternErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            PatternErrorCode::StarNotAtEnd => "starNotAtEnd",
            PatternErrorCode::OddDigits => "oddDigits",
            PatternErrorCode::UnpairedWildcard => "unpairedWildcard",
            PatternErrorCode::BadCharacter => "badCharacter",
        }
    }

    /// `<prefix>.pattern.<code>` message key, e.g. `macros.issue.pattern.oddDigits`.
    pub fn issue_code(self) -> String {
        format!("pattern.{}", self.as_str())
    }
}

/// Why `input` is not a valid pattern, in the order the syntax is checked (same as
/// [`BytePattern::parse`]).
fn classify(input: &str) -> PatternErrorCode {
    let mut chars: Vec<char> = input.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.last() == Some(&'*') {
        chars.pop();
    }
    if chars.contains(&'*') {
        return PatternErrorCode::StarNotAtEnd;
    }
    if !chars.len().is_multiple_of(2) {
        return PatternErrorCode::OddDigits;
    }
    if chars.chunks(2).any(|p| p != ['?', '?'] && p.contains(&'?')) {
        return PatternErrorCode::UnpairedWildcard;
    }
    PatternErrorCode::BadCharacter
}

pub fn parse_byte_pattern(input: &str) -> Result<BytePattern, PatternErrorCode> {
    BytePattern::parse(input).map_err(|_| classify(input))
}

/// Error code for an invalid pattern, `None` if valid (the empty pattern is valid).
pub fn validate_byte_pattern(input: &str) -> Option<PatternErrorCode> {
    parse_byte_pattern(input).err()
}

/// Parses and matches; `None` if the pattern is invalid.
#[cfg(test)]
pub fn match_byte_pattern(pattern: &str, value: &[u8]) -> Option<bool> {
    parse_byte_pattern(pattern).ok().map(|p| p.matches(value))
}

/// A concrete value matching `p` (wildcards filled by `fill`; `*` adds nothing).
#[cfg(test)]
pub fn sample_for_pattern(p: &BytePattern, mut fill: impl FnMut() -> u8) -> Vec<u8> {
    p.bytes
        .iter()
        .map(|b| match b {
            PatternByte::Exact(v) => *v,
            PatternByte::Any => fill(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use PatternErrorCode::*;

    #[test]
    fn parses_bytes_wildcards_and_prefix_star() {
        let p = parse_byte_pattern(" 01 ?? ff * ").expect("valid");
        assert_eq!(
            p.bytes,
            vec![
                PatternByte::Exact(1),
                PatternByte::Any,
                PatternByte::Exact(255)
            ]
        );
        assert!(p.prefix);
        assert_eq!(p.to_string(), "01??FF*");
    }

    #[test]
    fn accepts_empty_and_star_only() {
        assert_eq!(validate_byte_pattern(""), None);
        assert_eq!(validate_byte_pattern("*"), None);
    }

    #[test]
    fn rejects_malformed_patterns_with_a_code() {
        let cases = [
            ("0", OddDigits),
            ("012", OddDigits),
            ("01*02", StarNotAtEnd),
            ("**", StarNotAtEnd),
            ("?1", UnpairedWildcard),
            ("1?", UnpairedWildcard),
            ("ZZ", BadCharacter),
            ("01:02", OddDigits),
            ("0x01", BadCharacter),
        ];
        for (input, code) in cases {
            assert_eq!(validate_byte_pattern(input), Some(code), "{input}");
        }
    }

    #[test]
    fn classification_agrees_with_ble_core_on_validity() {
        for s in [
            "", "*", "00", "??", "0?", "?0", "G0", "0*0", "0102*", " 0 1 ", "ａｂ", "01 ?? ?",
        ] {
            assert_eq!(
                BytePattern::parse(s).is_ok(),
                validate_byte_pattern(s).is_none(),
                "{s:?}"
            );
        }
    }

    #[test]
    fn matches_exact_length_without_star() {
        assert_eq!(match_byte_pattern("0102", &[1, 2]), Some(true));
        assert_eq!(match_byte_pattern("0102", &[1, 2, 3]), Some(false));
        assert_eq!(match_byte_pattern("0102", &[1]), Some(false));
        assert_eq!(match_byte_pattern("0102", &[1, 3]), Some(false));
    }

    #[test]
    fn wildcards_match_any_byte_value() {
        assert_eq!(match_byte_pattern("01??03", &[1, 0, 3]), Some(true));
        assert_eq!(match_byte_pattern("01??03", &[1, 255, 3]), Some(true));
        assert_eq!(match_byte_pattern("01??03", &[1, 255, 4]), Some(false));
    }

    #[test]
    fn star_allows_longer_values() {
        assert_eq!(match_byte_pattern("01??FF*", &[1, 9, 255]), Some(true));
        assert_eq!(
            match_byte_pattern("01??FF*", &[1, 9, 255, 7, 7]),
            Some(true)
        );
        assert_eq!(match_byte_pattern("01??FF*", &[1, 9]), Some(false));
        assert_eq!(match_byte_pattern("*", &[]), Some(true));
        assert_eq!(match_byte_pattern("*", &[1, 2, 3]), Some(true));
    }

    #[test]
    fn empty_pattern_matches_only_the_empty_value() {
        assert_eq!(match_byte_pattern("", &[]), Some(true));
        assert_eq!(match_byte_pattern("", &[0]), Some(false));
    }

    #[test]
    fn case_insensitive_and_invalid_is_none() {
        assert_eq!(match_byte_pattern("ab", &[0xab]), Some(true));
        assert_eq!(match_byte_pattern("zz", &[0]), None);
    }

    #[test]
    fn sample_fills_wildcards_and_matches_itself() {
        let p = parse_byte_pattern("A5??FF*").expect("valid");
        let s = sample_for_pattern(&p, || 7);
        assert_eq!(s, vec![0xa5, 7, 0xff]);
        assert!(p.matches(&s));
    }
}
