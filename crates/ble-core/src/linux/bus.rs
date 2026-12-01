//! System-bus connection, the mirror of BlueZ objects, and the router task.
//!
//! # Connection and tasks
//! One `zbus::Connection` to the system bus, owned by one **router task** (spawned by
//! [`super::LinuxBackend`]). The router subscribes to two match rules — every signal from
//! `org.bluez` (ObjectManager `InterfacesAdded`/`InterfacesRemoved`, `PropertiesChanged`) and
//! `NameOwnerChanged` for `org.bluez` — and keeps a mirror of the objects we care about
//! (`Adapter1`, `LEAdvertisingManager1`, `GattManager1`, `Device1`), seeded with
//! `GetManagedObjects`.
//! Command tasks (`scan_start`, ...) only read the mirror and make their own method calls on a
//! clone of the connection.
//!
//! zbus blocks the socket reader while a stream's queue is full, which would also stall method
//! replies, so the router never awaits anything but its streams: `GetManagedObjects` runs
//! concurrently with draining them, and the signals that arrive meanwhile are applied after the
//! snapshot unless they were received before the reply (`Message::recv_position`).
//!
//! # Signals → events
//! - Adapter1 / LEAdvertisingManager1 changes, adapters added/removed, bluetoothd gone or
//!   (re)started, bus connection lost → re-pick the adapter, recompute `AdapterInfo`, emit
//!   `adapter:state` when it differs from the last one.
//! - Device1 `InterfacesAdded` carrying RSSI, or `PropertiesChanged` carrying a per-advert
//!   property ([`super::adv::is_sighting`]), on the scanned adapter while a scan session is
//!   registered → `AdvReport` (built from the merged mirror entry) → the session's batcher.
//! - Scanned adapter: `Powered` false, `Discovering` false (received after our StartDiscovery
//!   reply), Adapter1 removed, bluetoothd gone, connection lost → external scan stop.
//!
//! If the bus or bluetoothd is missing the backend reports `available:false`; the router keeps
//! waiting for bluetoothd (`NameOwnerChanged`) and retries the bus connection with backoff.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures_core::Stream;
use parking_lot::Mutex;
use tokio::sync::watch;
use tokio::time::Instant;
use zbus::message::{Sequence, Type as MsgType};
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedObjectPath};

use crate::addr::BtAddr;
use crate::error::{CoreError, CoreResult};
use crate::events::{CoreEvent, EventSink};
use crate::packet_log::now_ms;
use crate::types::{AdapterInfo, AdvReport, BackendKind};

use super::adapter::{self, Candidate};
use super::adv;
use super::error_map;
use super::props::{self, IfaceMap, PropMap};
use super::scan::{ScanShared, StopAt};

pub(crate) const BLUEZ: &str = "org.bluez";
pub(crate) const ADAPTER_IFACE: &str = "org.bluez.Adapter1";
pub(crate) const DEVICE_IFACE: &str = "org.bluez.Device1";
pub(crate) const GATT_SERVICE_IFACE: &str = "org.bluez.GattService1";
pub(crate) const GATT_CHAR_IFACE: &str = "org.bluez.GattCharacteristic1";
pub(crate) const GATT_DESC_IFACE: &str = "org.bluez.GattDescriptor1";
pub(crate) const ADV_MANAGER_IFACE: &str = "org.bluez.LEAdvertisingManager1";
pub(crate) const GATT_MANAGER_IFACE: &str = "org.bluez.GattManager1";
pub(crate) const OBJECT_MANAGER_IFACE: &str = "org.freedesktop.DBus.ObjectManager";
pub(crate) const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";

/// Upper bound for one method call.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for connecting to the system bus.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a command waits for the router's first look at the bus.
const SYNC_WAIT: Duration = Duration::from_secs(5);
/// Bus reconnect backoff.
const RETRY_MIN: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(30);
/// Delay before re-reading BlueZ objects after a failed `GetManagedObjects`.
const RESYNC_RETRY: Duration = Duration::from_secs(3);
/// Queue of the BlueZ signal stream (hundreds of signals/s while scanning a busy room).
const SIGNAL_QUEUE: usize = 4096;

/// Why there is (or is not) a usable BlueZ.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Availability {
    /// The router has not finished its first look yet.
    Starting,
    /// No system bus connection (message: why).
    NoBus(String),
    /// Connected, but `org.bluez` has no owner (bluetoothd not running) or did not answer.
    NoBluez,
    /// Mirror is in sync with bluetoothd.
    Ready,
}

/// The interfaces of an adapter object we mirror.
const ADAPTER_IFACES: [&str; 3] = [ADAPTER_IFACE, ADV_MANAGER_IFACE, GATT_MANAGER_IFACE];

/// The objects we mirror. Only the interfaces we read are kept.
#[derive(Default)]
struct Mirror {
    /// Adapter path → `Adapter1` / `LEAdvertisingManager1` / `GattManager1` properties.
    adapters: HashMap<String, IfaceMap>,
    /// Device path → `Device1` properties.
    devices: HashMap<String, PropMap>,
}

impl Mirror {
    fn from_objects(objects: HashMap<OwnedObjectPath, IfaceMap>) -> Self {
        let mut m = Self::default();
        for (path, ifaces) in objects {
            m.add(path.as_str(), ifaces);
        }
        m
    }

    fn add(&mut self, path: &str, mut ifaces: IfaceMap) {
        if let Some(dev) = ifaces.remove(DEVICE_IFACE) {
            self.devices.insert(path.to_owned(), dev);
        }
        for iface in ADAPTER_IFACES {
            if let Some(p) = ifaces.remove(iface) {
                self.adapters
                    .entry(path.to_owned())
                    .or_default()
                    .insert(iface.to_owned(), p);
            }
        }
    }

    fn adapter_props(&self, path: &str) -> Option<&PropMap> {
        self.adapters.get(path).and_then(|i| i.get(ADAPTER_IFACE))
    }

    fn candidates(&self) -> Vec<Candidate<'_>> {
        self.adapters
            .iter()
            .filter_map(|(path, ifaces)| {
                let a = ifaces.get(ADAPTER_IFACE)?;
                Some(Candidate {
                    path,
                    powered: props::get_bool(a, "Powered").unwrap_or(false),
                })
            })
            .collect()
    }
}

/// Device object of the given adapter? (`/org/bluez/hci0/dev_AA_BB_..`, not its GATT children.)
fn is_device_of(path: &str, adapter_path: &str) -> bool {
    path.strip_prefix(adapter_path)
        .and_then(|rest| rest.strip_prefix("/dev_"))
        .is_some_and(|rest| !rest.contains('/'))
}

struct State {
    avail: Availability,
    conn: Option<Connection>,
    mirror: Mirror,
    /// Adapter in use (object path).
    selected: Option<String>,
    /// The last adapter chosen, kept while it is gone (bluetoothd restart, adapter unplugged)
    /// so that it is chosen again when it comes back, even unpowered.
    remembered: Option<String>,
    /// Last computed adapter snapshot (starts as "unavailable"; every change is emitted).
    last_info: AdapterInfo,
    /// Registered scan session (reports and external stops go there).
    scan: Option<Arc<ScanShared>>,
}

/// What a command requires of the chosen adapter (see [`Bus::target_for`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Need {
    /// LE central (scan, connect, pair).
    Central,
    /// GATT server + connectable advertising (`AdapterInfo.peripheral_supported`).
    Peripheral,
    /// `LEAdvertisingManager1` only (beacon).
    Advertising,
}

/// What the adapter's `LEAdvertisingManager1` lets us choose.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AdvCaps {
    /// `MinInterval`/`MaxInterval`/`TxPower` are honoured. BlueZ parses them only with
    /// `Experimental` before 5.77 and ignores them otherwise; `SupportedFeatures` is exported
    /// under exactly the same condition, so its presence is the test.
    pub interval: bool,
}

impl AdvCaps {
    fn from_manager(m: Option<&PropMap>) -> Self {
        Self {
            interval: m.is_some_and(|m| m.contains_key("SupportedFeatures")),
        }
    }
}

/// What a command needs to talk to the chosen adapter.
pub(crate) struct Target {
    pub conn: Connection,
    pub path: String,
}

/// Shared between the router task and the command tasks.
pub(crate) struct Bus {
    events: Arc<dyn EventSink>,
    /// `BLEWORKER_ADAPTER` as an object path.
    wanted: Option<String>,
    state: Mutex<State>,
    /// Becomes true after the router's first attempt to read the bus (success or not).
    synced: watch::Sender<bool>,
    /// Receive connection-related signals ([`LinkSignal`]): the central, peripheral and beacon
    /// areas.
    link: Mutex<Vec<Weak<dyn LinkObserver>>>,
    /// Bumped whenever everything we registered with bluetoothd is gone (bluetoothd stopped or
    /// restarted, bus connection lost): registrations made under an older value are void.
    generation: AtomicU64,
}

/// A device as the mirror knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceView {
    pub path: String,
    pub name: Option<String>,
    pub paired: bool,
    pub connected: bool,
}

/// Connection-related BlueZ signals, forwarded by the router (in receive order, from the
/// router task, outside the state lock) to the [`LinkObserver`]. `at` is the receive position,
/// to tell signals that predate a method reply from those that follow it.
#[derive(Debug, Clone)]
pub(crate) enum LinkSignal {
    /// `Device1` properties changed (only when one of [`LINK_DEVICE_PROPS`] changed).
    Device {
        path: String,
        changed: PropMap,
        at: Sequence,
    },
    /// `Device1.Disconnected(reason, message)` (BlueZ 5.83+), sent just before `Connected`
    /// turns false.
    Disconnected {
        path: String,
        reason: String,
        message: String,
        at: Sequence,
    },
    /// The `Device1` object was removed.
    DeviceRemoved { path: String },
    /// `GattCharacteristic1` properties (changed, or initial ones from `InterfacesAdded`):
    /// `Value` (notifications in the StartNotify fallback) and `MTU`.
    Char {
        path: String,
        props: PropMap,
        /// True for `InterfacesAdded` (initial values, never a notification).
        added: bool,
        at: Sequence,
    },
    /// Every connection on `adapter` (all adapters if `None`) is gone: adapter removed,
    /// bluetoothd stopped, bus connection lost.
    AdapterGone {
        adapter: Option<String>,
        reason: String,
    },
}

/// Device1 properties whose changes matter to connections.
const LINK_DEVICE_PROPS: [&str; 4] = ["Connected", "ServicesResolved", "Paired", "Bonded"];

/// Receiver of [`LinkSignal`]s. Called on the router task: must not block or await (take
/// short locks, enqueue, log, emit — like the scan batcher).
pub(crate) trait LinkObserver: Send + Sync {
    fn on_link(&self, signal: LinkSignal);
}

/// Outputs computed under the state lock, performed after releasing it.
#[derive(Default)]
struct Effects {
    reports: Vec<AdvReport>,
    stop: Option<(StopAt, CoreError)>,
    adapter_state: Option<AdapterInfo>,
    scan: Option<Arc<ScanShared>>,
    link: Vec<LinkSignal>,
}

/// A decoded BlueZ signal.
#[derive(Debug)]
enum Signal {
    Added {
        path: String,
        ifaces: IfaceMap,
    },
    Removed {
        path: String,
        ifaces: Vec<String>,
    },
    Changed {
        path: String,
        iface: String,
        changed: PropMap,
        invalidated: Vec<String>,
    },
    /// `Device1.Disconnected(reason, message)`.
    DeviceDisconnected {
        path: String,
        reason: String,
        message: String,
    },
}

fn decode_signal(msg: &Message) -> Option<Signal> {
    if msg.message_type() != MsgType::Signal {
        return None;
    }
    let hdr = msg.header();
    let path = hdr.path()?.as_str().to_owned();
    let iface = hdr.interface()?.as_str();
    let member = hdr.member()?.as_str();
    let body = msg.body();
    let r = match (iface, member) {
        (OBJECT_MANAGER_IFACE, "InterfacesAdded") => body
            .deserialize::<(OwnedObjectPath, IfaceMap)>()
            .map(|(p, ifaces)| Signal::Added {
                path: p.as_str().to_owned(),
                ifaces,
            }),
        (OBJECT_MANAGER_IFACE, "InterfacesRemoved") => body
            .deserialize::<(OwnedObjectPath, Vec<String>)>()
            .map(|(p, ifaces)| Signal::Removed {
                path: p.as_str().to_owned(),
                ifaces,
            }),
        (PROPERTIES_IFACE, "PropertiesChanged") => body
            .deserialize::<(String, PropMap, Vec<String>)>()
            .map(|(iface, changed, invalidated)| Signal::Changed {
                path,
                iface,
                changed,
                invalidated,
            }),
        (DEVICE_IFACE, "Disconnected") => {
            body.deserialize::<(String, String)>()
                .map(|(reason, message)| Signal::DeviceDisconnected {
                    path,
                    reason,
                    message,
                })
        }
        _ => return None,
    };
    match r {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::debug!(error = %e, member, "undecodable BlueZ signal");
            None
        }
    }
}

/// `NameOwnerChanged(name, old, new)` → `Some(true)` if `org.bluez` has a (new) owner.
fn decode_owner_change(msg: &Message) -> Option<bool> {
    let (name, _old, new) = msg.body().deserialize::<(String, String, String)>().ok()?;
    (name == BLUEZ).then_some(!new.is_empty())
}

type Streams = (Pin<Box<MessageStream>>, Pin<Box<MessageStream>>);

async fn next(s: &mut Pin<Box<MessageStream>>) -> Option<zbus::Result<Message>> {
    std::future::poll_fn(|cx| s.as_mut().poll_next(cx)).await
}

async fn connect() -> CoreResult<(Connection, Streams)> {
    let conn = match tokio::time::timeout(CONNECT_TIMEOUT, Connection::system()).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => return Err(error_map::from_zbus(&e, "connecting to the system bus")),
        Err(_) => {
            return Err(CoreError::timeout("connecting to the system bus timed out"));
        }
    };
    let rule = |r: zbus::Result<MatchRule<'static>>| {
        r.map_err(|e| CoreError::internal(format!("match rule: {e}")))
    };
    let bluez_rule = rule(
        MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender(BLUEZ)
            .build(),
    )?;
    let owner_rule = rule(
        MatchRule::builder()
            .msg_type(MsgType::Signal)
            .sender(DBUS_NAME)
            .interface(DBUS_NAME)
            .member("NameOwnerChanged")
            .add_arg(BLUEZ)
            .build(),
    )?;
    let sub = |e: zbus::Error| error_map::from_zbus(&e, "subscribing to BlueZ signals");
    let bluez = MessageStream::for_match_rule(bluez_rule, &conn, NonZeroUsize::new(SIGNAL_QUEUE))
        .await
        .map_err(sub)?;
    let owner = MessageStream::for_match_rule(owner_rule, &conn, NonZeroUsize::new(16))
        .await
        .map_err(sub)?;
    Ok((conn, (Box::pin(bluez), Box::pin(owner))))
}

/// `GetManagedObjects` result: `None` if bluetoothd is not running, else the reply's receive
/// position and the objects.
type Fetched = CoreResult<Option<(Sequence, HashMap<OwnedObjectPath, IfaceMap>)>>;

async fn fetch_objects(conn: &Connection) -> Fetched {
    let call = async {
        // Ask the bus first so that we never auto-start bluetoothd by calling it.
        let has_owner: bool = conn
            .call_method(
                Some(DBUS_NAME),
                DBUS_PATH,
                Some(DBUS_NAME),
                "NameHasOwner",
                &(BLUEZ,),
            )
            .await
            .and_then(|m| m.body().deserialize())
            .map_err(|e| error_map::from_zbus(&e, "NameHasOwner"))?;
        if !has_owner {
            return Ok(None);
        }
        let reply = conn
            .call_method(
                Some(BLUEZ),
                "/",
                Some(OBJECT_MANAGER_IFACE),
                "GetManagedObjects",
                &(),
            )
            .await
            .map_err(|e| error_map::from_zbus(&e, "GetManagedObjects"))?;
        let objects: HashMap<OwnedObjectPath, IfaceMap> = reply
            .body()
            .deserialize()
            .map_err(|e| error_map::from_zbus(&e, "GetManagedObjects reply"))?;
        Ok(Some((reply.recv_position(), objects)))
    };
    match tokio::time::timeout(CALL_TIMEOUT, call).await {
        Ok(r) => r,
        Err(_) => Err(CoreError::timeout("reading BlueZ objects timed out")),
    }
}

/// [`fetch_objects`] while draining both streams (zbus stalls the connection if they fill up).
/// `None` if the connection was lost meanwhile.
async fn fetch_draining(
    conn: &Connection,
    bluez: &mut Pin<Box<MessageStream>>,
    owner: &mut Pin<Box<MessageStream>>,
) -> Option<(Fetched, Vec<Held>)> {
    let fut = fetch_objects(conn);
    tokio::pin!(fut);
    let mut held = Vec::new();
    loop {
        tokio::select! {
            r = &mut fut => return Some((r, held)),
            m = next(bluez) => match m {
                Some(Ok(m)) => held.push(Held::Bluez(m)),
                Some(Err(e)) => tracing::debug!(error = %e, "signal stream error"),
                None => return None,
            },
            m = next(owner) => match m {
                Some(Ok(m)) => held.push(Held::Owner(m)),
                Some(Err(e)) => tracing::debug!(error = %e, "owner stream error"),
                None => return None,
            },
        }
    }
}

/// A message held while a resync was in flight.
enum Held {
    Bluez(Message),
    Owner(Message),
}

/// How a serve loop ended.
enum Ended {
    ConnectionLost,
}

impl Bus {
    pub(crate) fn new(events: Arc<dyn EventSink>, wanted: Option<String>) -> Self {
        let (synced, _) = watch::channel(false);
        Self {
            events,
            wanted,
            state: Mutex::new(State {
                avail: Availability::Starting,
                conn: None,
                mirror: Mirror::default(),
                selected: None,
                remembered: None,
                last_info: AdapterInfo::unavailable_for(BackendKind::Bluez),
                scan: None,
            }),
            synced,
            link: Mutex::new(Vec::new()),
            generation: AtomicU64::new(0),
        }
    }

    /// Add a receiver of [`LinkSignal`]s.
    pub(crate) fn add_link_observer(&self, observer: Weak<dyn LinkObserver>) {
        self.link.lock().push(observer);
    }

    /// Bumped whenever everything we registered with bluetoothd is gone (see the field).
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    // ───────────── command side ─────────────

    /// Wait (bounded) for the router's first look at the bus.
    pub(crate) async fn wait_synced(&self) {
        let mut rx = self.synced.subscribe();
        if tokio::time::timeout(SYNC_WAIT, rx.wait_for(|v| *v))
            .await
            .is_err()
        {
            tracing::warn!("BlueZ state not known yet after {SYNC_WAIT:?}");
        }
    }

    /// Current adapter snapshot.
    pub(crate) fn adapter_info(&self) -> AdapterInfo {
        self.state.lock().last_info.clone()
    }

    /// The chosen adapter, ready for scanning, or the contract error why not.
    pub(crate) fn scan_target(&self) -> CoreResult<Target> {
        self.adapter_target()
    }

    /// The chosen adapter, available and powered (scan, connect, pair), or the contract error
    /// why not.
    pub(crate) fn adapter_target(&self) -> CoreResult<Target> {
        self.target_for(Need::Central).map(|(t, _)| t)
    }

    /// The chosen adapter for the GATT server: available, LE, peripheral role (GattManager1 +
    /// LEAdvertisingManager1), powered — checked in the order of `win/peripheral.rs`.
    pub(crate) fn peripheral_target(&self) -> CoreResult<(Target, AdvCaps)> {
        self.target_for(Need::Peripheral)
    }

    /// The chosen adapter for a beacon: available, powered, with an advertising manager.
    pub(crate) fn advertising_target(&self) -> CoreResult<(Target, AdvCaps)> {
        self.target_for(Need::Advertising)
    }

    fn target_for(&self, need: Need) -> CoreResult<(Target, AdvCaps)> {
        let st = self.state.lock();
        match &st.avail {
            Availability::Ready => {}
            Availability::Starting => {
                return Err(CoreError::adapter_unavailable(
                    "the Bluetooth service (BlueZ) did not answer yet",
                ));
            }
            Availability::NoBus(why) => {
                return Err(CoreError::adapter_unavailable(format!(
                    "system D-Bus unavailable: {why}"
                )));
            }
            Availability::NoBluez => {
                return Err(CoreError::adapter_unavailable(
                    "the Bluetooth service (bluetoothd) is not running",
                ));
            }
        }
        let Some(conn) = st.conn.clone() else {
            return Err(CoreError::adapter_unavailable("system D-Bus unavailable"));
        };
        let Some(path) = st.selected.clone() else {
            return Err(CoreError::adapter_unavailable(match &self.wanted {
                Some(w) => format!(
                    "Bluetooth adapter {} ({}) not found",
                    adapter::adapter_name(w),
                    adapter::ADAPTER_ENV
                ),
                None => "no Bluetooth adapter found".to_owned(),
            }));
        };
        let name = adapter::adapter_name(&path);
        if !st.last_info.central_supported {
            return Err(CoreError::adapter_unavailable(format!(
                "Bluetooth adapter {name} does not support Bluetooth Low Energy"
            )));
        }
        let manager = st
            .mirror
            .adapters
            .get(&path)
            .and_then(|i| i.get(ADV_MANAGER_IFACE));
        match need {
            Need::Central => {}
            // Same text as `win/peripheral.rs`.
            Need::Peripheral if !st.last_info.peripheral_supported => {
                return Err(CoreError::unsupported(
                    "this Bluetooth adapter does not support the peripheral role (GATT server)",
                ));
            }
            Need::Peripheral => {}
            // Same text as `sim/` (`bluetooth_error(NotSupported, "beacon aborted")` on WinRT).
            Need::Advertising if manager.is_none() => {
                return Err(CoreError::unsupported("beacon aborted: not supported"));
            }
            Need::Advertising => {}
        }
        if !st.last_info.radio_on {
            return Err(CoreError::radio_off(format!(
                "Bluetooth adapter {name} is powered off (turn Bluetooth on)"
            )));
        }
        let caps = AdvCaps::from_manager(manager);
        Ok((Target { conn, path }, caps))
    }

    /// The device object of `addr` under `adapter_path`, if BlueZ has one (seen by a scan, or
    /// known from an earlier connection / bond).
    pub(crate) fn device(&self, adapter_path: &str, addr: BtAddr) -> Option<DeviceView> {
        let path = device_path(adapter_path, addr);
        let st = self.state.lock();
        let d = st.mirror.devices.get(&path)?;
        Some(DeviceView {
            name: props::get_str(d, "Name")
                .map(str::to_owned)
                .filter(|n| !n.is_empty()),
            paired: props::get_bool(d, "Paired").unwrap_or(false),
            connected: props::get_bool(d, "Connected").unwrap_or(false),
            path,
        })
    }

    /// Register the scan session that receives reports and external stops.
    pub(crate) fn set_scan(&self, s: Arc<ScanShared>) {
        self.state.lock().scan = Some(s);
    }

    /// Unregister `s` (no-op if another session replaced it).
    pub(crate) fn clear_scan(&self, s: &Arc<ScanShared>) {
        let mut st = self.state.lock();
        if st.scan.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, s)) {
            st.scan = None;
        }
    }

    // ───────────── router ─────────────

    /// The router task: connect, serve until the connection is lost, retry. Never returns.
    pub(crate) async fn run(self: Arc<Self>) {
        let mut backoff = RETRY_MIN;
        loop {
            match connect().await {
                Ok((conn, streams)) => {
                    tracing::info!("connected to the system bus");
                    backoff = RETRY_MIN;
                    let Ended::ConnectionLost = self.serve(conn, streams).await;
                    tracing::warn!("system bus connection lost; reconnecting");
                    self.lost(
                        Availability::NoBus("connection lost".to_owned()),
                        CoreError::adapter_unavailable("scan stopped: D-Bus connection lost"),
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, retry_in = ?backoff, "system bus unavailable");
                    self.lost(
                        Availability::NoBus(e.message.clone()),
                        CoreError::adapter_unavailable("scan stopped: D-Bus connection lost"),
                    );
                }
            }
            self.synced.send_replace(true);
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(RETRY_MAX);
        }
    }

    async fn serve(&self, conn: Connection, (mut bluez, mut owner): Streams) -> Ended {
        self.state.lock().conn = Some(conn.clone());
        let mut resync_at = Some(Instant::now());
        loop {
            if resync_at.is_some_and(|t| t <= Instant::now()) {
                resync_at = None;
                let Some((fetched, held)) = fetch_draining(&conn, &mut bluez, &mut owner).await
                else {
                    return Ended::ConnectionLost;
                };
                let snapshot_at = match fetched {
                    Ok(Some((at, objects))) => {
                        tracing::info!(objects = objects.len(), "BlueZ objects read");
                        self.apply_snapshot(Mirror::from_objects(objects));
                        Some(at)
                    }
                    Ok(None) => {
                        tracing::info!("bluetoothd is not running; waiting for it");
                        self.bluez_gone();
                        None
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "reading BlueZ objects failed; retrying");
                        self.bluez_gone();
                        resync_at = Some(Instant::now() + RESYNC_RETRY);
                        None
                    }
                };
                self.synced.send_replace(true);
                // What arrived while reading: anything received before the reply is already
                // part of the snapshot.
                let newer = |m: &Message| snapshot_at.is_none_or(|s| m.recv_position() > s);
                for h in held {
                    match h {
                        Held::Bluez(m) if snapshot_at.is_some() && newer(&m) => self.on_bluez(&m),
                        Held::Owner(m) if newer(&m) && self.on_owner(&m) => {
                            resync_at = Some(Instant::now());
                        }
                        _ => {}
                    }
                }
                continue;
            }
            let wake = resync_at;
            tokio::select! {
                m = next(&mut bluez) => match m {
                    Some(Ok(m)) => self.on_bluez(&m),
                    Some(Err(e)) => tracing::debug!(error = %e, "signal stream error"),
                    None => return Ended::ConnectionLost,
                },
                m = next(&mut owner) => match m {
                    Some(Ok(m)) => {
                        if self.on_owner(&m) {
                            resync_at = Some(Instant::now());
                        }
                    }
                    Some(Err(e)) => tracing::debug!(error = %e, "owner stream error"),
                    None => return Ended::ConnectionLost,
                },
                () = async {
                    match wake {
                        Some(t) => tokio::time::sleep_until(t).await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
        }
    }

    /// `NameOwnerChanged` for `org.bluez`. Returns true if the objects must be re-read.
    fn on_owner(&self, msg: &Message) -> bool {
        match decode_owner_change(msg) {
            Some(true) => {
                tracing::info!("bluetoothd (re)started");
                // A restarted daemon has none of our state (discovery sessions included).
                self.bluez_gone();
                true
            }
            Some(false) => {
                tracing::warn!("bluetoothd stopped");
                self.bluez_gone();
                false
            }
            None => false,
        }
    }

    /// bluetoothd not running (or not answering): empty mirror, stop the scan.
    fn bluez_gone(&self) {
        self.lost(
            Availability::NoBluez,
            CoreError::adapter_unavailable(
                "scan stopped: the Bluetooth service (bluetoothd) stopped",
            ),
        );
    }

    /// Clear everything we know about BlueZ (no bus / no daemon).
    fn lost(&self, avail: Availability, scan_error: CoreError) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let link_reason = match &avail {
            Availability::NoBus(_) => "the D-Bus connection was lost".to_owned(),
            _ => "the Bluetooth service (bluetoothd) stopped".to_owned(),
        };
        let mut fx = Effects::default();
        {
            let mut st = self.state.lock();
            if matches!(avail, Availability::NoBus(_)) {
                st.conn = None;
            }
            st.avail = avail;
            st.mirror = Mirror::default();
            if let Some(s) = st.scan.clone() {
                fx.scan = Some(s);
                fx.stop = Some((StopAt::Always, scan_error));
            }
            fx.link.push(LinkSignal::AdapterGone {
                adapter: None,
                reason: link_reason,
            });
            self.reselect(&mut st, &mut fx);
        }
        self.perform(fx);
    }

    fn apply_snapshot(&self, mirror: Mirror) {
        let mut fx = Effects::default();
        {
            let mut st = self.state.lock();
            st.avail = Availability::Ready;
            st.mirror = mirror;
            if let Some(s) = st.scan.clone() {
                if st.mirror.adapter_props(&s.adapter_path).is_none() {
                    fx.stop = Some((StopAt::Always, removed_error(&s.adapter_path)));
                }
                fx.scan = Some(s);
            }
            self.reselect(&mut st, &mut fx);
        }
        self.perform(fx);
    }

    /// Re-pick the adapter and note an `adapter:state` if the snapshot changed.
    fn reselect(&self, st: &mut State, fx: &mut Effects) {
        let current = st.selected.as_deref().or(st.remembered.as_deref());
        let selected =
            adapter::pick_adapter(&st.mirror.candidates(), self.wanted.as_deref(), current);
        if selected != st.selected {
            match &selected {
                Some(p) => tracing::info!(
                    adapter = adapter::adapter_name(p),
                    "using Bluetooth adapter"
                ),
                None => tracing::info!("no Bluetooth adapter"),
            }
        }
        if selected.is_some() {
            st.remembered.clone_from(&selected);
        }
        st.selected = selected;
        let info = match &st.selected {
            Some(p) => {
                let ifaces = st.mirror.adapters.get(p);
                match ifaces.and_then(|i| i.get(ADAPTER_IFACE)) {
                    Some(a) => adapter::adapter_info(
                        a,
                        ifaces.and_then(|i| i.get(ADV_MANAGER_IFACE)),
                        ifaces.is_some_and(|i| i.contains_key(GATT_MANAGER_IFACE)),
                    ),
                    None => AdapterInfo::unavailable_for(BackendKind::Bluez),
                }
            }
            None => AdapterInfo::unavailable_for(BackendKind::Bluez),
        };
        if info != st.last_info {
            st.last_info = info.clone();
            fx.adapter_state = Some(info);
        }
    }

    fn on_bluez(&self, msg: &Message) {
        let Some(sig) = decode_signal(msg) else {
            return;
        };
        let at = msg.recv_position();
        let mut fx = Effects::default();
        {
            let mut st = self.state.lock();
            if st.avail != Availability::Ready {
                // Signals before the first snapshot are covered by it.
                return;
            }
            let scan = st.scan.clone();
            let scan_path = scan.as_ref().map(|s| s.adapter_path.clone());
            let mut adapter_changed = false;
            match sig {
                Signal::Added { path, ifaces } => {
                    let has_adapter = ADAPTER_IFACES.iter().any(|i| ifaces.contains_key(*i));
                    let sighting = ifaces
                        .get(DEVICE_IFACE)
                        .is_some_and(|d| d.contains_key("RSSI"));
                    if let Some(c) = ifaces.get(GATT_CHAR_IFACE)
                        && c.contains_key("MTU")
                    {
                        fx.link.push(LinkSignal::Char {
                            path: path.clone(),
                            props: c.clone(),
                            added: true,
                            at,
                        });
                    }
                    st.mirror.add(&path, ifaces);
                    adapter_changed = has_adapter;
                    if sighting
                        && scan_path.as_deref().is_some_and(|a| is_device_of(&path, a))
                        && let Some(r) = st
                            .mirror
                            .devices
                            .get(&path)
                            .and_then(|d| adv::report_from_device(d, now_ms()))
                    {
                        fx.reports.push(r);
                    }
                }
                Signal::Removed { path, ifaces } => {
                    for iface in &ifaces {
                        match iface.as_str() {
                            DEVICE_IFACE => {
                                st.mirror.devices.remove(&path);
                                fx.link
                                    .push(LinkSignal::DeviceRemoved { path: path.clone() });
                            }
                            ADAPTER_IFACE | ADV_MANAGER_IFACE | GATT_MANAGER_IFACE => {
                                if let Some(m) = st.mirror.adapters.get_mut(&path) {
                                    m.remove(iface);
                                    if m.is_empty() {
                                        st.mirror.adapters.remove(&path);
                                    }
                                }
                                adapter_changed = true;
                                if iface == ADAPTER_IFACE {
                                    fx.link.push(LinkSignal::AdapterGone {
                                        adapter: Some(path.clone()),
                                        reason: format!(
                                            "Bluetooth adapter {} was removed",
                                            adapter::adapter_name(&path)
                                        ),
                                    });
                                }
                                if iface == ADAPTER_IFACE && scan_path.as_deref() == Some(&path) {
                                    fx.stop = Some((StopAt::Always, removed_error(&path)));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Signal::Changed {
                    path,
                    iface,
                    changed,
                    invalidated,
                } => match iface.as_str() {
                    DEVICE_IFACE => {
                        if LINK_DEVICE_PROPS.iter().any(|k| changed.contains_key(*k)) {
                            fx.link.push(LinkSignal::Device {
                                path: path.clone(),
                                changed: changed.clone(),
                                at,
                            });
                        }
                        let dev = st.mirror.devices.entry(path.clone()).or_default();
                        props::merge(dev, &changed, &invalidated);
                        if adv::is_sighting(&changed)
                            && scan_path.as_deref().is_some_and(|a| is_device_of(&path, a))
                            && let Some(r) = adv::report_from_device(dev, now_ms())
                        {
                            fx.reports.push(r);
                        }
                    }
                    ADAPTER_IFACE | ADV_MANAGER_IFACE => {
                        if let Some(p) = st
                            .mirror
                            .adapters
                            .get_mut(&path)
                            .and_then(|m| m.get_mut(&iface))
                        {
                            props::merge(p, &changed, &invalidated);
                        }
                        adapter_changed = true;
                        if iface == ADAPTER_IFACE && scan_path.as_deref() == Some(&path) {
                            let name = adapter::adapter_name(&path);
                            if props::get_bool(&changed, "Powered") == Some(false) {
                                fx.stop = Some((
                                    StopAt::After(at),
                                    CoreError::radio_off(format!(
                                        "scan stopped: Bluetooth adapter {name} was powered off"
                                    )),
                                ));
                            } else if props::get_bool(&changed, "Discovering") == Some(false) {
                                fx.stop = Some((
                                    StopAt::After(at),
                                    CoreError::internal(format!(
                                        "scan stopped: BlueZ ended discovery on {name}"
                                    )),
                                ));
                            }
                        }
                    }
                    GATT_CHAR_IFACE
                        if changed.contains_key("Value") || changed.contains_key("MTU") =>
                    {
                        fx.link.push(LinkSignal::Char {
                            path,
                            props: changed,
                            added: false,
                            at,
                        });
                    }
                    _ => {}
                },
                Signal::DeviceDisconnected {
                    path,
                    reason,
                    message,
                } => fx.link.push(LinkSignal::Disconnected {
                    path,
                    reason,
                    message,
                    at,
                }),
            }
            if adapter_changed {
                self.reselect(&mut st, &mut fx);
            }
            fx.scan = scan;
        }
        self.perform(fx);
    }

    /// Deliver what a state change produced (outside the state lock).
    fn perform(&self, fx: Effects) {
        if let Some(s) = &fx.scan {
            if !fx.reports.is_empty() {
                s.offer(fx.reports);
            }
            if let Some((at, e)) = fx.stop {
                s.external_stop(at, e);
            }
        }
        if let Some(info) = fx.adapter_state {
            self.events.emit(CoreEvent::AdapterState(info));
        }
        if !fx.link.is_empty() {
            let observers: Vec<Arc<dyn LinkObserver>> =
                self.link.lock().iter().filter_map(Weak::upgrade).collect();
            for sig in fx.link {
                for o in &observers {
                    o.on_link(sig.clone());
                }
            }
        }
    }
}

/// `Device1` object path of `addr` under `adapter_path` (`.../dev_AA_BB_CC_DD_EE_FF`).
pub(crate) fn device_path(adapter_path: &str, addr: BtAddr) -> String {
    format!("{adapter_path}/dev_{}", addr.to_string().replace(':', "_"))
}

fn removed_error(adapter_path: &str) -> CoreError {
    CoreError::adapter_unavailable(format!(
        "scan stopped: Bluetooth adapter {} was removed",
        adapter::adapter_name(adapter_path)
    ))
}

#[cfg(test)]
mod tests {
    use zbus::OwnedVariant;

    use super::super::props::build::*;
    use super::*;

    #[test]
    fn device_paths() {
        assert!(is_device_of(
            "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF",
            "/org/bluez/hci0"
        ));
        assert!(!is_device_of(
            "/org/bluez/hci1/dev_AA_BB_CC_DD_EE_FF",
            "/org/bluez/hci0"
        ));
        assert!(!is_device_of(
            "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service000a",
            "/org/bluez/hci0"
        ));
        assert!(!is_device_of("/org/bluez/hci0", "/org/bluez/hci0"));
        assert!(!is_device_of("/org/bluez/hci01/dev_AA", "/org/bluez/hci0"));
    }

    #[test]
    fn mirror_keeps_only_our_interfaces() {
        let mut objects: HashMap<OwnedObjectPath, IfaceMap> = HashMap::new();
        let mut hci0 = IfaceMap::new();
        hci0.insert(
            ADAPTER_IFACE.into(),
            props(vec![("Powered", OwnedVariant::from(true))]),
        );
        hci0.insert(ADV_MANAGER_IFACE.into(), props(vec![]));
        hci0.insert("org.bluez.Media1".into(), props(vec![]));
        let mut dev = IfaceMap::new();
        dev.insert(
            DEVICE_IFACE.into(),
            props(vec![("Address", s("AA:BB:CC:DD:EE:FF"))]),
        );
        let mut svc = IfaceMap::new();
        svc.insert("org.bluez.GattService1".into(), props(vec![]));
        objects.insert(OwnedObjectPath::try_from("/org/bluez/hci0").unwrap(), hci0);
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF").unwrap(),
            dev,
        );
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0001").unwrap(),
            svc,
        );
        let m = Mirror::from_objects(objects);
        assert_eq!(m.adapters.len(), 1);
        assert_eq!(m.adapters["/org/bluez/hci0"].len(), 2);
        assert_eq!(m.devices.len(), 1);
        assert_eq!(
            m.candidates(),
            vec![Candidate {
                path: "/org/bluez/hci0",
                powered: true
            }]
        );
    }

    /// Signals decode from real wire messages (not only from hand-built maps).
    #[test]
    fn decodes_wire_signals() {
        use zbus::Variant;

        let changed: HashMap<&str, Variant<'_>> = [
            ("RSSI", Variant::from(-42i16)),
            ("ManufacturerData", {
                let m: HashMap<u16, Variant<'_>> =
                    [(0x004Cu16, Variant::new(Variant::from(vec![1u8, 2])))].into();
                Variant::from(m)
            }),
        ]
        .into();
        let msg = Message::signal(
            "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF",
            PROPERTIES_IFACE,
            "PropertiesChanged",
        )
        .build(&(DEVICE_IFACE, changed, vec!["TxPower"]))
        .unwrap();
        let Some(Signal::Changed {
            path,
            iface,
            changed,
            invalidated,
        }) = decode_signal(&msg)
        else {
            panic!("not decoded");
        };
        assert_eq!(path, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF");
        assert_eq!(iface, DEVICE_IFACE);
        assert_eq!(props::get_i16(&changed, "RSSI"), Some(-42));
        let md = props::get(&changed, "ManufacturerData").unwrap();
        let e = props::dict_entries(md);
        assert_eq!(props::as_u16(e[0].0), Some(0x004C));
        assert_eq!(props::as_bytes(e[0].1), Some(vec![1, 2]));
        assert_eq!(invalidated, vec!["TxPower".to_owned()]);
        assert!(adv::is_sighting(&changed));

        let mut dev: HashMap<&str, HashMap<&str, Variant<'_>>> = HashMap::new();
        dev.insert(
            DEVICE_IFACE,
            [
                ("Address", Variant::from("AA:BB:CC:DD:EE:FF")),
                ("RSSI", Variant::from(-50i16)),
            ]
            .into(),
        );
        let path = zbus::ObjectPath::try_from("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF").unwrap();
        let msg = Message::signal("/", OBJECT_MANAGER_IFACE, "InterfacesAdded")
            .build(&(path, dev))
            .unwrap();
        let Some(Signal::Added { path, ifaces }) = decode_signal(&msg) else {
            panic!("not decoded");
        };
        assert_eq!(path, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF");
        let r = adv::report_from_device(&ifaces[DEVICE_IFACE], 1.0).unwrap();
        assert_eq!((r.address.as_str(), r.rssi), ("AA:BB:CC:DD:EE:FF", -50));

        let msg = Message::signal(DBUS_PATH, DBUS_NAME, "NameOwnerChanged")
            .build(&(BLUEZ, ":1.5", ""))
            .unwrap();
        assert_eq!(decode_owner_change(&msg), Some(false));
        let msg = Message::signal(DBUS_PATH, DBUS_NAME, "NameOwnerChanged")
            .build(&(BLUEZ, "", ":1.9"))
            .unwrap();
        assert_eq!(decode_owner_change(&msg), Some(true));
    }

    fn adapters(list: &[(&str, bool)]) -> Mirror {
        let mut m = Mirror::default();
        for (path, powered) in list {
            let mut i = IfaceMap::new();
            i.insert(
                ADAPTER_IFACE.into(),
                props(vec![
                    ("Powered", OwnedVariant::from(*powered)),
                    ("Address", s("00:00:5E:00:53:07")),
                ]),
            );
            m.adapters.insert((*path).to_owned(), i);
        }
        m
    }

    /// The adapter chosen before a bluetoothd restart is chosen again when it comes back,
    /// even unpowered while another one is powered.
    #[test]
    fn adapter_choice_survives_bluetoothd_restart() {
        let bus = Bus::new(crate::events::CollectSink::new(), None);
        bus.apply_snapshot(adapters(&[
            ("/org/bluez/hci0", true),
            ("/org/bluez/hci1", true),
        ]));
        assert_eq!(
            bus.state.lock().selected.as_deref(),
            Some("/org/bluez/hci0")
        );
        bus.bluez_gone();
        assert_eq!(bus.state.lock().selected, None);
        assert!(!bus.adapter_info().available);
        bus.apply_snapshot(adapters(&[
            ("/org/bluez/hci0", false),
            ("/org/bluez/hci1", true),
        ]));
        assert_eq!(
            bus.state.lock().selected.as_deref(),
            Some("/org/bluez/hci0")
        );
        let info = bus.adapter_info();
        assert!(info.available && !info.radio_on);
        // Gone for good: another adapter is used, and remembered from then on.
        bus.apply_snapshot(adapters(&[("/org/bluez/hci1", true)]));
        assert_eq!(
            bus.state.lock().selected.as_deref(),
            Some("/org/bluez/hci1")
        );
        bus.apply_snapshot(adapters(&[
            ("/org/bluez/hci0", true),
            ("/org/bluez/hci1", false),
        ]));
        assert_eq!(
            bus.state.lock().selected.as_deref(),
            Some("/org/bluez/hci1")
        );
    }

    #[derive(Default)]
    struct Observer(parking_lot::Mutex<Vec<LinkSignal>>);
    impl LinkObserver for Observer {
        fn on_link(&self, signal: LinkSignal) {
            self.0.lock().push(signal);
        }
    }

    /// Connection-related signals reach the link observer; per-advert ones do not.
    #[test]
    fn link_signals_are_forwarded() {
        use zbus::Variant;

        let bus = Bus::new(crate::events::CollectSink::new(), None);
        let obs = Arc::new(Observer::default());
        let weak: Weak<dyn LinkObserver> = Arc::downgrade(&obs) as Weak<dyn LinkObserver>;
        bus.add_link_observer(weak);
        bus.apply_snapshot(adapters(&[("/org/bluez/hci1", true)]));
        let dev = "/org/bluez/hci1/dev_00_00_5E_00_53_08";
        let changed = |k: &'static str, v: Variant<'static>| {
            let m: HashMap<&str, Variant<'_>> = [(k, v)].into();
            Message::signal(dev, PROPERTIES_IFACE, "PropertiesChanged")
                .build(&(DEVICE_IFACE, m, Vec::<&str>::new()))
                .unwrap()
        };
        bus.on_bluez(&changed("RSSI", Variant::from(-40i16)));
        bus.on_bluez(&changed("Connected", Variant::from(false)));
        let msg = Message::signal(dev, DEVICE_IFACE, "Disconnected")
            .build(&(
                "org.bluez.Reason.Remote",
                "Connection terminated by remote user",
            ))
            .unwrap();
        bus.on_bluez(&msg);
        let m: HashMap<&str, Variant<'_>> = [("Value", Variant::from(vec![1u8, 2]))].into();
        let msg = Message::signal(
            format!("{dev}/service0010/char0011").as_str(),
            PROPERTIES_IFACE,
            "PropertiesChanged",
        )
        .build(&(GATT_CHAR_IFACE, m, Vec::<&str>::new()))
        .unwrap();
        bus.on_bluez(&msg);
        let p = zbus::ObjectPath::try_from(dev).unwrap();
        let msg = Message::signal("/", OBJECT_MANAGER_IFACE, "InterfacesRemoved")
            .build(&(p, vec![DEVICE_IFACE]))
            .unwrap();
        bus.on_bluez(&msg);
        bus.bluez_gone();

        let got = obs.0.lock();
        assert_eq!(got.len(), 5, "{got:?}");
        assert!(matches!(&got[0], LinkSignal::Device { path, changed, .. }
            if path == dev && props::get_bool(changed, "Connected") == Some(false)));
        assert!(matches!(&got[1], LinkSignal::Disconnected { message, .. }
            if message == "Connection terminated by remote user"));
        assert!(
            matches!(&got[2], LinkSignal::Char { added: false, props: p, .. }
            if props::get_bytes(p, "Value") == Some(vec![1, 2]))
        );
        assert!(matches!(&got[3], LinkSignal::DeviceRemoved { path } if path == dev));
        assert!(matches!(
            &got[4],
            LinkSignal::AdapterGone { adapter: None, .. }
        ));
    }
}
