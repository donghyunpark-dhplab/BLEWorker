//! Central / GATT client over BlueZ (ARCHITECTURE §3.4, docs/ARCHITECTURE.md §12.1), with the event, log and
//! error semantics of `win/central.rs` (and `sim/central.rs`).
//!
//! # Connection table and event order
//! One table `BtAddr → Entry` (pending attempt or connection) under one `parking_lot` lock.
//! Every `central:connection` event of an address is emitted **under that lock**, and whoever
//! removes an entry emits its `disconnected`, so per address the events read
//! `(connecting (connected update*)? disconnected)*` (like `sim/`). Lock order: table →
//! `Conn::st`; neither is held across an `.await`; the event sink only enqueues.
//!
//! BlueZ calls of one address (`Connect` of an attempt, the `Disconnect` after our own
//! disconnect) are serialized by a per-address async lock, so a new attempt never races the
//! previous connection's `Disconnect`; the attempt waits for it after emitting `connecting`
//! (cancellable, bounded by its timeout → `busy`, as on Windows).
//!
//! # Connect
//! Only devices BlueZ knows (a `Device1` object, i.e. seen by a scan) can be connected
//! (`notFound` otherwise). The attempt receives the device's link signals first, then reads a
//! `GetManagedObjects` snapshot (`S0`):
//! - `Connected` already true (another app, or a link left behind by an earlier run): no
//!   `Device1.Connect` (BlueZ does not answer it on a connected device); the link is
//!   **adopted**.
//! - otherwise `Device1.Connect`. We go on at its reply or at a `Connected=true` received after
//!   `S0`, whichever comes first; the reply is still received in the background. Measured
//!   (BlueZ 5.85, LE): the reply comes at about the time the link comes up (`Connected=true`
//!   within ~0.1 s of it), `ServicesResolved` ~1 s later. Either may arrive first, and going on
//!   at the signal keeps us moving if the reply is late or missing (e.g. BlueZ not answering a
//!   `Connect` on a link that is up). The link is **ours** if the reply is Ok or the link came
//!   up while it was pending; an `AlreadyConnected` reply (also a late one) makes it adopted;
//!   another error before the link came up leaves no link of ours.
//!
//! Then an authoritative snapshot (position `S`): `Connected` must be true; with `discover`
//! (default) we wait for `ServicesResolved` (BlueZ discovers on every connection) and build the
//! tree from a snapshot taken after it. All of that within `timeoutMs` (→ `timeout`); cancel
//! by `central_disconnect` (→ `cancelled`).
//!
//! `Device1.Disconnect` drops the link for every client on the host, so we call it only for links
//! we opened: our disconnect / shutdown of an owned connection, and a timeout/cancel/failure
//! while our `Connect` is pending (BlueZ keeps trying otherwise) or after the link came up.
//! Adopted links are only released on our side (subscriptions, table entry, `disconnected`),
//! with a "link kept" log entry naming `bluetoothctl disconnect`.
//!
//! # Signals → events
//! The router (`bus.rs`) forwards [`LinkSignal`]s in receive order. Every signal carries its
//! receive position; a connection only reacts to signals received after its snapshot `S`, so a
//! late `Connected=false` of a previous link never ends the new one.
//! - `Connected=false` after `S` → link lost: `disconnected` + `central/info/disconnect`
//!   "link lost (…)", with the reason text of `Device1.Disconnected` (BlueZ 5.83+) when it came.
//! - device object removed, adapter removed, bluetoothd stopped, bus lost → the same.
//! - `Paired` → `update`; `GattCharacteristic1.MTU` (BlueZ 5.62+) → `update` + `central/info/mtu`.
//! - notifications: see [`notify`](super::notify).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::{Mutex, MutexGuard};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use zbus::message::Sequence;
use zbus::{Connection, Message, OwnedObjectPath, Variant};

use crate::addr::BtAddr;
use crate::backend::{BackendContext, NotificationHub};
use crate::error::{CoreError, CoreResult};
use crate::events::CoreEvent;
use crate::packet_log::{LogDraft, PacketLog, now_ms};
use crate::types::{
    ConnectOptions, ConnectionInfo, ConnectionState, GattService, LogDir, LogOp, SubscribeMode,
};

use super::adapter;
use super::agent::{AgentService, PairContext, PairEnd, pairing_result};
use super::bus::{
    ADAPTER_IFACE, BLUEZ, Bus, DEVICE_IFACE, GATT_CHAR_IFACE, GATT_DESC_IFACE, LinkObserver,
    LinkSignal, OBJECT_MANAGER_IFACE,
};
use super::error_map;
use super::gatt::{
    self, CharSlot, DescSlot, Discovery, HandleMap, PROP_INDICATE, PROP_NOTIFY, UUID_CCCD,
};
use super::notify::{self, EchoFilter, NotifyCtx};
use super::props::{self, IfaceMap};

/// Single GATT operation (read/write/subscribe/descriptor), as `win/`.
const GATT_OP_TIMEOUT: Duration = Duration::from_secs(30);
/// Waiting for BlueZ' discovery in `central_discover`.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);
/// Pairing may wait for the user on the device side.
const PAIR_TIMEOUT: Duration = Duration::from_secs(60);
/// One 0x2901 read during discovery.
const USER_DESC_TIMEOUT: Duration = Duration::from_secs(5);
/// `Device1.Disconnect` (ours, or cancelling a connect).
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Other bookkeeping calls (GetManagedObjects, RemoveDevice, StopNotify).
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `central_disconnect` / shutdown wait for a cancelled connect to finish.
const CANCEL_WAIT: Duration = Duration::from_secs(5);

const LINK_LOST: &str = "link lost (remote disconnected or out of range)";

pub(crate) struct CentralArea {
    sh: Arc<CentralShared>,
}

struct CentralShared {
    ctx: BackendContext,
    bus: Arc<Bus>,
    hub: NotificationHub,
    /// The process' pairing agent (shared with the peripheral).
    agent: Arc<AgentService>,
    /// Connections and connects in progress. Lock order: `table` → `Conn::st`.
    table: Mutex<BTreeMap<BtAddr, Entry>>,
    /// Serializes BlueZ connect/disconnect calls per address.
    addr_locks: Mutex<HashMap<BtAddr, Arc<tokio::sync::Mutex<()>>>>,
    /// One pairing at a time (one agent per client; it answers for one pairing).
    pair_lock: tokio::sync::Mutex<()>,
    next_id: AtomicU64,
}

enum Entry {
    Pending(Pending),
    Connected(Arc<Conn>),
}

struct Pending {
    id: u64,
    /// Attached once the device object is known (receives link signals from then on).
    conn: Option<Arc<Conn>>,
    cancel: Option<oneshot::Sender<()>>,
    /// Resolves when the connect call has returned.
    finished: Option<oneshot::Receiver<()>>,
}

/// One connection (or the attempt that becomes it).
struct Conn {
    addr: BtAddr,
    /// `Device1` object path.
    path: String,
    /// Adapter object path.
    adapter: String,
    bus: Connection,
    log: Arc<dyn PacketLog>,
    hub: NotificationHub,
    st: Mutex<ConnState>,
    /// Bumped on every link signal for this device (waiters re-check `st`).
    wake: watch::Sender<u64>,
    next_sub: AtomicU64,
}

#[derive(Default)]
struct ConnState {
    /// False once torn down (late tasks do nothing).
    alive: bool,
    /// Position of the connect snapshot; signals at or before it are history.
    since: Option<Sequence>,
    /// Last `Connected=false` / `ServicesResolved=true` received.
    down_at: Option<Sequence>,
    resolved_at: Option<Sequence>,
    /// Last `Device1.Disconnected` reason text.
    disconnect_reason: Option<(Sequence, String)>,
    /// Adapter/daemon/device gone (no position: always applies).
    gone: Option<String>,
    /// MTU seen while the attempt was pending.
    mtu_seen: Option<(Sequence, u16)>,
    /// Our unpair is removing the device (reason text of the coming disconnect).
    unpairing: bool,
    /// Last `Connected` value seen (connect snapshot or signal) and its receive position.
    connected: Option<(Sequence, bool)>,
    /// Who opened the link (decides whether we may `Device1.Disconnect` it).
    link: Link,
    /// Receives our `Device1.Connect` reply (aborted by [`Conn::kill`]).
    connect_task: Option<JoinHandle<()>>,
    name: Option<String>,
    mtu: Option<u16>,
    paired: bool,
    services: Option<Vec<GattService>>,
    map: HandleMap,
    /// By characteristic (declaration) handle.
    subs: HashMap<u16, Sub>,
}

/// Who opened the link of a connection. Only links we opened are ever `Device1.Disconnect`ed:
/// that call drops the link for every client on the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Link {
    /// `Device1.Connect` not called (yet).
    #[default]
    NotCalled,
    /// Our `Connect` is pending and the link is not up: cancelling our attempt needs a
    /// `Disconnect` (BlueZ keeps trying otherwise).
    Calling,
    /// Ours: `Connected` was false before we called `Connect`, and our `Connect` returned Ok or
    /// the link came up while it was pending (BlueZ answers an LE `Connect` at about the time
    /// the link comes up, so either may be seen first). A late `AlreadyConnected` reply still
    /// makes it adopted.
    Owned,
    /// The link existed before: `Connected` already true (no `Connect` call), or our `Connect`
    /// answered `AlreadyConnected`. Never disconnected by us.
    Adopted,
    /// Our `Connect` failed before the link came up (no link of ours).
    Refused,
}

/// What tearing down a connection does to the BlueZ link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Release {
    /// Ours: `Device1.Disconnect`.
    Disconnect,
    /// Adopted: leave it up.
    Keep,
    /// No link of ours to care about.
    Nothing,
}

/// Log text for an adopted link we leave up.
fn link_kept(addr: BtAddr) -> String {
    format!(
        "link kept: it existed before BLEWorker connected (another app or an earlier run) — run \
         `bluetoothctl disconnect {addr}` to drop it"
    )
}

fn is_already_connected(e: &zbus::Error) -> bool {
    matches!(e, zbus::Error::MethodError(name, _, _)
        if name.as_str() == "org.bluez.Error.AlreadyConnected")
}

struct Sub {
    id: u64,
    indication: bool,
    kind: SubKind,
}

enum SubKind {
    /// `AcquireNotify`: values arrive on a socket read by this task.
    Acquired(JoinHandle<()>),
    /// `StartNotify` fallback: values arrive as `Value` PropertiesChanged.
    Started {
        path: String,
        filter: EchoFilter<Sequence>,
    },
}

impl Drop for Sub {
    fn drop(&mut self) {
        if let SubKind::Acquired(t) = &self.kind {
            // Closing the socket ends BlueZ' notify session (it writes the CCCD).
            t.abort();
        }
    }
}

fn disconnected_info(addr: BtAddr, name: Option<String>, paired: bool) -> ConnectionInfo {
    ConnectionInfo {
        address: addr.to_string(),
        name,
        state: ConnectionState::Disconnected,
        mtu: None,
        paired,
        services: None,
    }
}

fn connecting_info(addr: BtAddr) -> ConnectionInfo {
    ConnectionInfo {
        address: addr.to_string(),
        name: None,
        state: ConnectionState::Connecting,
        mtu: None,
        paired: false,
        services: None,
    }
}

fn mode_name(m: SubscribeMode) -> &'static str {
    match m {
        SubscribeMode::None => "none",
        SubscribeMode::Notify => "notify",
        SubscribeMode::Indicate => "indicate",
    }
}

fn cancelled_error(addr: BtAddr) -> CoreError {
    CoreError::cancelled(format!("connect to {addr} cancelled"))
}

fn not_found_device(addr: BtAddr) -> CoreError {
    CoreError::not_found(format!(
        "device {addr} not found (is it advertising and in range? On Linux a device must be \
         seen by a scan before it can be connected)"
    ))
}

/// `/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF[/...]` → (device path, address).
fn device_of(path: &str) -> Option<(&str, BtAddr)> {
    let i = path.find("/dev_")?;
    let rest = &path[i + 5..];
    let end = rest.find('/').map_or(path.len(), |j| i + 5 + j);
    let dev = &path[..end];
    let addr = BtAddr::parse(&path[i + 5..end].replace('_', ":")).ok()?;
    Some((dev, addr))
}

/// `Device1.Connect` failure → contract error.
fn connect_error(e: &zbus::Error, addr: BtAddr) -> CoreError {
    match e {
        zbus::Error::MethodError(name, desc, _) => {
            let d = desc.as_deref().map(str::trim).unwrap_or_default();
            match name.as_str() {
                "org.bluez.Error.Failed" | "org.bluez.Error.BREDR.ProfileUnavailable" => {
                    CoreError::not_connected(if d.is_empty() {
                        format!("connect: device unreachable ({name})")
                    } else {
                        format!("connect: device unreachable: {d} ({name})")
                    })
                }
                "org.bluez.Error.InProgress" => CoreError::busy(format!(
                    "a connect to {addr} is already in progress (BlueZ)"
                )),
                "org.bluez.Error.DoesNotExist" | "org.freedesktop.DBus.Error.UnknownObject" => {
                    not_found_device(addr)
                }
                _ => error_map::from_error_name(name.as_str(), desc.as_deref(), "connect"),
            }
        }
        other => error_map::from_zbus(other, "connect"),
    }
}

/// Method call with a deadline (→ `timeout` "{what} timed out after N ms").
async fn call<B>(
    bus: &Connection,
    (path, iface): (&str, &str),
    method: &str,
    body: &B,
    timeout: Duration,
    what: &str,
    map: impl FnOnce(&zbus::Error) -> CoreError,
) -> CoreResult<Message>
where
    B: serde::Serialize + zbus::DynamicType,
{
    let fut = bus.call_method(Some(BLUEZ), path, Some(iface), method, body);
    match tokio::time::timeout(timeout, fut).await {
        Ok(Ok(m)) => Ok(m),
        Ok(Err(e)) => Err(map(&e)),
        Err(_) => Err(CoreError::timeout(format!(
            "{what} timed out after {} ms",
            timeout.as_millis()
        ))),
    }
}

type Objects = HashMap<OwnedObjectPath, IfaceMap>;

/// Authoritative object snapshot and its receive position.
async fn snapshot(bus: &Connection) -> CoreResult<(Sequence, Objects)> {
    let reply = call(
        bus,
        ("/", OBJECT_MANAGER_IFACE),
        "GetManagedObjects",
        &(),
        CALL_TIMEOUT,
        "reading BlueZ objects",
        |e| error_map::from_zbus(e, "GetManagedObjects"),
    )
    .await?;
    let objects: Objects = reply
        .body()
        .deserialize()
        .map_err(|e| error_map::from_zbus(&e, "GetManagedObjects reply"))?;
    Ok((reply.recv_position(), objects))
}

/// Device1 properties of `path` in a snapshot.
fn device_props<'o>(objects: &'o Objects, path: &str) -> Option<&'o props::PropMap> {
    objects
        .iter()
        .find(|(p, _)| p.as_str() == path)
        .and_then(|(_, i)| i.get(DEVICE_IFACE))
}

fn empty_options() -> HashMap<&'static str, Variant<'static>> {
    HashMap::new()
}

async fn read_value(
    bus: &Connection,
    path: &str,
    iface: &str,
    what: &str,
    timeout: Duration,
) -> CoreResult<(Sequence, Vec<u8>)> {
    let reply = call(
        bus,
        (path, iface),
        "ReadValue",
        &(empty_options(),),
        timeout,
        what,
        |e| gatt::gatt_error_zbus(e, what),
    )
    .await?;
    let v: Vec<u8> = reply
        .body()
        .deserialize()
        .map_err(|e| CoreError::internal(format!("{what}: bad reply: {e}")))?;
    Ok((reply.recv_position(), v))
}

/// Read the 0x2901 descriptors of a fresh discovery (failures leave the text empty, as `win/`).
async fn read_user_descriptions(bus: &Connection, d: &mut Discovery) {
    for (handle, path) in std::mem::take(&mut d.user_descriptions) {
        match read_value(
            bus,
            &path,
            GATT_DESC_IFACE,
            "user description read",
            USER_DESC_TIMEOUT,
        )
        .await
        {
            Ok((_, v)) => {
                if let Some(t) = gatt::user_description_text(&v) {
                    d.set_user_description(handle, t);
                }
            }
            Err(e) => tracing::debug!(error = %e, path, "user description not readable"),
        }
    }
}

impl Conn {
    fn info(&self) -> ConnectionInfo {
        let st = self.st.lock();
        ConnectionInfo {
            address: self.addr.to_string(),
            name: st.name.clone(),
            state: ConnectionState::Connected,
            mtu: st.mtu,
            paired: st.paired,
            services: st.services.clone(),
        }
    }

    fn disconnected_info(&self) -> ConnectionInfo {
        let st = self.st.lock();
        disconnected_info(self.addr, st.name.clone(), st.paired)
    }

    /// Stop everything of this connection (notification sockets closed, the `Connect` reply no
    /// longer awaited).
    fn kill(&self) {
        let subs = {
            let mut st = self.st.lock();
            st.alive = false;
            if let Some(t) = st.connect_task.take() {
                t.abort();
            }
            std::mem::take(&mut st.subs)
        };
        drop(subs);
        self.wake.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// Record a `Connected` value seen at `at` (older ones never replace newer ones).
    fn note_connected(st: &mut ConnState, at: Sequence, connected: bool) {
        if st.connected.is_none_or(|(p, _)| at > p) {
            st.connected = Some((at, connected));
        }
    }

    /// Is the link (last we heard) up?
    fn link_up(&self) -> bool {
        let st = self.st.lock();
        st.gone.is_none() && st.connected.is_some_and(|(_, c)| c)
    }

    /// What tearing this connection down does to the BlueZ link.
    fn release(&self) -> Release {
        match self.st.lock().link {
            Link::Calling | Link::Owned => Release::Disconnect,
            Link::Adopted => Release::Keep,
            Link::NotCalled | Link::Refused => Release::Nothing,
        }
    }

    /// Our `Connect` replied (no state change once the connection is killed).
    fn on_connect_reply(&self, r: &Result<(), zbus::Error>) {
        let mut st = self.st.lock();
        if !st.alive {
            return;
        }
        st.link = match (st.link, r) {
            (Link::Calling | Link::Owned, Err(e)) if is_already_connected(e) => Link::Adopted,
            (Link::Calling, Ok(())) => Link::Owned,
            (Link::Calling, Err(_)) => Link::Refused,
            // Went ahead on `Connected=true`: ours unless BlueZ says it was there already.
            (other, _) => other,
        };
    }

    /// Call `Device1.Connect`; its reply is received by a task (it may outlive the wait).
    fn start_connect(self: &Arc<Self>) -> oneshot::Receiver<Result<(), zbus::Error>> {
        let (tx, rx) = oneshot::channel();
        let weak = Arc::downgrade(self);
        let bus = self.bus.clone();
        let path = self.path.clone();
        let mut st = self.st.lock();
        st.link = Link::Calling;
        st.connect_task = Some(tokio::spawn(async move {
            let r = bus
                .call_method(
                    Some(BLUEZ),
                    path.as_str(),
                    Some(DEVICE_IFACE),
                    "Connect",
                    &(),
                )
                .await
                .map(|_| ());
            if let Some(c) = weak.upgrade() {
                c.on_connect_reply(&r);
            }
            let _ = tx.send(r);
        }));
        rx
    }

    /// Wait for our `Connect` reply, or for `Connected=true` received after `after` (then the
    /// reply decides ownership in the background).
    async fn wait_connect(
        &self,
        mut reply: oneshot::Receiver<Result<(), zbus::Error>>,
        after: Sequence,
    ) -> CoreResult<()> {
        let mut rx = self.wake.subscribe();
        loop {
            {
                let mut st = self.st.lock();
                if let Some(g) = &st.gone {
                    return Err(CoreError::not_connected(format!(
                        "{} disconnected while connecting: {g}",
                        self.addr
                    )));
                }
                if st.connected.is_some_and(|(at, c)| c && at > after) {
                    if st.link == Link::Calling {
                        // `Connected` was false at `after`: the link is ours.
                        st.link = Link::Owned;
                    }
                    return Ok(());
                }
            }
            tokio::select! {
                r = &mut reply => {
                    return match r {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(e)) if is_already_connected(&e) => Ok(()),
                        Ok(Err(e)) => Err(connect_error(&e, self.addr)),
                        Err(_) => Err(CoreError::internal("the connect call was abandoned")),
                    };
                }
                c = rx.changed() => {
                    if c.is_err() {
                        return Err(CoreError::internal("connection state channel closed"));
                    }
                }
            }
        }
    }

    fn bump(&self) {
        self.wake.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// Wait until BlueZ reports `ServicesResolved` after `after`, or the link is lost.
    async fn wait_resolved(&self, after: Sequence, during: &str) -> CoreResult<()> {
        let mut rx = self.wake.subscribe();
        loop {
            {
                let st = self.st.lock();
                if let Some(g) = &st.gone {
                    return Err(CoreError::not_connected(format!(
                        "{} disconnected {during}: {g}",
                        self.addr
                    )));
                }
                if st.down_at.is_some_and(|d| d > after) || !st.alive {
                    return Err(CoreError::not_connected(format!(
                        "{} disconnected {during}",
                        self.addr
                    )));
                }
                if st.resolved_at.is_some_and(|r| r > after) {
                    return Ok(());
                }
            }
            if rx.changed().await.is_err() {
                return Err(CoreError::internal("connection state channel closed"));
            }
        }
    }

    /// `Device1.Disconnect` (best effort; "not connected" is fine).
    async fn bluez_disconnect(&self) -> Result<(), CoreError> {
        match call(
            &self.bus,
            (&self.path, DEVICE_IFACE),
            "Disconnect",
            &(),
            DISCONNECT_TIMEOUT,
            "disconnect",
            |e| error_map::from_zbus(e, "Disconnect"),
        )
        .await
        {
            Ok(_) => Ok(()),
            Err(e) if e.code == crate::types::ErrorCode::NotConnected => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// A connect in progress (the pending entry's owner). Answers its `connecting` with
/// `disconnected` if it fails (or is dropped) while its entry is still in the table.
struct Attempt<'a> {
    sh: &'a CentralShared,
    addr: BtAddr,
    id: u64,
    armed: bool,
}

impl Attempt<'_> {
    fn owns(&self, t: &BTreeMap<BtAddr, Entry>) -> bool {
        matches!(t.get(&self.addr), Some(Entry::Pending(p)) if p.id == self.id)
    }

    fn fail(&mut self) {
        if !std::mem::replace(&mut self.armed, false) {
            return;
        }
        let mut t = self.sh.table.lock();
        if self.owns(&t)
            && let Some(Entry::Pending(p)) = t.remove(&self.addr)
        {
            let (name, paired) = p.conn.as_ref().map_or((None, false), |c| {
                let st = c.st.lock();
                (st.name.clone(), st.paired)
            });
            if let Some(c) = &p.conn {
                c.kill();
            }
            self.sh.emit(disconnected_info(self.addr, name, paired));
        }
    }

    /// Attach the connection object (link signals reach it from now on). False if cancelled.
    fn attach(&self, conn: &Arc<Conn>) -> bool {
        let mut t = self.sh.table.lock();
        match t.get_mut(&self.addr) {
            Some(Entry::Pending(p)) if p.id == self.id => {
                p.conn = Some(conn.clone());
                true
            }
            _ => false,
        }
    }

    /// Enter the table as connected and announce it.
    fn commit(&mut self, conn: &Arc<Conn>, since: Sequence) -> CoreResult<ConnectionInfo> {
        let mut t = self.sh.table.lock();
        if !self.owns(&t) {
            self.armed = false;
            return Err(cancelled_error(self.addr));
        }
        {
            let mut st = conn.st.lock();
            if let Some(g) = &st.gone {
                return Err(CoreError::not_connected(format!(
                    "{} disconnected before the connection was established: {g}",
                    self.addr
                )));
            }
            if st.down_at.is_some_and(|d| d > since) {
                return Err(CoreError::not_connected(format!(
                    "{} disconnected before the connection was established",
                    self.addr
                )));
            }
            st.since = Some(since);
        }
        self.armed = false;
        t.insert(self.addr, Entry::Connected(conn.clone()));
        let info = conn.info();
        self.sh.emit(info.clone());
        Ok(info)
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        self.fail();
    }
}

/// The attribute an operation targets (fields of its log entries).
#[derive(Clone, Default)]
struct Target {
    service: Option<String>,
    char_uuid: Option<String>,
    handle: Option<u16>,
}

impl Target {
    fn handle(h: u16) -> Self {
        Self {
            handle: Some(h),
            ..Self::default()
        }
    }

    fn of_char(slot: &CharSlot, handle: u16) -> Self {
        Self {
            service: Some(slot.service_uuid.clone()),
            char_uuid: Some(slot.char_uuid.clone()),
            handle: Some(handle),
        }
    }

    fn draft(&self, dir: LogDir, op: LogOp, addr: BtAddr) -> LogDraft {
        let mut d = LogDraft::central(dir, op).address(addr);
        if let Some(s) = &self.service {
            d = d.service(s.clone());
        }
        if let Some(c) = &self.char_uuid {
            d = d.char_uuid(c.clone());
        }
        if let Some(h) = self.handle {
            d = d.handle(h);
        }
        d
    }
}

/// Values to log/publish after the locks are released.
type Deliveries = Vec<(NotifyCtx, f64, Vec<u8>)>;

impl CentralShared {
    fn emit(&self, info: ConnectionInfo) {
        self.ctx.events.emit(CoreEvent::CentralConnection(info));
    }

    fn log(&self, d: LogDraft) {
        self.ctx.log.log(d);
    }

    fn get(&self, addr: BtAddr) -> CoreResult<Arc<Conn>> {
        match self.table.lock().get(&addr) {
            Some(Entry::Connected(c)) => Ok(c.clone()),
            _ => Err(CoreError::not_connected(format!("{addr} is not connected"))),
        }
    }

    fn addr_lock(&self, addr: BtAddr) -> Arc<tokio::sync::Mutex<()>> {
        self.addr_locks.lock().entry(addr).or_default().clone()
    }

    /// The connection or pending attempt for a device path.
    fn conn_for<'t>(
        t: &'t BTreeMap<BtAddr, Entry>,
        addr: BtAddr,
        path: &str,
    ) -> Option<(&'t Arc<Conn>, bool)> {
        match t.get(&addr)? {
            Entry::Connected(c) if c.path == path => Some((c, true)),
            Entry::Pending(Pending { conn: Some(c), .. }) if c.path == path => Some((c, false)),
            _ => None,
        }
    }

    /// Remove `conn` (if it is the current connection), emit `disconnected`, return the log
    /// entry to write once the lock is released.
    fn drop_locked(
        &self,
        t: &mut MutexGuard<'_, BTreeMap<BtAddr, Entry>>,
        conn: &Arc<Conn>,
        reason: String,
    ) -> Option<LogDraft> {
        if !matches!(t.get(&conn.addr), Some(Entry::Connected(c)) if Arc::ptr_eq(c, conn)) {
            return None;
        }
        t.remove(&conn.addr);
        let info = conn.disconnected_info();
        conn.kill();
        self.emit(info);
        Some(
            LogDraft::central(LogDir::Info, LogOp::Disconnect)
                .address(conn.addr)
                .message(reason),
        )
    }

    /// The reason text for a link loss of `conn` seen now.
    fn loss_reason(st: &ConnState) -> String {
        if st.unpairing {
            return "disconnected: the device was removed (unpair)".to_owned();
        }
        match (&st.disconnect_reason, st.since) {
            (Some((at, why)), Some(since)) if *at > since => format!("link lost ({why})"),
            _ => LINK_LOST.to_owned(),
        }
    }

    fn emit_update(&self, conn: &Arc<Conn>) {
        let t = self.table.lock();
        if matches!(t.get(&conn.addr), Some(Entry::Connected(c)) if Arc::ptr_eq(c, conn)) {
            self.emit(conn.info());
        }
    }

    fn set_paired(&self, conn: Option<Arc<Conn>>, paired: bool) {
        if let Some(c) = conn {
            let changed = std::mem::replace(&mut c.st.lock().paired, paired) != paired;
            if changed {
                self.emit_update(&c);
            }
        }
    }

    /// MTU of `conn` changed (connected): log + update.
    fn mtu_locked(
        &self,
        t: &MutexGuard<'_, BTreeMap<BtAddr, Entry>>,
        conn: &Arc<Conn>,
        mtu: u16,
    ) -> Option<LogDraft> {
        if !matches!(t.get(&conn.addr), Some(Entry::Connected(c)) if Arc::ptr_eq(c, conn)) {
            return None;
        }
        let changed = conn.st.lock().mtu.replace(mtu) != Some(mtu);
        if !changed {
            return None;
        }
        self.emit(conn.info());
        Some(
            LogDraft::central(LogDir::Info, LogOp::Mtu)
                .address(conn.addr)
                .message(format!("MTU {mtu}")),
        )
    }
}

impl LinkObserver for CentralShared {
    fn on_link(&self, signal: LinkSignal) {
        let mut logs: Vec<LogDraft> = Vec::new();
        let mut deliveries: Deliveries = Vec::new();
        {
            let mut t = self.table.lock();
            match signal {
                LinkSignal::Device { path, changed, at } => {
                    let Some((_, addr)) = device_of(&path) else {
                        return;
                    };
                    let Some((conn, connected)) = Self::conn_for(&t, addr, &path) else {
                        return;
                    };
                    let conn = conn.clone();
                    let mut lost = None;
                    let mut paired_changed = false;
                    {
                        let mut st = conn.st.lock();
                        let after_since = st.since.is_some_and(|s| at > s);
                        if let Some(c) = props::get_bool(&changed, "Connected") {
                            Conn::note_connected(&mut st, at, c);
                        }
                        if props::get_bool(&changed, "Connected") == Some(false) {
                            st.down_at = Some(at);
                            if connected && after_since {
                                lost = Some(Self::loss_reason(&st));
                            }
                        }
                        if props::get_bool(&changed, "ServicesResolved") == Some(true) {
                            st.resolved_at = Some(at);
                        }
                        if let Some(p) = props::get_bool(&changed, "Paired")
                            && connected
                            && after_since
                            && st.paired != p
                        {
                            st.paired = p;
                            paired_changed = true;
                        }
                    }
                    conn.bump();
                    if let Some(reason) = lost {
                        logs.extend(self.drop_locked(&mut t, &conn, reason));
                    } else if paired_changed {
                        self.emit(conn.info());
                    }
                }
                LinkSignal::Disconnected {
                    path,
                    reason,
                    message,
                    at,
                } => {
                    let Some((_, addr)) = device_of(&path) else {
                        return;
                    };
                    if let Some((conn, _)) = Self::conn_for(&t, addr, &path) {
                        let text = if message.trim().is_empty() {
                            reason
                        } else {
                            message
                        };
                        conn.st.lock().disconnect_reason = Some((at, text));
                    }
                }
                LinkSignal::DeviceRemoved { path } => {
                    let Some((_, addr)) = device_of(&path) else {
                        return;
                    };
                    let Some((conn, connected)) = Self::conn_for(&t, addr, &path) else {
                        return;
                    };
                    let conn = conn.clone();
                    let reason = {
                        let mut st = conn.st.lock();
                        st.gone = Some("BlueZ removed the device".to_owned());
                        if st.unpairing {
                            Self::loss_reason(&st)
                        } else {
                            "link lost (BlueZ removed the device)".to_owned()
                        }
                    };
                    conn.bump();
                    if connected {
                        logs.extend(self.drop_locked(&mut t, &conn, reason));
                    }
                }
                LinkSignal::AdapterGone { adapter, reason } => {
                    let hit: Vec<(Arc<Conn>, bool)> = t
                        .values()
                        .filter_map(|e| match e {
                            Entry::Connected(c) => Some((c.clone(), true)),
                            Entry::Pending(Pending { conn: Some(c), .. }) => {
                                Some((c.clone(), false))
                            }
                            Entry::Pending(_) => None,
                        })
                        .filter(|(c, _)| adapter.as_deref().is_none_or(|a| a == c.adapter))
                        .collect();
                    for (conn, connected) in hit {
                        conn.st.lock().gone = Some(reason.clone());
                        conn.bump();
                        if connected {
                            logs.extend(self.drop_locked(
                                &mut t,
                                &conn,
                                format!("link lost ({reason})"),
                            ));
                        }
                    }
                }
                LinkSignal::Char {
                    path,
                    props: p,
                    added,
                    at,
                } => {
                    let Some((dev, addr)) = device_of(&path) else {
                        return;
                    };
                    let Some((conn, connected)) = Self::conn_for(&t, addr, dev) else {
                        return;
                    };
                    let conn = conn.clone();
                    if let Some(mtu) = props::get_u16(&p, "MTU").filter(|m| *m > 0) {
                        if connected {
                            let fresh = conn.st.lock().since.is_some_and(|s| at > s);
                            if fresh {
                                logs.extend(self.mtu_locked(&t, &conn, mtu));
                            }
                        } else {
                            conn.st.lock().mtu_seen = Some((at, mtu));
                        }
                    }
                    if !added
                        && connected
                        && let Some(value) = props::get_bytes(&p, "Value")
                    {
                        let ts = now_ms();
                        let mut st = conn.st.lock();
                        let fresh = st.since.is_some_and(|s| at > s);
                        let found = st
                            .map
                            .char_by_path(&path)
                            .map(|(h, slot)| (h, slot.clone()));
                        if let (true, Some((handle, slot))) = (fresh, found)
                            && let Some(sub) = st.subs.get_mut(&handle)
                            && let SubKind::Started { filter, .. } = &mut sub.kind
                        {
                            let ctx = NotifyCtx::new(
                                &conn.log,
                                &conn.hub,
                                conn.addr,
                                handle,
                                &slot,
                                sub.indication,
                            );
                            for (ts, v) in filter.on_value(at, ts, value) {
                                deliveries.push((ctx.clone(), ts, v));
                            }
                        }
                    }
                }
            }
        }
        for (ctx, ts, v) in deliveries {
            ctx.deliver(ts, v);
        }
        for d in logs {
            self.log(d);
        }
    }
}

/// A connection and one of its discovered characteristics.
type CharLookup = (Arc<Conn>, CharSlot);

impl CentralArea {
    pub(crate) fn new(
        ctx: &BackendContext,
        bus: Arc<Bus>,
        hub: NotificationHub,
        agent: Arc<AgentService>,
    ) -> Self {
        let sh = Arc::new(CentralShared {
            ctx: ctx.clone(),
            bus: bus.clone(),
            hub,
            agent,
            table: Mutex::new(BTreeMap::new()),
            addr_locks: Mutex::new(HashMap::new()),
            pair_lock: tokio::sync::Mutex::new(()),
            next_id: AtomicU64::new(1),
        });
        let weak: Weak<dyn LinkObserver> = Arc::downgrade(&sh) as Weak<dyn LinkObserver>;
        bus.add_link_observer(weak);
        Self { sh }
    }

    fn log(&self, d: LogDraft) {
        self.sh.ctx.log.log(d);
    }

    // ───────────────────────────── connect / disconnect ─────────────────────────────

    pub(crate) async fn connect(
        &self,
        address: BtAddr,
        options: ConnectOptions,
    ) -> CoreResult<ConnectionInfo> {
        let sh = &*self.sh;
        let discover = options.discover_or_default();
        let timeout = Duration::from_millis(options.timeout_ms_or_default().max(1));
        let tx = LogDraft::central(LogDir::Tx, LogOp::Connect)
            .address(address)
            .message(if discover {
                "connect + discover"
            } else {
                "connect"
            });
        let id = sh.next_id.fetch_add(1, Ordering::Relaxed);
        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
        let (finished_tx, finished_rx) = oneshot::channel::<()>();
        let busy = {
            let mut t = sh.table.lock();
            match t.get(&address) {
                Some(Entry::Connected(c)) => return Ok(c.info()),
                Some(Entry::Pending(_)) => true,
                None => {
                    t.insert(
                        address,
                        Entry::Pending(Pending {
                            id,
                            conn: None,
                            cancel: Some(cancel_tx),
                            finished: Some(finished_rx),
                        }),
                    );
                    self.log(tx.clone());
                    sh.emit(connecting_info(address));
                    false
                }
            }
        };
        if busy {
            self.log(tx);
            let e = CoreError::busy(format!("a connect to {address} is already in progress"));
            self.log(
                LogDraft::central(LogDir::Info, LogOp::Connect)
                    .address(address)
                    .failed(&e),
            );
            return Err(e);
        }
        // Dropped when this call returns (a cancelling disconnect waits for it).
        let _finished = finished_tx;
        let t0 = Instant::now();
        let mut attempt = Attempt {
            sh,
            addr: address,
            id,
            armed: true,
        };
        let mut conn_slot: Option<Arc<Conn>> = None;
        let deadline = Instant::now() + timeout;
        // The previous connection's Disconnect (if any) first. Held until this attempt has
        // cleaned up, so a later attempt never overlaps our Connect / Disconnect calls.
        let lock = sh.addr_lock(address);
        let guard = tokio::select! {
            biased;
            _ = &mut cancel_rx => Err(cancelled_error(address)),
            g = tokio::time::timeout_at(deadline, lock.lock_owned()) => g.map_err(|_| {
                CoreError::busy(format!(
                    "the previous connection to {address} is still being closed"
                ))
            }),
        };
        let guard = match guard {
            Ok(g) => g,
            Err(e) => {
                attempt.fail();
                self.log(
                    LogDraft::central(LogDir::Info, LogOp::Connect)
                        .address(address)
                        .duration(t0.elapsed())
                        .failed(&e),
                );
                return Err(e);
            }
        };

        let steps = async {
            let target = sh.bus.adapter_target()?;
            let dev = sh
                .bus
                .device(&target.path, address)
                .ok_or_else(|| not_found_device(address))?;
            let conn = Arc::new(Conn {
                addr: address,
                path: dev.path.clone(),
                adapter: target.path.clone(),
                bus: target.conn.clone(),
                log: sh.ctx.log.clone(),
                hub: sh.hub.clone(),
                st: Mutex::new(ConnState {
                    alive: true,
                    name: dev.name.clone(),
                    paired: dev.paired,
                    ..ConnState::default()
                }),
                wake: watch::channel(0).0,
                next_sub: AtomicU64::new(1),
            });
            conn_slot = Some(conn.clone());
            // Link signals of the device reach `conn` from here on (the router receives every
            // BlueZ signal), so the snapshot below and the signals after it miss nothing.
            if !attempt.attach(&conn) {
                return Err(cancelled_error(address));
            }
            let (s0, objects) = snapshot(&conn.bus).await?;
            let already = device_props(&objects, &conn.path)
                .ok_or_else(|| not_found_device(address))
                .map(|d| props::get_bool(d, "Connected") == Some(true))?;
            Conn::note_connected(&mut conn.st.lock(), s0, already);
            let (s1, objects) = if already {
                // BlueZ already has the link (another app, or one left behind): its Connect
                // would not answer (it tries BR/EDR on a dual-mode device). Use it as it is.
                conn.st.lock().link = Link::Adopted;
                (s0, objects)
            } else {
                let reply = conn.start_connect();
                conn.wait_connect(reply, s0).await?;
                snapshot(&conn.bus).await?
            };
            let dprops =
                device_props(&objects, &conn.path).ok_or_else(|| not_found_device(address))?;
            if props::get_bool(dprops, "Connected") != Some(true) {
                return Err(CoreError::not_connected(format!(
                    "{address} disconnected before the connection was established"
                )));
            }
            {
                let mut st = conn.st.lock();
                Conn::note_connected(&mut st, s1, true);
                st.paired = props::get_bool(dprops, "Paired").unwrap_or(false);
                if let Some(n) = props::get_str(dprops, "Name").filter(|n| !n.is_empty()) {
                    st.name = Some(n.to_owned());
                }
            }
            let resolved = props::get_bool(dprops, "ServicesResolved") == Some(true);
            let (last, objects) = if discover && !resolved {
                conn.wait_resolved(s1, "during service discovery").await?;
                snapshot(&conn.bus).await?
            } else {
                (s1, objects)
            };
            let mut d = gatt::build_from_objects(&conn.path, &objects);
            if discover {
                read_user_descriptions(&conn.bus, &mut d).await;
            }
            Ok::<_, CoreError>((conn, s1, last, d))
        };
        let r = tokio::select! {
            biased;
            _ = &mut cancel_rx => Err(cancelled_error(address)),
            r = tokio::time::timeout_at(deadline, steps) => r.unwrap_or_else(|_| {
                Err(CoreError::timeout(format!(
                    "connect timed out after {} ms",
                    timeout.as_millis()
                )))
            }),
        };
        let done = LogDraft::central(LogDir::Info, LogOp::Connect)
            .address(address)
            .duration(t0.elapsed());
        let (conn, s1, last, d) = match r {
            Ok(x) => x,
            Err(e) => {
                attempt.fail();
                self.log(done.failed(&e));
                if let Some(c) = conn_slot.take() {
                    // Still holding the address lock.
                    self.release_failed(&c, "Disconnect after a failed connect")
                        .await;
                }
                return Err(e);
            }
        };
        let summary = discover.then(|| d.summary());
        {
            let mut st = conn.st.lock();
            st.mtu = d.mtu;
            if let Some((at, m)) = st.mtu_seen
                && at > last
            {
                st.mtu = Some(m);
            }
            if discover {
                st.services = Some(d.services.clone());
                st.map = d.map.clone();
            }
        }
        let info = match attempt.commit(&conn, s1) {
            Ok(info) => info,
            Err(e) => {
                attempt.fail();
                conn.kill();
                self.log(done.failed(&e));
                self.release_failed(&conn, "Disconnect after a cancelled connect")
                    .await;
                drop(guard);
                return Err(e);
            }
        };
        drop(guard);
        let mut msg = String::from("connected");
        if let Some(m) = info.mtu {
            msg.push_str(&format!(", MTU {m}"));
        }
        if let Some(s) = summary {
            msg.push_str(&format!(", {s}"));
        }
        self.log(done.message(msg));
        Ok(info)
    }

    /// After a failed / cancelled connect: `Device1.Disconnect` only a link we opened (or our
    /// own attempt still in progress), otherwise say that the link was kept.
    async fn release_failed(&self, c: &Conn, what: &str) {
        match c.release() {
            Release::Disconnect => {
                // BlueZ keeps connecting (or stays connected) otherwise.
                if let Err(e) = c.bluez_disconnect().await {
                    tracing::warn!(error = %e, address = %c.addr, "{what}");
                }
            }
            Release::Keep if c.link_up() => self.log(
                LogDraft::central(LogDir::Info, LogOp::Connect)
                    .address(c.addr)
                    .message(link_kept(c.addr)),
            ),
            Release::Keep | Release::Nothing => {}
        }
    }

    pub(crate) async fn disconnect(&self, address: BtAddr) -> CoreResult<()> {
        let sh = &*self.sh;
        self.log(LogDraft::central(LogDir::Tx, LogOp::Disconnect).address(address));
        let t0 = Instant::now();
        let done = |d: Duration| {
            LogDraft::central(LogDir::Info, LogOp::Disconnect)
                .address(address)
                .duration(d)
        };
        let lock = sh.addr_lock(address);
        enum Taken {
            Pending(Pending),
            Connected(Arc<Conn>, Release, Option<tokio::sync::OwnedMutexGuard<()>>),
            None,
        }
        let taken = {
            let mut t = sh.table.lock();
            match t.remove(&address) {
                Some(Entry::Pending(p)) => {
                    let (name, paired) = p.conn.as_ref().map_or((None, false), |c| {
                        let st = c.st.lock();
                        (st.name.clone(), st.paired)
                    });
                    sh.emit(disconnected_info(address, name, paired));
                    Taken::Pending(p)
                }
                Some(Entry::Connected(c)) => {
                    let info = c.disconnected_info();
                    c.kill();
                    let release = c.release();
                    sh.emit(info);
                    // Taken with the removal: a new connect to the address waits for our
                    // Disconnect below.
                    let guard = (release == Release::Disconnect)
                        .then(|| lock.clone().try_lock_owned().ok())
                        .flatten();
                    Taken::Connected(c, release, guard)
                }
                None => Taken::None,
            }
        };
        match taken {
            Taken::Pending(mut p) => {
                if let Some(tx) = p.cancel.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = p.finished.take() {
                    let _ = tokio::time::timeout(CANCEL_WAIT, rx).await;
                }
                self.log(done(t0.elapsed()).message("connect cancelled"));
                Ok(())
            }
            Taken::Connected(c, Release::Disconnect, guard) => {
                let _guard = match guard {
                    Some(g) => g,
                    None => lock.lock_owned().await,
                };
                let msg = match c.bluez_disconnect().await {
                    Ok(()) => "disconnected".to_owned(),
                    Err(e) => {
                        tracing::warn!(error = %e, %address, "BlueZ Disconnect failed");
                        format!("disconnected; BlueZ Disconnect failed: {e}")
                    }
                };
                self.log(done(t0.elapsed()).message(msg));
                Ok(())
            }
            Taken::Connected(c, Release::Keep, _) => {
                // Device1.Disconnect would drop the link for every client on the host.
                self.log(done(t0.elapsed()).message(link_kept(c.addr)));
                Ok(())
            }
            Taken::Connected(_, Release::Nothing, _) => {
                self.log(done(t0.elapsed()).message("disconnected"));
                Ok(())
            }
            Taken::None => {
                let e = CoreError::not_connected(format!("{address} is not connected"));
                self.log(done(t0.elapsed()).failed(&e));
                Err(e)
            }
        }
    }

    pub(crate) fn connections(&self) -> Vec<ConnectionInfo> {
        self.sh
            .table
            .lock()
            .values()
            .filter_map(|e| match e {
                Entry::Connected(c) => Some(c.info()),
                Entry::Pending(_) => None,
            })
            .collect()
    }

    // ───────────────────────────── discovery ─────────────────────────────

    pub(crate) async fn discover(
        &self,
        address: BtAddr,
        cached: bool,
    ) -> CoreResult<Vec<GattService>> {
        let sh = &*self.sh;
        self.log(
            LogDraft::central(LogDir::Tx, LogOp::Discover)
                .address(address)
                .message(if cached { "cached" } else { "uncached" }),
        );
        let t0 = Instant::now();
        let r = async {
            let conn = sh.get(address)?;
            if !cached {
                self.log(
                    LogDraft::central(LogDir::Info, LogOp::Discover)
                        .address(address)
                        .message(
                            "uncached discovery cannot be forced on Linux: BlueZ discovers the \
                             services itself on every connection; returning BlueZ' result",
                        ),
                );
            }
            let d = tokio::time::timeout(DISCOVERY_TIMEOUT, async {
                let (s, objects) = snapshot(&conn.bus).await?;
                let resolved = device_props(&objects, &conn.path)
                    .and_then(|p| props::get_bool(p, "ServicesResolved"))
                    == Some(true);
                let objects = if resolved {
                    objects
                } else {
                    conn.wait_resolved(s, "during discovery").await?;
                    snapshot(&conn.bus).await?.1
                };
                let mut d = gatt::build_from_objects(&conn.path, &objects);
                read_user_descriptions(&conn.bus, &mut d).await;
                Ok::<_, CoreError>(d)
            })
            .await
            .unwrap_or_else(|_| {
                Err(CoreError::timeout(format!(
                    "discovery timed out after {} ms",
                    DISCOVERY_TIMEOUT.as_millis()
                )))
            })?;
            let summary = d.summary();
            let services = d.services.clone();
            let t = sh.table.lock();
            if !matches!(t.get(&address), Some(Entry::Connected(c)) if Arc::ptr_eq(c, &conn)) {
                return Err(CoreError::not_connected(format!(
                    "{address} disconnected during discovery"
                )));
            }
            {
                let mut st = conn.st.lock();
                st.services = Some(d.services);
                st.map = d.map;
            }
            sh.emit(conn.info());
            Ok((services, summary))
        }
        .await;
        let done = LogDraft::central(LogDir::Info, LogOp::Discover)
            .address(address)
            .duration(t0.elapsed());
        match r {
            Ok((services, summary)) => {
                self.log(done.message(summary));
                Ok(services)
            }
            Err(e) => {
                self.log(done.failed(&e));
                Err(e)
            }
        }
    }

    // ───────────────────────────── characteristics ─────────────────────────────

    fn lookup_char(&self, address: BtAddr, handle: u16) -> (CoreResult<CharLookup>, Target) {
        let r = self.sh.get(address).and_then(|c| {
            let slot = c.st.lock().map.char(handle).cloned();
            slot.map(|s| (c, s))
        });
        let target = match &r {
            Ok((_, s)) => Target::of_char(s, handle),
            Err(_) => Target::handle(handle),
        };
        (r, target)
    }

    pub(crate) async fn read(&self, address: BtAddr, handle: u16) -> CoreResult<Vec<u8>> {
        let (lookup, target) = self.lookup_char(address, handle);
        self.log(target.draft(LogDir::Tx, LogOp::Read, address));
        let t0 = Instant::now();
        let r = match lookup {
            Ok((conn, slot)) => read_char(&conn, handle, &slot).await,
            Err(e) => Err(e),
        };
        let d = target
            .draft(LogDir::Rx, LogOp::Read, address)
            .duration(t0.elapsed());
        self.log(match &r {
            Ok(v) => d.value_bytes(v),
            Err(e) => d.failed(e),
        });
        r
    }

    pub(crate) async fn write(
        &self,
        address: BtAddr,
        handle: u16,
        value: &[u8],
        with_response: bool,
    ) -> CoreResult<()> {
        let op = if with_response {
            LogOp::Write
        } else {
            LogOp::WriteNoRsp
        };
        let (lookup, target) = self.lookup_char(address, handle);
        self.log(target.draft(LogDir::Tx, op, address).value_bytes(value));
        let t0 = Instant::now();
        let r = match lookup {
            Ok((conn, slot)) => {
                let what = if with_response {
                    "write"
                } else {
                    "write without response"
                };
                let mut opts = empty_options();
                opts.insert(
                    "type",
                    Variant::from(if with_response { "request" } else { "command" }),
                );
                call(
                    &conn.bus,
                    (&slot.path, GATT_CHAR_IFACE),
                    "WriteValue",
                    &(value, opts),
                    GATT_OP_TIMEOUT,
                    what,
                    |e| gatt::gatt_error_zbus(e, what),
                )
                .await
                .map(|_| ())
            }
            Err(e) => Err(e),
        };
        self.log(
            target
                .draft(LogDir::Info, op, address)
                .duration(t0.elapsed())
                .result(&r),
        );
        r
    }

    pub(crate) async fn subscribe(
        &self,
        address: BtAddr,
        handle: u16,
        mode: SubscribeMode,
    ) -> CoreResult<()> {
        let (lookup, target) = self.lookup_char(address, handle);
        self.log(
            target
                .draft(LogDir::Tx, LogOp::Subscribe, address)
                .message(mode_name(mode)),
        );
        let t0 = Instant::now();
        let r = match lookup {
            Ok((conn, slot)) => self.subscribe_steps(&conn, handle, &slot, mode).await,
            Err(e) => Err(e),
        };
        self.log(
            target
                .draft(LogDir::Info, LogOp::Subscribe, address)
                .message(mode_name(mode))
                .duration(t0.elapsed())
                .result(&r),
        );
        r
    }

    async fn subscribe_steps(
        &self,
        conn: &Arc<Conn>,
        handle: u16,
        slot: &CharSlot,
        mode: SubscribeMode,
    ) -> CoreResult<()> {
        subscribe_check(slot.properties, handle, mode)?;
        if mode == SubscribeMode::None {
            let sub = conn.st.lock().subs.remove(&handle);
            let started = match &sub {
                Some(Sub {
                    kind: SubKind::Started { path, .. },
                    ..
                }) => Some(path.clone()),
                _ => None,
            };
            // Dropping an acquired subscription closes its socket: BlueZ unsubscribes.
            drop(sub);
            return match started {
                None => Ok(()),
                Some(path) => call(
                    &conn.bus,
                    (&path, GATT_CHAR_IFACE),
                    "StopNotify",
                    &(),
                    GATT_OP_TIMEOUT,
                    "unsubscribe",
                    |e| gatt::gatt_error_zbus(e, "unsubscribe"),
                )
                .await
                .map(|_| ()),
            };
        }
        if conn.st.lock().subs.contains_key(&handle) {
            return Ok(());
        }
        let indication = mode == SubscribeMode::Indicate;
        let id = conn.next_sub.fetch_add(1, Ordering::Relaxed);
        let ctx = NotifyCtx::new(&conn.log, &conn.hub, conn.addr, handle, slot, indication);
        match notify::acquire(&conn.bus, &slot.path, GATT_OP_TIMEOUT).await {
            Ok((fd, mtu)) => {
                let task = notify::spawn_reader(fd, ctx, {
                    let weak = Arc::downgrade(conn);
                    move || {
                        if let Some(c) = weak.upgrade() {
                            let mut st = c.st.lock();
                            if st.subs.get(&handle).is_some_and(|s| s.id == id) {
                                st.subs.remove(&handle);
                            }
                        }
                    }
                });
                let mut st = conn.st.lock();
                if !st.alive {
                    task.abort();
                    return Err(CoreError::not_connected("subscribe: device unreachable"));
                }
                st.subs.insert(
                    handle,
                    Sub {
                        id,
                        indication,
                        kind: SubKind::Acquired(task),
                    },
                );
                let need_mtu = st.mtu.is_none() && mtu > 0;
                drop(st);
                if need_mtu {
                    let t = self.sh.table.lock();
                    let l = self.sh.mtu_locked(&t, conn, mtu);
                    drop(t);
                    if let Some(l) = l {
                        self.log(l);
                    }
                }
                Ok(())
            }
            Err(notify::AcquireError::Fallback(why)) => {
                tracing::info!(%why, "AcquireNotify not usable; using StartNotify");
                // Registered first, so values sent right after the CCCD write are not lost.
                conn.st.lock().subs.insert(
                    handle,
                    Sub {
                        id,
                        indication,
                        kind: SubKind::Started {
                            path: slot.path.clone(),
                            filter: EchoFilter::default(),
                        },
                    },
                );
                let r = call(
                    &conn.bus,
                    (&slot.path, GATT_CHAR_IFACE),
                    "StartNotify",
                    &(),
                    GATT_OP_TIMEOUT,
                    "subscribe",
                    |e| gatt::gatt_error_zbus(e, "subscribe"),
                )
                .await;
                if let Err(e) = r {
                    let mut st = conn.st.lock();
                    if st.subs.get(&handle).is_some_and(|s| s.id == id) {
                        st.subs.remove(&handle);
                    }
                    return Err(e);
                }
                Ok(())
            }
            Err(notify::AcquireError::Failed(e)) => Err(e),
        }
    }

    // ───────────────────────────── descriptors ─────────────────────────────

    fn lookup_desc(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
    ) -> (CoreResult<(Arc<Conn>, DescSlot)>, Target) {
        let r = self.sh.get(address).and_then(|c| {
            let found = {
                let st = c.st.lock();
                st.map
                    .desc(char_handle, desc_handle)
                    .map(|(ch, d)| (ch.clone(), d.clone()))
            };
            found.map(|(ch, d)| (c, ch, d))
        });
        match r {
            Ok((c, ch, d)) => (
                Ok((c, d)),
                Target {
                    service: Some(ch.service_uuid),
                    char_uuid: Some(ch.char_uuid),
                    handle: Some(desc_handle),
                },
            ),
            Err(e) => (Err(e), Target::handle(desc_handle)),
        }
    }

    pub(crate) async fn read_descriptor(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
    ) -> CoreResult<Vec<u8>> {
        let (lookup, target) = self.lookup_desc(address, char_handle, desc_handle);
        let name = lookup
            .as_ref()
            .ok()
            .map(|(_, d)| format!("descriptor {}", d.desc_uuid));
        let with_name = |d: LogDraft| match &name {
            Some(n) => d.message(n.clone()),
            None => d,
        };
        self.log(with_name(target.draft(
            LogDir::Tx,
            LogOp::DescRead,
            address,
        )));
        let t0 = Instant::now();
        let r = match lookup {
            Ok((conn, d)) => read_value(
                &conn.bus,
                &d.path,
                GATT_DESC_IFACE,
                "descriptor read",
                GATT_OP_TIMEOUT,
            )
            .await
            .map(|(_, v)| v),
            Err(e) => Err(e),
        };
        let d =
            with_name(target.draft(LogDir::Rx, LogOp::DescRead, address)).duration(t0.elapsed());
        self.log(match &r {
            Ok(v) => d.value_bytes(v),
            Err(e) => d.failed(e),
        });
        r
    }

    pub(crate) async fn write_descriptor(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
        value: &[u8],
    ) -> CoreResult<()> {
        let (lookup, target) = self.lookup_desc(address, char_handle, desc_handle);
        let name = lookup
            .as_ref()
            .ok()
            .map(|(_, d)| format!("descriptor {}", d.desc_uuid));
        let with_name = |d: LogDraft| match &name {
            Some(n) => d.message(n.clone()),
            None => d,
        };
        self.log(with_name(target.draft(LogDir::Tx, LogOp::DescWrite, address)).value_bytes(value));
        let t0 = Instant::now();
        let r = match lookup {
            Ok((_, d)) if d.short == Some(UUID_CCCD) => Err(cccd_write_error()),
            Ok((conn, d)) => call(
                &conn.bus,
                (&d.path, GATT_DESC_IFACE),
                "WriteValue",
                &(value, empty_options()),
                GATT_OP_TIMEOUT,
                "descriptor write",
                |e| gatt::gatt_error_zbus(e, "descriptor write"),
            )
            .await
            .map(|_| ()),
            Err(e) => Err(e),
        };
        let d =
            with_name(target.draft(LogDir::Info, LogOp::DescWrite, address)).duration(t0.elapsed());
        self.log(d.result(&r));
        r
    }

    // ───────────────────────────── pairing ─────────────────────────────

    /// The device object for `address` on the chosen adapter, and its connection if any.
    fn device_for(
        &self,
        address: BtAddr,
    ) -> CoreResult<(
        super::bus::Target,
        super::bus::DeviceView,
        Option<Arc<Conn>>,
    )> {
        let conn = self.sh.get(address).ok();
        let target = self.sh.bus.adapter_target()?;
        let dev = self
            .sh
            .bus
            .device(&target.path, address)
            .ok_or_else(|| not_found_device(address))?;
        Ok((target, dev, conn))
    }

    pub(crate) async fn pair(&self, address: BtAddr, pin: Option<String>) -> CoreResult<()> {
        // The PIN itself is never logged.
        self.log(
            LogDraft::central(LogDir::Tx, LogOp::Pair)
                .address(address)
                .message(if pin.is_some() {
                    "pair (with PIN)"
                } else {
                    "pair"
                }),
        );
        let t0 = Instant::now();
        let r = async {
            let (target, dev, conn) = self.device_for(address)?;
            if dev.paired {
                return Ok(("already paired", conn));
            }
            let _one = self.sh.pair_lock.lock().await;
            self.sh
                .agent
                .pair_begin(
                    &target.conn,
                    PairContext {
                        device_path: dev.path.clone(),
                        pin,
                    },
                    address,
                )
                .await?;
            let end = PairEnd::new(self.sh.agent.clone());
            let r = tokio::time::timeout(
                PAIR_TIMEOUT,
                target.conn.call_method(
                    Some(BLUEZ),
                    dev.path.as_str(),
                    Some(DEVICE_IFACE),
                    "Pair",
                    &(),
                ),
            )
            .await;
            let flags = end.finish().await;
            let status = match r {
                Ok(Ok(_)) => pairing_result(None, flags)?,
                Ok(Err(zbus::Error::MethodError(name, desc, _))) => {
                    pairing_result(Some((name.as_str(), desc.as_deref())), flags)?
                }
                Ok(Err(e)) => return Err(error_map::from_zbus(&e, "pairing failed")),
                Err(_) => {
                    // BlueZ keeps waiting for the device otherwise.
                    if let Err(e) = call(
                        &target.conn,
                        (&dev.path, DEVICE_IFACE),
                        "CancelPairing",
                        &(),
                        CALL_TIMEOUT,
                        "CancelPairing",
                        |e| error_map::from_zbus(e, "CancelPairing"),
                    )
                    .await
                    {
                        tracing::debug!(error = %e, "CancelPairing failed");
                    }
                    return Err(CoreError::timeout(format!(
                        "pairing timed out after {} ms",
                        PAIR_TIMEOUT.as_millis()
                    )));
                }
            };
            Ok((status, conn))
        }
        .await;
        let done = LogDraft::central(LogDir::Info, LogOp::Pair)
            .address(address)
            .duration(t0.elapsed());
        match r {
            Ok((status, conn)) => {
                self.sh.set_paired(conn, true);
                self.log(done.message(status));
                Ok(())
            }
            Err(e) => {
                self.log(done.failed(&e));
                Err(e)
            }
        }
    }

    pub(crate) async fn unpair(&self, address: BtAddr) -> CoreResult<()> {
        self.log(
            LogDraft::central(LogDir::Tx, LogOp::Pair)
                .address(address)
                .message("unpair"),
        );
        let t0 = Instant::now();
        let r = async {
            let (target, dev, conn) = self.device_for(address)?;
            if !dev.paired {
                return Ok(("already unpaired", conn, None));
            }
            if let Some(c) = &conn {
                c.st.lock().unpairing = true;
            }
            let path = zbus::ObjectPath::try_from(dev.path.as_str())
                .map_err(|e| CoreError::internal(format!("device path: {e}")))?;
            let r = call(
                &target.conn,
                (&target.path, ADAPTER_IFACE),
                "RemoveDevice",
                &(&path,),
                CALL_TIMEOUT,
                "unpairing",
                |e| error_map::from_zbus(e, "unpairing failed"),
            )
            .await;
            if let Err(e) = r {
                if let Some(c) = &conn {
                    c.st.lock().unpairing = false;
                }
                return Err(e);
            }
            Ok(("unpaired", conn, Some(target.path)))
        }
        .await;
        let done = LogDraft::central(LogDir::Info, LogOp::Pair)
            .address(address)
            .duration(t0.elapsed());
        match r {
            Ok((status, conn, removed)) => {
                self.sh.set_paired(conn, false);
                self.log(done.message(status));
                if let Some(adapter_path) = removed {
                    self.log(
                        LogDraft::central(LogDir::Info, LogOp::Pair)
                            .address(address)
                            .message(format!(
                                "BlueZ removed the device object of {address} on {}: scan again \
                                 before connecting to it",
                                adapter::adapter_name(&adapter_path)
                            )),
                    );
                }
                Ok(())
            }
            Err(e) => {
                self.log(done.failed(&e));
                Err(e)
            }
        }
    }

    // ───────────────────────────── lifecycle ─────────────────────────────

    /// Disconnect everything we connected and cancel pending connects (app exit).
    pub(crate) async fn shutdown(&self) {
        let sh = &*self.sh;
        let (pending, closed) = {
            let mut t = sh.table.lock();
            let mut pending = Vec::new();
            let mut closed = Vec::new();
            for (addr, e) in std::mem::take(&mut *t) {
                match e {
                    Entry::Pending(mut p) => {
                        let name = p.conn.as_ref().and_then(|c| c.st.lock().name.clone());
                        sh.emit(disconnected_info(addr, name, false));
                        if let Some(tx) = p.cancel.take() {
                            let _ = tx.send(());
                        }
                        pending.extend(p.finished.take());
                    }
                    Entry::Connected(c) => {
                        let info = c.disconnected_info();
                        c.kill();
                        sh.emit(info);
                        closed.push(c);
                    }
                }
            }
            (pending, closed)
        };
        for c in closed {
            let msg = match c.release() {
                Release::Disconnect => {
                    if let Err(e) = c.bluez_disconnect().await {
                        tracing::warn!(error = %e, address = %c.addr, "Disconnect on shutdown failed");
                    }
                    "disconnected (shutdown)".to_owned()
                }
                Release::Keep => format!("closed (shutdown); {}", link_kept(c.addr)),
                Release::Nothing => "disconnected (shutdown)".to_owned(),
            };
            self.log(
                LogDraft::central(LogDir::Info, LogOp::Disconnect)
                    .address(c.addr)
                    .message(msg),
            );
        }
        let _ = tokio::time::timeout(CANCEL_WAIT, async {
            for rx in pending {
                let _ = rx.await;
            }
        })
        .await;
    }
}

impl Drop for CentralArea {
    fn drop(&mut self) {
        let entries = std::mem::take(&mut *self.sh.table.lock());
        for e in entries.into_values() {
            if let Entry::Connected(c) = e {
                c.kill();
            }
        }
    }
}

/// CCCD writes go through `central_subscribe` on BlueZ.
fn cccd_write_error() -> CoreError {
    CoreError::unsupported(
        "writing the CCCD (0x2902) directly is not supported on Linux: BlueZ manages it; use \
         subscribe (notify/indicate/none) instead",
    )
}

/// Can `mode` be requested on a characteristic with `props`? (BlueZ always subscribes to
/// notifications when a characteristic supports both.)
fn subscribe_check(props: u32, handle: u16, mode: SubscribeMode) -> CoreResult<()> {
    let notify = props & PROP_NOTIFY != 0;
    let indicate = props & PROP_INDICATE != 0;
    match mode {
        SubscribeMode::None if !notify && !indicate => Err(CoreError::invalid_argument(format!(
            "characteristic 0x{handle:04X} has no CCCD"
        ))),
        SubscribeMode::Notify if !notify => Err(CoreError::invalid_argument(format!(
            "characteristic 0x{handle:04X} does not support notify"
        ))),
        SubscribeMode::Indicate if !indicate => Err(CoreError::invalid_argument(format!(
            "characteristic 0x{handle:04X} does not support indicate"
        ))),
        SubscribeMode::Indicate if notify => Err(CoreError::unsupported(format!(
            "characteristic 0x{handle:04X} supports notify and indicate: on Linux BlueZ always \
             subscribes to notifications then; subscribe with notify"
        ))),
        _ => Ok(()),
    }
}

/// Read a characteristic; while a `StartNotify` subscription is active, BlueZ' `Value` signal
/// caused by this read is not reported as a notification ([`EchoFilter`]).
async fn read_char(conn: &Arc<Conn>, handle: u16, slot: &CharSlot) -> CoreResult<Vec<u8>> {
    let filtered = {
        let mut st = conn.st.lock();
        match st.subs.get_mut(&handle) {
            Some(Sub {
                kind: SubKind::Started { filter, .. },
                ..
            }) => {
                filter.read_started();
                true
            }
            _ => false,
        }
    };
    let r = read_value(
        &conn.bus,
        &slot.path,
        GATT_CHAR_IFACE,
        "read",
        GATT_OP_TIMEOUT,
    )
    .await;
    if filtered {
        let mut out = Vec::new();
        let ctx;
        {
            let mut st = conn.st.lock();
            match st.subs.get_mut(&handle) {
                Some(Sub {
                    kind: SubKind::Started { filter, .. },
                    indication,
                    ..
                }) => {
                    ctx = Some(NotifyCtx::new(
                        &conn.log,
                        &conn.hub,
                        conn.addr,
                        handle,
                        slot,
                        *indication,
                    ));
                    out = filter.read_done(r.as_ref().ok().map(|(at, v)| (*at, v.as_slice())));
                }
                _ => ctx = None,
            }
        }
        if let Some(ctx) = ctx {
            for (ts, v) in out {
                ctx.deliver(ts, v);
            }
        }
    }
    r.map(|(_, v)| v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ErrorCode;

    #[test]
    fn device_paths() {
        let (dev, a) =
            device_of("/org/bluez/hci1/dev_00_00_5E_00_53_08/service0001/char0002").unwrap();
        assert_eq!(dev, "/org/bluez/hci1/dev_00_00_5E_00_53_08");
        assert_eq!(a.to_string(), "00:00:5E:00:53:08");
        let (dev, _) = device_of("/org/bluez/hci1/dev_00_00_5E_00_53_08").unwrap();
        assert_eq!(dev, "/org/bluez/hci1/dev_00_00_5E_00_53_08");
        assert!(device_of("/org/bluez/hci1").is_none());
        assert!(device_of("/org/bluez/hci1/dev_zz").is_none());
        let a = BtAddr::parse("00:00:5E:00:53:08").unwrap();
        assert_eq!(
            super::super::bus::device_path("/org/bluez/hci1", a),
            "/org/bluez/hci1/dev_00_00_5E_00_53_08"
        );
    }

    #[test]
    fn subscribe_rules() {
        let both = PROP_NOTIFY | PROP_INDICATE;
        assert!(subscribe_check(PROP_NOTIFY, 3, SubscribeMode::Notify).is_ok());
        assert!(subscribe_check(PROP_INDICATE, 3, SubscribeMode::Indicate).is_ok());
        assert!(subscribe_check(both, 3, SubscribeMode::Notify).is_ok());
        assert_eq!(
            subscribe_check(both, 3, SubscribeMode::Indicate)
                .unwrap_err()
                .code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            subscribe_check(PROP_INDICATE, 3, SubscribeMode::Notify)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            subscribe_check(PROP_NOTIFY, 3, SubscribeMode::Indicate)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            subscribe_check(0, 3, SubscribeMode::None)
                .unwrap_err()
                .message,
            "characteristic 0x0003 has no CCCD"
        );
        assert!(subscribe_check(both, 3, SubscribeMode::None).is_ok());
        assert_eq!(cccd_write_error().code, ErrorCode::Unsupported);
    }

    #[test]
    fn connect_errors() {
        let a = BtAddr::parse("00:00:5E:00:53:08").unwrap();
        let e = |n: &str, d: Option<&str>| {
            connect_error(
                &zbus::Error::MethodError(
                    zbus::names::OwnedErrorName::try_from(n.to_owned()).unwrap(),
                    d.map(str::to_owned),
                    Message::method_call("/", "x").build(&()).unwrap(),
                ),
                a,
            )
        };
        let x = e(
            "org.bluez.Error.Failed",
            Some("le-connection-abort-by-local"),
        );
        assert_eq!(x.code, ErrorCode::NotConnected);
        assert!(x.message.contains("le-connection-abort-by-local"));
        assert_eq!(e("org.bluez.Error.InProgress", None).code, ErrorCode::Busy);
        assert_eq!(
            e("org.bluez.Error.NotReady", None).code,
            ErrorCode::RadioOff
        );
        assert_eq!(
            e("org.freedesktop.DBus.Error.UnknownObject", None).code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn loss_reasons() {
        let mut st = ConnState::default();
        assert_eq!(CentralShared::loss_reason(&st), LINK_LOST);
        st.since = Some(Sequence::default());
        // A reason received at (not after) the connect snapshot is history.
        st.disconnect_reason = Some((Sequence::default(), "Connection timeout".into()));
        assert_eq!(CentralShared::loss_reason(&st), LINK_LOST);
        st.unpairing = true;
        assert!(CentralShared::loss_reason(&st).contains("unpair"));
    }
}
