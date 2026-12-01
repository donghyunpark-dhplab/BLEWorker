//! LE advertisements we export (`org.bluez.LEAdvertisement1`) and register with
//! `LEAdvertisingManager1` — for the GATT server and for beacons.
//!
//! - GATT server: `Type` "peripheral" (connectable) or "broadcast" (non-connectable profile),
//!   the profile's service UUIDs as far as they fit a legacy advertisement (the rest is left
//!   out and reported, like WinRT's `startedWithoutAllAdvertisementData`), `LocalName` = the
//!   profile name (in the scan response), `Discoverable` from the profile (peripheral type only:
//!   BlueZ refuses discoverable flags on broadcasts).
//! - Beacon: `Type` "broadcast" with one `ManufacturerData` entry.
//! - `MinInterval`/`MaxInterval` (100–150 ms, the kernel's "fast" interval) only where BlueZ
//!   honours them ([`AdvCaps::interval`]: 5.77+, or `Experimental` before); otherwise left out
//!   and said once in the log. `TxPower` is never set (the contract has no value for it).
//! - Non-connectable advertising goes out from a non-resolvable random address (the kernel's
//!   `hci_get_random_address` with `require_privacy`), which scanners then see.
//!
//! BlueZ calls `Release` when it drops an advertisement by itself (adapter gone, bluetoothd
//! exiting); the owner is told through a callback.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::task::JoinHandle;
use zbus::Connection;

use crate::error::{CoreError, CoreResult};
use crate::packet_log::{LogDraft, PacketLog};
use crate::types::{ErrorCode, LogDir, LogOp};
use crate::uuid;

use super::bus::{AdvCaps, BLUEZ, CALL_TIMEOUT, Target};
use super::error_map;
use super::props::PropMap;
use super::server::{self, Call, Exported, val};

pub(crate) const ADV_IFACE: &str = "org.bluez.LEAdvertisement1";
const ADV_MANAGER_IFACE: &str = "org.bluez.LEAdvertisingManager1";
/// Advertising interval when it can be chosen (ms).
pub(crate) const MIN_INTERVAL_MS: u32 = 100;
pub(crate) const MAX_INTERVAL_MS: u32 = 150;
/// Legacy advertising data (31 bytes) minus the Flags AD structure.
pub(crate) const UUID_BUDGET: usize = 31 - 3;
/// Longest local name in a legacy scan response (31 bytes minus the AD header).
pub(crate) const MAX_NAME_LEN: usize = 29;

/// Info logged for non-connectable advertising.
pub(crate) const RANDOM_ADDRESS_NOTE: &str = "non-connectable advertising goes out from a random \
     (non-resolvable) address on Linux: scanners see that address, not the adapter's";

/// What to advertise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AdvSpec {
    pub connectable: bool,
    /// Ignored when not connectable.
    pub discoverable: bool,
    pub service_uuids: Vec<String>,
    pub local_name: Option<String>,
    pub manufacturer: Option<(u16, Vec<u8>)>,
    pub interval: bool,
}

/// `LEAdvertisement1` properties of `spec`.
pub(crate) fn adv_props(spec: &AdvSpec) -> PropMap {
    let mut p = PropMap::new();
    p.insert(
        "Type".into(),
        val::s(if spec.connectable {
            "peripheral"
        } else {
            "broadcast"
        }),
    );
    if !spec.service_uuids.is_empty() {
        p.insert("ServiceUUIDs".into(), val::strs(&spec.service_uuids));
    }
    if let Some(n) = &spec.local_name {
        p.insert("LocalName".into(), val::s(n));
    }
    if let Some((company, data)) = &spec.manufacturer {
        p.insert("ManufacturerData".into(), val::msd(*company, data));
    }
    if spec.connectable {
        p.insert("Discoverable".into(), val::b(spec.discoverable));
    }
    if spec.interval {
        p.insert("MinInterval".into(), val::u32(MIN_INTERVAL_MS));
        p.insert("MaxInterval".into(), val::u32(MAX_INTERVAL_MS));
    }
    p
}

/// Bytes of one UUID in advertising data (BlueZ shortens SIG-based UUIDs).
fn uuid_len(u: &str) -> usize {
    match uuid::parse(u) {
        Ok(v) if uuid::to_u16(v).is_some() => 2,
        Ok(v) if uuid::to_u32(v).is_some() => 4,
        _ => 16,
    }
}

/// The service UUIDs that fit `budget` bytes of advertising data, in order (BlueZ writes one
/// "complete list" AD structure per UUID size: 2 header bytes + the UUIDs), and the rest.
pub(crate) fn fit_service_uuids(uuids: &[String], budget: usize) -> (Vec<String>, Vec<String>) {
    let mut sizes = [0usize; 3]; // count of 16-, 32-, 128-bit UUIDs taken
    let cost = |s: &[usize; 3]| {
        [2usize, 4, 16]
            .iter()
            .zip(s)
            .map(|(len, n)| if *n == 0 { 0 } else { 2 + len * n })
            .sum::<usize>()
    };
    let mut fit = Vec::new();
    let mut rest = Vec::new();
    for u in uuids {
        if fit.contains(u) {
            continue;
        }
        let idx = match uuid_len(u) {
            2 => 0,
            4 => 1,
            _ => 2,
        };
        let mut next = sizes;
        next[idx] += 1;
        if cost(&next) <= budget {
            sizes = next;
            fit.push(u.clone());
        } else {
            rest.push(u.clone());
        }
    }
    (fit, rest)
}

/// The profile name as an advertised local name: trimmed, at most [`MAX_NAME_LEN`] bytes (cut
/// at a character boundary); `None` if empty.
pub(crate) fn local_name(name: &str) -> Option<String> {
    let n = name.trim();
    if n.is_empty() {
        return None;
    }
    let mut end = n.len().min(MAX_NAME_LEN);
    while !n.is_char_boundary(end) {
        end -= 1;
    }
    Some(n[..end].to_owned())
}

/// `RegisterAdvertisement` failure → contract error.
pub(crate) fn register_error(e: &zbus::Error, what: &str) -> CoreError {
    let mut err = error_map::from_zbus(e, what);
    if let zbus::Error::MethodError(name, _, _) = e {
        match name.as_str() {
            "org.bluez.Error.NotPermitted" => err.code = ErrorCode::Busy,
            "org.bluez.Error.InvalidLength" => err.code = ErrorCode::InvalidArgument,
            _ => {}
        }
    }
    err
}

/// Logs the advertising-interval limitation once per backend.
#[derive(Default)]
pub(crate) struct AdvNotes {
    interval_logged: AtomicBool,
}

impl AdvNotes {
    /// Whether to set the interval; logs the limitation the first time it applies.
    pub(crate) fn interval(&self, caps: AdvCaps, log: &dyn PacketLog) -> bool {
        if caps.interval {
            return true;
        }
        if !self.interval_logged.swap(true, Ordering::SeqCst) {
            log.log(LogDraft::peripheral(LogDir::Info, LogOp::AdvStart).message(
                "advertising interval: system default (choosing the interval needs BlueZ \
                     5.77 or newer)",
            ));
        }
        false
    }
}

/// A registered advertisement and the task serving its object. Dropping it stops serving
/// (BlueZ drops the advertisement when our bus connection closes); [`Advertisement::unregister`]
/// unregisters first.
pub(crate) struct Advertisement {
    conn: Connection,
    adapter_path: String,
    path: String,
    generation: u64,
    task: JoinHandle<()>,
    /// Set once BlueZ released it or we unregister it.
    released: Arc<AtomicBool>,
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    mut stream: std::pin::Pin<Box<zbus::MessageStream>>,
    conn: Connection,
    objs: Vec<Exported>,
    released: Arc<AtomicBool>,
    on_release: Box<dyn Fn() + Send + Sync>,
) {
    while let Some(m) = server::next(&mut stream).await {
        let Ok(msg) = m else { continue };
        let Some(call) = Call::decode(msg) else {
            continue;
        };
        if server::standard(&conn, &call, &objs).await {
            continue;
        }
        if call.iface == ADV_IFACE && call.member == "Release" {
            call.reply(&conn, &()).await;
            if !released.swap(true, Ordering::SeqCst) {
                on_release();
            }
            continue;
        }
        server::unknown(&conn, &call, &objs).await;
    }
}

impl Advertisement {
    /// Export `props` at `path` and register it on `target`'s adapter. `generation` is the
    /// bus generation at the start (see [`super::bus::Bus::generation`]).
    pub(crate) async fn register(
        target: &Target,
        generation: u64,
        path: String,
        props: PropMap,
        on_release: Box<dyn Fn() + Send + Sync>,
    ) -> CoreResult<Self> {
        let stream = server::call_stream(&target.conn, &path).await?;
        let objs = vec![Exported {
            path: path.clone(),
            iface: ADV_IFACE,
            props,
        }];
        let released = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(serve(
            stream,
            target.conn.clone(),
            objs,
            released.clone(),
            on_release,
        ));
        let adv = Self {
            conn: target.conn.clone(),
            adapter_path: target.path.clone(),
            path,
            generation,
            task,
            released,
        };
        let p = server::object_path(&adv.path)?;
        let body = (&p, PropMap::new());
        let call = adv.conn.call_method(
            Some(BLUEZ),
            adv.adapter_path.as_str(),
            Some(ADV_MANAGER_IFACE),
            "RegisterAdvertisement",
            &body,
        );
        match tokio::time::timeout(CALL_TIMEOUT, call).await {
            Ok(Ok(_)) => Ok(adv),
            Ok(Err(e)) => Err(register_error(&e, "starting advertising")),
            Err(_) => {
                // It may still complete: unregister (best effort) so nothing stays behind.
                adv.unregister(generation).await;
                Err(CoreError::timeout(format!(
                    "starting advertising timed out after {} ms",
                    CALL_TIMEOUT.as_millis()
                )))
            }
        }
    }

    /// Unregister (unless BlueZ released it or forgot it: `generation` differs) and stop
    /// serving. Best effort.
    pub(crate) async fn unregister(self, generation: u64) {
        if self.generation != generation || self.released.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(p) = server::object_path(&self.path) else {
            return;
        };
        let body = (&p,);
        let call = self.conn.call_method(
            Some(BLUEZ),
            self.adapter_path.as_str(),
            Some(ADV_MANAGER_IFACE),
            "UnregisterAdvertisement",
            &body,
        );
        match tokio::time::timeout(CALL_TIMEOUT, call).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::debug!(error = %e, path = %self.path, "UnregisterAdvertisement"),
            Err(_) => tracing::debug!(path = %self.path, "UnregisterAdvertisement timed out"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::props;
    use super::*;

    const U16: &str = "0000180d-0000-1000-8000-00805f9b34fb";
    const U16B: &str = "0000180f-0000-1000-8000-00805f9b34fb";
    const U128A: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
    const U128B: &str = "0000fff0-1234-5678-9abc-def012345678";

    #[test]
    fn uuids_that_fit() {
        // One 128-bit (18) + two 16-bit (6) = 24 ≤ 28; a second 128-bit would need 16 more.
        let all = vec![
            U128A.to_owned(),
            U16.to_owned(),
            U128B.to_owned(),
            U16B.to_owned(),
        ];
        let (fit, rest) = fit_service_uuids(&all, UUID_BUDGET);
        assert_eq!(fit, vec![U128A.to_owned(), U16.to_owned(), U16B.to_owned()]);
        assert_eq!(rest, vec![U128B.to_owned()]);
        let (fit, rest) = fit_service_uuids(&[U16.to_owned(), U16.to_owned()], UUID_BUDGET);
        assert_eq!((fit.len(), rest.len()), (1, 0), "duplicates once");
        assert_eq!(uuid_len("0000fe2c-0000-1000-8000-00805f9b34fb"), 2);
        assert_eq!(uuid_len("12345678-0000-1000-8000-00805f9b34fb"), 4);
    }

    #[test]
    fn names() {
        assert_eq!(local_name("  "), None);
        assert_eq!(local_name(" Heart rate ").as_deref(), Some("Heart rate"));
        let long = "가".repeat(20); // 60 bytes
        let n = local_name(&long).unwrap();
        assert!(n.len() <= MAX_NAME_LEN && n.len() == 27, "{}", n.len());
    }

    #[test]
    fn advertisement_properties() {
        let spec = AdvSpec {
            connectable: true,
            discoverable: false,
            service_uuids: vec![U16.to_owned()],
            local_name: Some("BW".into()),
            manufacturer: None,
            interval: true,
        };
        let p = adv_props(&spec);
        assert_eq!(props::get_str(&p, "Type"), Some("peripheral"));
        assert_eq!(props::get_bool(&p, "Discoverable"), Some(false));
        assert_eq!(props::get_str(&p, "LocalName"), Some("BW"));
        assert!(p.contains_key("MinInterval") && p.contains_key("MaxInterval"));
        assert!(!p.contains_key("TxPower"));
        let beacon = AdvSpec {
            connectable: false,
            discoverable: true,
            service_uuids: vec![],
            local_name: None,
            manufacturer: Some((0x004C, vec![1, 2])),
            interval: false,
        };
        let p = adv_props(&beacon);
        assert_eq!(props::get_str(&p, "Type"), Some("broadcast"));
        assert!(
            !p.contains_key("Discoverable"),
            "broadcasts carry no discoverable flags"
        );
        assert!(!p.contains_key("MinInterval") && !p.contains_key("ServiceUUIDs"));
        let md = props::get(&p, "ManufacturerData").unwrap();
        let e = props::dict_entries(md);
        assert_eq!(props::as_u16(e[0].0), Some(0x004C));
        assert_eq!(props::as_bytes(e[0].1), Some(vec![1, 2]));
    }

    #[test]
    fn register_errors() {
        let e = zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from("org.bluez.Error.NotPermitted".to_owned())
                .unwrap(),
            Some("Maximum advertisements reached".into()),
            zbus::Message::method_call("/", "x").build(&()).unwrap(),
        );
        let c = register_error(&e, "starting advertising");
        assert_eq!(c.code, ErrorCode::Busy);
        assert!(c.message.contains("Maximum advertisements reached"));
    }
}
