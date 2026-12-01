//! Peripheral / GATT server over BlueZ (ARCHITECTURE §3.5, docs/ARCHITECTURE.md §12.1), with the event, log
//! and error semantics of `win/peripheral.rs` (and `sim/peripheral.rs`).
//!
//! # Objects
//! `peripheral_start` exports one application per session under
//! `/org/bleworker/peripheral{N}/app` (an `ObjectManager` root with `service{i}` /
//! `char{j}` / `desc0` children: `GattService1`, `GattCharacteristic1` with the profile's
//! flags, and a 0x2901 `GattDescriptor1` for a user description), registers it with
//! `GattManager1.RegisterApplication`, then registers the advertisement
//! `/org/bleworker/peripheral{N}/adv` (see [`super::advert`]). Handles are left to BlueZ.
//! All calls are served by hand on the backend's bus connection ([`super::server`]).
//!
//! # Requests (BlueZ → us)
//! - `ReadValue(options)`: answered from the value store at `offset` (shared
//!   [`read_slice`]); logs `peripheral/rx/readRequest` with the client (`device` option) and
//!   the returned bytes, `"offset N"` when non-zero. Errors are D-Bus names BlueZ turns into
//!   ATT codes (`InvalidOffset` → 0x07, `InvalidValueLength` → 0x0D, others → 0x0E).
//! - `WriteValue(value, options)`: stored with [`apply_write`] (offset = long writes), logged
//!   as `peripheral/rx/writeRequest`, `peripheral:state` emitted, responders fired. BlueZ does
//!   not say whether a write was a request or a command; it answers writes to characteristics
//!   that allow write-without-response itself and calls us without waiting for a reply. So:
//!   reply awaited → "write"; no reply awaited on a write-without-response-only characteristic
//!   → "write without response"; both allowed → said so in the message.
//! - `AcquireNotify(options)` (offered through `NotifyAcquired`): BlueZ calls it per client
//!   when that client enables notifications/indications. We create a `SOCK_SEQPACKET` pair,
//!   keep one end, return the other with the MTU: the client's address and the subscriber list
//!   come from here, and the socket closing (unsubscribe, link loss) ends the subscription.
//!   Each change logs `peripheral/info/subscribers` and emits `peripheral:state`.
//! - `StartNotify`/`StopNotify` (fallback, when BlueZ did not use or get a socket): counted
//!   anonymously; notifications then go out as `PropertiesChanged(Value)`, which BlueZ sends to
//!   every subscribed client. `Confirm` (indication confirmed, fallback) is counted.
//!
//! # Notify
//! `peripheral_notify` / responders store the value, emit state, write it to every client
//! socket of the characteristic (or emit `Value` in the fallback) and log
//! `peripheral/tx/notifySent` "sent to N clients" (failures listed; all failed → `gattError`).
//! For a characteristic with indicate but not notify, every client indicates: BlueZ writes one
//! byte to the socket when the client confirms, and a client counts as sent once confirmed
//! (within [`INDICATE_TIMEOUT`]). With both flags BlueZ picks per client (by its CCCD), which
//! it does not tell us, so no confirmation is awaited.
//!
//! # Lifecycle
//! Each session has a generation number (epoch); requests and responder firings of a stopped
//! session change nothing. bluetoothd stopping or the adapter going away (or BlueZ releasing
//! the advertisement) marks the advertising `aborted` like a WinRT provider; `peripheral_stop`
//! then only tears down what still exists. The server does not take over incoming pairing:
//! the desktop's agent answers it (see [`super::agent`]; becoming the default agent is behind
//! `LinuxOptions::default_agent`, off).

use std::collections::BTreeMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::Interest;
use tokio::net::UnixDatagram;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use zbus::{Connection, Message, Variant};

use crate::backend::BackendContext;
use crate::error::{CoreError, CoreResult};
use crate::events::CoreEvent;
use crate::hex;
use crate::packet_log::LogDraft;
use crate::peripheral_logic::{
    ATT_INVALID_LENGTH, ATT_INVALID_OFFSET, CompiledResponder, adv_status_name, apply_write,
    compile_responders, notify_sent_message, origin_prefix, read_slice, running_state,
    subscribers_message, triggered, write_request_message,
};
use crate::types::{LogDir, LogOp, PeripheralCharProperty, PeripheralProfile, PeripheralState};
use crate::uuid;

use super::advert::{self, AdvNotes, AdvSpec, Advertisement};
use super::agent::{AgentService, device_address};
use super::bus::{
    BLUEZ, Bus, CALL_TIMEOUT, GATT_CHAR_IFACE, GATT_DESC_IFACE, GATT_MANAGER_IFACE,
    GATT_SERVICE_IFACE, LinkObserver, LinkSignal, PROPERTIES_IFACE, Target,
};
use super::error_map;
use super::gatt::att_error_name;
use super::props::{self, PropMap};
use super::server::{self, Call, Exported, val};

/// One `peripheral_notify` (writes and confirmations), as `win/`.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a client may take to confirm an indication.
pub(crate) const INDICATE_TIMEOUT: Duration = Duration::from_secs(10);
/// 16-bit services BlueZ provides itself (GAP, GATT); refused like `sim/` (and WinRT).
const RESERVED_SERVICES: [u16; 2] = [0x1800, 0x1801];
const UUID_USER_DESC: &str = "00002901-0000-1000-8000-00805f9b34fb";
/// `AcquireNotify` without an `mtu` option (BlueZ always sends one).
const DEFAULT_MTU: u16 = 23;

/// D-Bus error names BlueZ maps to ATT codes (`gatt-database.c`, `dbus_error_to_att_ecode`).
const ERR_INVALID_OFFSET: &str = "org.bluez.Error.InvalidOffset";
const ERR_INVALID_LENGTH: &str = "org.bluez.Error.InvalidValueLength";
const ERR_NOT_SUPPORTED: &str = "org.bluez.Error.NotSupported";
const ERR_NOT_PERMITTED: &str = "org.bluez.Error.NotPermitted";
/// Any name BlueZ does not map → ATT "Unlikely Error" (as WinRT's `ATT_UNLIKELY`).
const ERR_UNLIKELY: &str = "org.bluez.Error.NotAvailable";

/// Peripheral-area state. The tokio mutex serializes start/stop.
pub(crate) struct PeripheralArea {
    sh: Arc<PeriShared>,
    op: tokio::sync::Mutex<()>,
}

struct PeriShared {
    ctx: BackendContext,
    bus: Arc<Bus>,
    agent: Arc<AgentService>,
    notes: Arc<AdvNotes>,
    /// Call `RequestDefaultAgent` while running.
    default_agent: bool,
    inner: Mutex<Option<PeriSession>>,
    next_epoch: AtomicU64,
    next_client: AtomicU64,
}

#[derive(Debug, Clone)]
struct LocalChar {
    uuid: String,
    service_uuid: String,
    path: String,
    props: Vec<PeripheralCharProperty>,
}

impl LocalChar {
    fn has(&self, p: PeripheralCharProperty) -> bool {
        self.props.contains(&p)
    }
    fn notifiable(&self) -> bool {
        self.has(PeripheralCharProperty::Notify) || self.has(PeripheralCharProperty::Indicate)
    }
    /// Every subscriber indicates.
    fn indicate_only(&self) -> bool {
        self.has(PeripheralCharProperty::Indicate) && !self.has(PeripheralCharProperty::Notify)
    }
    fn flags(&self) -> Vec<&'static str> {
        self.props
            .iter()
            .map(|p| match p {
                PeripheralCharProperty::Read => "read",
                PeripheralCharProperty::Write => "write",
                PeripheralCharProperty::WriteWithoutResponse => "write-without-response",
                PeripheralCharProperty::Notify => "notify",
                PeripheralCharProperty::Indicate => "indicate",
            })
            .collect()
    }
}

struct LocalDesc {
    path: String,
    char_path: String,
    value: Vec<u8>,
}

/// One client socket from `AcquireNotify`.
struct Client {
    id: u64,
    char_uuid: String,
    handle: ClientHandle,
    reader: JoinHandle<()>,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// What a notification needs of a client.
#[derive(Clone)]
struct ClientHandle {
    /// `None` if BlueZ did not name the device.
    address: Option<String>,
    sock: Arc<UnixDatagram>,
    /// Indications sent (tickets) and confirmations received.
    sent: Arc<AtomicU64>,
    confirms: watch::Receiver<u64>,
}

struct PeriSession {
    epoch: u64,
    profile_id: String,
    adapter_path: String,
    conn: Connection,
    /// Bus generation at the start: registrations are void once it changes.
    generation: u64,
    app_path: String,
    services: Vec<(String, String)>,
    chars: Vec<LocalChar>,
    descs: Vec<LocalDesc>,
    /// Char UUID → value (first match wins for duplicate UUIDs, contract limitation).
    values: BTreeMap<String, Vec<u8>>,
    /// Char UUID → subscribed client addresses (from the client sockets).
    subscribers: BTreeMap<String, Vec<String>>,
    clients: Vec<Client>,
    /// Char UUID → `StartNotify` sessions (fallback; reset by `StopNotify`).
    fallback: BTreeMap<String, u32>,
    /// Char UUID → `Confirm` calls (fallback indications).
    confirms: BTreeMap<String, watch::Sender<u64>>,
    responders: Arc<Vec<CompiledResponder>>,
    /// Advertising status per service (`GattServiceProviderAdvertisementStatus` values).
    statuses: Vec<i32>,
    app_task: Option<JoinHandle<()>>,
    app_registered: bool,
    adv: Option<Advertisement>,
    /// `AgentService::peripheral_begin` was called.
    agent: bool,
}

impl Drop for PeriSession {
    fn drop(&mut self) {
        if let Some(t) = self.app_task.take() {
            t.abort();
        }
    }
}

impl PeriSession {
    fn state(&self) -> PeripheralState {
        running_state(
            &self.profile_id,
            &self.statuses,
            &self.subscribers,
            &self.values,
        )
    }

    fn char(&self, uuid: &str) -> Option<&LocalChar> {
        self.chars.iter().find(|c| c.uuid == uuid)
    }

    fn char_at(&self, path: &str) -> Option<&LocalChar> {
        self.chars.iter().find(|c| c.path == path)
    }

    /// The exported interfaces with their current properties.
    fn objects(&self) -> Vec<Exported> {
        let mut out = Vec::with_capacity(self.services.len() + self.chars.len() * 2);
        for (uuid, path) in &self.services {
            out.push(Exported {
                path: path.clone(),
                iface: GATT_SERVICE_IFACE,
                props: [
                    ("UUID".to_owned(), val::s(uuid)),
                    ("Primary".to_owned(), val::b(true)),
                ]
                .into(),
            });
        }
        for c in &self.chars {
            let svc = self
                .services
                .iter()
                .find(|(_, p)| c.path.starts_with(&format!("{p}/")))
                .map(|(_, p)| p.as_str())
                .unwrap_or_default();
            let mut p: PropMap = [
                ("UUID".to_owned(), val::s(&c.uuid)),
                ("Service".to_owned(), val::path(svc)),
                ("Flags".to_owned(), val::strs(&c.flags())),
                (
                    "Value".to_owned(),
                    val::bytes(self.values.get(&c.uuid).map_or(&[][..], Vec::as_slice)),
                ),
            ]
            .into();
            if c.notifiable() {
                // Its presence tells BlueZ that we implement AcquireNotify.
                p.insert("NotifyAcquired".to_owned(), val::b(false));
            }
            out.push(Exported {
                path: c.path.clone(),
                iface: GATT_CHAR_IFACE,
                props: p,
            });
        }
        for d in &self.descs {
            out.push(Exported {
                path: d.path.clone(),
                iface: GATT_DESC_IFACE,
                props: [
                    ("UUID".to_owned(), val::s(UUID_USER_DESC)),
                    ("Characteristic".to_owned(), val::path(&d.char_path)),
                    ("Flags".to_owned(), val::strs(&["read"])),
                    ("Value".to_owned(), val::bytes(&d.value)),
                ]
                .into(),
            });
        }
        out
    }

    /// Recompute the subscriber list of `uuid` from the client sockets; the new list if it
    /// changed.
    fn refresh_subscribers(&mut self, uuid: &str) -> Option<Vec<String>> {
        let mut now: Vec<String> = Vec::new();
        for c in self.clients.iter().filter(|c| c.char_uuid == uuid) {
            if let Some(a) = &c.handle.address
                && !now.contains(a)
            {
                now.push(a.clone());
            }
        }
        let before = self.subscribers.get(uuid).cloned().unwrap_or_default();
        if before == now {
            return None;
        }
        self.subscribers.insert(uuid.to_owned(), now.clone());
        Some(now)
    }
}

/// Client address from the `device` option.
fn client_of(opts: &PropMap) -> Option<String> {
    props::get_str(opts, "device")
        .and_then(device_address)
        .map(|(_, a)| a.to_string())
}

fn offset_of(opts: &PropMap) -> u32 {
    props::get_u16(opts, "offset").map_or(0, u32::from)
}

/// `SOCK_SEQPACKET` pair (one packet = one value; closing one end hangs up the other).
fn socket_pair() -> std::io::Result<(OwnedFd, OwnedFd)> {
    use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
    socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .map_err(std::io::Error::from)
}

fn tokio_socket(fd: OwnedFd) -> std::io::Result<UnixDatagram> {
    // A connected SOCK_SEQPACKET socket: send/recv move one packet, as on a datagram socket.
    let s = std::os::unix::net::UnixDatagram::from(fd);
    s.set_nonblocking(true)?;
    UnixDatagram::from_std(s)
}

/// Count confirmation bytes until the socket hangs up (or fails).
async fn read_client(sock: Arc<UnixDatagram>, confirms: watch::Sender<u64>) {
    let mut buf = [0u8; 64];
    loop {
        let Ok(ready) = sock.ready(Interest::READABLE).await else {
            return;
        };
        match sock.try_recv(&mut buf) {
            Ok(0) if ready.is_read_closed() => return,
            Ok(n) => {
                let k = buf[..n].iter().filter(|b| **b == 0x01).count() as u64;
                if k > 0 {
                    confirms.send_modify(|c| *c += k);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => {
                tracing::debug!(error = %e, "notification socket failed");
                return;
            }
        }
    }
}

/// Send one value to one client (and wait for its confirmation if it indicates).
async fn send_one(c: ClientHandle, value: Arc<Vec<u8>>, indicate: bool) -> Result<(), String> {
    let who = c.address.clone().unwrap_or_else(|| "unknown client".into());
    let ticket = if indicate {
        c.sent.fetch_add(1, Ordering::SeqCst) + 1
    } else {
        0
    };
    match tokio::time::timeout(NOTIFY_TIMEOUT, c.sock.send(&value)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return Err(format!("{who}: {e}")),
        Err(_) => return Err(format!("{who}: sending timed out")),
    }
    if !indicate {
        return Ok(());
    }
    let mut rx = c.confirms.clone();
    match tokio::time::timeout(INDICATE_TIMEOUT, rx.wait_for(|n| *n >= ticket)).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(_)) => Err(format!(
            "{who}: unsubscribed before confirming the indication"
        )),
        Err(_) => Err(format!(
            "{who}: indication not confirmed within {} s",
            INDICATE_TIMEOUT.as_secs()
        )),
    }
}

// ───────────────────────────── request handling ─────────────────────────────

async fn serve_app(
    mut stream: std::pin::Pin<Box<zbus::MessageStream>>,
    conn: Connection,
    sh: Weak<PeriShared>,
    epoch: u64,
) {
    while let Some(m) = server::next(&mut stream).await {
        let Ok(msg) = m else { continue };
        let Some(call) = Call::decode(msg) else {
            continue;
        };
        let Some(sh) = sh.upgrade() else { return };
        sh.handle(&conn, epoch, call).await;
    }
}

impl PeriShared {
    fn emit_state(&self, state: PeripheralState) {
        self.ctx.events.emit(CoreEvent::PeripheralState(state));
    }

    /// Run `f` on the current session (if `epoch` is given, only if it is that generation).
    fn with_session<R>(
        &self,
        epoch: Option<u64>,
        f: impl FnOnce(&mut PeriSession) -> R,
    ) -> Option<R> {
        let mut g = self.inner.lock();
        match g.as_mut() {
            Some(s) if epoch.is_none_or(|e| e == s.epoch) => Some(f(s)),
            _ => None,
        }
    }

    fn draft(dir: LogDir, op: LogOp, ch: &LocalChar, client: &Option<String>) -> LogDraft {
        let d = LogDraft::peripheral(dir, op)
            .service(ch.service_uuid.clone())
            .char_uuid(ch.uuid.clone());
        match client {
            Some(a) => d.address_str(a.clone()),
            None => d,
        }
    }

    fn log_subscribers(&self, ch: &LocalChar, message: String, state: PeripheralState) {
        self.ctx
            .log
            .log(Self::draft(LogDir::Info, LogOp::Subscribers, ch, &None).message(message));
        self.emit_state(state);
    }

    async fn handle(self: &Arc<Self>, conn: &Connection, epoch: u64, call: Call) {
        let Some(objs) = self.with_session(Some(epoch), |s| s.objects()) else {
            call.reply_error(conn, ERR_UNLIKELY, "the GATT server stopped")
                .await;
            return;
        };
        if server::standard(conn, &call, &objs).await {
            return;
        }
        match (call.iface.as_str(), call.member.as_str()) {
            (GATT_CHAR_IFACE, "ReadValue") => self.on_read(conn, epoch, &call).await,
            (GATT_CHAR_IFACE, "WriteValue") => self.on_write(conn, epoch, &call).await,
            (GATT_CHAR_IFACE, "AcquireNotify") => self.on_acquire(conn, epoch, &call).await,
            (GATT_CHAR_IFACE, "StartNotify") => self.on_start_stop(conn, epoch, &call, true).await,
            (GATT_CHAR_IFACE, "StopNotify") => self.on_start_stop(conn, epoch, &call, false).await,
            (GATT_CHAR_IFACE, "Confirm") => self.on_confirm(conn, epoch, &call).await,
            (GATT_DESC_IFACE, "ReadValue") => self.on_desc_read(conn, epoch, &call).await,
            (GATT_DESC_IFACE, "WriteValue") => {
                call.reply_error(conn, ERR_NOT_PERMITTED, "read-only descriptor")
                    .await;
            }
            _ => server::unknown(conn, &call, &objs).await,
        }
    }

    fn char_of(&self, epoch: u64, path: &str) -> Option<LocalChar> {
        self.with_session(Some(epoch), |s| s.char_at(path).cloned())
            .flatten()
    }

    async fn on_read(self: &Arc<Self>, conn: &Connection, epoch: u64, call: &Call) {
        let opts = call.options();
        let offset = offset_of(&opts);
        let client = client_of(&opts);
        let found = self
            .with_session(Some(epoch), |s| {
                let ch = s.char_at(&call.path)?.clone();
                let v = s.values.get(&ch.uuid).cloned().unwrap_or_default();
                Some((ch, v))
            })
            .flatten();
        let Some((ch, value)) = found else {
            call.reply_error(conn, ERR_UNLIKELY, "the GATT server stopped")
                .await;
            return;
        };
        let mut d = Self::draft(LogDir::Rx, LogOp::ReadRequest, &ch, &client);
        if offset > 0 {
            d = d.message(format!("offset {offset}"));
        }
        match read_slice(&value, offset) {
            Ok(slice) => {
                call.reply(conn, &(slice.to_vec(),)).await;
                self.ctx.log.log(d.value_bytes(slice));
            }
            Err(att) => {
                call.reply_error(conn, ERR_INVALID_OFFSET, "invalid offset")
                    .await;
                let e = CoreError::gatt(
                    format!("read at offset {offset}: {}", att_error_name(att)),
                    Some(att),
                );
                self.ctx.log.log(d.failed(&e));
            }
        }
    }

    async fn on_desc_read(&self, conn: &Connection, epoch: u64, call: &Call) {
        let offset = offset_of(&call.options());
        let value = self
            .with_session(Some(epoch), |s| {
                s.descs
                    .iter()
                    .find(|d| d.path == call.path)
                    .map(|d| d.value.clone())
            })
            .flatten();
        match value.as_deref().map(|v| read_slice(v, offset)) {
            Some(Ok(slice)) => call.reply(conn, &(slice.to_vec(),)).await,
            Some(Err(_)) => {
                call.reply_error(conn, ERR_INVALID_OFFSET, "invalid offset")
                    .await;
            }
            None => {
                call.reply_error(conn, ERR_UNLIKELY, "the GATT server stopped")
                    .await;
            }
        }
    }

    async fn on_write(self: &Arc<Self>, conn: &Connection, epoch: u64, call: &Call) {
        let (data, opts): (Vec<u8>, PropMap) = match call.msg.body().deserialize() {
            Ok(x) => x,
            Err(e) => {
                tracing::debug!(error = %e, "malformed WriteValue");
                call.reply_error(conn, "org.bluez.Error.InvalidArguments", "malformed")
                    .await;
                return;
            }
        };
        let offset = offset_of(&opts);
        let client = client_of(&opts);
        let outcome = self
            .with_session(Some(epoch), |s| {
                let ch = s.char_at(&call.path)?.clone();
                let r = {
                    let stored = s.values.entry(ch.uuid.clone()).or_default();
                    apply_write(stored, offset, &data)
                };
                Some((ch, r.map(|()| (s.state(), s.responders.clone()))))
            })
            .flatten();
        let Some((ch, r)) = outcome else {
            call.reply_error(conn, ERR_UNLIKELY, "the GATT server stopped")
                .await;
            return;
        };
        let msg = if !call.no_reply() {
            write_request_message(true, offset)
        } else if !ch.has(PeripheralCharProperty::Write) {
            write_request_message(false, offset)
        } else {
            let mut m = String::from(
                "write or write without response (BlueZ does not tell which when both are \
                 allowed)",
            );
            if offset > 0 {
                m.push_str(&format!(", offset {offset}"));
            }
            m
        };
        let d = Self::draft(LogDir::Rx, LogOp::WriteRequest, &ch, &client)
            .value_bytes(&data)
            .message(msg);
        match r {
            Ok((state, responders)) => {
                call.reply(conn, &()).await;
                self.ctx.log.log(d);
                self.emit_state(state);
                for t in triggered(responders.as_slice(), &ch.uuid, &data) {
                    let sh = self.clone();
                    tokio::spawn(async move {
                        if t.delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(t.delay_ms)).await;
                        }
                        // Logged (and failures reported) by `notify` itself.
                        let _ = notify(
                            &sh,
                            Some(epoch),
                            &t.notify_char,
                            &t.value,
                            Some("responder"),
                        )
                        .await;
                    });
                }
            }
            Err(att) => {
                let name = if att == ATT_INVALID_LENGTH {
                    ERR_INVALID_LENGTH
                } else if att == ATT_INVALID_OFFSET {
                    ERR_INVALID_OFFSET
                } else {
                    ERR_UNLIKELY
                };
                call.reply_error(conn, name, att_error_name(att)).await;
                let e = CoreError::gatt(
                    format!("write rejected: {}", att_error_name(att)),
                    Some(att),
                );
                self.ctx.log.log(d.failed(&e));
            }
        }
    }

    async fn on_acquire(self: &Arc<Self>, conn: &Connection, epoch: u64, call: &Call) {
        let opts = call.options();
        let mtu = props::get_u16(&opts, "mtu").unwrap_or(DEFAULT_MTU);
        let address = client_of(&opts);
        let Some(ch) = self.char_of(epoch, &call.path) else {
            call.reply_error(conn, ERR_UNLIKELY, "the GATT server stopped")
                .await;
            return;
        };
        if !ch.notifiable() {
            call.reply_error(conn, ERR_NOT_SUPPORTED, "neither notify nor indicate")
                .await;
            return;
        }
        // Any error but `Failed` makes BlueZ fall back to StartNotify.
        let pair = socket_pair().and_then(|(ours, theirs)| Ok((tokio_socket(ours)?, theirs)));
        let (sock, theirs) = match pair {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "notification socket");
                call.reply_error(conn, ERR_NOT_SUPPORTED, "no notification socket")
                    .await;
                return;
            }
        };
        let sock = Arc::new(sock);
        let id = self.next_client.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = watch::channel(0u64);
        let weak = Arc::downgrade(self);
        let reader = {
            let sock = sock.clone();
            tokio::spawn(async move {
                read_client(sock, tx).await;
                if let Some(sh) = weak.upgrade() {
                    sh.client_gone(epoch, id);
                }
            })
        };
        let client = Client {
            id,
            char_uuid: ch.uuid.clone(),
            handle: ClientHandle {
                address,
                sock,
                sent: Arc::new(AtomicU64::new(0)),
                confirms: rx,
            },
            reader,
        };
        let added = self.with_session(Some(epoch), |s| {
            s.clients.push(client);
            (s.refresh_subscribers(&ch.uuid), s.state())
        });
        let Some((changed, state)) = added else {
            call.reply_error(conn, ERR_UNLIKELY, "the GATT server stopped")
                .await;
            return;
        };
        let fd = zbus::OwnedFd::from(theirs);
        if let Err(e) = conn.reply(&call.msg.header(), &(fd, mtu)).await {
            tracing::debug!(error = %e, "AcquireNotify reply failed");
            self.client_gone(epoch, id);
            return;
        }
        if let Some(clients) = changed {
            self.log_subscribers(&ch, subscribers_message(&clients), state);
        }
    }

    /// A client socket closed (unsubscribed, link lost) or failed.
    fn client_gone(&self, epoch: u64, id: u64) {
        let r = self
            .with_session(Some(epoch), |s| {
                let i = s.clients.iter().position(|c| c.id == id)?;
                let c = s.clients.remove(i);
                let changed = s.refresh_subscribers(&c.char_uuid);
                let ch = s.char(&c.char_uuid).cloned();
                Some((c, ch, changed, s.state()))
            })
            .flatten();
        // The client (and its reader handle) is dropped outside the lock.
        if let Some((_client, Some(ch), Some(clients), state)) = r {
            self.log_subscribers(&ch, subscribers_message(&clients), state);
        }
    }

    async fn on_start_stop(&self, conn: &Connection, epoch: u64, call: &Call, start: bool) {
        let Some(ch) = self.char_of(epoch, &call.path) else {
            call.reply_error(conn, ERR_UNLIKELY, "the GATT server stopped")
                .await;
            return;
        };
        if !ch.notifiable() {
            call.reply_error(conn, ERR_NOT_SUPPORTED, "neither notify nor indicate")
                .await;
            return;
        }
        let state = self.with_session(Some(epoch), |s| {
            let n = s.fallback.entry(ch.uuid.clone()).or_insert(0);
            if start {
                *n += 1;
            } else {
                *n = 0;
            }
            s.state()
        });
        call.reply(conn, &()).await;
        if let Some(state) = state {
            let msg = if start {
                "notifications enabled through StartNotify (BlueZ did not use a notification \
                 socket; the client is not known)"
            } else {
                "notifications disabled through StopNotify (no StartNotify client left)"
            };
            self.log_subscribers(&ch, msg.to_owned(), state);
        }
    }

    async fn on_confirm(&self, conn: &Connection, epoch: u64, call: &Call) {
        if let Some(ch) = self.char_of(epoch, &call.path) {
            self.with_session(Some(epoch), |s| {
                s.confirms
                    .entry(ch.uuid)
                    .or_insert_with(|| watch::channel(0).0)
                    .send_modify(|c| *c += 1);
            });
        }
        // `[noreply]`: nothing is sent unless the caller waits.
        call.reply(conn, &()).await;
    }

    /// Advertising stopped by itself: every service `aborted`, logged, state emitted (as a
    /// WinRT provider's status change). `epoch` `None` = whatever runs on `adapter` (or on any
    /// adapter if `None`).
    fn aborted(&self, epoch: Option<u64>, adapter: Option<&str>, reason: &str) {
        let r = self
            .with_session(epoch, |s| {
                if adapter.is_some_and(|a| a != s.adapter_path)
                    || s.statuses.iter().all(|&x| x == 3)
                {
                    return None;
                }
                s.statuses.fill(3);
                let svcs: Vec<String> = s.services.iter().map(|(u, _)| u.clone()).collect();
                Some((svcs, s.state()))
            })
            .flatten();
        let Some((svcs, state)) = r else { return };
        for svc in svcs {
            let e = CoreError::adapter_unavailable(format!(
                "service {svc}: advertising aborted ({reason})"
            ));
            self.ctx.log.log(
                LogDraft::peripheral(LogDir::Info, LogOp::AdvStart)
                    .service(svc.clone())
                    .failed(&e),
            );
        }
        self.emit_state(state);
    }

    /// Unregister what still exists and drop the session (its tasks and sockets).
    async fn close(&self, mut s: PeriSession) {
        let generation = self.bus.generation();
        if let Some(adv) = s.adv.take() {
            adv.unregister(generation).await;
        }
        if s.app_registered
            && s.generation == generation
            && let Err(e) = gatt_manager_call(
                &s.conn,
                &s.adapter_path,
                "UnregisterApplication",
                &s.app_path,
            )
            .await
        {
            tracing::debug!(error = %e, "UnregisterApplication failed");
        }
        if s.agent && self.agent.peripheral_end().await {
            self.ctx
                .log
                .log(LogDraft::peripheral(LogDir::Info, LogOp::Pair).message(
                    "pairing agent: no longer the default (BlueZ makes the agent that was the \
                     default before the default again)",
                ));
        }
        drop(s);
    }
}

impl LinkObserver for PeriShared {
    fn on_link(&self, signal: LinkSignal) {
        if let LinkSignal::AdapterGone { adapter, reason } = signal {
            self.aborted(None, adapter.as_deref(), &reason);
        }
    }
}

async fn gatt_manager_call(
    conn: &Connection,
    adapter_path: &str,
    method: &str,
    app_path: &str,
) -> CoreResult<()> {
    let p = server::object_path(app_path)?;
    let what = if method == "RegisterApplication" {
        "registering the GATT application"
    } else {
        "unregistering the GATT application"
    };
    let options = PropMap::new();
    let fut = async {
        if method == "RegisterApplication" {
            conn.call_method(
                Some(BLUEZ),
                adapter_path,
                Some(GATT_MANAGER_IFACE),
                method,
                &(&p, &options),
            )
            .await
        } else {
            conn.call_method(
                Some(BLUEZ),
                adapter_path,
                Some(GATT_MANAGER_IFACE),
                method,
                &(&p,),
            )
            .await
        }
    };
    match tokio::time::timeout(CALL_TIMEOUT, fut).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(error_map::from_zbus(&e, what)),
        Err(_) => Err(CoreError::timeout(format!(
            "{what} timed out after {} ms",
            CALL_TIMEOUT.as_millis()
        ))),
    }
}

/// `PropertiesChanged(Value)` on our characteristic: BlueZ notifies/indicates every client
/// that enabled the CCCD (the `StartNotify` path).
async fn emit_value(conn: &Connection, path: &str, value: &[u8]) -> CoreResult<()> {
    let changed: std::collections::HashMap<&str, Variant<'_>> =
        [("Value", Variant::from(value.to_vec()))].into();
    let msg = Message::signal(path, PROPERTIES_IFACE, "PropertiesChanged")
        .build(&(GATT_CHAR_IFACE, changed, Vec::<&str>::new()))
        .map_err(|e| CoreError::internal(format!("PropertiesChanged: {e}")))?;
    conn.send(&msg)
        .await
        .map_err(|e| error_map::from_zbus(&e, "notify"))
}

// ───────────────────────────── notify ─────────────────────────────

/// Update the value and send it to the subscribed clients; logs `peripheral/tx/notifySent`.
/// `epoch` pins the session (responders); `origin` prefixes the log message.
async fn notify(
    sh: &Arc<PeriShared>,
    epoch: Option<u64>,
    uuid: &str,
    value: &[u8],
    origin: Option<&str>,
) -> CoreResult<u32> {
    let t0 = Instant::now();
    let base = LogDraft::peripheral(LogDir::Tx, LogOp::NotifySent)
        .char_uuid(uuid.to_owned())
        .value_bytes(value);
    let prefix = origin_prefix(origin);
    let prep = sh
        .with_session(epoch, |s| {
            let ch = s.char(uuid).cloned().ok_or_else(|| {
                CoreError::not_found(format!(
                    "characteristic {uuid} is not in the running profile"
                ))
            })?;
            if !ch.notifiable() {
                return Err(CoreError::invalid_argument(format!(
                    "characteristic {uuid} has neither notify nor indicate"
                )));
            }
            s.values.insert(uuid.to_owned(), value.to_vec());
            let clients: Vec<ClientHandle> = s
                .clients
                .iter()
                .filter(|c| c.char_uuid == uuid)
                .map(|c| c.handle.clone())
                .collect();
            let fallback = s.fallback.get(uuid).copied().unwrap_or(0);
            let confirms = (fallback > 0).then(|| {
                s.confirms
                    .entry(uuid.to_owned())
                    .or_insert_with(|| watch::channel(0).0)
                    .subscribe()
            });
            Ok((ch, clients, fallback, confirms, s.conn.clone(), s.state()))
        })
        .unwrap_or_else(|| Err(CoreError::invalid_argument("peripheral not running")));
    let (ch, clients, fallback, confirms, conn, state) = match prep {
        Ok(x) => x,
        Err(e) => {
            let d = base.failed(&e);
            let m = format!("{prefix}{}", d.message.clone().unwrap_or_default());
            sh.ctx.log.log(d.message(m));
            return Err(e);
        }
    };
    sh.emit_state(state);

    let indicate = ch.indicate_only();
    let r: CoreResult<(u32, Vec<String>)> = if let Some(mut confirms) = confirms {
        // Fallback: BlueZ sends `Value` to every subscribed client (sockets included).
        let n = fallback + u32::try_from(clients.len()).unwrap_or(u32::MAX);
        let before = *confirms.borrow_and_update();
        match emit_value(&conn, &ch.path, value).await {
            Err(e) => Err(e),
            Ok(()) if !indicate => Ok((n, Vec::new())),
            Ok(()) => {
                let target = before + u64::from(n);
                let _ = tokio::time::timeout(INDICATE_TIMEOUT, confirms.wait_for(|c| *c >= target))
                    .await;
                let got = u32::try_from(confirms.borrow().saturating_sub(before))
                    .unwrap_or(u32::MAX)
                    .min(n);
                let mut failures = Vec::new();
                if got < n {
                    failures.push(format!(
                        "{} client{} did not confirm the indication within {} s",
                        n - got,
                        if n - got == 1 { "" } else { "s" },
                        INDICATE_TIMEOUT.as_secs()
                    ));
                }
                Ok((got, failures))
            }
        }
    } else {
        let value = Arc::new(value.to_vec());
        let mut set = JoinSet::new();
        for c in clients {
            set.spawn(send_one(c, value.clone(), indicate));
        }
        let mut sent = 0u32;
        let mut failures = Vec::new();
        while let Some(r) = set.join_next().await {
            match r {
                Ok(Ok(())) => sent += 1,
                Ok(Err(why)) => failures.push(why),
                Err(e) => failures.push(format!("internal: {e}")),
            }
        }
        Ok((sent, failures))
    };

    let d = base.service(ch.service_uuid.clone()).duration(t0.elapsed());
    match r {
        Ok((sent, failures)) => {
            let msg = notify_sent_message(&prefix, sent, &failures);
            if sent == 0 && !failures.is_empty() {
                let e = CoreError::gatt(msg, None);
                sh.ctx.log.log(d.failed(&e).message(e.message.clone()));
                return Err(e);
            }
            sh.ctx.log.log(d.message(msg));
            Ok(sent)
        }
        Err(e) => {
            sh.ctx.log.log(d.failed(&e));
            Err(e)
        }
    }
}

// ───────────────────────────── operations ─────────────────────────────

impl PeripheralArea {
    pub(crate) fn new(
        ctx: &BackendContext,
        bus: Arc<Bus>,
        agent: Arc<AgentService>,
        notes: Arc<AdvNotes>,
        default_agent: bool,
    ) -> Self {
        let sh = Arc::new(PeriShared {
            ctx: ctx.clone(),
            bus: bus.clone(),
            agent,
            notes,
            default_agent,
            inner: Mutex::new(None),
            next_epoch: AtomicU64::new(1),
            next_client: AtomicU64::new(1),
        });
        let weak: Weak<dyn LinkObserver> = Arc::downgrade(&sh) as Weak<dyn LinkObserver>;
        bus.add_link_observer(weak);
        Self {
            sh,
            op: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) async fn start(&self, profile: PeripheralProfile) -> CoreResult<()> {
        let _op = self.op.lock().await;
        let sh = &self.sh;
        sh.ctx.log.log(
            LogDraft::peripheral(LogDir::Tx, LogOp::AdvStart)
                .message(format!("GATT server, profile \"{}\"", profile.name)),
        );
        let t0 = Instant::now();
        let running = sh.inner.lock().is_some();
        let r = if running {
            Err(CoreError::busy(
                "peripheral already running (stop it first)",
            ))
        } else {
            self.start_session(&profile).await
        };
        let done = LogDraft::peripheral(LogDir::Info, LogOp::AdvStart).duration(t0.elapsed());
        match r {
            Ok(state) => {
                sh.ctx
                    .log
                    .log(done.message(state.advertising_status.clone()));
                sh.emit_state(state);
                Ok(())
            }
            Err(e) => {
                sh.ctx.log.log(done.failed(&e));
                Err(e)
            }
        }
    }

    /// Validate, export, register the application, the agent and the advertisement.
    async fn start_session(&self, profile: &PeripheralProfile) -> CoreResult<PeripheralState> {
        let sh = &self.sh;
        if profile.services.is_empty() {
            return Err(CoreError::invalid_argument("profile has no services"));
        }
        let responders = Arc::new(compile_responders(profile)?);
        let (target, caps) = sh.bus.peripheral_target()?;
        if let Some(svc) = profile.services.iter().find(|s| {
            uuid::parse(&s.uuid)
                .ok()
                .and_then(uuid::to_u16)
                .is_some_and(|u| RESERVED_SERVICES.contains(&u))
        }) {
            // As `sim/` (`check_bluetooth_error(NotSupported, "creating service …")` on WinRT).
            return Err(CoreError::unsupported(format!(
                "creating service {}: not supported",
                svc.uuid
            )));
        }

        let epoch = sh.next_epoch.fetch_add(1, Ordering::Relaxed);
        let base = format!("{}/peripheral{epoch}", server::ROOT);
        let app_path = format!("{base}/app");
        let mut services = Vec::new();
        let mut chars = Vec::new();
        let mut descs = Vec::new();
        let mut values = BTreeMap::new();
        for (i, svc) in profile.services.iter().enumerate() {
            let spath = format!("{app_path}/service{i}");
            for (j, c) in svc.characteristics.iter().enumerate() {
                let cpath = format!("{spath}/char{j}");
                let initial = hex::decode(&c.initial_value)?;
                values.entry(c.uuid.clone()).or_insert(initial);
                if let Some(text) = c
                    .user_description
                    .as_deref()
                    .filter(|d| !d.trim().is_empty())
                {
                    descs.push(LocalDesc {
                        path: format!("{cpath}/desc0"),
                        char_path: cpath.clone(),
                        value: text.as_bytes().to_vec(),
                    });
                }
                chars.push(LocalChar {
                    uuid: c.uuid.clone(),
                    service_uuid: svc.uuid.clone(),
                    path: cpath,
                    props: c.properties.clone(),
                });
            }
            services.push((svc.uuid.clone(), spath));
        }
        let generation = sh.bus.generation();
        // Listening before registering, so that BlueZ' first calls are answered.
        let stream = server::call_stream(&target.conn, &app_path).await?;
        let session = PeriSession {
            epoch,
            profile_id: profile.id.clone(),
            adapter_path: target.path.clone(),
            conn: target.conn.clone(),
            generation,
            app_path: app_path.clone(),
            services,
            chars,
            descs,
            values,
            subscribers: BTreeMap::new(),
            clients: Vec::new(),
            fallback: BTreeMap::new(),
            confirms: BTreeMap::new(),
            responders,
            statuses: vec![0; profile.services.len()],
            app_task: Some(tokio::spawn(serve_app(
                stream,
                target.conn.clone(),
                Arc::downgrade(sh),
                epoch,
            ))),
            app_registered: false,
            adv: None,
            agent: false,
        };
        // Published before registering so that the first requests already find it.
        *sh.inner.lock() = Some(session);

        let omitted = match self
            .register(epoch, &target, caps, generation, &base, profile)
            .await
        {
            Ok(o) => o,
            Err(e) => {
                let s = sh.inner.lock().take();
                if let Some(s) = s {
                    sh.close(s).await;
                }
                return Err(e);
            }
        };

        // Per-service advertising status (as WinRT's `AdvertisementStatusChanged`).
        for (idx, svc) in profile.services.iter().map(|s| &s.uuid).enumerate() {
            let st = if omitted.contains(svc) { 4 } else { 2 };
            let state = sh.with_session(Some(epoch), |s| {
                if let Some(x) = s.statuses.get_mut(idx) {
                    *x = st;
                }
                s.state()
            });
            let Some(state) = state else { break };
            sh.ctx.log.log(
                LogDraft::peripheral(LogDir::Info, LogOp::AdvStart)
                    .service(svc.clone())
                    .message(format!(
                        "service {svc}: advertising {}",
                        adv_status_name(st)
                    )),
            );
            sh.emit_state(state);
        }
        let note = |m: String| {
            sh.ctx
                .log
                .log(LogDraft::peripheral(LogDir::Info, LogOp::AdvStart).message(m));
        };
        if !omitted.is_empty() {
            note(format!(
                "service UUIDs not advertised (no room in a legacy advertisement): {}",
                omitted.join(", ")
            ));
        }
        if !profile.connectable {
            note(advert::RANDOM_ADDRESS_NOTE.to_owned());
            if profile.discoverable {
                note(
                    "non-connectable advertisement: BlueZ sends broadcasts without the \
                     discoverable flag"
                        .to_owned(),
                );
            }
        }
        sh.with_session(Some(epoch), |s| s.state())
            .ok_or_else(|| CoreError::cancelled("peripheral stopped while starting"))
    }

    /// RegisterApplication, the agent, RegisterAdvertisement. Returns the service UUIDs left
    /// out of the advertisement.
    async fn register(
        &self,
        epoch: u64,
        target: &Target,
        caps: super::bus::AdvCaps,
        generation: u64,
        base: &str,
        profile: &PeripheralProfile,
    ) -> CoreResult<Vec<String>> {
        let sh = &self.sh;
        let app_path = format!("{base}/app");
        gatt_manager_call(&target.conn, &target.path, "RegisterApplication", &app_path).await?;
        sh.with_session(Some(epoch), |s| s.app_registered = true);

        if sh.default_agent {
            sh.with_session(Some(epoch), |s| s.agent = true);
            let d = LogDraft::peripheral(LogDir::Info, LogOp::Pair);
            match sh
                .agent
                .peripheral_begin(&target.conn, &target.path, true)
                .await
            {
                Ok(()) => sh.ctx.log.log(d.message(
                    "pairing agent: BLEWorker is the default pairing agent while the GATT \
                     server runs (it rejects every pairing it did not start)",
                )),
                // Not fatal: the server works, incoming pairing goes to the system's agent.
                Err(e) => sh.ctx.log.log(d.failed(&e.context(
                    "pairing agent (incoming pairing is answered by the system's agent)",
                ))),
            }
        } else {
            sh.ctx
                .log
                .log(LogDraft::peripheral(LogDir::Info, LogOp::Pair).message(
                    "pairing agent: incoming pairing is answered by the system's pairing agent \
                     (BLEWorker does not become the default agent)",
                ));
        }

        let uuids: Vec<String> = profile.services.iter().map(|s| s.uuid.clone()).collect();
        let (fit, omitted) = advert::fit_service_uuids(&uuids, advert::UUID_BUDGET);
        let spec = AdvSpec {
            connectable: profile.connectable,
            discoverable: profile.discoverable,
            service_uuids: fit,
            local_name: advert::local_name(&profile.name),
            manufacturer: None,
            interval: sh.notes.interval(caps, sh.ctx.log.as_ref()),
        };
        let weak = Arc::downgrade(sh);
        let on_release = Box::new(move || {
            if let Some(sh) = weak.upgrade() {
                sh.aborted(Some(epoch), None, "BlueZ released the advertisement");
            }
        });
        let adv = Advertisement::register(
            target,
            generation,
            format!("{base}/adv"),
            advert::adv_props(&spec),
            on_release,
        )
        .await?;
        let left = sh.with_session(Some(epoch), |s| s.adv = Some(adv));
        if left.is_none() {
            return Err(CoreError::cancelled("peripheral stopped while starting"));
        }
        Ok(omitted)
    }

    pub(crate) async fn stop(&self) -> CoreResult<()> {
        let _op = self.op.lock().await;
        let sh = &self.sh;
        let session = sh.inner.lock().take();
        let Some(session) = session else {
            return Ok(());
        };
        let t0 = Instant::now();
        sh.close(session).await;
        sh.ctx.log.log(
            LogDraft::peripheral(LogDir::Tx, LogOp::AdvStop)
                .message("GATT server stopped")
                .duration(t0.elapsed()),
        );
        sh.emit_state(PeripheralState::stopped());
        Ok(())
    }

    pub(crate) fn state(&self) -> PeripheralState {
        self.sh
            .with_session(None, |s| s.state())
            .unwrap_or_else(PeripheralState::stopped)
    }

    pub(crate) fn set_value(&self, char_uuid: &str, value: &[u8]) -> CoreResult<()> {
        let sh = &self.sh;
        let state = sh
            .with_session(None, |s| {
                if s.char(char_uuid).is_none() {
                    return Err(CoreError::not_found(format!(
                        "characteristic {char_uuid} is not in the running profile"
                    )));
                }
                s.values.insert(char_uuid.to_owned(), value.to_vec());
                Ok(s.state())
            })
            .unwrap_or_else(|| Err(CoreError::invalid_argument("peripheral not running")))?;
        sh.emit_state(state);
        Ok(())
    }

    pub(crate) async fn notify(&self, char_uuid: &str, value: &[u8]) -> CoreResult<u32> {
        notify(&self.sh, None, char_uuid, value, None).await
    }
}

impl Drop for PeripheralArea {
    fn drop(&mut self) {
        // Tasks and sockets end with the session; BlueZ drops our registrations when the bus
        // connection closes.
        drop(self.sh.inner.lock().take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_flags_and_modes() {
        let c = LocalChar {
            uuid: "u".into(),
            service_uuid: "s".into(),
            path: "/p".into(),
            props: vec![
                PeripheralCharProperty::Read,
                PeripheralCharProperty::WriteWithoutResponse,
                PeripheralCharProperty::Indicate,
            ],
        };
        assert_eq!(
            c.flags(),
            vec!["read", "write-without-response", "indicate"]
        );
        assert!(c.notifiable() && c.indicate_only());
        let both = LocalChar {
            props: vec![
                PeripheralCharProperty::Notify,
                PeripheralCharProperty::Indicate,
            ],
            ..c.clone()
        };
        assert!(!both.indicate_only());
    }

    #[test]
    fn options() {
        let opts: PropMap = [
            (
                "device".to_owned(),
                val::path("/org/bluez/hci1/dev_C0_11_22_33_44_01"),
            ),
            ("offset".to_owned(), zbus::OwnedVariant::from(4u16)),
            ("mtu".to_owned(), zbus::OwnedVariant::from(185u16)),
        ]
        .into();
        assert_eq!(client_of(&opts).as_deref(), Some("C0:11:22:33:44:01"));
        assert_eq!(offset_of(&opts), 4);
        assert_eq!(offset_of(&PropMap::new()), 0);
        assert_eq!(client_of(&PropMap::new()), None);
    }

    /// The socket pair carries packets and hangs up when one end closes.
    #[tokio::test]
    async fn seqpacket_pair() {
        let (a, b) = socket_pair().unwrap();
        let a = Arc::new(tokio_socket(a).unwrap());
        let b = tokio_socket(b).unwrap();
        a.send(&[1, 2, 3]).await.unwrap();
        a.send(&[4]).await.unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(b.recv(&mut buf).await.unwrap(), 3);
        assert_eq!(b.recv(&mut buf).await.unwrap(), 1);
        let (tx, mut rx) = watch::channel(0u64);
        let reader = tokio::spawn(read_client(a.clone(), tx));
        b.send(&[1]).await.unwrap();
        rx.wait_for(|c| *c == 1).await.unwrap();
        drop(b);
        tokio::time::timeout(Duration::from_secs(2), reader)
            .await
            .expect("reader ends on hang-up")
            .unwrap();
    }
}
