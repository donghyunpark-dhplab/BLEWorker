//! UUID text input for editors: the 16-bit short form (`"180F"`,
//! `"0x180f"`), the 32-bit form and full 128-bit UUIDs (dashed, undashed or in braces), always
//! producing the canonical contract form (lowercase 36 chars).

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::names::expand_uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UuidInputError {
    Empty,
    Invalid,
}

pub fn parse_uuid_input(input: &str) -> Result<String, UuidInputError> {
    let mut s = input.trim();
    if s.is_empty() {
        return Err(UuidInputError::Empty);
    }
    if let Some(inner) = s.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
        s = inner.trim();
    }
    let dashed;
    if s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        dashed = format!(
            "{}-{}-{}-{}-{}",
            &s[..8],
            &s[8..12],
            &s[12..16],
            &s[16..20],
            &s[20..]
        );
        s = &dashed;
    }
    expand_uuid(s).ok_or(UuidInputError::Invalid)
}

/// Canonical UUID or `None`.
pub fn normalize_uuid_input(input: &str) -> Option<String> {
    parse_uuid_input(input).ok()
}

/// Canonical UUID comparison (case, short vs full form).
pub fn uuid_equals(a: &str, b: &str) -> bool {
    let canon = |s: &str| expand_uuid(s).unwrap_or_else(|| s.trim().to_lowercase());
    canon(a) == canon(b)
}

/// Random version-4 UUID (new custom services / characteristics). `fill` supplies the 16
/// random bytes (injectable for tests).
pub fn random_uuid128_with(fill: impl FnOnce(&mut [u8; 16])) -> String {
    let mut b = [0u8; 16];
    fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = |r: std::ops::Range<usize>| b[r].iter().map(|x| format!("{x:02x}")).collect::<String>();
    format!(
        "{}-{}-{}-{}-{}",
        h(0..4),
        h(4..6),
        h(6..8),
        h(8..10),
        h(10..16)
    )
}

/// 16 bytes that differ per call and per process. Not cryptographic: these ids only tell
/// stored items apart (`RandomState` is seeded randomly by the OS per process, the counter and
/// the clock separate calls).
fn entropy(out: &mut [u8; 16]) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    for (i, chunk) in out.chunks_mut(8).enumerate() {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(n);
        h.write_u128(nanos);
        h.write_usize(i);
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
}

/// Random v4 UUID.
pub fn random_uuid128() -> String {
    random_uuid128_with(entropy)
}

/// Unique id for stored items (profiles, macros, parsers).
pub fn new_id() -> String {
    random_uuid128()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "-0000-1000-8000-00805f9b34fb";

    #[test]
    fn expands_short_forms() {
        assert_eq!(
            normalize_uuid_input("180F").as_deref(),
            Some(format!("0000180f{BASE}").as_str())
        );
        assert_eq!(
            normalize_uuid_input(" 0x2A19 ").as_deref(),
            Some(format!("00002a19{BASE}").as_str())
        );
        assert_eq!(
            normalize_uuid_input("12345678").as_deref(),
            Some(format!("12345678{BASE}").as_str())
        );
    }

    #[test]
    fn accepts_full_uuids_in_any_form() {
        let want = Some("6e400001-b5a3-f393-e0a9-e50e24dcca9e".to_owned());
        assert_eq!(
            normalize_uuid_input("6E400001-B5A3-F393-E0A9-E50E24DCCA9E"),
            want
        );
        assert_eq!(
            normalize_uuid_input("6e400001b5a3f393e0a9e50e24dcca9e"),
            want
        );
        assert_eq!(
            normalize_uuid_input("{6e400001-b5a3-f393-e0a9-e50e24dcca9e}"),
            want
        );
    }

    #[test]
    fn reports_empty_and_invalid() {
        assert_eq!(parse_uuid_input("   "), Err(UuidInputError::Empty));
        for bad in [
            "18",
            "180",
            "18 0F",
            "zzzz",
            "6e400001-b5a3-f393-e0a9-e50e24dcca9",
            "12345",
        ] {
            assert_eq!(parse_uuid_input(bad), Err(UuidInputError::Invalid), "{bad}");
        }
    }

    #[test]
    fn random_uuid_is_a_v4_uuid() {
        assert_eq!(
            random_uuid128_with(|b| b.fill(0xff)),
            "ffffffff-ffff-4fff-bfff-ffffffffffff"
        );
        let a = random_uuid128();
        assert!(normalize_uuid_input(&a).is_some());
        assert_eq!(a.as_bytes()[14], b'4');
        assert_ne!(a, random_uuid128());
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn compares_canonically() {
        assert!(uuid_equals("180f", "0000180F-0000-1000-8000-00805F9B34FB"));
        assert!(!uuid_equals("180f", "180e"));
        assert!(
            uuid_equals(" Foo ", "foo"),
            "unparseable: trimmed, case-insensitive"
        );
    }
}
