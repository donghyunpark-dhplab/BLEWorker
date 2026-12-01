//! Value decoding with user parser definitions (ARCHITECTURE §3.7).
//!
//! Field semantics are those documented on `ParserField` (`types`). The app's Definitions tab
//! preview and value display use this decoder too, so they and the log's `decoded` always agree:
//! - `at` absolute offset, else continue at the previous field's end; the cursor always moves
//!   to the field's end (also when `at` is given and when the field fails to decode);
//! - `length` for utf8/hex/skip (default: rest of value, `0` bytes if the cursor is already at
//!   the end — an empty text is not an error);
//! - per-field `endian` overrides `ParserDef.endian` (irrelevant for 1-byte types);
//! - integers: `(raw & mask) >> shift` on the unsigned bits (mask defaults to the whole field,
//!   bits above the field are ignored); signed types are then sign-extended from the width of
//!   `mask >> shift` (a masked signed type is a signed bitfield; without a mask this equals an
//!   arithmetic shift). `enumMap` (decimal-string keys) maps that integer to a label, otherwise
//!   display `raw * scale + offset` (12 significant digits) when scaling is set, else the exact
//!   integer (64-bit values are never rounded);
//! - floats: `value * scale + offset`, shown with 7 (f32) / 15 (f64) significant digits;
//!   number formatting is [`format_number`] (JavaScript `Number` → string rules);
//! - bool: 1 byte, `!= 0`; utf8: lossy UTF-8 (U+FFFD per maximal invalid subpart, BOM kept)
//!   cut at the first NUL; hex: spaced uppercase (`"0A 1B"`);
//! - `skip` produces no output field;
//! - too few bytes → that field gets `error` (empty `value`/`raw`) and decoding continues with
//!   later fields that can still be decoded (e.g. ones with an explicit `at`).
//!
//! Parser selection: `charUuid` equal (canonical compare) AND (`ops` empty OR contains the
//! entry's op); first match wins.

use std::collections::HashSet;

use crate::error::{CoreError, CoreResult};
use crate::hex;
use crate::types::{
    DecodedField, Definitions, Endian, FieldType, LogEntry, LogOp, ParserDef, ParserField,
};
use crate::uuid;

/// Largest `at` / `length` accepted by [`validate`] (ATT values are at most 512 bytes; this is
/// only a sanity bound).
pub const MAX_OFFSET: u32 = 65_535;

/// Largest `mask` accepted by [`validate`]: 2^53-1, the largest integer a JSON number (an IEEE
/// double, e.g. in JavaScript) represents exactly. A bigger mask would be silently rounded by the
/// editor and could no longer round-trip (contract type `ParserField`).
pub const MAX_MASK: u64 = (1 << 53) - 1;

/// Largest `shift` accepted by [`validate`] (contract type `ParserField`).
pub const MAX_SHIFT: u32 = 63;

/// Byte width of integer types (the ones `mask` / `shift` / `enumMap` apply to).
pub fn int_width(t: FieldType) -> Option<usize> {
    Some(match t {
        FieldType::U8 | FieldType::I8 => 1,
        FieldType::U16 | FieldType::I16 => 2,
        FieldType::U24 | FieldType::I24 => 3,
        FieldType::U32 | FieldType::I32 => 4,
        FieldType::U64 | FieldType::I64 => 8,
        _ => return None,
    })
}

/// Fixed byte size of numeric/bool types; `None` for length-based utf8/hex/skip.
pub fn fixed_size(t: FieldType) -> Option<usize> {
    match t {
        FieldType::F32 => Some(4),
        FieldType::F64 => Some(8),
        FieldType::Bool => Some(1),
        _ => int_width(t),
    }
}

fn is_signed(t: FieldType) -> bool {
    matches!(
        t,
        FieldType::I8 | FieldType::I16 | FieldType::I24 | FieldType::I32 | FieldType::I64
    )
}

fn finite_or(v: Option<f64>, fallback: f64) -> f64 {
    match v {
        Some(x) if x.is_finite() => x,
        _ => fallback,
    }
}

fn has_scaling(f: &ParserField) -> bool {
    finite_or(f.scale, 1.0) != 1.0 || finite_or(f.offset, 0.0) != 0.0
}

fn scaled(f: &ParserField, v: f64) -> f64 {
    v * finite_or(f.scale, 1.0) + finite_or(f.offset, 0.0)
}

/// Number → display string without binary-float noise. Matches JavaScript's number formatting,
/// `String(Number(x.toPrecision(precision)))`:
/// - integral values below 1e15 print exactly (`-0` → `"0"`);
/// - otherwise round to `precision` significant digits, ties away from zero
///   (`0.30000000000000004` → `"0.3"`), trailing zeros dropped;
/// - plain decimal notation for 1e-6 ≤ |x| < 1e21, else exponent notation (`"1e-7"`,
///   `"1.5e+21"`); `"NaN"`, `"Infinity"`, `"-Infinity"`.
pub fn format_number(x: f64, precision: usize) -> String {
    if x.is_nan() {
        return "NaN".to_owned();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_owned();
    }
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return format!("{}", x as i64);
    }
    let p = precision.clamp(1, 17);
    let (digits, exp) = round_significant(x.abs(), p);
    // Like `Number(…)` then `String(…)`: back to the nearest double, then its shortest
    // round-trip digits (identical to `digits` for p <= 15; differs only for p 16–17).
    let decimal = format!(
        "{}e{}",
        String::from_utf8_lossy(&digits),
        exp - (digits.len() as i32 - 1)
    );
    let shortest = format!("{:e}", decimal.parse::<f64>().unwrap_or(x.abs()));
    let (mant, e) = shortest.split_once('e').unwrap_or((&shortest, "0"));
    let digits: Vec<u8> = mant.bytes().filter(u8::is_ascii_digit).collect();
    let exp: i32 = e.parse().unwrap_or(0);
    let mut out = String::with_capacity(digits.len() + 8);
    if x < 0.0 {
        out.push('-');
    }
    js_layout(&mut out, &digits, exp);
    out
}

/// `a` (finite, > 0) rounded to `p` significant digits, ties away from zero (like JS
/// `toPrecision`; Rust's own `{:.e}` rounds ties to even). Returns the digits without trailing
/// zeros and the decimal exponent of the first digit.
fn round_significant(a: f64, p: usize) -> (Vec<u8>, i32) {
    // 40 extra digits of the (correctly rounded) exact expansion are far more than a double
    // needs for its digit at position `p` to be exact, so `>= '5'` is an exact half-up test.
    let s = format!("{:.*e}", p + 40, a);
    let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let mut exp: i32 = exp.parse().unwrap_or(0);
    let all: Vec<u8> = mant.bytes().filter(u8::is_ascii_digit).collect();
    let mut d = all[..p].to_vec();
    if all[p] >= b'5' {
        let mut i = p;
        loop {
            if i == 0 {
                // 9…9 rounded up to 10…0.
                d.insert(0, b'1');
                d.pop();
                exp += 1;
                break;
            }
            i -= 1;
            if d[i] == b'9' {
                d[i] = b'0';
            } else {
                d[i] += 1;
                break;
            }
        }
    }
    while d.len() > 1 && d.last() == Some(&b'0') {
        d.pop();
    }
    (d, exp)
}

/// Lay out significant `digits` (first digit has decimal exponent `exp`) the way JavaScript's
/// Number → String conversion does.
fn js_layout(out: &mut String, digits: &[u8], exp: i32) {
    let k = digits.len() as i32;
    let n = exp + 1; // value = 0.d1d2… × 10^n
    let push = |out: &mut String, d: &[u8]| out.extend(d.iter().map(|&b| char::from(b)));
    if k <= n && n <= 21 {
        push(out, digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        push(out, &digits[..n as usize]);
        out.push('.');
        push(out, &digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        push(out, digits);
    } else {
        push(out, &digits[..1]);
        if k > 1 {
            out.push('.');
            push(out, &digits[1..]);
        }
        out.push('e');
        out.push(if n - 1 < 0 { '-' } else { '+' });
        out.push_str(&(n - 1).abs().to_string());
    }
}

fn read_uint(bytes: &[u8], little: bool) -> u64 {
    let mut v: u64 = 0;
    for i in 0..bytes.len() {
        let b = bytes[if little { bytes.len() - 1 - i } else { i }];
        v = (v << 8) | u64::from(b);
    }
    v
}

fn error_field(f: &ParserField, message: String) -> DecodedField {
    DecodedField {
        name: f.name.clone(),
        value: String::new(),
        raw: String::new(),
        unit: f.unit.clone(),
        error: Some(message),
    }
}

/// Decode one integer field from exactly `width` bytes (already bounds-checked).
///
/// Bitfield extraction works on the raw (unsigned) bits: `(raw & mask) >> shift`, where `mask`
/// defaults to the whole field and bits above the field width are ignored. For signed types the
/// result is then sign-extended from its own width, the bit length of `mask >> shift` — i.e. a
/// signed type with a mask is a signed bitfield, like C's `int x : 4`. Without a mask this is
/// exactly an arithmetic shift of the sign-extended value.
fn decode_int(f: &ParserField, slice: &[u8], little: bool) -> String {
    let bits = slice.len() * 8;
    let field_mask = if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let raw = read_uint(slice, little);
    let mask = f.mask.unwrap_or(u64::MAX) & field_mask;
    let shift = f.shift.unwrap_or(0);
    let (bitsval, width_mask) = if shift >= 64 {
        (0, 0)
    } else {
        ((raw & mask) >> shift, mask >> shift)
    };
    let mut v = i128::from(bitsval);
    if is_signed(f.field_type) {
        let width = 64 - width_mask.leading_zeros();
        if width > 0 && (bitsval >> (width - 1)) & 1 == 1 {
            v -= 1i128 << width;
        }
    }
    if let Some(label) = f.enum_map.as_ref().and_then(|m| m.get(&v.to_string())) {
        return label.clone();
    }
    if has_scaling(f) {
        format_number(scaled(f, v as f64), 12)
    } else {
        v.to_string()
    }
}

/// Decode `bytes` with `def`. Never fails as a whole; per-field problems go to
/// `DecodedField.error`.
pub fn decode(def: &ParserDef, bytes: &[u8]) -> Vec<DecodedField> {
    let mut out = Vec::with_capacity(def.fields.len());
    let mut cursor: usize = 0;
    for f in &def.fields {
        let little = f.endian.unwrap_or(def.endian) == Endian::Le;
        let start = f.at.map_or(cursor, |a| a as usize);
        let size = match fixed_size(f.field_type) {
            Some(n) => n,
            None => f
                .length
                .map_or(bytes.len().saturating_sub(start), |l| l as usize),
        };
        let end = start.saturating_add(size);
        cursor = end;

        if f.field_type == FieldType::Skip {
            continue;
        }
        if end > bytes.len() {
            let avail = bytes.len().saturating_sub(start);
            out.push(error_field(
                f,
                format!("needs {size} byte(s) at offset {start}, only {avail} available"),
            ));
            continue;
        }

        let slice = &bytes[start..end];
        let value = match f.field_type {
            FieldType::Utf8 => {
                // C string: the text ends at the first NUL (fixed-size buffers are NUL padded
                // and may hold stale bytes after the terminator); `raw` keeps every byte.
                let text = slice
                    .iter()
                    .position(|&b| b == 0)
                    .map_or(slice, |i| &slice[..i]);
                String::from_utf8_lossy(text).into_owned()
            }
            FieldType::Hex => hex::encode_with_sep(slice, " "),
            FieldType::Bool => if slice[0] != 0 { "true" } else { "false" }.to_owned(),
            FieldType::F32 => {
                let mut b = [0u8; 4];
                b.copy_from_slice(slice);
                let x = if little {
                    f32::from_le_bytes(b)
                } else {
                    f32::from_be_bytes(b)
                };
                let x = f64::from(x);
                let shown = if has_scaling(f) { scaled(f, x) } else { x };
                format_number(shown, 7)
            }
            FieldType::F64 => {
                let mut b = [0u8; 8];
                b.copy_from_slice(slice);
                let x = if little {
                    f64::from_le_bytes(b)
                } else {
                    f64::from_be_bytes(b)
                };
                let shown = if has_scaling(f) { scaled(f, x) } else { x };
                format_number(shown, 15)
            }
            FieldType::Skip => continue,
            _ => decode_int(f, slice, little),
        };
        out.push(DecodedField {
            name: f.name.clone(),
            value,
            raw: hex::encode(slice),
            unit: f.unit.clone(),
            error: None,
        });
    }
    out
}

/// Canonical-compare two UUID strings (any form `uuid::parse` accepts: short 16/32-bit, `0x`,
/// braces, compact 32 digits, any case, surrounding whitespace). If either does not parse, the
/// trimmed strings are compared case-insensitively. Fast path for the common case where both
/// are already canonical (backend entries and validated definitions are).
pub fn uuid_eq(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let dashed = |s: &str| {
        let b = s.as_bytes();
        b.len() == 36 && b[8] == b'-' && !b[0].is_ascii_whitespace() && !b[35].is_ascii_whitespace()
    };
    if dashed(a) && dashed(b) {
        // Both full dashed form (or garbage of that shape): case-insensitive equality was the
        // whole test.
        return false;
    }
    match (uuid::parse(a), uuid::parse(b)) {
        (Ok(x), Ok(y)) => x == y,
        (Err(_), Err(_)) => a.trim().eq_ignore_ascii_case(b.trim()),
        _ => false,
    }
}

/// First parser applicable to (`char_uuid`, `op`), if any.
pub fn select<'a>(defs: &'a Definitions, char_uuid: &str, op: LogOp) -> Option<&'a ParserDef> {
    defs.parsers
        .iter()
        .find(|p| uuid_eq(&p.char_uuid, char_uuid) && (p.ops.is_empty() || p.ops.contains(&op)))
}

/// `decoded` for a log entry: `None` if the entry has no value/charUuid or no parser matches.
pub fn decode_entry(defs: &Definitions, entry: &LogEntry) -> Option<Vec<DecodedField>> {
    if defs.parsers.is_empty() {
        return None;
    }
    let char_uuid = entry.char_uuid.as_deref()?;
    let value = entry.value.as_deref()?;
    let def = select(defs, char_uuid, entry.op)?;
    let bytes = crate::hex::decode(value).ok()?;
    Some(decode(def, &bytes))
}

fn trimmed_opt(s: &mut Option<String>) {
    if let Some(v) = s {
        let t = v.trim();
        if t.is_empty() {
            *s = None;
        } else if t.len() != v.len() {
            *s = Some(t.to_owned());
        }
    }
}

fn validate_field(pctx: &str, i: usize, f: &mut ParserField) -> CoreResult<()> {
    let fname = f.name.trim().to_owned();
    let ctx = if fname.is_empty() {
        format!("{pctx}, field #{}", i + 1)
    } else {
        format!("{pctx}, field {fname:?}")
    };
    let bad = |why: String| CoreError::invalid_argument(format!("{ctx}: {why}"));
    if fname.is_empty() && f.field_type != FieldType::Skip {
        return Err(bad("empty name".into()));
    }
    f.name = fname;
    if let Some(at) = f.at.filter(|a| *a > MAX_OFFSET) {
        return Err(bad(format!("offset {at} exceeds {MAX_OFFSET}")));
    }
    if let Some(len) = f.length.filter(|l| *l > MAX_OFFSET) {
        return Err(bad(format!("length {len} exceeds {MAX_OFFSET}")));
    }
    for (what, v) in [("scale", f.scale), ("offset", f.offset)] {
        if v.is_some_and(|x| !x.is_finite()) {
            return Err(bad(format!("{what} must be a finite number")));
        }
    }
    // The value ranges of mask/shift are part of the document format (they must survive a trip
    // through a JSON number in JavaScript), so they hold for every field type. A negative or
    // non-integer value, or one above u64/u32, already fails deserialization (`mask: u64`,
    // `shift: u32` in types.rs) before this runs.
    if let Some(mask) = f.mask.filter(|m| *m > MAX_MASK) {
        return Err(bad(format!(
            "mask {mask} exceeds {MAX_MASK} (2^53-1, the largest integer a JSON number holds exactly)"
        )));
    }
    if let Some(shift) = f.shift.filter(|s| *s > MAX_SHIFT) {
        return Err(bad(format!("shift {shift} exceeds {MAX_SHIFT}")));
    }
    // Beyond that, mask/shift/enumMap only apply to integers; they are ignored (not rejected)
    // elsewhere so switching a field's type in the editor never makes the document unsaveable.
    if let Some(width) = int_width(f.field_type) {
        if let Some(shift) = f.shift.filter(|s| *s as usize >= width * 8) {
            return Err(bad(format!(
                "shift {shift} must be smaller than the field width ({} bits)",
                width * 8
            )));
        }
        if let Some(map) = &f.enum_map {
            for key in map.keys() {
                if key.trim().parse::<i128>().is_err() || key.trim() != key {
                    return Err(bad(format!("enumMap key {key:?} is not a decimal integer")));
                }
            }
        }
    }
    trimmed_opt(&mut f.unit);
    Ok(())
}

/// Validate a definitions document before saving (`defs_set`): UUIDs parse (and are
/// canonicalized in place), names/ids are non-empty, parser ids unique, offsets/lengths sane,
/// masks at most [`MAX_MASK`] and shifts at most [`MAX_SHIFT`] (any field type), integer shifts
/// smaller than the field width, enum keys are decimal integers, scale/offset finite.
/// Errors with `invalidArgument` naming the parser and field.
pub fn validate(defs: &mut Definitions) -> CoreResult<()> {
    for (i, n) in defs.uuid_names.iter_mut().enumerate() {
        n.uuid = uuid::normalize(&n.uuid).map_err(|e| e.context(format!("uuidNames[{i}]")))?;
        let name = n.name.trim();
        if name.is_empty() {
            return Err(CoreError::invalid_argument(format!(
                "uuidNames[{i}] ({}): empty name",
                n.uuid
            )));
        }
        n.name = name.to_owned();
    }
    let mut ids = HashSet::new();
    for (i, p) in defs.parsers.iter_mut().enumerate() {
        let id = p.id.trim().to_owned();
        if id.is_empty() {
            return Err(CoreError::invalid_argument(format!(
                "parser #{} ({:?}): empty id",
                i + 1,
                p.name
            )));
        }
        if !ids.insert(id.clone()) {
            return Err(CoreError::invalid_argument(format!(
                "parser {id:?}: duplicate id"
            )));
        }
        p.id = id;
        let pctx = format!(
            "parser {:?}",
            if p.name.trim().is_empty() {
                &p.id
            } else {
                &p.name
            }
        );
        p.char_uuid = uuid::normalize(&p.char_uuid).map_err(|e| e.context(&pctx))?;
        for (j, f) in p.fields.iter_mut().enumerate() {
            validate_field(&pctx, j, f)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet_log::LogDraft;
    use crate::types::{ErrorCode, LogDir, UuidKind, UuidName};
    use std::collections::BTreeMap;

    const CHAR: &str = "0000fff1-0000-1000-8000-00805f9b34fb";

    fn field(name: &str, t: FieldType) -> ParserField {
        ParserField {
            name: name.into(),
            field_type: t,
            at: None,
            length: None,
            endian: None,
            mask: None,
            shift: None,
            scale: None,
            offset: None,
            unit: None,
            enum_map: None,
        }
    }

    fn pdef(fields: Vec<ParserField>, endian: Endian) -> ParserDef {
        ParserDef {
            id: "p1".into(),
            name: "test".into(),
            char_uuid: CHAR.into(),
            ops: vec![],
            endian,
            fields,
        }
    }

    fn dec(fields: Vec<ParserField>, hex_s: &str) -> Vec<DecodedField> {
        decode(&pdef(fields, Endian::Le), &hex::decode(hex_s).unwrap())
    }

    fn values(r: &[DecodedField]) -> Vec<&str> {
        r.iter().map(|f| f.value.as_str()).collect()
    }

    #[test]
    fn endian_and_continuation() {
        let r = dec(
            vec![field("a", FieldType::U16), field("b", FieldType::U16)],
            "3412 3412",
        );
        assert_eq!(values(&r), ["4660", "4660"]);
        assert_eq!(r[0].raw, "3412");
        let be = decode(
            &pdef(vec![field("a", FieldType::U16)], Endian::Be),
            &[0x12, 0x34],
        );
        assert_eq!(be[0].value, "4660");
        let mut f = field("a", FieldType::U16);
        f.endian = Some(Endian::Be);
        assert_eq!(dec(vec![f], "1234")[0].value, "4660");
    }

    #[test]
    fn all_integer_types() {
        let one = |t: FieldType, h: &str| dec(vec![field("x", t)], h)[0].value.clone();
        assert_eq!(one(FieldType::U8, "FF"), "255");
        assert_eq!(one(FieldType::I8, "FF"), "-1");
        assert_eq!(one(FieldType::I8, "7F"), "127");
        assert_eq!(one(FieldType::U16, "FFFF"), "65535");
        assert_eq!(one(FieldType::I16, "0080"), "-32768");
        assert_eq!(one(FieldType::U24, "010203"), (0x030201).to_string());
        assert_eq!(one(FieldType::I24, "FFFFFF"), "-1");
        assert_eq!(one(FieldType::I24, "000080"), "-8388608");
        assert_eq!(one(FieldType::U32, "FFFFFFFF"), "4294967295");
        assert_eq!(one(FieldType::I32, "00000080"), "-2147483648");
        assert_eq!(
            one(FieldType::U64, "FFFFFFFFFFFFFFFF"),
            "18446744073709551615"
        );
        assert_eq!(one(FieldType::I64, "FFFFFFFFFFFFFFFF"), "-1");
        assert_eq!(
            one(FieldType::I64, "0000000000000080"),
            i64::MIN.to_string()
        );
    }

    #[test]
    fn mask_shift_enum_scale() {
        let mut hi = field("hi", FieldType::U8);
        hi.at = Some(0);
        hi.mask = Some(0xF0);
        hi.shift = Some(4);
        let mut lo = field("lo", FieldType::U8);
        lo.at = Some(0);
        lo.mask = Some(0x0F);
        assert_eq!(values(&dec(vec![hi, lo], "A5")), ["10", "5"]);

        // Signed + mask = signed bitfield (sign-extended from the mask width); shift alone is
        // an arithmetic shift.
        let mut s = field("s", FieldType::I8);
        s.mask = Some(0x0F);
        assert_eq!(dec(vec![s], "FF")[0].value, "-1");
        let mut s = field("s", FieldType::I16);
        s.shift = Some(4);
        assert_eq!(dec(vec![s], "00FF")[0].value, "-16");

        let mut t = field("temp", FieldType::I16);
        t.scale = Some(0.01);
        t.unit = Some("C".into());
        let mut x = field("x", FieldType::U8);
        x.scale = Some(0.1);
        x.offset = Some(1.0);
        let r = dec(vec![t, x], "2A09 03");
        assert_eq!(r[0].value, "23.46");
        assert_eq!(r[0].unit.as_deref(), Some("C"));
        assert_eq!(r[0].raw, "2A09");
        assert_eq!(r[1].value, "1.3");

        let mut m = field("mode", FieldType::U8);
        m.enum_map = Some(BTreeMap::from([
            ("0".to_string(), "Off".to_string()),
            ("1".to_string(), "On".to_string()),
        ]));
        assert_eq!(dec(vec![m.clone()], "01")[0].value, "On");
        assert_eq!(dec(vec![m], "07")[0].value, "7");
        let mut masked = field("m", FieldType::U8);
        masked.mask = Some(0x03);
        masked.enum_map = Some(BTreeMap::from([("2".to_string(), "Two".to_string())]));
        assert_eq!(dec(vec![masked], "FE")[0].value, "Two");
        // Enum wins over scaling; negative keys work.
        let mut neg = field("n", FieldType::I8);
        neg.scale = Some(2.0);
        neg.enum_map = Some(BTreeMap::from([("-1".to_string(), "minus".to_string())]));
        assert_eq!(dec(vec![neg.clone()], "FF")[0].value, "minus");
        assert_eq!(dec(vec![neg], "02")[0].value, "4");
        // Huge shift on unvalidated input never panics.
        let mut big = field("b", FieldType::U8);
        big.shift = Some(200);
        assert_eq!(dec(vec![big], "FF")[0].value, "0");
    }

    #[test]
    fn floats_bool_text_hex() {
        let one = |f: ParserField, h: &str| dec(vec![f], h)[0].value.clone();
        assert_eq!(one(field("b", FieldType::Bool), "00"), "false");
        assert_eq!(one(field("b", FieldType::Bool), "02"), "true");
        assert_eq!(one(field("f", FieldType::F32), "C3F54840"), "3.14");
        let mut be = field("f", FieldType::F32);
        be.endian = Some(Endian::Be);
        assert_eq!(one(be, "4048F5C3"), "3.14");
        assert_eq!(one(field("d", FieldType::F64), "1F85EB51B81E0940"), "3.14");
        let mut sc = field("f", FieldType::F32);
        sc.scale = Some(2.0);
        assert_eq!(one(sc, "0000C03F"), "3");
        assert_eq!(one(field("f", FieldType::F32), "0000C07F"), "NaN");
        assert_eq!(one(field("f", FieldType::F32), "0000807F"), "Infinity");
        assert_eq!(one(field("f", FieldType::F32), "000080FF"), "-Infinity");

        let mut name = field("name", FieldType::Utf8);
        name.length = Some(5);
        let r = dec(
            vec![name, field("rest", FieldType::Utf8)],
            "48 69 00 00 00 21 21",
        );
        assert_eq!(r[0].value, "Hi");
        assert_eq!(r[0].raw, "4869000000");
        assert_eq!(r[1].value, "!!");
        // Invalid UTF-8 is shown lossily, never an error.
        let r = dec(vec![field("t", FieldType::Utf8)], "41FF42");
        assert_eq!(r[0].value, "A\u{FFFD}B");
        assert!(r[0].error.is_none());
        // Korean text.
        let r = dec(
            vec![field("t", FieldType::Utf8)],
            &hex::encode("한글".as_bytes()),
        );
        assert_eq!(r[0].value, "한글");

        let mut blob = field("blob", FieldType::Hex);
        blob.length = Some(3);
        let r = dec(vec![blob], "0A1B2C3D");
        assert_eq!(r[0].value, "0A 1B 2C");
        assert_eq!(r[0].raw, "0A1B2C");
    }

    #[test]
    fn skip_and_absolute_offsets() {
        let mut pad = field("pad", FieldType::Skip);
        pad.length = Some(2);
        let r = dec(vec![pad, field("v", FieldType::U8)], "AA BB 07");
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].name.as_str(), r[0].value.as_str()), ("v", "7"));

        let at = |n: &str, a: Option<u32>| {
            let mut f = field(n, FieldType::U8);
            f.at = a;
            f
        };
        let r = dec(
            vec![
                at("last", Some(3)),
                at("next", None),
                at("first", Some(0)),
                at("after", None),
            ],
            "01 02 03 04 05",
        );
        assert_eq!(values(&r), ["4", "5", "1", "2"]);
        // Empty remainder → empty text, not an error.
        let r = dec(
            vec![field("a", FieldType::U8), field("t", FieldType::Utf8)],
            "01",
        );
        assert_eq!(r[1].value, "");
        assert!(r[1].error.is_none());
        let r = dec(vec![field("h", FieldType::Hex)], "");
        assert_eq!((r[0].value.as_str(), r[0].error.is_none()), ("", true));
    }

    #[test]
    fn short_input_errors_per_field_and_continues() {
        let mut c = field("c", FieldType::U8);
        c.at = Some(0);
        let mut unit = field("b", FieldType::U16);
        unit.unit = Some("V".into());
        let r = dec(vec![field("a", FieldType::U8), unit, c], "01 02");
        assert_eq!(r[0].value, "1");
        assert!(r[0].error.is_none());
        let e = r[1].error.as_deref().unwrap();
        assert!(
            e.contains("needs 2 byte(s) at offset 1, only 1 available"),
            "{e}"
        );
        assert_eq!((r[1].value.as_str(), r[1].raw.as_str()), ("", ""));
        assert_eq!(r[1].unit.as_deref(), Some("V"));
        assert_eq!(r[2].value, "1");

        let mut t = field("t", FieldType::Utf8);
        t.length = Some(4);
        assert!(dec(vec![t], "4142")[0].error.is_some());
        // Offset beyond the end for a rest-of-value field.
        let mut h = field("h", FieldType::Hex);
        h.at = Some(10);
        assert!(dec(vec![h], "01")[0].error.is_some());
        // Every field after a too-short one (without `at`) also reports an error.
        let r = dec(
            vec![field("a", FieldType::U32), field("b", FieldType::U8)],
            "010203",
        );
        assert!(r[0].error.is_some() && r[1].error.is_some());
        // Huge offsets never overflow.
        let mut far = field("far", FieldType::U64);
        far.at = Some(u32::MAX);
        assert!(dec(vec![far], "00")[0].error.is_some());
        assert!(dec(vec![], "01").is_empty());
    }

    #[test]
    fn number_formatting() {
        assert_eq!(format_number(0.1 + 0.2, 12), "0.3");
        assert_eq!(format_number(-0.0, 12), "0");
        assert_eq!(format_number(25.0, 12), "25");
        assert_eq!(format_number(-40.5, 12), "-40.5");
        assert_eq!(format_number(1.0 / 3.0, 7), "0.3333333");
        assert_eq!(format_number(123_456_789.123, 7), "123456800");
        // JS layout and half-up ties.
        assert_eq!(format_number(1.5e-7, 12), "1.5e-7");
        assert_eq!(format_number(-0.000_001_5, 12), "-0.0000015");
        assert_eq!(format_number(1.5e21, 12), "1.5e+21");
        assert_eq!(format_number(2.5e21, 1), "3e+21");
        assert_eq!(format_number(9.999_999_9, 7), "10");
        assert_eq!(format_number(0.999_999_99, 7), "1");
        assert_eq!(format_number(1_048_576.5, 7), "1048577");
        assert_eq!(format_number(12.345, 17), "12.345");
        assert_eq!(format_number(0.1 + 0.2, 17), "0.30000000000000004");
    }

    fn defs_with(parsers: Vec<ParserDef>) -> Definitions {
        Definitions {
            uuid_names: vec![],
            parsers,
        }
    }

    #[test]
    fn selection() {
        let mk = |id: &str, ops: Vec<LogOp>, char_uuid: &str| ParserDef {
            id: id.into(),
            char_uuid: char_uuid.into(),
            ops,
            ..pdef(vec![field("x", FieldType::U8)], Endian::Le)
        };
        let defs = defs_with(vec![
            mk("write-only", vec![LogOp::Write, LogOp::WriteNoRsp], CHAR),
            mk("any", vec![], CHAR),
            mk("second-any", vec![], CHAR),
            mk("other", vec![], "0000fff2-0000-1000-8000-00805f9b34fb"),
        ]);
        assert_eq!(select(&defs, CHAR, LogOp::Write).unwrap().id, "write-only");
        assert_eq!(select(&defs, CHAR, LogOp::Notify).unwrap().id, "any");
        assert_eq!(
            select(&defs, "0000fff2-0000-1000-8000-00805f9b34fb", LogOp::Read)
                .unwrap()
                .id,
            "other"
        );
        assert_eq!(
            select(&defs, &CHAR.to_uppercase(), LogOp::Notify)
                .unwrap()
                .id,
            "any"
        );
        assert_eq!(select(&defs, "fff1", LogOp::Notify).unwrap().id, "any");
        assert!(select(&defs, "0000aaaa-0000-1000-8000-00805f9b34fb", LogOp::Write).is_none());
        assert!(select(&defs, "garbage", LogOp::Write).is_none());
        // A non-canonical parser UUID still matches canonical entries.
        let defs = defs_with(vec![mk("short", vec![], "FFF1")]);
        assert_eq!(select(&defs, CHAR, LogOp::Read).unwrap().id, "short");
    }

    #[test]
    fn decode_entry_requires_value_and_char() {
        let defs = defs_with(vec![pdef(vec![field("x", FieldType::U8)], Endian::Le)]);
        let e = LogDraft::central(LogDir::Rx, LogOp::Notify)
            .char_uuid(CHAR)
            .value_hex("07")
            .into_entry(1);
        assert_eq!(decode_entry(&defs, &e).unwrap()[0].value, "7");
        let mut no_val = e.clone();
        no_val.value = None;
        assert!(decode_entry(&defs, &no_val).is_none());
        let mut no_char = e.clone();
        no_char.char_uuid = None;
        assert!(decode_entry(&defs, &no_char).is_none());
        let mut bad_hex = e.clone();
        bad_hex.value = Some("0".into());
        assert!(decode_entry(&defs, &bad_hex).is_none());
        assert!(decode_entry(&Definitions::default(), &e).is_none());
    }

    /// Conformance vectors (`testdata/parser_vectors.json`). Every `DecodedField` must match
    /// exactly, except `error`, which is compared as present vs absent only (the vectors do not
    /// fix the message wording).
    ///
    /// Every decode vector's `def` must also pass [`validate`], so the vectors only describe
    /// documents that can actually be saved. A vector that deliberately feeds the decoder an unsaveable definition (decode
    /// robustness on unvalidated input) carries `"invalid": true`; for those, validation must
    /// fail instead, so the flag cannot be left on a vector that has become valid.
    #[test]
    fn shared_conformance_vectors() {
        #[derive(serde::Deserialize)]
        struct DecodeVector {
            name: String,
            def: ParserDef,
            hex: String,
            expect: Vec<DecodedField>,
            /// Intentionally invalid definition (see above).
            #[serde(default)]
            invalid: bool,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SelectVector {
            name: String,
            defs: Definitions,
            char_uuid: String,
            op: LogOp,
            expect_parser_id: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Vectors {
            decode: Vec<DecodeVector>,
            select: Vec<SelectVector>,
        }
        /// The field with `error` reduced to present/absent.
        fn comparable(fields: &[DecodedField]) -> Vec<DecodedField> {
            let has = |e: &Option<String>| e.as_ref().map(|_| "error".to_owned());
            fields
                .iter()
                .map(|f| DecodedField {
                    error: has(&f.error),
                    ..f.clone()
                })
                .collect()
        }

        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../testdata/parser_vectors.json"
        );
        let text = std::fs::read_to_string(path).expect("read parser_vectors.json");
        let vectors: Vectors = serde_json::from_str(&text).expect("parse parser_vectors.json");
        assert!(vectors.decode.len() >= 60);

        let mut failures = Vec::new();
        for v in &vectors.decode {
            let mut doc = Definitions {
                uuid_names: Vec::new(),
                parsers: vec![v.def.clone()],
            };
            match (validate(&mut doc), v.invalid) {
                (Ok(()), false) | (Err(_), true) => {}
                (Err(e), false) => failures.push(format!(
                    "decode {:?}: def rejected by validate() ({}); fix the vector or mark it \"invalid\": true",
                    v.name, e.message
                )),
                (Ok(()), true) => failures.push(format!(
                    "decode {:?}: marked \"invalid\" but validate() accepts it",
                    v.name
                )),
            }
            let bytes = hex::decode(&v.hex).expect("vector hex");
            let got = comparable(&decode(&v.def, &bytes));
            let want = comparable(&v.expect);
            if got != want {
                failures.push(format!(
                    "decode {:?}:\n  got  {got:?}\n  want {want:?}",
                    v.name
                ));
            }
        }
        for v in &vectors.select {
            let got = select(&v.defs, &v.char_uuid, v.op).map(|p| p.id.clone());
            if got != v.expect_parser_id {
                failures.push(format!(
                    "select {:?}: got {got:?}, want {:?}",
                    v.name, v.expect_parser_id
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn validate_canonicalizes_and_rejects() {
        let mut f = field(" t ", FieldType::I16);
        f.unit = Some("  ".into());
        let mut defs = Definitions {
            uuid_names: vec![UuidName {
                uuid: "FFF0".into(),
                name: " Vendor ".into(),
                kind: UuidKind::Service,
            }],
            parsers: vec![ParserDef {
                id: " p1 ".into(),
                char_uuid: "FFF1".into(),
                ..pdef(vec![f, field("", FieldType::Skip)], Endian::Le)
            }],
        };
        validate(&mut defs).unwrap();
        assert_eq!(
            defs.uuid_names[0].uuid,
            "0000fff0-0000-1000-8000-00805f9b34fb"
        );
        assert_eq!(defs.uuid_names[0].name, "Vendor");
        assert_eq!(defs.parsers[0].id, "p1");
        assert_eq!(defs.parsers[0].char_uuid, CHAR);
        assert_eq!(defs.parsers[0].fields[0].name, "t");
        assert_eq!(defs.parsers[0].fields[0].unit, None);

        let good = || pdef(vec![field("x", FieldType::U8)], Endian::Le);
        let check = |mutate: &dyn Fn(&mut Definitions), needle: &str| {
            let mut d = defs_with(vec![good()]);
            mutate(&mut d);
            let e = validate(&mut d).expect_err(needle);
            assert_eq!(e.code, ErrorCode::InvalidArgument);
            assert!(e.message.contains(needle), "{} !~ {needle}", e.message);
        };
        check(&|d| d.parsers[0].char_uuid = "nope".into(), "invalid UUID");
        check(&|d| d.parsers[0].id = " ".into(), "empty id");
        check(&|d| d.parsers.push(good()), "duplicate id");
        check(&|d| d.parsers[0].fields[0].name = "".into(), "empty name");
        check(&|d| d.parsers[0].fields[0].shift = Some(8), "shift 8");
        check(
            &|d| d.parsers[0].fields[0].at = Some(70_000),
            "offset 70000",
        );
        check(
            &|d| d.parsers[0].fields[0].length = Some(70_000),
            "length 70000",
        );
        check(&|d| d.parsers[0].fields[0].scale = Some(f64::NAN), "scale");
        check(
            &|d| d.parsers[0].fields[0].offset = Some(f64::INFINITY),
            "offset must",
        );
        check(
            &|d| {
                d.parsers[0].fields[0].enum_map =
                    Some(BTreeMap::from([("one".to_string(), "1".to_string())]))
            },
            "enumMap key \"one\"",
        );
        check(
            &|d| {
                d.uuid_names.push(UuidName {
                    uuid: "zz".into(),
                    name: "x".into(),
                    kind: UuidKind::Descriptor,
                })
            },
            "uuidNames[0]",
        );
        check(
            &|d| {
                d.uuid_names.push(UuidName {
                    uuid: "2901".into(),
                    name: " ".into(),
                    kind: UuidKind::Descriptor,
                })
            },
            "empty name",
        );
        // Messages name the parser and the field.
        let mut d = defs_with(vec![good()]);
        d.parsers[0].fields[0].shift = Some(9);
        let e = validate(&mut d).unwrap_err();
        assert!(
            e.message.contains("parser \"test\", field \"x\""),
            "{}",
            e.message
        );
        // mask/shift/enum on non-integer fields are ignored, not rejected (within the ranges).
        let mut d = defs_with(vec![good()]);
        d.parsers[0].fields[0].field_type = FieldType::Utf8;
        d.parsers[0].fields[0].shift = Some(40);
        d.parsers[0].fields[0].mask = Some(MAX_MASK);
        d.parsers[0].fields[0].enum_map = Some(BTreeMap::from([("x".into(), "y".into())]));
        assert!(validate(&mut d).is_ok());
    }

    #[test]
    fn validate_mask_and_shift_ranges() {
        let with = |t: FieldType, mask: Option<u64>, shift: Option<u32>| {
            let mut f = field("bits", t);
            f.mask = mask;
            f.shift = shift;
            let mut d = defs_with(vec![pdef(vec![f], Endian::Le)]);
            validate(&mut d)
        };
        // Boundaries are accepted.
        assert!(with(FieldType::U64, Some(MAX_MASK), Some(MAX_SHIFT)).is_ok());
        assert!(with(FieldType::I64, Some(MAX_MASK), Some(0)).is_ok());
        assert!(with(FieldType::U8, Some(0), None).is_ok());
        // One past the boundary is rejected, naming the parser and the field, for any type.
        for t in [
            FieldType::U64,
            FieldType::U8,
            FieldType::Utf8,
            FieldType::F32,
        ] {
            for mask in [MAX_MASK + 1, 0xFFFF_FFFF_0000_0000, u64::MAX] {
                let e = with(t, Some(mask), None).expect_err("mask out of range");
                assert_eq!(e.code, ErrorCode::InvalidArgument);
                assert!(
                    e.message.contains("parser \"test\", field \"bits\"")
                        && e.message
                            .contains(&format!("mask {mask} exceeds {MAX_MASK}")),
                    "{}",
                    e.message
                );
            }
            for shift in [MAX_SHIFT + 1, 99, u32::MAX] {
                let e = with(t, None, Some(shift)).expect_err("shift out of range");
                assert_eq!(e.code, ErrorCode::InvalidArgument);
                assert!(
                    e.message.contains("parser \"test\", field \"bits\"")
                        && e.message.contains(&format!("shift {shift} exceeds 63")),
                    "{}",
                    e.message
                );
            }
        }
        // Integer shifts must still be smaller than the field width.
        let e = with(FieldType::U16, None, Some(16)).unwrap_err();
        assert!(
            e.message.contains("shift 16 must be smaller"),
            "{}",
            e.message
        );
    }

    /// Values outside u64/u32 (negative, fractional, or the rounded `18446744073709552000` a
    /// JavaScript double produces for 2^64-1) never reach `validate`: the typed document fails
    /// to deserialize as a whole.
    #[test]
    fn out_of_type_mask_or_shift_fails_deserialization() {
        let doc = |mask: &str, shift: &str| {
            format!(
                r#"{{"uuidNames":[],"parsers":[{{"id":"p","name":"n","charUuid":"fff1",
                "ops":[],"endian":"le","fields":[{{"name":"a","type":"u64",
                "mask":{mask},"shift":{shift}}}]}}]}}"#
            )
        };
        let parse = |m: &str, s: &str| serde_json::from_str::<Definitions>(&doc(m, s));
        assert!(parse("9007199254740991", "63").is_ok());
        assert!(parse("18446744073709551615", "0").is_ok()); // u64::MAX: parses, validate rejects
        for (m, s) in [
            ("18446744073709552000", "0"),
            ("-1", "0"),
            ("1.5", "0"),
            ("1", "-1"),
            ("1", "4294967296"),
        ] {
            assert!(
                parse(m, s).is_err(),
                "mask {m} shift {s} should not deserialize"
            );
        }
    }
}
