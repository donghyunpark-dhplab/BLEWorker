//! HEX text input helpers for the editors (normalization and the
//! peripheral editor's HEX issue codes). Tolerant like the contract: whitespace, `:` `,` `-` `_`
//! separators and `0x` prefixes are accepted; canonical form is UPPERCASE without separators.
//!
//! The check order is fixed (a bad character is reported before an odd digit
//! count), which is what the issue texts expect; ble-core's `hex::decode` checks the count
//! first.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HexError {
    /// A character outside `0-9A-F`.
    Invalid,
    /// An odd number of digits.
    Odd,
}

impl HexError {
    /// Issue code (`hexInvalid` / `hexOdd`).
    pub fn code(self) -> &'static str {
        match self {
            HexError::Invalid => "hexInvalid",
            HexError::Odd => "hexOdd",
        }
    }
}

/// Strips separators / `0x` prefixes and uppercases. Does not validate.
pub fn strip_hex(input: &str) -> String {
    let mut s = String::with_capacity(input.len());
    let lower = input.to_ascii_lowercase();
    let mut rest = lower.as_str();
    // `replace(/0x/gi, "")`: every "0x", wherever it is.
    while let Some(at) = rest.find("0x") {
        s.push_str(&rest[..at]);
        rest = &rest[at + 2..];
    }
    s.push_str(rest);
    s.chars()
        .filter(|c| !(c.is_whitespace() || matches!(c, ':' | ',' | '-' | '_')))
        .flat_map(char::to_uppercase)
        .collect()
}

/// Canonical HEX of `input`.
pub fn normalize_hex(input: &str) -> Result<String, HexError> {
    let s = strip_hex(input);
    if s.chars().any(|c| !matches!(c, '0'..='9' | 'A'..='F')) {
        return Err(HexError::Invalid);
    }
    if !s.len().is_multiple_of(2) {
        return Err(HexError::Odd);
    }
    Ok(s)
}

/// Like [`normalize_hex`] without the reason.
pub fn try_normalize_hex(input: &str) -> Option<String> {
    normalize_hex(input).ok()
}

/// `"hexInvalid"` / `"hexOdd"` for invalid input.
pub fn hex_issue_code(input: &str) -> Option<&'static str> {
    normalize_hex(input).err().map(HexError::code)
}

/// Canonical HEX → bytes (call with [`normalize_hex`] output).
pub fn hex_to_bytes(canonical: &str) -> Vec<u8> {
    canonical
        .as_bytes()
        .chunks(2)
        .filter_map(|p| std::str::from_utf8(p).ok())
        .filter_map(|p| u8::from_str_radix(p, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_tolerantly() {
        assert_eq!(normalize_hex("0x0a 1b-ff"), Ok("0A1BFF".to_owned()));
        assert_eq!(normalize_hex(""), Ok(String::new()));
        assert_eq!(normalize_hex("0a:1b,2c_3d"), Ok("0A1B2C3D".to_owned()));
        assert_eq!(normalize_hex("A0x1"), Ok("A1".to_owned()));
        assert_eq!(hex_to_bytes("0A1BFF"), vec![0x0a, 0x1b, 0xff]);
    }

    #[test]
    fn classifies_errors_like_the_ts_editors() {
        assert_eq!(hex_issue_code("0102"), None);
        assert_eq!(hex_issue_code("012"), Some("hexOdd"));
        assert_eq!(hex_issue_code("0G"), Some("hexInvalid"));
        // A bad character wins over an odd digit count.
        assert_eq!(hex_issue_code("G"), Some("hexInvalid"));
        assert_eq!(try_normalize_hex("zz"), None);
    }
}
