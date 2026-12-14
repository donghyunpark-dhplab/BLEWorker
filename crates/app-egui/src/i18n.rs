//! Translations (ARCHITECTURE §9.1, docs/ARCHITECTURE.md §13).
//!
//! The dictionaries are `assets/i18n/{ko,en}.json` (the source of truth, edited by hand), embedded
//! at compile time. They are nested objects whose leaves are the texts; a key is the dotted path.
//! The tests below hold both files to the same shape: identical key sets, identical `{placeholder}`
//! sets per key, every value a non-empty string, no duplicate or dotted keys, no empty objects.
//!
//! ```ignore
//! t("scan.start")                               // current locale
//! t_with("status.logCount", &[("count", "3")])  // `{name}` placeholders (see `interpolate`)
//! error_title(&err)                             // translated `code` (+ ATT code); `message` is the detail
//! ```
//!
//! Lookup order: current locale → English → the key itself (+ one warning per missing key).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};

use ble_core::CoreError;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Locale {
    Ko,
    En,
}

impl Locale {
    pub const ALL: [Locale; 2] = [Locale::Ko, Locale::En];

    pub fn as_str(self) -> &'static str {
        match self {
            Locale::Ko => "ko",
            Locale::En => "en",
        }
    }

    pub fn parse(s: &str) -> Option<Locale> {
        match s {
            "ko" => Some(Locale::Ko),
            "en" => Some(Locale::En),
            _ => None,
        }
    }

    /// Key of the locale's own name in the settings screen.
    pub fn label_key(self) -> &'static str {
        match self {
            Locale::Ko => "settings.langKo",
            Locale::En => "settings.langEn",
        }
    }
}

/// `"ko-KR"` / `"ko_KR.UTF-8"` → Korean; everything else → English.
pub fn locale_from_language(lang: &str) -> Locale {
    if lang.trim().to_ascii_lowercase().starts_with("ko") {
        Locale::Ko
    } else {
        Locale::En
    }
}

/// The OS display language as a BCP-47-ish tag (`"ko-KR"`), empty if unknown.
#[cfg(windows)]
pub fn os_language() -> String {
    use windows::Win32::Globalization::{
        GetUserDefaultUILanguage, LCIDToLocaleName, LOCALE_ALLOW_NEUTRAL_NAMES,
    };
    let mut buf = [0u16; 85];
    // SAFETY: plain Win32 calls; `buf` outlives the call and its length is passed with it.
    let n = unsafe {
        let lang = u32::from(GetUserDefaultUILanguage());
        LCIDToLocaleName(lang, Some(&mut buf), LOCALE_ALLOW_NEUTRAL_NAMES)
    };
    // `n` counts the terminating NUL; 0 means failure.
    let len = usize::try_from(n).unwrap_or(0).saturating_sub(1);
    String::from_utf16_lossy(&buf[..len.min(buf.len())])
}

/// The OS display language from the POSIX locale variables (gettext order).
#[cfg(not(windows))]
pub fn os_language() -> String {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let language =
        var("LANGUAGE").and_then(|v| v.split(':').find(|s| !s.is_empty()).map(str::to_owned));
    var("LC_ALL")
        .or(language)
        .or_else(|| var("LC_MESSAGES"))
        .or_else(|| var("LANG"))
        .unwrap_or_default()
}

/// Locale to use when the user has not picked one.
pub fn detect_locale() -> Locale {
    locale_from_language(&os_language())
}

/// Both dictionaries, flattened to `"area.item" → text`.
pub struct Catalog {
    ko: HashMap<String, String>,
    en: HashMap<String, String>,
}

impl Catalog {
    /// Parses the embedded JSON dictionaries.
    pub fn embedded() -> Result<Catalog, String> {
        Ok(Catalog {
            ko: parse_dictionary(include_str!("../assets/i18n/ko.json"))
                .map_err(|e| format!("ko.json: {e}"))?,
            en: parse_dictionary(include_str!("../assets/i18n/en.json"))
                .map_err(|e| format!("en.json: {e}"))?,
        })
    }

    fn empty() -> Catalog {
        Catalog {
            ko: HashMap::new(),
            en: HashMap::new(),
        }
    }

    fn dict(&self, locale: Locale) -> &HashMap<String, String> {
        match locale {
            Locale::Ko => &self.ko,
            Locale::En => &self.en,
        }
    }

    /// Text for `key`: `locale`, then English. `None` if neither has it.
    pub fn lookup(&self, locale: Locale, key: &str) -> Option<&str> {
        self.dict(locale)
            .get(key)
            .or_else(|| self.en.get(key))
            .map(String::as_str)
    }
}

/// Nested JSON object → flat map of string leaves. Non-string, non-object values are an error.
pub fn parse_dictionary(json: &str) -> Result<HashMap<String, String>, String> {
    fn walk(prefix: &str, v: &Value, out: &mut HashMap<String, String>) -> Result<(), String> {
        match v {
            Value::String(s) => {
                out.insert(prefix.to_owned(), s.clone());
                Ok(())
            }
            Value::Object(map) => {
                for (k, v) in map {
                    let key = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    walk(&key, v, out)?;
                }
                Ok(())
            }
            other => Err(format!("{prefix}: expected string or object, got {other}")),
        }
    }
    let root: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    if !root.is_object() {
        return Err("top level must be an object".into());
    }
    let mut out = HashMap::new();
    walk("", &root, &mut out)?;
    Ok(out)
}

/// Replaces `{name}` (name = `[A-Za-z0-9_]+`) with the matching param. Unknown placeholders stay
/// as-is.
pub fn interpolate(template: &str, params: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let closed = name_len > 0 && after[name_len..].starts_with('}');
        if closed {
            let name = &after[..name_len];
            match params.iter().find(|(k, _)| *k == name) {
                Some((_, v)) => out.push_str(v),
                None => {
                    out.push('{');
                    out.push_str(name);
                    out.push('}');
                }
            }
            rest = &after[name_len + 1..];
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// The `{name}` placeholders of a template, sorted and de-duplicated.
#[cfg(test)]
pub fn placeholders(template: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let name_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        if name_len > 0 && after[name_len..].starts_with('}') {
            found.push(after[..name_len].to_owned());
            rest = &after[name_len + 1..];
        } else {
            rest = after;
        }
    }
    found.sort();
    found.dedup();
    found
}

// ───────────────────────────── global state ─────────────────────────────

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| match Catalog::embedded() {
    Ok(c) => c,
    Err(e) => {
        // Only possible with a broken build (the JSON is checked by the tests below).
        tracing::error!("i18n dictionaries unreadable, showing keys: {e}");
        Catalog::empty()
    }
});

static LOCALE: AtomicU8 = AtomicU8::new(1); // 0 = ko, 1 = en

static WARNED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

pub fn set_locale(locale: Locale) {
    LOCALE.store(
        match locale {
            Locale::Ko => 0,
            Locale::En => 1,
        },
        Ordering::Relaxed,
    );
}

#[cfg(test)]
thread_local! {
    /// A locale for this test thread only (the global one is shared by the tests that run in
    /// parallel): see [`with_test_locale`].
    static TEST_LOCALE: std::cell::Cell<Option<Locale>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with `locale` as the locale of this thread (tests only), without touching the
/// process-wide one.
#[cfg(test)]
pub fn with_test_locale<R>(locale: Locale, f: impl FnOnce() -> R) -> R {
    let before = TEST_LOCALE.with(|c| c.replace(Some(locale)));
    let out = f();
    TEST_LOCALE.with(|c| c.set(before));
    out
}

pub fn locale() -> Locale {
    #[cfg(test)]
    if let Some(l) = TEST_LOCALE.with(std::cell::Cell::get) {
        return l;
    }
    if LOCALE.load(Ordering::Relaxed) == 0 {
        Locale::Ko
    } else {
        Locale::En
    }
}

fn missing(key: &str) {
    let mut warned = WARNED.lock();
    if !warned.contains(key) {
        tracing::warn!(key, "missing translation");
        warned.insert(key.to_owned());
    }
}

/// Translated text for `key` in the current locale; the key itself if it does not exist.
pub fn t(key: &str) -> Cow<'static, str> {
    let catalog: &'static Catalog = &CATALOG;
    match catalog.lookup(locale(), key) {
        Some(s) => Cow::Borrowed(s),
        None => {
            missing(key);
            Cow::Owned(key.to_owned())
        }
    }
}

/// [`t`] in a given locale (e.g. to size a layout for the longest of all translations).
pub fn t_in(locale: Locale, key: &str) -> Cow<'static, str> {
    let catalog: &'static Catalog = &CATALOG;
    match catalog.lookup(locale, key) {
        Some(s) => Cow::Borrowed(s),
        None => {
            missing(key);
            Cow::Owned(key.to_owned())
        }
    }
}

/// [`t`] with `{name}` placeholders filled from `params`. When `params` has `count` and it is 1,
/// the `{key}_one` text is used if the dictionary has one (English "1 device", not "1 devices").
pub fn t_with(key: &str, params: &[(&str, &str)]) -> String {
    interpolate(&t(&plural_key(key, params)), params)
}

/// `{key}_one` when `params` has `count` = "1" and that key exists, else `key`.
fn plural_key(key: &str, params: &[(&str, &str)]) -> String {
    let one = params
        .iter()
        .any(|(name, value)| *name == "count" && value.trim() == "1");
    if one {
        let key_one = format!("{key}_one");
        if CATALOG.lookup(locale(), &key_one).is_some() {
            return key_one;
        }
    }
    key.to_owned()
}

/// User-facing name of an error: translated `code` plus the ATT error when present, e.g.
/// `"GATT error (ATT error 0x0E)"`. The English `message` is *not* included (it is the detail).
pub fn error_title(err: &CoreError) -> String {
    let mut text = t(&format!("errors.{}", err.code.as_str())).into_owned();
    if let Some(p) = err.protocol_error {
        let code = format!("0x{p:02X}");
        text.push_str(&format!(
            " ({})",
            t_with("errors.protocolError", &[("code", &code)])
        ));
    }
    text
}

/// `12345` → `"12,345"` (both locales group by 3 with a comma).
pub fn fmt_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::ErrorCode;
    use std::collections::BTreeSet;

    fn catalog() -> Catalog {
        Catalog::embedded().expect("embedded dictionaries parse")
    }

    #[test]
    fn ko_and_en_have_identical_key_sets_and_non_empty_values() {
        let c = catalog();
        let ko: BTreeSet<_> = c.ko.keys().collect();
        let en: BTreeSet<_> = c.en.keys().collect();
        assert!(ko.len() > 100, "dictionary looks truncated: {}", ko.len());
        assert_eq!(
            ko.symmetric_difference(&en).collect::<Vec<_>>(),
            Vec::<&&String>::new()
        );
        for (k, v) in c.ko.iter().chain(c.en.iter()) {
            assert!(!v.is_empty(), "empty text: {k}");
        }
    }

    #[test]
    fn per_key_placeholder_sets_match() {
        let c = catalog();
        for (k, ko) in &c.ko {
            let en = &c.en[k];
            assert_eq!(
                placeholders(ko),
                placeholders(en),
                "placeholders differ: {k}"
            );
        }
    }

    #[test]
    fn every_error_code_is_translated() {
        let c = catalog();
        for code in ErrorCode::ALL {
            let key = format!("errors.{}", code.as_str());
            assert!(c.ko.contains_key(&key), "ko {key}");
            assert!(c.en.contains_key(&key), "en {key}");
        }
    }

    #[test]
    fn looks_up_dotted_keys_with_english_fallback() {
        let c = catalog();
        assert_eq!(c.lookup(Locale::Ko, "nav.scan"), Some("스캐너"));
        assert_eq!(c.lookup(Locale::En, "nav.scan"), Some("Scanner"));
        assert_eq!(c.lookup(Locale::En, "nav"), None);
        assert_eq!(c.lookup(Locale::En, "nope.nothing"), None);
        let mut partial = Catalog::empty();
        partial.en.insert("a.b".into(), "B".into());
        assert_eq!(partial.lookup(Locale::Ko, "a.b"), Some("B"));
    }

    #[test]
    fn interpolates_placeholders() {
        assert_eq!(
            interpolate("ATT error {code}", &[("code", "0x0E")]),
            "ATT error 0x0E"
        );
        assert_eq!(
            interpolate("{a}/{b}/{c}", &[("a", "1"), ("b", "x")]),
            "1/x/{c}"
        );
        assert_eq!(interpolate("plain", &[]), "plain");
        assert_eq!(interpolate("{a}{a}", &[("a", "z")]), "zz");
        // Not placeholders: empty name, non-word chars, unclosed.
        assert_eq!(interpolate("{} {a-b} {x", &[("x", "1")]), "{} {a-b} {x");
        assert_eq!(interpolate("한글 {n}개", &[("n", "3")]), "한글 3개");
        assert_eq!(placeholders("{b} {a} {b} {} {c"), vec!["a", "b"]);
    }

    #[test]
    fn detects_locale_from_os_language() {
        assert_eq!(locale_from_language("ko-KR"), Locale::Ko);
        assert_eq!(locale_from_language("ko"), Locale::Ko);
        assert_eq!(locale_from_language("ko_KR.UTF-8"), Locale::Ko);
        assert_eq!(locale_from_language("en-US"), Locale::En);
        assert_eq!(locale_from_language("ja-JP"), Locale::En);
        assert_eq!(locale_from_language(""), Locale::En);
        assert_eq!(locale_from_language("C"), Locale::En);
    }

    #[test]
    fn global_t_missing_key_returns_key_and_describes_errors() {
        // Only this test touches the global locale.
        set_locale(Locale::En);
        assert_eq!(t("nav.scan"), "Scanner");
        assert_eq!(t("no.such.key"), "no.such.key");
        assert_eq!(t_with("scan.deviceCount", &[("count", "3")]), "3 devices");
        let e = CoreError::gatt("write failed", Some(0x0E));
        assert_eq!(error_title(&e), "GATT error (ATT error 0x0E)");
        assert_eq!(t_with("scan.deviceCount", &[("count", "1")]), "1 device");
        set_locale(Locale::Ko);
        assert_eq!(locale(), Locale::Ko);
        assert_eq!(t("nav.scan"), "스캐너");
        set_locale(Locale::En);
    }

    #[test]
    fn formats_counts_with_grouping() {
        assert_eq!(fmt_count(0), "0");
        assert_eq!(fmt_count(999), "999");
        assert_eq!(fmt_count(1000), "1,000");
        assert_eq!(fmt_count(50_000), "50,000");
        assert_eq!(fmt_count(1_234_567), "1,234,567");
    }

    /// Raw dictionary tree that, unlike `serde_json::Value`, rejects duplicate object keys (a
    /// hand-edited file must not silently lose a text) and any value that is neither a string nor
    /// an object.
    enum Node {
        Text(String),
        Object(Vec<(String, Node)>),
    }

    impl<'de> serde::Deserialize<'de> for Node {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Node, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = Node;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("a string or an object")
                }
                fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<Node, E> {
                    Ok(Node::Text(s.to_owned()))
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut m: A,
                ) -> Result<Node, A::Error> {
                    let mut entries: Vec<(String, Node)> = Vec::new();
                    while let Some((k, v)) = m.next_entry::<String, Node>()? {
                        if entries.iter().any(|(e, _)| *e == k) {
                            return Err(serde::de::Error::custom(format!("duplicate key {k:?}")));
                        }
                        entries.push((k, v));
                    }
                    Ok(Node::Object(entries))
                }
            }
            d.deserialize_any(V)
        }
    }

    /// Checks one dictionary file's tree; returns its flattened keys.
    fn check_tree(file: &str, prefix: &str, node: &Node, keys: &mut Vec<String>) {
        match node {
            Node::Text(s) => {
                assert!(!s.is_empty(), "{file}: empty string at {prefix}");
                keys.push(prefix.to_owned());
            }
            Node::Object(entries) => {
                assert!(!entries.is_empty(), "{file}: empty object at {prefix:?}");
                for (k, v) in entries {
                    assert!(
                        !k.is_empty() && !k.contains('.'),
                        "{file}: key {k:?} at {prefix:?} is empty or contains '.'"
                    );
                    let key = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    check_tree(file, &key, v, keys);
                }
            }
        }
    }

    #[test]
    fn dictionary_files_are_well_formed_and_parallel() {
        let mut flat = Vec::new();
        for (file, text) in [
            ("ko.json", include_str!("../assets/i18n/ko.json")),
            ("en.json", include_str!("../assets/i18n/en.json")),
        ] {
            let root: Node = serde_json::from_str(text).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert!(
                matches!(root, Node::Object(_)),
                "{file}: top level must be an object"
            );
            let mut keys = Vec::new();
            check_tree(file, "", &root, &mut keys);
            flat.push(keys.into_iter().collect::<BTreeSet<_>>());
        }
        let (ko, en) = (&flat[0], &flat[1]);
        assert_eq!(
            ko.difference(en).collect::<Vec<_>>(),
            Vec::<&String>::new(),
            "keys missing in en.json"
        );
        assert_eq!(
            en.difference(ko).collect::<Vec<_>>(),
            Vec::<&String>::new(),
            "keys missing in ko.json"
        );
    }

    #[test]
    fn rejects_malformed_dictionaries() {
        assert!(parse_dictionary("[]").is_err());
        assert!(serde_json::from_str::<Node>(r#"{"a": "x", "a": "y"}"#).is_err());
        assert!(serde_json::from_str::<Node>(r#"{"a": null}"#).is_err());
        assert!(parse_dictionary(r#"{"a": 1}"#).is_err());
        assert_eq!(
            parse_dictionary(r#"{"a": {"b": "x"}}"#).expect("valid")["a.b"],
            "x"
        );
    }
    /// WRD-1, WRD-5: the dictionary keeps to GLOSSARY 5 (the words it says not to use, the em
    /// dash). Hangul is written as escapes (no Hangul literals in code).
    #[test]
    fn dictionary_follows_the_glossary() {
        let c = catalog();
        // (word, glossary entry): Korean.
        let ko_banned = [
            ("송신", "G-5"),
            ("수신", "G-5"),
            ("전송", "G-6"),
            ("완료", "G-22"),
            ("재개", "G-26"),
            ("다크", "G-31"),
            ("라이트", "G-31"),
            ("접속", "G-3"),
            ("연결 해제", "G-4"),
            ("연결 중", "G-21"),
            ("제한 시간", "G-15"),
            ("서비스", "G-51"),
            ("특성", "G-51"),
            ("주변기기", "G-51"),
            ("HEX", "G-37"),
            ("송출", "G-127"),
            ("Mock", "G-58"),
            ("Company ID", "G-124: 회사 ID"),
            ("광고 주기", "G-126"),
            ("CCCD(2902)", "G-118"),
        ];
        let en_banned = [
            ("HEX", "G-37"),
            ("Try again", "G-65"),
            (" dev.", "G-45"),
            ("(s)", "plural: use a _one key"),
            ("Done", "G-22"),
            (" (ms)", "FRM-3: unit after the field"),
            (" (dBm)", "FRM-3: unit after the field"),
            ("Responders", "G-128"),
            ("on air", "G-127"),
            ("On air", "G-127"),
            ("Mock", "G-58"),
            ("mock", "G-58"),
            ("Path-loss", "G-123"),
            ("Est. ", "G-121: only in narrow places"),
            ("Adv ", "G-126: only in narrow places"),
            ("CCCD (2902)", "G-118"),
            ("company ID", "G-124"),
        ];
        let mut bad = Vec::new();
        for (key, text) in &c.ko {
            for (word, rule) in ko_banned {
                if text.contains(word) {
                    bad.push(format!("ko {key}: {rule}"));
                }
            }
        }
        for (key, text) in &c.en {
            for (word, rule) in en_banned {
                if text.contains(word) {
                    bad.push(format!("en {key}: {rule} {text:?}"));
                }
            }
        }
        // GM-54: Korean times take the Korean unit, not "s", after a number or a placeholder.
        for (key, text) in &c.ko {
            let b = text.as_bytes();
            for i in 1..b.len().saturating_sub(1) {
                let unit = b[i] == b' ' && b[i + 1] == b's';
                let after = b.get(i + 2).is_none_or(|c| !c.is_ascii_alphabetic());
                if unit && after && (b[i - 1].is_ascii_digit() || b[i - 1] == b'}') {
                    bad.push(format!("ko {key}: GM-54 {text:?}"));
                }
            }
        }
        for (lang, dict) in [("ko", &c.ko), ("en", &c.en)] {
            for (key, text) in dict {
                if text.contains('—') {
                    bad.push(format!("{lang} {key}: em dash (G-35)"));
                }
            }
        }
        bad.sort();
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn a_count_of_one_takes_the_one_key() {
        // Locale-free (other tests change the locale): both dictionaries have every _one key.
        let one = [("count", "1")];
        assert_eq!(plural_key("macros.stepCount", &one), "macros.stepCount_one");
        assert_eq!(
            plural_key("macros.stepCount", &[("count", "2")]),
            "macros.stepCount"
        );
        assert_eq!(plural_key("gatt.mtu", &one), "gatt.mtu");
        let c = catalog();
        assert_eq!(c.en["macros.stepCount_one"], "{count} step");
        assert_eq!(c.en["macros.stepCount"], "{count} steps");
    }
}
