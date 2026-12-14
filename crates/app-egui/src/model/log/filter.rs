//! Helpers around the contract's `LogFilter` (the list/badge parts).
//!
//! The matching rules themselves live in ble-core only: the dock evaluates entries with
//! [`ble_core::logbook::CompiledFilter`] (prepared once per filter change), the very code that
//! `log_query` / `log_export` run, so the view equals what an export with the same filter writes.
//! See its documentation for the rules.

use ble_core::types::{LogDir, LogFilter, LogOp, LogRole};

/// Filter-popover order of the roles.
pub const LOG_ROLES: [LogRole; 3] = [LogRole::Central, LogRole::Peripheral, LogRole::System];
/// `LOG_DIRS`
pub const LOG_DIRS: [LogDir; 4] = [LogDir::Tx, LogDir::Rx, LogDir::Info, LogDir::Error];

/// Operations per role (`LOG_OPS`).
pub fn log_ops(role: LogRole) -> &'static [LogOp] {
    use LogOp::*;
    match role {
        LogRole::Central => &[
            Connect, Disconnect, Discover, Read, Write, WriteNoRsp, Notify, Indicate, Subscribe,
            DescRead, DescWrite, Mtu, Pair,
        ],
        LogRole::Peripheral => &[
            AdvStart,
            AdvStop,
            ReadRequest,
            WriteRequest,
            Subscribers,
            NotifySent,
        ],
        LogRole::System => &[Scan, Macro, Note],
    }
}

fn nonblank(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn some_items<T>(v: &Option<Vec<T>>) -> bool {
    v.as_ref().is_some_and(|v| !v.is_empty())
}

/// Anything set? (blank text and empty lists do not count)
pub fn is_active(f: &LogFilter) -> bool {
    some_items(&f.origins)
        || some_items(&f.roles)
        || some_items(&f.dirs)
        || some_items(&f.ops)
        || nonblank(&f.address).is_some()
        || nonblank(&f.char_uuid).is_some()
        || nonblank(&f.text).is_some()
        || f.from_ts_ms.is_some()
        || f.to_ts_ms.is_some()
}

/// Number of distinct filter dimensions in use (badge on the filter button).
pub fn count_parts(f: &LogFilter) -> usize {
    [
        some_items(&f.origins),
        some_items(&f.roles),
        some_items(&f.dirs),
        some_items(&f.ops),
        nonblank(&f.address).is_some(),
        nonblank(&f.char_uuid).is_some(),
        nonblank(&f.text).is_some(),
        f.from_ts_ms.is_some() || f.to_ts_ms.is_some(),
    ]
    .into_iter()
    .filter(|b| *b)
    .count()
}

/// Drops empty parts so the filter can be sent to the core (`None` if nothing is filtered).
pub fn normalize(f: &LogFilter) -> Option<LogFilter> {
    if !is_active(f) {
        return None;
    }
    fn list<T: Clone>(v: &Option<Vec<T>>) -> Option<Vec<T>> {
        v.clone().filter(|v| !v.is_empty())
    }
    Some(LogFilter {
        origins: list(&f.origins),
        roles: list(&f.roles),
        dirs: list(&f.dirs),
        ops: list(&f.ops),
        address: nonblank(&f.address).map(str::to_owned),
        char_uuid: nonblank(&f.char_uuid).map(str::to_owned),
        text: nonblank(&f.text).map(str::to_owned),
        from_ts_ms: f.from_ts_ms,
        to_ts_ms: f.to_ts_ms,
    })
}

/// Adds or removes `v` in an optional list (for the filter popover toggles).
pub fn toggle<T: PartialEq + Copy>(list: &mut Option<Vec<T>>, v: T, on: bool) {
    let cur = list.get_or_insert_with(Vec::new);
    if on {
        if !cur.contains(&v) {
            cur.push(v);
        }
    } else {
        cur.retain(|x| *x != v);
    }
}

/// Whether `v` is in an optional list.
pub fn has<T: PartialEq>(list: &Option<Vec<T>>, v: &T) -> bool {
    list.as_ref().is_some_and(|l| l.contains(v))
}

/// Index of the first item with `seq >= min_seq` among `len` seq-ascending items, `seq_at(i)`
/// giving the seq of item `i` (binary search).
pub fn lower_bound_seq(len: usize, seq_at: impl Fn(usize) -> u64, min_seq: u64) -> usize {
    let (mut lo, mut hi) = (0usize, len);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if seq_at(mid) < min_seq {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ble_core::logbook::CompiledFilter;
    use ble_core::types::{DecodedField, LogEntry};

    /// Test log entry.
    pub(crate) fn entry() -> LogEntry {
        LogEntry {
            seq: 1,
            ts_ms: 1000.0,
            role: LogRole::Central,
            dir: LogDir::Tx,
            op: LogOp::Read,
            address: Some("AA:BB:CC:DD:EE:FF".into()),
            service_uuid: None,
            char_uuid: Some("00002a19-0000-1000-8000-00805f9b34fb".into()),
            handle: Some(3),
            value: Some("0A1B".into()),
            ok: true,
            message: None,
            duration_ms: None,
            decoded: None,
            origin: None,
        }
    }

    fn pred(f: LogFilter) -> impl Fn(&LogEntry) -> bool {
        let c = CompiledFilter::new(&f);
        move |e| c.matches(e)
    }

    #[test]
    fn detects_empty_filters() {
        assert!(!is_active(&LogFilter::default()));
        let blank = LogFilter {
            roles: Some(vec![]),
            text: Some("  ".into()),
            ..LogFilter::default()
        };
        assert!(!is_active(&blank));
        let f = LogFilter {
            roles: Some(vec![]),
            text: Some(" x ".into()),
            ..LogFilter::default()
        };
        assert_eq!(
            normalize(&f),
            Some(LogFilter {
                text: Some("x".into()),
                ..LogFilter::default()
            })
        );
        let f = LogFilter {
            roles: Some(vec![LogRole::Central]),
            dirs: Some(vec![LogDir::Rx, LogDir::Tx]),
            text: Some("a".into()),
            ..LogFilter::default()
        };
        assert_eq!(count_parts(&f), 3);
    }

    /// #23: "Sent by" is a filter group like the others: it counts, it survives
    /// `normalize`, "user" matches the entries without an origin and "macro" the others.
    #[test]
    fn origin_is_a_filter_group() {
        use ble_core::types::LogOrigin;
        let from_macro = LogEntry {
            origin: Some(LogOrigin::Macro),
            ..entry()
        };
        let f = |o| LogFilter {
            origins: Some(vec![o]),
            ..LogFilter::default()
        };
        assert!(is_active(&f(LogOrigin::Macro)));
        assert_eq!(count_parts(&f(LogOrigin::User)), 1);
        assert_eq!(normalize(&f(LogOrigin::Macro)), Some(f(LogOrigin::Macro)));
        assert!(!is_active(&LogFilter {
            origins: Some(vec![]),
            ..LogFilter::default()
        }));
        let user = pred(f(LogOrigin::User));
        let mac = pred(f(LogOrigin::Macro));
        assert!(user(&entry()) && !user(&from_macro));
        assert!(mac(&from_macro) && !mac(&entry()));
        let both = pred(LogFilter {
            origins: Some(vec![LogOrigin::User, LogOrigin::Macro]),
            ..LogFilter::default()
        });
        assert!(both(&entry()) && both(&from_macro));
    }

    #[test]
    fn matches_role_dir_op_sets() {
        let p = pred(LogFilter {
            roles: Some(vec![LogRole::Central]),
            dirs: Some(vec![LogDir::Rx, LogDir::Tx]),
            ops: Some(vec![LogOp::Read]),
            ..LogFilter::default()
        });
        assert!(p(&entry()));
        assert!(!p(&LogEntry {
            dir: LogDir::Info,
            ..entry()
        }));
        assert!(!p(&LogEntry {
            role: LogRole::System,
            ..entry()
        }));
        assert!(!p(&LogEntry {
            op: LogOp::Write,
            ..entry()
        }));
    }

    #[test]
    fn matches_address_and_char_exactly_case_insensitive() {
        let addr = |a: &str| LogFilter {
            address: Some(a.into()),
            ..LogFilter::default()
        };
        assert!(pred(addr("aa:bb:cc:dd:ee:ff"))(&entry()));
        assert!(!pred(addr("AA:BB:CC:DD:EE:00"))(&entry()));
        assert!(!pred(addr("AA:BB:CC:DD:EE:FF"))(&LogEntry {
            address: None,
            ..entry()
        }));
        assert!(pred(LogFilter {
            char_uuid: Some("00002A19-0000-1000-8000-00805F9B34FB".into()),
            ..LogFilter::default()
        })(&entry()));
    }

    #[test]
    fn searches_message_hex_and_decoded_text() {
        let text = |t: &str| {
            pred(LogFilter {
                text: Some(t.into()),
                ..LogFilter::default()
            })
        };
        assert!(text("timeout")(&LogEntry {
            message: Some("gattError: Timeout".into()),
            ..entry()
        }));
        assert!(text("0a 1b")(&entry()));
        assert!(!text("1b0a")(&entry()));
        let decoded = LogEntry {
            decoded: Some(vec![DecodedField {
                name: "Level".into(),
                value: "87".into(),
                raw: "57".into(),
                unit: Some("%".into()),
                error: None,
            }]),
            ..entry()
        };
        assert!(text("level")(&decoded));
        assert!(text("%")(&decoded));
        assert!(!text("-")(&entry()));
    }

    #[test]
    fn applies_time_bounds_inclusively() {
        let p = pred(LogFilter {
            from_ts_ms: Some(1000.0),
            to_ts_ms: Some(2000.0),
            ..LogFilter::default()
        });
        let at = |ts: f64| LogEntry {
            ts_ms: ts,
            ..entry()
        };
        assert!(p(&at(1000.0)));
        assert!(p(&at(2000.0)));
        assert!(!p(&at(2001.0)));
    }

    #[test]
    fn binary_searches_seq() {
        let list: Vec<LogEntry> = [1, 3, 5, 7].map(|seq| LogEntry { seq, ..entry() }).into();
        let lb = |min| lower_bound_seq(list.len(), |i| list[i].seq, min);
        assert_eq!(lb(0), 0);
        assert_eq!(lb(3), 1);
        assert_eq!(lb(4), 2);
        assert_eq!(lb(8), 4);
    }

    #[test]
    fn compiled_filter_agrees_with_matches_filter() {
        let decoded = Some(vec![DecodedField {
            name: "Temp".into(),
            value: "21.5".into(),
            raw: "0D86".into(),
            unit: Some("°C".into()),
            error: Some("short".into()),
        }]);
        let corpus = [
            entry(),
            LogEntry {
                address: None,
                char_uuid: None,
                value: None,
                ..entry()
            },
            LogEntry {
                role: LogRole::Peripheral,
                dir: LogDir::Rx,
                op: LogOp::WriteRequest,
                address: Some("11:22:33:44:55:66".into()),
                message: Some("Hello World".into()),
                decoded,
                ..entry()
            },
            LogEntry {
                dir: LogDir::Error,
                op: LogOp::Connect,
                ok: false,
                message: Some("gattError: 0x05".into()),
                ts_ms: 5000.0,
                ..entry()
            },
        ];
        let filters = [
            LogFilter::default(),
            LogFilter {
                address: Some("aa:bb".into()),
                ..LogFilter::default()
            },
            LogFilter {
                address: Some("aabbccddeeff".into()),
                ..LogFilter::default()
            },
            LogFilter {
                char_uuid: Some("2a19".into()),
                ..LogFilter::default()
            },
            LogFilter {
                text: Some("0x0a, 1b".into()),
                ..LogFilter::default()
            },
            LogFilter {
                text: Some("SHORT".into()),
                ..LogFilter::default()
            },
            LogFilter {
                text: Some("05".into()),
                ..LogFilter::default()
            },
            LogFilter {
                text: Some("°c".into()),
                roles: Some(vec![LogRole::Peripheral]),
                ..LogFilter::default()
            },
            LogFilter {
                dirs: Some(vec![LogDir::Error]),
                to_ts_ms: Some(4000.0),
                ..LogFilter::default()
            },
            LogFilter {
                ops: Some(vec![]),
                text: Some("   ".into()),
                ..LogFilter::default()
            },
        ];
        for f in &filters {
            let p = pred(f.clone());
            for e in &corpus {
                assert_eq!(
                    p(e),
                    ble_core::logbook::matches_filter(e, f),
                    "filter {f:?} entry {e:?}"
                );
            }
        }
    }

    #[test]
    fn toggles_lists() {
        let mut l = None;
        toggle(&mut l, LogDir::Rx, true);
        toggle(&mut l, LogDir::Rx, true);
        toggle(&mut l, LogDir::Tx, true);
        assert_eq!(l, Some(vec![LogDir::Rx, LogDir::Tx]));
        toggle(&mut l, LogDir::Rx, false);
        assert!(has(&l, &LogDir::Tx) && !has(&l, &LogDir::Rx));
        assert_eq!(log_ops(LogRole::Central).len(), 13);
        let all: usize = LOG_ROLES.iter().map(|r| log_ops(*r).len()).sum();
        assert_eq!(all, 22, "every LogOp appears once");
    }
}
