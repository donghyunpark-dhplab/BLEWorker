//! D-Bus property values as BlueZ sends them (`a{sv}` dictionaries of [`OwnedVariant`]) and the
//! small typed accessors the pure modules use. No bus access here.
//!
//! BlueZ nests variants (`ManufacturerData` is `a{qv}` whose values are `v` holding `ay`), and
//! whether a value arrives wrapped depends on how it was decoded, so every accessor looks
//! through any number of `Variant::Variant` layers first.

use std::collections::HashMap;

use zbus::{OwnedVariant, Variant};

/// One interface's properties: name → value.
pub(crate) type PropMap = HashMap<String, OwnedVariant>;
/// One object's interfaces: interface name → properties (`InterfacesAdded`,
/// `GetManagedObjects`).
pub(crate) type IfaceMap = HashMap<String, PropMap>;

/// The value inside any number of `v` wrappers.
pub(crate) fn inner<'b, 'a>(v: &'b Variant<'a>) -> &'b Variant<'a> {
    let mut v = v;
    while let Variant::Variant(b) = v {
        v = b;
    }
    v
}

/// Property `key` with its `v` wrappers removed.
pub(crate) fn get<'m>(props: &'m PropMap, key: &str) -> Option<&'m Variant<'static>> {
    props.get(key).map(|v| inner(v))
}

pub(crate) fn as_bool(v: &Variant<'_>) -> Option<bool> {
    match inner(v) {
        Variant::Bool(b) => Some(*b),
        _ => None,
    }
}

/// `n` (also accepts other integer types that fit, for robustness).
pub(crate) fn as_i16(v: &Variant<'_>) -> Option<i16> {
    match inner(v) {
        Variant::I16(n) => Some(*n),
        Variant::I32(n) => i16::try_from(*n).ok(),
        Variant::U8(n) => Some(i16::from(*n)),
        Variant::U16(n) => i16::try_from(*n).ok(),
        _ => None,
    }
}

/// `q`.
pub(crate) fn as_u16(v: &Variant<'_>) -> Option<u16> {
    match inner(v) {
        Variant::U16(n) => Some(*n),
        Variant::U8(n) => Some(u16::from(*n)),
        _ => None,
    }
}

/// `y`.
pub(crate) fn as_u8(v: &Variant<'_>) -> Option<u8> {
    match inner(v) {
        Variant::U8(n) => Some(*n),
        _ => None,
    }
}

/// `s` or `o`.
pub(crate) fn as_str<'b>(v: &'b Variant<'_>) -> Option<&'b str> {
    match inner(v) {
        Variant::Str(s) => Some(s),
        Variant::ObjectPath(p) => Some(p.as_str()),
        _ => None,
    }
}

/// `ay`.
pub(crate) fn as_bytes(v: &Variant<'_>) -> Option<Vec<u8>> {
    match inner(v) {
        Variant::Array(a) => a.inner().iter().map(as_u8).collect(),
        _ => None,
    }
}

/// `as`. Non-string elements are skipped.
pub(crate) fn as_str_list(v: &Variant<'_>) -> Option<Vec<String>> {
    match inner(v) {
        Variant::Array(a) => Some(
            a.inner()
                .iter()
                .filter_map(|e| as_str(e).map(str::to_owned))
                .collect(),
        ),
        _ => None,
    }
}

/// Entries of an `a{..}` dictionary (in key order).
pub(crate) fn dict_entries<'b>(v: &'b Variant<'_>) -> Vec<(&'b Variant<'b>, &'b Variant<'b>)> {
    match inner(v) {
        Variant::Dict(d) => d.iter().collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn get_bool(props: &PropMap, key: &str) -> Option<bool> {
    get(props, key).and_then(as_bool)
}

pub(crate) fn get_i16(props: &PropMap, key: &str) -> Option<i16> {
    get(props, key).and_then(as_i16)
}

pub(crate) fn get_u16(props: &PropMap, key: &str) -> Option<u16> {
    get(props, key).and_then(as_u16)
}

pub(crate) fn get_str<'m>(props: &'m PropMap, key: &str) -> Option<&'m str> {
    get(props, key).and_then(as_str)
}

pub(crate) fn get_bytes(props: &PropMap, key: &str) -> Option<Vec<u8>> {
    get(props, key).and_then(as_bytes)
}

pub(crate) fn get_str_list(props: &PropMap, key: &str) -> Option<Vec<String>> {
    get(props, key).and_then(as_str_list)
}

/// Apply a `PropertiesChanged` (changed values, invalidated names) to a cached map.
pub(crate) fn merge(cache: &mut PropMap, changed: &PropMap, invalidated: &[String]) {
    for (k, v) in changed {
        cache.insert(k.clone(), v.clone());
    }
    for k in invalidated {
        cache.remove(k);
    }
}

/// Test helpers: hand-built values in the shapes BlueZ sends.
#[cfg(test)]
pub(crate) mod build {
    use std::collections::HashMap;

    use zbus::{OwnedVariant, Variant};

    use super::PropMap;

    pub(crate) fn ov(v: Variant<'static>) -> OwnedVariant {
        OwnedVariant::try_from(v).expect("owned variant")
    }
    pub(crate) fn s(x: &str) -> OwnedVariant {
        ov(Variant::from(x.to_owned()))
    }
    pub(crate) fn bytes(x: &[u8]) -> OwnedVariant {
        ov(Variant::from(x.to_vec()))
    }
    pub(crate) fn strs(x: &[&str]) -> OwnedVariant {
        ov(Variant::from(
            x.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>(),
        ))
    }
    /// `a{qv}` with `ay` values.
    pub(crate) fn msd(entries: &[(u16, &[u8])]) -> OwnedVariant {
        let m: HashMap<u16, Variant<'static>> = entries
            .iter()
            .map(|(k, d)| (*k, Variant::new(Variant::from(d.to_vec()))))
            .collect();
        ov(Variant::from(m))
    }
    /// `a{sv}` with `ay` values.
    pub(crate) fn svc_data(entries: &[(&str, &[u8])]) -> OwnedVariant {
        let m: HashMap<String, Variant<'static>> = entries
            .iter()
            .map(|(k, d)| ((*k).to_owned(), Variant::new(Variant::from(d.to_vec()))))
            .collect();
        ov(Variant::from(m))
    }
    /// `a{yv}` with `ay` values.
    pub(crate) fn adv_data(entries: &[(u8, &[u8])]) -> OwnedVariant {
        let m: HashMap<u8, Variant<'static>> = entries
            .iter()
            .map(|(k, d)| (*k, Variant::new(Variant::from(d.to_vec()))))
            .collect();
        ov(Variant::from(m))
    }
    pub(crate) fn props(entries: Vec<(&str, OwnedVariant)>) -> PropMap {
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::build::*;
    use super::*;

    #[test]
    fn accessors_look_through_variant_wrappers() {
        let p = props(vec![
            ("RSSI", OwnedVariant::from(-61i16)),
            ("Powered", OwnedVariant::from(true)),
            (
                "Wrapped",
                ov(Variant::Variant(Box::new(Variant::Variant(Box::new(
                    Variant::U16(7),
                ))))),
            ),
            ("Alias", s("hci")),
            ("Flags", bytes(&[0x06])),
            ("UUIDs", strs(&["a", "b"])),
        ]);
        assert_eq!(get_i16(&p, "RSSI"), Some(-61));
        assert_eq!(get_bool(&p, "Powered"), Some(true));
        assert_eq!(get_u16(&p, "Wrapped"), Some(7));
        assert_eq!(get_str(&p, "Alias"), Some("hci"));
        assert_eq!(get_bytes(&p, "Flags"), Some(vec![0x06]));
        assert_eq!(
            get_str_list(&p, "UUIDs"),
            Some(vec!["a".into(), "b".into()])
        );
        // Wrong type / missing → None.
        assert_eq!(get_bool(&p, "RSSI"), None);
        assert_eq!(get_i16(&p, "Missing"), None);
        assert_eq!(get_bytes(&p, "UUIDs"), None);
    }

    #[test]
    fn dict_entries_in_key_order() {
        let v = msd(&[(0x0075, &[1]), (0x004C, &[2, 3])]);
        let e = dict_entries(&v);
        assert_eq!(e.len(), 2);
        assert_eq!(as_u16(e[0].0), Some(0x004C));
        assert_eq!(as_bytes(e[0].1), Some(vec![2, 3]));
        assert_eq!(as_u16(e[1].0), Some(0x0075));
    }

    #[test]
    fn merge_changed_and_invalidated() {
        let mut cache = props(vec![
            ("RSSI", OwnedVariant::from(-70i16)),
            ("TxPower", OwnedVariant::from(4i16)),
        ]);
        let changed = props(vec![("RSSI", OwnedVariant::from(-50i16))]);
        merge(&mut cache, &changed, &["TxPower".to_owned()]);
        assert_eq!(get_i16(&cache, "RSSI"), Some(-50));
        assert!(!cache.contains_key("TxPower"));
    }
}
