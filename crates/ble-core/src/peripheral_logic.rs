//! Platform-neutral GATT-server and beacon logic shared by the peripheral backends
//! (`win/peripheral.rs`, `win/beacon.rs`, `sim/peripheral.rs`; later `linux/`): value-store
//! reads/writes with offsets, responder compilation/matching (via [`crate::pattern`]),
//! advertising-status aggregation, the contract state snapshot, beacon payload checks and the
//! packet-log messages every backend writes the same way (ARCHITECTURE §3.5).
//!
//! Moved out of `win/peri_logic.rs` unchanged (plus the pure parts of `win/peripheral.rs` and
//! `win/beacon.rs`), so its tests run on every platform.

use std::collections::BTreeMap;

use crate::error::{CoreError, CoreResult};
use crate::hex;
use crate::pattern::BytePattern;
use crate::types::{
    PeripheralCharProperty, PeripheralProfile, PeripheralState, PeripheralSubscriber,
    ResponderResponse,
};

/// ATT "Invalid Offset".
pub(crate) const ATT_INVALID_OFFSET: u8 = 0x07;
/// ATT "Invalid Attribute Value Length".
pub(crate) const ATT_INVALID_LENGTH: u8 = 0x0D;
/// ATT "Unlikely Error".
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ATT_UNLIKELY: u8 = 0x0E;
/// Longest attribute value allowed by the spec.
pub(crate) const MAX_ATTR_LEN: usize = 512;

/// The bytes a Read (Blob) request at `offset` returns; `offset > len` → Invalid Offset.
pub(crate) fn read_slice(value: &[u8], offset: u32) -> Result<&[u8], u8> {
    let off = offset as usize;
    value.get(off..).ok_or(ATT_INVALID_OFFSET)
}

/// Apply a (possibly offset) write: offset 0 replaces the value, otherwise the value is cut
/// at `offset` and `data` appended (prepared/long writes). Errors are ATT codes.
pub(crate) fn apply_write(stored: &mut Vec<u8>, offset: u32, data: &[u8]) -> Result<(), u8> {
    let off = offset as usize;
    if off > stored.len() {
        return Err(ATT_INVALID_OFFSET);
    }
    if off + data.len() > MAX_ATTR_LEN {
        return Err(ATT_INVALID_LENGTH);
    }
    stored.truncate(off);
    stored.extend_from_slice(data);
    Ok(())
}

/// What a responder sends.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reply {
    Echo,
    Fixed(Vec<u8>),
}

/// A validated `PeripheralResponder`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompiledResponder {
    pub on_write_char: String,
    pub pattern: Option<BytePattern>,
    pub notify_char: String,
    pub reply: Reply,
    pub delay_ms: u64,
}

/// One responder firing: notify `notify_char` with `value` after `delay_ms`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Trigger {
    pub notify_char: String,
    pub value: Vec<u8>,
    pub delay_ms: u64,
}

fn char_props<'a>(p: &'a PeripheralProfile, uuid: &str) -> Option<&'a [PeripheralCharProperty]> {
    p.services
        .iter()
        .flat_map(|s| &s.characteristics)
        .find(|c| c.uuid == uuid)
        .map(|c| c.properties.as_slice())
}

/// Validate the profile's responders (UUIDs are already canonical — the facade normalizes
/// profiles). Errors are `invalidArgument`.
pub(crate) fn compile_responders(p: &PeripheralProfile) -> CoreResult<Vec<CompiledResponder>> {
    let mut out = Vec::with_capacity(p.responders.len());
    for (i, r) in p.responders.iter().enumerate() {
        let ctx = |m: String| CoreError::invalid_argument(format!("responder #{}: {m}", i + 1));
        let writable = char_props(p, &r.on_write_char).is_some_and(|props| {
            props.contains(&PeripheralCharProperty::Write)
                || props.contains(&PeripheralCharProperty::WriteWithoutResponse)
        });
        if !writable {
            return Err(ctx(format!(
                "onWriteChar {} is not a writable characteristic of this profile",
                r.on_write_char
            )));
        }
        let notifiable = char_props(p, &r.notify_char).is_some_and(|props| {
            props.contains(&PeripheralCharProperty::Notify)
                || props.contains(&PeripheralCharProperty::Indicate)
        });
        if !notifiable {
            return Err(ctx(format!(
                "notifyChar {} is not a notify/indicate characteristic of this profile",
                r.notify_char
            )));
        }
        let pattern = match &r.r#match {
            None => None,
            Some(m) => Some(BytePattern::parse(m).map_err(|e| ctx(e.message))?),
        };
        let reply = match &r.response {
            ResponderResponse::Echo => Reply::Echo,
            ResponderResponse::Fixed { value } => {
                Reply::Fixed(hex::decode(value).map_err(|e| ctx(e.message))?)
            }
        };
        out.push(CompiledResponder {
            on_write_char: r.on_write_char.clone(),
            pattern,
            notify_char: r.notify_char.clone(),
            reply,
            delay_ms: r.delay_ms,
        });
    }
    Ok(out)
}

/// Responders fired by a Write of `value` on `char_uuid`, in profile order.
pub(crate) fn triggered(rs: &[CompiledResponder], char_uuid: &str, value: &[u8]) -> Vec<Trigger> {
    rs.iter()
        .filter(|r| r.on_write_char == char_uuid)
        .filter(|r| r.pattern.as_ref().is_none_or(|p| p.matches(value)))
        .map(|r| Trigger {
            notify_char: r.notify_char.clone(),
            value: match &r.reply {
                Reply::Echo => value.to_vec(),
                Reply::Fixed(v) => v.clone(),
            },
            delay_ms: r.delay_ms,
        })
        .collect()
}

/// `GattServiceProviderAdvertisementStatus` name (contract strings).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn adv_status_name(status: i32) -> &'static str {
    match status {
        0 => "created",
        1 => "stopped",
        2 => "started",
        3 => "aborted",
        4 => "startedWithoutAllAdvertisementData",
        _ => "created",
    }
}

/// One status for several providers: any aborted → aborted; all started → started; started
/// with some partial → startedWithoutAllAdvertisementData; otherwise the "least advanced".
pub(crate) fn aggregate_adv_status(statuses: &[i32]) -> &'static str {
    if statuses.is_empty() {
        return "stopped";
    }
    if statuses.contains(&3) {
        return "aborted";
    }
    if statuses.iter().all(|&s| s == 2) {
        return "started";
    }
    if statuses.iter().all(|&s| s == 2 || s == 4) {
        return "startedWithoutAllAdvertisementData";
    }
    if statuses.contains(&1) {
        return "stopped";
    }
    "created"
}

/// `GattServiceProviderAdvertisementStatus.Created`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ADV_CREATED: i32 = 0;
/// `GattServiceProviderAdvertisementStatus.Aborted`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ADV_ABORTED: i32 = 3;

/// Verdict of one poll while a GATT server start waits for advertising to settle.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdvSettle {
    /// Keep polling.
    Wait,
    /// Start finished (advertising up, or providers still "created" at the deadline).
    Ready,
    /// Provider at this index aborted: with an error, or still aborted at the deadline.
    Failed(usize),
}

/// Judge the providers' `(status, error)` pairs after `StartAdvertising`. Windows reports an
/// error-free "aborted" a few ms before "started" (connectable + discoverable), so that one
/// only fails once the deadline has passed; an "aborted" with a non-zero error fails at once.
/// "created" waits until the deadline and then counts as ready (not discoverable / not
/// connectable providers stay there); any other value (started, partial, stopped, unknown)
/// counts as settled.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn adv_settle(statuses: &[(i32, Option<i32>)], deadline_passed: bool) -> AdvSettle {
    if let Some(i) = statuses
        .iter()
        .position(|&(s, e)| s == ADV_ABORTED && e.is_some_and(|e| e != 0))
    {
        return AdvSettle::Failed(i);
    }
    if let Some(i) = statuses.iter().position(|&(s, _)| s == ADV_ABORTED) {
        return if deadline_passed {
            AdvSettle::Failed(i)
        } else {
            AdvSettle::Wait
        };
    }
    if deadline_passed || statuses.iter().all(|&(s, _)| s != ADV_CREATED) {
        AdvSettle::Ready
    } else {
        AdvSettle::Wait
    }
}

/// Contract state of a running server.
pub(crate) fn running_state(
    profile_id: &str,
    statuses: &[i32],
    subscribers: &BTreeMap<String, Vec<String>>,
    values: &BTreeMap<String, Vec<u8>>,
) -> PeripheralState {
    PeripheralState {
        running: true,
        advertising_status: aggregate_adv_status(statuses).to_owned(),
        profile_id: Some(profile_id.to_owned()),
        subscribers: subscribers
            .iter()
            .filter(|(_, c)| !c.is_empty())
            .map(|(u, c)| PeripheralSubscriber {
                char_uuid: u.clone(),
                clients: c.clone(),
            })
            .collect(),
        values: values
            .iter()
            .map(|(u, v)| (u.clone(), hex::encode(v)))
            .collect(),
    }
}

/// Legacy advertising payload (31 bytes) minus the manufacturer AD header (length, type,
/// 2-byte company id). Windows may additionally reserve room for Flags; it then rejects the
/// start and the error is reported.
pub(crate) const MAX_BEACON_DATA: usize = 31 - 4;

/// Validate the beacon payload length.
pub(crate) fn check_beacon_data(data: &[u8]) -> CoreResult<()> {
    if data.len() > MAX_BEACON_DATA {
        return Err(CoreError::invalid_argument(format!(
            "beacon data is {} bytes; a legacy advertisement fits at most {MAX_BEACON_DATA}",
            data.len()
        )));
    }
    Ok(())
}

// ───────────────────────────── log messages ─────────────────────────────

/// Message of a `peripheral/rx/writeRequest` entry.
pub(crate) fn write_request_message(with_response: bool, offset: u32) -> String {
    let mut msg = String::from(if with_response {
        "write"
    } else {
        "write without response"
    });
    if offset > 0 {
        msg.push_str(&format!(", offset {offset}"));
    }
    msg
}

/// Message of a `peripheral/info/subscribers` entry (the clients now subscribed to one
/// characteristic).
pub(crate) fn subscribers_message(clients: &[String]) -> String {
    let mut msg = format!(
        "{} subscribed client{}",
        clients.len(),
        if clients.len() == 1 { "" } else { "s" }
    );
    if !clients.is_empty() {
        msg.push_str(": ");
        msg.push_str(&clients.join(", "));
    }
    msg
}

/// `"responder: "` for responder-triggered notifications, `""` for `peripheral_notify`.
pub(crate) fn origin_prefix(origin: Option<&str>) -> String {
    origin.map(|o| format!("{o}: ")).unwrap_or_default()
}

/// Message of a finished `peripheral/tx/notifySent` entry.
pub(crate) fn notify_sent_message(prefix: &str, sent: u32, failures: &[String]) -> String {
    let mut msg = format!(
        "{prefix}sent to {sent} client{}",
        if sent == 1 { "" } else { "s" }
    );
    if !failures.is_empty() {
        msg.push_str("; failed: ");
        msg.push_str(&failures.join("; "));
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        ErrorCode, PeripheralCharacteristic, PeripheralResponder, PeripheralService,
    };

    const W: &str = "0000fff1-0000-1000-8000-00805f9b34fb";
    const N: &str = "0000fff2-0000-1000-8000-00805f9b34fb";

    fn profile(responders: Vec<PeripheralResponder>) -> PeripheralProfile {
        let ch = |u: &str, p: Vec<PeripheralCharProperty>| PeripheralCharacteristic {
            uuid: u.into(),
            properties: p,
            initial_value: String::new(),
            user_description: None,
        };
        PeripheralProfile {
            id: "p".into(),
            name: "P".into(),
            services: vec![PeripheralService {
                uuid: "0000fff0-0000-1000-8000-00805f9b34fb".into(),
                characteristics: vec![
                    ch(W, vec![PeripheralCharProperty::Write]),
                    ch(N, vec![PeripheralCharProperty::Notify]),
                ],
            }],
            responders,
            connectable: true,
            discoverable: true,
        }
    }

    fn responder(m: Option<&str>, resp: ResponderResponse, delay: u64) -> PeripheralResponder {
        PeripheralResponder {
            on_write_char: W.into(),
            r#match: m.map(str::to_owned),
            notify_char: N.into(),
            response: resp,
            delay_ms: delay,
        }
    }

    #[test]
    fn reads_with_offset() {
        assert_eq!(read_slice(&[1, 2, 3], 0), Ok(&[1u8, 2, 3][..]));
        assert_eq!(read_slice(&[1, 2, 3], 2), Ok(&[3u8][..]));
        assert_eq!(read_slice(&[1, 2, 3], 3), Ok(&[][..]));
        assert_eq!(read_slice(&[1, 2, 3], 4), Err(ATT_INVALID_OFFSET));
    }

    #[test]
    fn writes_with_offset() {
        let mut v = vec![9, 9, 9];
        apply_write(&mut v, 0, &[1, 2]).unwrap();
        assert_eq!(v, vec![1, 2]);
        apply_write(&mut v, 2, &[3, 4]).unwrap();
        assert_eq!(v, vec![1, 2, 3, 4]);
        apply_write(&mut v, 1, &[7]).unwrap();
        assert_eq!(v, vec![1, 7]);
        assert_eq!(apply_write(&mut v, 5, &[0]), Err(ATT_INVALID_OFFSET));
        assert_eq!(
            apply_write(&mut v, 0, &[0; MAX_ATTR_LEN + 1]),
            Err(ATT_INVALID_LENGTH)
        );
        assert_eq!(v, vec![1, 7]); // unchanged on error
    }

    #[test]
    fn responders_compile_and_fire() {
        let p = profile(vec![
            responder(None, ResponderResponse::Echo, 0),
            responder(
                Some("01??*"),
                ResponderResponse::Fixed {
                    value: "0A0B".into(),
                },
                100,
            ),
        ]);
        let rs = compile_responders(&p).unwrap();
        assert_eq!(rs.len(), 2);
        let t = triggered(&rs, W, &[0x01, 0x55, 0x66]);
        assert_eq!(
            t,
            vec![
                Trigger {
                    notify_char: N.into(),
                    value: vec![0x01, 0x55, 0x66],
                    delay_ms: 0
                },
                Trigger {
                    notify_char: N.into(),
                    value: vec![0x0A, 0x0B],
                    delay_ms: 100
                },
            ]
        );
        // Pattern mismatch → only the echo fires; other chars → nothing.
        assert_eq!(triggered(&rs, W, &[0x02]).len(), 1);
        assert!(triggered(&rs, N, &[0x01, 0x00]).is_empty());
    }

    #[test]
    fn responder_validation() {
        let bad_pattern = profile(vec![responder(Some("0"), ResponderResponse::Echo, 0)]);
        let e = compile_responders(&bad_pattern).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        assert!(e.message.starts_with("responder #1"));

        let mut wrong_chars = responder(None, ResponderResponse::Echo, 0);
        wrong_chars.notify_char = W.into(); // W is write-only
        assert_eq!(
            compile_responders(&profile(vec![wrong_chars]))
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        let mut unknown = responder(None, ResponderResponse::Echo, 0);
        unknown.on_write_char = "0000aaaa-0000-1000-8000-00805f9b34fb".into();
        assert!(compile_responders(&profile(vec![unknown])).is_err());
        assert!(compile_responders(&profile(vec![])).unwrap().is_empty());
    }

    #[test]
    fn adv_status_aggregation() {
        assert_eq!(aggregate_adv_status(&[]), "stopped");
        assert_eq!(aggregate_adv_status(&[2, 2]), "started");
        assert_eq!(
            aggregate_adv_status(&[2, 4]),
            "startedWithoutAllAdvertisementData"
        );
        assert_eq!(aggregate_adv_status(&[2, 3]), "aborted");
        assert_eq!(aggregate_adv_status(&[0, 2]), "created");
        assert_eq!(aggregate_adv_status(&[1, 2]), "stopped");
        assert_eq!(adv_status_name(4), "startedWithoutAllAdvertisementData");
    }

    #[test]
    fn adv_settle_verdicts() {
        use AdvSettle::{Failed, Ready, Wait};
        const STOPPED: i32 = 1;
        const STARTED: i32 = 2;
        const PARTIAL: i32 = 4;
        let ok = |s: i32| (s, None);
        let created = ok(ADV_CREATED);
        let started = ok(STARTED);
        let transient = ok(ADV_ABORTED);
        let zero_err = (ADV_ABORTED, Some(0));
        let real_err = (ADV_ABORTED, Some(9));

        // Error-free "aborted" before "started" (Windows, connectable + discoverable).
        assert_eq!(adv_settle(&[transient], false), Wait);
        assert_eq!(adv_settle(&[zero_err], false), Wait);
        assert_eq!(adv_settle(&[started], false), Ready);
        // Still aborted at the deadline.
        assert_eq!(adv_settle(&[transient], true), Failed(0));
        // Aborted with an error fails at once.
        assert_eq!(adv_settle(&[real_err], false), Failed(0));
        assert_eq!(adv_settle(&[real_err], true), Failed(0));
        // Still "created" (not discoverable / not connectable): wait, then ready.
        assert_eq!(adv_settle(&[created], false), Wait);
        assert_eq!(adv_settle(&[created], true), Ready);
        assert_eq!(adv_settle(&[ok(PARTIAL)], false), Ready);
        assert_eq!(adv_settle(&[started, ok(PARTIAL)], false), Ready);
        // Other values keep the old "not created = settled" meaning.
        assert_eq!(adv_settle(&[ok(STOPPED)], false), Ready);
        assert_eq!(adv_settle(&[ok(7)], false), Ready);
        // An error stored with a non-aborted status does not fail.
        assert_eq!(adv_settle(&[(STARTED, Some(9))], false), Ready);

        // Several services.
        assert_eq!(adv_settle(&[started, transient], false), Wait);
        assert_eq!(adv_settle(&[started, transient], true), Failed(1));
        assert_eq!(adv_settle(&[started, real_err], false), Failed(1));
        assert_eq!(adv_settle(&[transient, real_err], false), Failed(1));
        assert_eq!(adv_settle(&[started, created], false), Wait);
        assert_eq!(adv_settle(&[started, created], true), Ready);
        assert_eq!(adv_settle(&[created, transient], true), Failed(1));
        assert_eq!(adv_settle(&[started, started, ok(PARTIAL)], false), Ready);
    }

    #[test]
    fn state_snapshot() {
        let mut subs = BTreeMap::new();
        subs.insert(N.to_owned(), vec!["AA:BB:CC:DD:EE:FF".to_owned()]);
        subs.insert(W.to_owned(), vec![]);
        let mut values = BTreeMap::new();
        values.insert(W.to_owned(), vec![0x00, 0x48]);
        let s = running_state("p1", &[2], &subs, &values);
        assert!(s.running);
        assert_eq!(s.advertising_status, "started");
        assert_eq!(s.profile_id.as_deref(), Some("p1"));
        assert_eq!(s.subscribers.len(), 1);
        assert_eq!(s.values.get(W).map(String::as_str), Some("0048"));
    }

    #[test]
    fn beacon_length_limit() {
        assert!(check_beacon_data(&[0; 23]).is_ok()); // iBeacon body
        assert!(check_beacon_data(&[0; MAX_BEACON_DATA]).is_ok());
        assert_eq!(
            check_beacon_data(&[0; MAX_BEACON_DATA + 1])
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn log_messages() {
        assert_eq!(write_request_message(true, 0), "write");
        assert_eq!(
            write_request_message(false, 4),
            "write without response, offset 4"
        );
        assert_eq!(subscribers_message(&[]), "0 subscribed clients");
        assert_eq!(
            subscribers_message(&["AA:BB:CC:DD:EE:FF".to_owned()]),
            "1 subscribed client: AA:BB:CC:DD:EE:FF"
        );
        assert_eq!(
            subscribers_message(&["A".to_owned(), "B".to_owned()]),
            "2 subscribed clients: A, B"
        );
        assert_eq!(origin_prefix(None), "");
        assert_eq!(origin_prefix(Some("responder")), "responder: ");
        assert_eq!(notify_sent_message("", 1, &[]), "sent to 1 client");
        assert_eq!(
            notify_sent_message("responder: ", 0, &["x: gone".to_owned(), "y".to_owned()]),
            "responder: sent to 0 clients; failed: x: gone; y"
        );
    }
}
