//! End-to-end test of the BlueZ backend against a **scripted `org.bluez`** on a private
//! `dbus-daemon` (zbus honours `DBUS_SYSTEM_BUS_ADDRESS`). No radio, no system bus.
//!
//! Central: the mock behaves like bluetoothd as far as the backend can tell (object tree,
//! signal order `Disconnected` → `Connected=false`, GATT objects exported on connect before
//! `ServicesResolved`, the `Value` echo after `ReadValue`, `AcquireNotify` sockets, agent calls
//! during `Pair`, name owner loss on a daemon restart).
//!
//! Peripheral: the mock takes `RegisterApplication` / `RegisterAdvertisement` (reading our
//! objects back like bluetoothd does), then plays remote Centrals against our GATT server
//! (`ReadValue`/`WriteValue` with `device`/`offset`/`mtu` options, write-without-response as a
//! no-reply call, `AcquireNotify` sockets with indication confirmations, `StartNotify` +
//! `Value` fallback), checks that our agent is not the default one and rejects pairing it did
//! not start (when made the default through the option), releases an
//! advertisement and restarts. It cannot prove BlueZ' own semantics (handles, timing, what is
//! on the air): the hardware tests (`bluez_central.rs`, `bluez_peripheral.rs`) are for that.
//!
//! Skipped when `dbus-daemon` is not installed.
#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::net::UnixDatagram;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ble_core::addr::BtAddr;
use ble_core::backend::{BackendContext, BleBackend};
use ble_core::events::{CoreEvent, EventSink};
use ble_core::linux::{LinuxBackend, LinuxOptions};
use ble_core::packet_log::{LogDraft, PacketLog};
use ble_core::types::{
    ConnectOptions, ConnectionInfo, ConnectionState, ErrorCode, LogDir, LogOp,
    PeripheralCharProperty as P, PeripheralCharacteristic, PeripheralProfile, PeripheralResponder,
    PeripheralService, PeripheralState, ResponderResponse, SubscribeMode,
};
use zbus::message::{Flags, Type as MsgType};
use zbus::{
    Connection, MatchRule, Message, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant,
    Variant,
};

const PROPS: &str = "org.freedesktop.DBus.Properties";
const OM: &str = "org.freedesktop.DBus.ObjectManager";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const SVC: &str = "org.bluez.GattService1";
const CHR: &str = "org.bluez.GattCharacteristic1";
const DSC: &str = "org.bluez.GattDescriptor1";
const GATT_MGR: &str = "org.bluez.GattManager1";
const ADV_MGR: &str = "org.bluez.LEAdvertisingManager1";
const AGENT_MGR: &str = "org.bluez.AgentManager1";
const ADV: &str = "org.bluez.LEAdvertisement1";
const AGENT: &str = "org.bluez.Agent1";

type PropMap = HashMap<String, OwnedVariant>;
type Ifaces = HashMap<String, PropMap>;

fn ov(v: Variant<'_>) -> OwnedVariant {
    OwnedVariant::try_from(v).expect("owned variant")
}
fn path_v(p: &str) -> OwnedVariant {
    ov(Variant::from(
        ObjectPath::try_from(p.to_owned()).expect("path"),
    ))
}
fn strs(x: &[&str]) -> OwnedVariant {
    ov(Variant::from(
        x.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>(),
    ))
}
fn props(entries: Vec<(&str, OwnedVariant)>) -> PropMap {
    entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

// ───────────────────────────── the private bus ─────────────────────────────

struct Daemon {
    child: Child,
    dir: std::path::PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn start_daemon() -> Option<(Daemon, String)> {
    let dir = std::env::temp_dir().join(format!("bleworker-mock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let sock = dir.join("bus");
    let address = format!("unix:path={}", sock.display());
    let child = Command::new("dbus-daemon")
        .args([
            "--session",
            "--nofork",
            "--nopidfile",
            "--address",
            &address,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let d = Daemon { child, dir };
    let t0 = Instant::now();
    while !sock.exists() {
        if t0.elapsed() > Duration::from_secs(5) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Some((d, address))
}

// ───────────────────────────── the mock bluetoothd ─────────────────────────────

#[derive(Clone, Copy, Debug)]
enum PairMode {
    /// RequestPasskey; pairs if the answer is this passkey.
    Passkey(u32),
    /// RequestConfirmation with this passkey.
    Confirm(u32),
}

/// How `Device1.Connect` of a (not yet connected) device behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectMode {
    /// The link comes up (signals) but the reply is held until [`Mock::release_connect`].
    SignalFirst,
    /// The link comes up; the reply is held until [`Mock::release_connect`], which answers
    /// `org.bluez.Error.AlreadyConnected`.
    AlreadyConnected,
    /// `Connected=true`, but discovery never finishes and the reply is held.
    NoDiscovery,
    /// No link; the reply is `org.bluez.Error.Failed`.
    Fail,
}

#[derive(Default)]
struct State {
    objects: BTreeMap<String, Ifaces>,
    slow_connect: HashSet<String>,
    held_connect: HashMap<String, Message>,
    connect_mode: HashMap<String, ConnectMode>,
    /// `SignalFirst` replies not sent yet.
    held_reply: HashMap<String, Message>,
    /// `Connect` calls on an already connected device: never answered (like bluetoothd on a
    /// dual-mode device it already has an LE link to).
    stuck_connect: Vec<Message>,
    acquire_in_progress: HashSet<String>,
    socks: HashMap<String, UnixDatagram>,
    started: HashSet<String>,
    writes: Vec<(String, Vec<u8>, Option<String>)>,
    calls: Vec<String>,
    agent: Option<(String, String)>,
    pair: HashMap<String, PairMode>,
    /// Agent answers seen by the mock (for checks): (method, reply or error).
    agent_answers: Vec<String>,
    /// `RequestDefaultAgent` caller: (sender, path).
    default_agent: Option<(String, String)>,
    /// Registered GATT applications: (sender, path, the objects read back at registration).
    apps: Vec<(String, String, HashMap<OwnedObjectPath, Ifaces>)>,
    /// Registered advertisements: (sender, path, `LEAdvertisement1` properties).
    advs: Vec<(String, String, PropMap)>,
}

#[derive(Clone)]
struct Mock {
    conn: Connection,
    st: Arc<Mutex<State>>,
    adapter: String,
}

fn char_props(uuid: &str, svc: &str, flags: &[&str], handle: u16, value: &[u8]) -> PropMap {
    props(vec![
        ("UUID", ov(Variant::from(uuid.to_owned()))),
        ("Service", path_v(svc)),
        ("Flags", strs(flags)),
        ("Handle", ov(Variant::from(handle))),
        ("MTU", ov(Variant::from(247u16))),
        ("Value", ov(Variant::from(value.to_vec()))),
    ])
}

fn desc_props(uuid: &str, chr: &str, handle: u16, value: &[u8]) -> PropMap {
    props(vec![
        ("UUID", ov(Variant::from(uuid.to_owned()))),
        ("Characteristic", path_v(chr)),
        ("Handle", ov(Variant::from(handle))),
        ("Value", ov(Variant::from(value.to_vec()))),
    ])
}

/// The GATT objects BlueZ exports for a connected device (the `types.rs` fixture + more).
fn gatt_objects(dev: &str) -> Vec<(String, &'static str, PropMap)> {
    let bas = format!("{dev}/service0001");
    let lvl = format!("{bas}/char0002");
    let uart = format!("{dev}/service0010");
    let rx = format!("{uart}/char0011");
    let ind = format!("{uart}/char0014");
    vec![
        (
            bas.clone(),
            SVC,
            props(vec![
                (
                    "UUID",
                    ov(Variant::from("0000180f-0000-1000-8000-00805f9b34fb")),
                ),
                ("Primary", ov(Variant::from(true))),
                ("Device", path_v(dev)),
                ("Handle", ov(Variant::from(1u16))),
            ]),
        ),
        (
            lvl.clone(),
            CHR,
            char_props(
                "00002a19-0000-1000-8000-00805f9b34fb",
                &bas,
                &["read", "notify"],
                2,
                &[87],
            ),
        ),
        (
            format!("{lvl}/desc0004"),
            DSC,
            desc_props("00002902-0000-1000-8000-00805f9b34fb", &lvl, 4, &[0, 0]),
        ),
        (
            format!("{lvl}/desc0005"),
            DSC,
            desc_props(
                "00002901-0000-1000-8000-00805f9b34fb",
                &lvl,
                5,
                b"Battery Level",
            ),
        ),
        (
            uart.clone(),
            SVC,
            props(vec![
                (
                    "UUID",
                    ov(Variant::from("6e400001-b5a3-f393-e0a9-e50e24dcca9e")),
                ),
                ("Primary", ov(Variant::from(true))),
                ("Device", path_v(dev)),
                ("Handle", ov(Variant::from(0x10u16))),
            ]),
        ),
        (
            rx.clone(),
            CHR,
            char_props(
                "6e400002-b5a3-f393-e0a9-e50e24dcca9e",
                &uart,
                &["read", "write", "write-without-response", "notify"],
                0x11,
                b"rx",
            ),
        ),
        (
            format!("{rx}/desc0013"),
            DSC,
            desc_props("00002902-0000-1000-8000-00805f9b34fb", &rx, 0x13, &[0, 0]),
        ),
        (
            ind.clone(),
            CHR,
            char_props(
                "6e400003-b5a3-f393-e0a9-e50e24dcca9e",
                &uart,
                &["indicate"],
                0x14,
                &[],
            ),
        ),
        (
            format!("{ind}/desc0016"),
            DSC,
            desc_props("00002902-0000-1000-8000-00805f9b34fb", &ind, 0x16, &[0, 0]),
        ),
    ]
}

async fn next(s: &mut Pin<Box<MessageStream>>) -> Option<zbus::Result<Message>> {
    std::future::poll_fn(|cx| futures_core::Stream::poll_next(s.as_mut(), cx)).await
}

impl Mock {
    async fn start(adapter_name: &str) -> Self {
        let conn = Connection::system().await.expect("mock bus connection");
        let m = Mock {
            conn: conn.clone(),
            st: Arc::new(Mutex::new(State::default())),
            adapter: format!("/org/bluez/{adapter_name}"),
        };
        {
            let mut st = m.st.lock().unwrap();
            let mut a = Ifaces::new();
            a.insert(
                ADAPTER.into(),
                props(vec![
                    ("Address", ov(Variant::from("00:00:5E:00:53:06"))),
                    ("Name", ov(Variant::from("mock"))),
                    ("Alias", ov(Variant::from("mock"))),
                    ("Powered", ov(Variant::from(true))),
                    ("Discovering", ov(Variant::from(false))),
                    ("Roles", strs(&["central", "peripheral"])),
                ]),
            );
            a.insert(GATT_MGR.into(), PropMap::new());
            // No `SupportedFeatures`: advertising intervals cannot be chosen (BlueZ < 5.77).
            a.insert(
                ADV_MGR.into(),
                props(vec![
                    ("SupportedInstances", ov(Variant::from(5u8))),
                    ("ActiveInstances", ov(Variant::from(0u8))),
                ]),
            );
            st.objects.insert(m.adapter.clone(), a);
            st.objects.insert("/org/bluez".into(), Ifaces::new());
        }
        let stream = MessageStream::from(&conn);
        tokio::spawn(m.clone().serve(Box::pin(stream)));
        conn.request_name("org.bluez").await.expect("own org.bluez");
        m
    }

    fn add_device(&self, addr: &str, name: &str) -> String {
        let path = format!("{}/dev_{}", self.adapter, addr.replace(':', "_"));
        let mut i = Ifaces::new();
        i.insert(
            DEVICE.into(),
            props(vec![
                ("Address", ov(Variant::from(addr.to_owned()))),
                ("AddressType", ov(Variant::from("random"))),
                ("Name", ov(Variant::from(name.to_owned()))),
                ("Alias", ov(Variant::from(name.to_owned()))),
                ("Adapter", path_v(&self.adapter)),
                ("Connected", ov(Variant::from(false))),
                ("ServicesResolved", ov(Variant::from(false))),
                ("Paired", ov(Variant::from(false))),
                ("Bonded", ov(Variant::from(false))),
                ("RSSI", ov(Variant::from(-50i16))),
            ]),
        );
        self.st.lock().unwrap().objects.insert(path.clone(), i);
        path
    }

    /// A device BlueZ already has a link to (another client connected it): `Connected=true`,
    /// and with `resolved` its GATT objects and `ServicesResolved=true`.
    fn add_connected_device(&self, addr: &str, name: &str, resolved: bool) -> String {
        let path = self.add_device(addr, name);
        let mut st = self.st.lock().unwrap();
        let d = st
            .objects
            .get_mut(&path)
            .and_then(|i| i.get_mut(DEVICE))
            .expect("device");
        d.insert("Connected".into(), ov(Variant::from(true)));
        d.insert("ServicesResolved".into(), ov(Variant::from(resolved)));
        if resolved {
            for (p, iface, pr) in gatt_objects(&path) {
                st.objects
                    .entry(p)
                    .or_default()
                    .insert(iface.to_owned(), pr);
            }
        }
        path
    }

    /// How many times the backend called `Device1.{member}` on `dev`.
    fn device_calls(&self, member: &str, dev: &str) -> usize {
        let want = format!("{DEVICE}.{member} {dev}");
        self.st
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| **c == want)
            .count()
    }

    /// Send the held reply of `dev` (Ok, or `AlreadyConnected` in that mode). False if none
    /// was held.
    async fn release_connect(&self, dev: &str) -> bool {
        let (held, mode) = {
            let mut st = self.st.lock().unwrap();
            (st.held_reply.remove(dev), st.connect_mode.get(dev).copied())
        };
        let Some(m) = held else { return false };
        if mode == Some(ConnectMode::AlreadyConnected) {
            self.reply_err(&m, "org.bluez.Error.AlreadyConnected", "Already Connected")
                .await;
        } else {
            self.conn.reply(&m.header(), &()).await.expect("reply");
        }
        true
    }

    async fn emit_changed(&self, path: &str, iface: &str, changed: Vec<(&str, OwnedVariant)>) {
        {
            let mut st = self.st.lock().unwrap();
            if let Some(p) = st.objects.get_mut(path).and_then(|i| i.get_mut(iface)) {
                for (k, v) in &changed {
                    p.insert((*k).to_owned(), v.clone());
                }
            }
        }
        let m: HashMap<&str, &OwnedVariant> = changed.iter().map(|(k, v)| (*k, v)).collect();
        let msg = Message::signal(path, PROPS, "PropertiesChanged")
            .build(&(iface, m, Vec::<&str>::new()))
            .expect("signal");
        self.conn.send(&msg).await.expect("send");
    }

    async fn emit_added(&self, path: &str, iface: &'static str, p: PropMap) {
        let mut i = Ifaces::new();
        i.insert(iface.to_owned(), p);
        self.st
            .lock()
            .unwrap()
            .objects
            .insert(path.to_owned(), i.clone());
        let msg = Message::signal("/", OM, "InterfacesAdded")
            .build(&(ObjectPath::try_from(path).expect("path"), i))
            .expect("signal");
        self.conn.send(&msg).await.expect("send");
    }

    async fn emit_removed(&self, path: &str) {
        let ifaces: Vec<String> = self
            .st
            .lock()
            .unwrap()
            .objects
            .remove(path)
            .map(|i| i.into_keys().collect())
            .unwrap_or_default();
        let msg = Message::signal("/", OM, "InterfacesRemoved")
            .build(&(ObjectPath::try_from(path).expect("path"), ifaces))
            .expect("signal");
        self.conn.send(&msg).await.expect("send");
    }

    fn bool_prop(&self, path: &str, iface: &str, name: &str) -> bool {
        self.st
            .lock()
            .unwrap()
            .objects
            .get(path)
            .and_then(|i| i.get(iface))
            .and_then(|p| p.get(name))
            .and_then(|v| bool::try_from(v.try_clone().ok()?).ok())
            .unwrap_or(false)
    }

    /// Link up, GATT objects exported, then ServicesResolved (BlueZ' order).
    async fn link_up(&self, dev: &str) {
        self.emit_changed(dev, DEVICE, vec![("Connected", ov(Variant::from(true)))])
            .await;
        for (p, iface, pr) in gatt_objects(dev) {
            self.emit_added(&p, iface, pr).await;
        }
        self.emit_changed(
            dev,
            DEVICE,
            vec![("ServicesResolved", ov(Variant::from(true)))],
        )
        .await;
    }

    /// `Disconnected(reason)`, then `Connected=false`, GATT objects gone (BlueZ' order).
    async fn link_down(&self, dev: &str, reason: &str, message: &str) {
        let msg = Message::signal(dev, DEVICE, "Disconnected")
            .build(&(reason, message))
            .expect("signal");
        self.conn.send(&msg).await.expect("send");
        self.emit_changed(
            dev,
            DEVICE,
            vec![
                ("ServicesResolved", ov(Variant::from(false))),
                ("Connected", ov(Variant::from(false))),
            ],
        )
        .await;
        let gatt: Vec<String> = self
            .st
            .lock()
            .unwrap()
            .objects
            .keys()
            .filter(|p| p.starts_with(&format!("{dev}/")))
            .cloned()
            .collect();
        for p in gatt.iter().rev() {
            self.emit_removed(p).await;
        }
        let mut st = self.st.lock().unwrap();
        st.socks.retain(|p, _| !p.starts_with(dev));
        st.started.retain(|p| !p.starts_with(dev));
    }

    /// A notification through the AcquireNotify socket.
    fn notify_fd(&self, chr: &str, v: &[u8]) -> bool {
        let st = self.st.lock().unwrap();
        st.socks.get(chr).is_some_and(|s| s.send(v).is_ok())
    }

    /// A notification through the `Value` property (StartNotify sessions).
    async fn notify_value(&self, chr: &str, v: &[u8]) {
        self.emit_changed(chr, CHR, vec![("Value", ov(Variant::from(v.to_vec())))])
            .await;
    }

    async fn serve(self, mut stream: Pin<Box<MessageStream>>) {
        while let Some(m) = next(&mut stream).await {
            let Ok(msg) = m else { continue };
            if msg.message_type() != MsgType::MethodCall {
                continue;
            }
            let me = self.clone();
            // Pair calls back into the agent: never block the loop.
            tokio::spawn(async move { me.handle(msg).await });
        }
    }

    async fn reply_err(&self, msg: &Message, name: &str, text: &str) {
        let _ = self.conn.reply_error(&msg.header(), name, &(text,)).await;
    }

    async fn handle(&self, msg: Message) {
        let hdr = msg.header();
        let path = hdr
            .path()
            .map(|p| p.as_str().to_owned())
            .unwrap_or_default();
        let iface = hdr
            .interface()
            .map(|i| i.as_str().to_owned())
            .unwrap_or_default();
        let member = hdr
            .member()
            .map(|m| m.as_str().to_owned())
            .unwrap_or_default();
        self.st
            .lock()
            .unwrap()
            .calls
            .push(format!("{iface}.{member} {path}"));
        let body = msg.body();
        let r = match (iface.as_str(), member.as_str()) {
            (OM, "GetManagedObjects") => {
                let all: HashMap<OwnedObjectPath, Ifaces> = self
                    .st
                    .lock()
                    .unwrap()
                    .objects
                    .iter()
                    .filter(|(_, i)| !i.is_empty())
                    .map(|(p, i)| {
                        (
                            OwnedObjectPath::try_from(p.clone()).expect("path"),
                            i.clone(),
                        )
                    })
                    .collect();
                self.conn.reply(&hdr, &(all,)).await
            }
            (ADAPTER, "SetDiscoveryFilter") => self.conn.reply(&hdr, &()).await,
            (ADAPTER, "StartDiscovery") => {
                let r = self.conn.reply(&hdr, &()).await;
                self.emit_changed(
                    &path,
                    ADAPTER,
                    vec![("Discovering", ov(Variant::from(true)))],
                )
                .await;
                r
            }
            (ADAPTER, "StopDiscovery") => {
                let r = self.conn.reply(&hdr, &()).await;
                self.emit_changed(
                    &path,
                    ADAPTER,
                    vec![("Discovering", ov(Variant::from(false)))],
                )
                .await;
                r
            }
            (ADAPTER, "RemoveDevice") => {
                let dev = body
                    .deserialize::<(OwnedObjectPath,)>()
                    .map(|x| x.0.as_str().to_owned())
                    .unwrap_or_default();
                if self.bool_prop(&dev, DEVICE, "Connected") {
                    self.link_down(
                        &dev,
                        "org.bluez.Reason.Local",
                        "Connection terminated by local host",
                    )
                    .await;
                }
                self.emit_removed(&dev).await;
                self.conn.reply(&hdr, &()).await
            }
            (DEVICE, "Connect") => {
                if self.st.lock().unwrap().slow_connect.contains(&path) {
                    self.st
                        .lock()
                        .unwrap()
                        .held_connect
                        .insert(path.clone(), msg.clone());
                    return;
                }
                if self.bool_prop(&path, DEVICE, "Connected") {
                    self.st.lock().unwrap().stuck_connect.push(msg.clone());
                    return;
                }
                let mode = self.st.lock().unwrap().connect_mode.get(&path).copied();
                match mode {
                    Some(ConnectMode::Fail) => {
                        self.reply_err(&msg, "org.bluez.Error.Failed", "Page Timeout")
                            .await;
                        return;
                    }
                    Some(ConnectMode::NoDiscovery) => {
                        self.emit_changed(
                            &path,
                            DEVICE,
                            vec![("Connected", ov(Variant::from(true)))],
                        )
                        .await;
                        self.st
                            .lock()
                            .unwrap()
                            .held_reply
                            .insert(path.clone(), msg.clone());
                        return;
                    }
                    _ => self.link_up(&path).await,
                }
                match mode {
                    Some(ConnectMode::SignalFirst | ConnectMode::AlreadyConnected) => {
                        self.st
                            .lock()
                            .unwrap()
                            .held_reply
                            .insert(path.clone(), msg.clone());
                        return;
                    }
                    _ => self.conn.reply(&hdr, &()).await,
                }
            }
            (DEVICE, "Disconnect") => {
                let pending = self.st.lock().unwrap().held_reply.remove(&path);
                if let Some(c) = pending {
                    self.reply_err(&c, "org.bluez.Error.Failed", "le-connection-abort-by-local")
                        .await;
                }
                let held = self.st.lock().unwrap().held_connect.remove(&path);
                if let Some(c) = held {
                    self.reply_err(&c, "org.bluez.Error.Failed", "le-connection-abort-by-local")
                        .await;
                    self.conn.reply(&hdr, &()).await
                } else if self.bool_prop(&path, DEVICE, "Connected") {
                    self.link_down(
                        &path,
                        "org.bluez.Reason.Local",
                        "Connection terminated by local host",
                    )
                    .await;
                    self.conn.reply(&hdr, &()).await
                } else {
                    self.reply_err(&msg, "org.bluez.Error.NotConnected", "Not Connected")
                        .await;
                    return;
                }
            }
            (DEVICE, "Pair") => {
                self.pair(&msg, &path).await;
                return;
            }
            ("org.bluez.AgentManager1", "RegisterAgent") => {
                let agent = body
                    .deserialize::<(OwnedObjectPath, String)>()
                    .map(|x| x.0.as_str().to_owned())
                    .unwrap_or_default();
                let sender = hdr
                    .sender()
                    .map(|s| s.as_str().to_owned())
                    .unwrap_or_default();
                self.st.lock().unwrap().agent = Some((sender, agent));
                self.conn.reply(&hdr, &()).await
            }
            ("org.bluez.AgentManager1", "UnregisterAgent") => {
                {
                    let mut st = self.st.lock().unwrap();
                    st.agent = None;
                    st.default_agent = None;
                }
                self.conn.reply(&hdr, &()).await
            }
            (AGENT_MGR, "RequestDefaultAgent") => {
                let agent = self.st.lock().unwrap().agent.clone();
                match agent {
                    Some(a) => {
                        self.st.lock().unwrap().default_agent = Some(a);
                        self.conn.reply(&hdr, &()).await
                    }
                    None => {
                        self.reply_err(&msg, "org.bluez.Error.DoesNotExist", "No such agent")
                            .await;
                        return;
                    }
                }
            }
            (GATT_MGR, "RegisterApplication") => {
                let app = body
                    .deserialize::<(OwnedObjectPath, HashMap<String, OwnedVariant>)>()
                    .map(|x| x.0.as_str().to_owned())
                    .unwrap_or_default();
                let sender = hdr
                    .sender()
                    .map(|s| s.as_str().to_owned())
                    .unwrap_or_default();
                // bluetoothd reads the whole tree before answering.
                let tree = self.managed(&sender, &app).await;
                self.st.lock().unwrap().apps.push((sender, app, tree));
                self.conn.reply(&hdr, &()).await
            }
            (GATT_MGR, "UnregisterApplication") => {
                let app = body
                    .deserialize::<(OwnedObjectPath,)>()
                    .map(|x| x.0.as_str().to_owned())
                    .unwrap_or_default();
                let found = {
                    let mut st = self.st.lock().unwrap();
                    let before = st.apps.len();
                    st.apps.retain(|(_, p, _)| *p != app);
                    st.apps.len() < before
                };
                if !found {
                    self.reply_err(&msg, "org.bluez.Error.DoesNotExist", "Does Not Exist")
                        .await;
                    return;
                }
                self.conn.reply(&hdr, &()).await
            }
            (ADV_MGR, "RegisterAdvertisement") => {
                let adv = body
                    .deserialize::<(OwnedObjectPath, HashMap<String, OwnedVariant>)>()
                    .map(|x| x.0.as_str().to_owned())
                    .unwrap_or_default();
                let sender = hdr
                    .sender()
                    .map(|s| s.as_str().to_owned())
                    .unwrap_or_default();
                // GDBusClient asks the advertisement's own path for its objects.
                let tree = self.managed(&sender, &adv).await;
                let p = tree
                    .iter()
                    .find(|(k, _)| k.as_str() == adv)
                    .and_then(|(_, i)| i.get(ADV))
                    .cloned();
                let Some(p) = p else {
                    self.reply_err(&msg, "org.bluez.Error.Failed", "no advertisement object")
                        .await;
                    return;
                };
                self.st.lock().unwrap().advs.push((sender, adv, p));
                self.conn.reply(&hdr, &()).await
            }
            (ADV_MGR, "UnregisterAdvertisement") => {
                let adv = body
                    .deserialize::<(OwnedObjectPath,)>()
                    .map(|x| x.0.as_str().to_owned())
                    .unwrap_or_default();
                let found = {
                    let mut st = self.st.lock().unwrap();
                    let before = st.advs.len();
                    st.advs.retain(|(_, p, _)| *p != adv);
                    st.advs.len() < before
                };
                if !found {
                    self.reply_err(&msg, "org.bluez.Error.DoesNotExist", "Does Not Exist")
                        .await;
                    return;
                }
                self.conn.reply(&hdr, &()).await
            }
            (CHR, "ReadValue") | (DSC, "ReadValue") => {
                let v = self
                    .st
                    .lock()
                    .unwrap()
                    .objects
                    .get(&path)
                    .and_then(|i| i.get(&iface))
                    .and_then(|p| p.get("Value"))
                    .and_then(|v| Vec::<u8>::try_from(v.try_clone().ok()?).ok())
                    .unwrap_or_default();
                if iface == CHR {
                    // BlueZ updates the cached Value (and signals it) before replying.
                    self.notify_value(&path, &v).await;
                }
                self.conn.reply(&hdr, &(v,)).await
            }
            (CHR, "WriteValue") | (DSC, "WriteValue") => {
                let (v, opts): (Vec<u8>, HashMap<String, OwnedVariant>) =
                    body.deserialize().unwrap_or_default();
                let typ = opts
                    .get("type")
                    .and_then(|t| String::try_from(t.try_clone().ok()?).ok());
                {
                    let mut st = self.st.lock().unwrap();
                    st.writes.push((path.clone(), v.clone(), typ));
                    if let Some(p) = st.objects.get_mut(&path).and_then(|i| i.get_mut(&iface)) {
                        p.insert("Value".into(), ov(Variant::from(v)));
                    }
                }
                self.conn.reply(&hdr, &()).await
            }
            (CHR, "AcquireNotify") => {
                if self.st.lock().unwrap().acquire_in_progress.contains(&path) {
                    self.reply_err(&msg, "org.bluez.Error.InProgress", "In Progress")
                        .await;
                    return;
                }
                let (ours, theirs) = UnixDatagram::pair().expect("socketpair");
                self.st.lock().unwrap().socks.insert(path.clone(), ours);
                let fd = zbus::OwnedFd::from(std::os::fd::OwnedFd::from(theirs));
                self.conn.reply(&hdr, &(fd, 247u16)).await
            }
            (CHR, "StartNotify") => {
                self.st.lock().unwrap().started.insert(path.clone());
                self.conn.reply(&hdr, &()).await
            }
            (CHR, "StopNotify") => {
                self.st.lock().unwrap().started.remove(&path);
                self.conn.reply(&hdr, &()).await
            }
            _ => {
                self.reply_err(&msg, "org.freedesktop.DBus.Error.UnknownMethod", "mock")
                    .await;
                return;
            }
        };
        if let Err(e) = r {
            eprintln!("mock reply failed: {e}");
        }
    }

    /// `GetManagedObjects` on one of the backend's objects.
    async fn managed(&self, sender: &str, path: &str) -> HashMap<OwnedObjectPath, Ifaces> {
        let r = self
            .conn
            .call_method(Some(sender), path, Some(OM), "GetManagedObjects", &())
            .await
            .expect("GetManagedObjects on the backend");
        r.body().deserialize().expect("managed objects")
    }

    /// Remove one interface of an object (`InterfacesRemoved`).
    async fn remove_iface(&self, path: &str, iface: &str) {
        if let Some(i) = self.st.lock().unwrap().objects.get_mut(path) {
            i.remove(iface);
        }
        let msg = Message::signal("/", OM, "InterfacesRemoved")
            .build(&(ObjectPath::try_from(path).expect("path"), vec![iface]))
            .expect("signal");
        self.conn.send(&msg).await.expect("send");
    }

    /// Add one interface to an object (`InterfacesAdded`).
    async fn add_iface(&self, path: &str, iface: &str, p: PropMap) {
        self.st
            .lock()
            .unwrap()
            .objects
            .entry(path.to_owned())
            .or_default()
            .insert(iface.to_owned(), p.clone());
        let mut i = Ifaces::new();
        i.insert(iface.to_owned(), p);
        let msg = Message::signal("/", OM, "InterfacesAdded")
            .build(&(ObjectPath::try_from(path).expect("path"), i))
            .expect("signal");
        self.conn.send(&msg).await.expect("send");
    }

    /// bluetoothd restart: everything registered with it is gone.
    async fn restart(&self) {
        {
            let mut st = self.st.lock().unwrap();
            st.apps.clear();
            st.advs.clear();
            st.agent = None;
            st.default_agent = None;
        }
        self.conn.release_name("org.bluez").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.conn.request_name("org.bluez").await.unwrap();
    }

    /// The backend's connection name (from its application registration).
    fn backend_name(&self) -> String {
        let st = self.st.lock().unwrap();
        st.apps
            .first()
            .map(|a| a.0.clone())
            .or_else(|| st.advs.first().map(|a| a.0.clone()))
            .expect("nothing registered")
    }

    /// Path of the registered application object with `iface` and `UUID` = `uuid`.
    fn app_object(&self, iface: &str, uuid: &str) -> String {
        let st = self.st.lock().unwrap();
        let (_, _, tree) = st.apps.first().expect("no application");
        tree.iter()
            .find(|(_, i)| {
                i.get(iface)
                    .and_then(|p| p.get("UUID"))
                    .and_then(|v| String::try_from(v.clone()).ok())
                    .is_some_and(|u| u == uuid)
            })
            .map(|(p, _)| p.as_str().to_owned())
            .expect("object not found")
    }

    fn options(device: &str, offset: u16, mtu: u16) -> HashMap<&'static str, Variant<'static>> {
        let mut o: HashMap<&'static str, Variant<'static>> = HashMap::new();
        o.insert(
            "device",
            Variant::from(ObjectPath::try_from(device.to_owned()).expect("path")),
        );
        o.insert("link", Variant::from("LE"));
        o.insert("mtu", Variant::from(mtu));
        if offset > 0 {
            o.insert("offset", Variant::from(offset));
        }
        o
    }

    /// A remote Central's `ReadValue` (through bluetoothd).
    async fn client_read(&self, path: &str, device: &str, offset: u16) -> Result<Vec<u8>, String> {
        let iface = if path.contains("/desc") { DSC } else { CHR };
        let r = self
            .conn
            .call_method(
                Some(self.backend_name().as_str()),
                path,
                Some(iface),
                "ReadValue",
                &(Self::options(device, offset, 185),),
            )
            .await
            .map_err(|e| e.to_string())?;
        r.body().deserialize::<Vec<u8>>().map_err(|e| e.to_string())
    }

    /// A remote Central's write. `no_reply`: bluetoothd's call for characteristics that allow
    /// write-without-response (it answers the client itself).
    async fn client_write(
        &self,
        path: &str,
        device: &str,
        offset: u16,
        value: &[u8],
        no_reply: bool,
    ) -> Result<(), String> {
        let body = (value.to_vec(), Self::options(device, offset, 185));
        let dest = self.backend_name();
        if no_reply {
            let msg = Message::method_call(path, "WriteValue")
                .destination(dest.as_str())
                .interface(CHR)
                .with_flags(Flags::NO_REPLY_EXPECTED)
                .build(&body)
                .map_err(|e| e.to_string())?;
            return self.conn.send(&msg).await.map_err(|e| e.to_string());
        }
        self.conn
            .call_method(Some(dest.as_str()), path, Some(CHR), "WriteValue", &body)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// A remote Central enables notifications: bluetoothd's `AcquireNotify`.
    async fn client_acquire(
        &self,
        path: &str,
        device: &str,
        mtu: u16,
    ) -> (tokio::net::UnixDatagram, u16) {
        let r = self
            .conn
            .call_method(
                Some(self.backend_name().as_str()),
                path,
                Some(CHR),
                "AcquireNotify",
                &(Self::options(device, 0, mtu),),
            )
            .await
            .expect("AcquireNotify");
        let (fd, mtu): (zbus::OwnedFd, u16) = r.body().deserialize().expect("fd, mtu");
        let s = UnixDatagram::from(std::os::fd::OwnedFd::from(fd));
        s.set_nonblocking(true).unwrap();
        (tokio::net::UnixDatagram::from_std(s).unwrap(), mtu)
    }

    async fn client_call(&self, path: &str, member: &str) -> Result<(), String> {
        self.conn
            .call_method(
                Some(self.backend_name().as_str()),
                path,
                Some(CHR),
                member,
                &(),
            )
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// bluetoothd asks the default agent (incoming pairing). `Ok(None)` = empty reply.
    async fn agent_call<B>(&self, member: &str, body: &B) -> Result<Option<u32>, String>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        let (sender, path) = self
            .st
            .lock()
            .unwrap()
            .default_agent
            .clone()
            .ok_or("no default agent")?;
        let r = self
            .conn
            .call_method(
                Some(sender.as_str()),
                path.as_str(),
                Some(AGENT),
                member,
                body,
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(r.body().deserialize::<u32>().ok())
    }

    /// bluetoothd drops an advertisement by itself and tells its owner.
    async fn release_adv(&self, path: &str) {
        let owner = {
            let mut st = self.st.lock().unwrap();
            let owner = st.advs.iter().find(|a| a.1 == path).map(|a| a.0.clone());
            st.advs.retain(|a| a.1 != path);
            owner
        };
        let owner = owner.expect("advertisement not registered");
        let msg = Message::method_call(path, "Release")
            .destination(owner.as_str())
            .interface(ADV)
            .with_flags(Flags::NO_REPLY_EXPECTED)
            .build(&())
            .expect("Release");
        self.conn.send(&msg).await.expect("send");
    }

    fn adv_prop<T>(&self, path_part: &str, name: &str) -> Option<T>
    where
        T: TryFrom<OwnedVariant>,
    {
        let st = self.st.lock().unwrap();
        let (_, _, p) = st.advs.iter().find(|a| a.1.contains(path_part))?;
        T::try_from(p.get(name)?.clone()).ok()
    }

    async fn pair(&self, msg: &Message, dev: &str) {
        let (agent, mode) = {
            let st = self.st.lock().unwrap();
            (st.agent.clone(), st.pair.get(dev).copied())
        };
        let Some((sender, apath)) = agent else {
            self.reply_err(msg, "org.bluez.Error.Failed", "No agent")
                .await;
            return;
        };
        let devp = ObjectPath::try_from(dev).expect("path");
        let agent = |m: &'static str| (sender.clone(), apath.clone(), m);
        let ok = match mode {
            Some(PairMode::Passkey(expect)) => {
                let (s, p, m) = agent("RequestPasskey");
                let r = self
                    .conn
                    .call_method(
                        Some(s.as_str()),
                        p.as_str(),
                        Some("org.bluez.Agent1"),
                        m,
                        &(&devp,),
                    )
                    .await;
                let got = r
                    .as_ref()
                    .ok()
                    .and_then(|r| r.body().deserialize::<u32>().ok());
                self.st
                    .lock()
                    .unwrap()
                    .agent_answers
                    .push(format!("{m} -> {got:?} {:?}", r.as_ref().err()));
                got == Some(expect)
            }
            Some(PairMode::Confirm(passkey)) => {
                let (s, p, m) = agent("RequestConfirmation");
                let r = self
                    .conn
                    .call_method(
                        Some(s.as_str()),
                        p.as_str(),
                        Some("org.bluez.Agent1"),
                        m,
                        &(&devp, passkey),
                    )
                    .await;
                self.st
                    .lock()
                    .unwrap()
                    .agent_answers
                    .push(format!("{m} -> {:?}", r.as_ref().map(|_| ())));
                r.is_ok()
            }
            None => true,
        };
        if ok {
            self.emit_changed(
                dev,
                DEVICE,
                vec![
                    ("Paired", ov(Variant::from(true))),
                    ("Bonded", ov(Variant::from(true))),
                ],
            )
            .await;
            let _ = self.conn.reply(&msg.header(), &()).await;
        } else {
            self.reply_err(
                msg,
                "org.bluez.Error.AuthenticationRejected",
                "Authentication Rejected",
            )
            .await;
        }
    }
}

// ───────────────────────────── observers ─────────────────────────────

#[derive(Default)]
struct Sink(Mutex<Vec<CoreEvent>>);
impl EventSink for Sink {
    fn emit(&self, ev: CoreEvent) {
        self.0.lock().unwrap().push(ev);
    }
}
impl Sink {
    fn conn_events(&self, addr: &str) -> Vec<ConnectionInfo> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                CoreEvent::CentralConnection(c) if c.address == addr => Some(c.clone()),
                _ => None,
            })
            .collect()
    }
}

#[derive(Default)]
struct Log(Mutex<Vec<LogDraft>>);
impl PacketLog for Log {
    fn log(&self, entry: LogDraft) {
        self.0.lock().unwrap().push(entry);
    }
}
impl Log {
    fn all(&self) -> Vec<LogDraft> {
        self.0.lock().unwrap().clone()
    }
    fn count(&self, dir: LogDir, op: LogOp, handle: u16) -> usize {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d.dir == dir && d.op == op && d.handle == Some(handle))
            .count()
    }
    fn has_message(&self, op: LogOp, needle: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .iter()
            .any(|d| d.op == op && d.message.as_deref().is_some_and(|m| m.contains(needle)))
    }
}

async fn wait_for(mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

/// Per address: `(connecting (connected update*)? disconnected)*`.
fn order_ok(events: &[ConnectionInfo]) -> bool {
    let mut s = 0; // 0 idle, 1 connecting, 2 connected
    for e in events {
        s = match (s, e.state) {
            (0, ConnectionState::Connecting) => 1,
            (1 | 2, ConnectionState::Connected) => 2,
            (1 | 2, ConnectionState::Disconnected) => 0,
            _ => return false,
        };
    }
    s != 1
}

// ───────────────────────────── the test ─────────────────────────────

#[test]
fn central_against_mock_bluez() {
    let Some((_daemon, address)) = start_daemon() else {
        eprintln!("skipped: dbus-daemon not available");
        return;
    };
    // SAFETY: set before any other thread of this test binary exists (the runtime is built
    // below; this binary has a single test).
    unsafe {
        std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", &address);
    }
    let adapter = std::env::var("BLEWORKER_ADAPTER").unwrap_or_else(|_| "hci0".into());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        let mock = Mock::start(&adapter).await;
        scenario(&mock).await;
        adopt_scenario(&mock).await;
        peripheral_scenario(&mock, &adapter).await;
    });
}

async fn scenario(mock: &Mock) {
    let a_str = "C0:11:22:33:44:01";
    let b_str = "C0:11:22:33:44:02";
    let dev_a = mock.add_device(a_str, "Mock A");
    let dev_b = mock.add_device(b_str, "Mock B");
    mock.st.lock().unwrap().slow_connect.insert(dev_b.clone());
    let a = BtAddr::parse(a_str).unwrap();
    let b = BtAddr::parse(b_str).unwrap();

    let sink = Arc::new(Sink::default());
    let log = Arc::new(Log::default());
    let backend = LinuxBackend::new(BackendContext {
        events: sink.clone(),
        log: log.clone(),
    });
    let info = backend.adapter_info().await.unwrap();
    assert!(info.available && info.radio_on, "{info:?}");

    // ── unknown device ──
    let e = backend
        .central_connect(
            BtAddr::parse("C0:11:22:33:44:99").unwrap(),
            ConnectOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);

    // ── connect + discover: the tree and handles of the contract fixture ──
    let info = backend
        .central_connect(a, ConnectOptions::default())
        .await
        .expect("connect");
    assert_eq!(info.state, ConnectionState::Connected);
    assert_eq!(info.name.as_deref(), Some("Mock A"));
    assert_eq!(info.mtu, Some(247));
    let services = info.services.clone().expect("services");
    assert_eq!(services.len(), 2);
    assert_eq!((services[0].handle, services[1].handle), (1, 0x10));
    let lvl = &services[0].characteristics[0];
    assert_eq!(lvl.handle, 2, "declaration handle, as BlueZ reports it");
    assert_eq!(lvl.user_description.as_deref(), Some("Battery Level"));
    assert_eq!(
        lvl.descriptors.iter().map(|d| d.handle).collect::<Vec<_>>(),
        vec![4, 5]
    );
    let rx = &services[1].characteristics[0];
    assert_eq!(rx.handle, 0x11);
    let ind = &services[1].characteristics[1];
    assert_eq!(ind.handle, 0x14);
    assert!(log.has_message(LogOp::Connect, "connected, MTU 247, 2 services, 3 chars"));

    // ── read / write / descriptors ──
    assert_eq!(backend.central_read(a, 2).await.unwrap(), vec![87]);
    backend.central_write(a, 0x11, &[1, 2], true).await.unwrap();
    backend.central_write(a, 0x11, &[3], false).await.unwrap();
    {
        let w = mock.st.lock().unwrap().writes.clone();
        assert_eq!(w[0].1, vec![1, 2]);
        assert_eq!(w[0].2.as_deref(), Some("request"));
        assert_eq!(w[1].2.as_deref(), Some("command"));
    }
    assert_eq!(
        backend.central_read_descriptor(a, 2, 5).await.unwrap(),
        b"Battery Level".to_vec()
    );
    let e = backend
        .central_write_descriptor(a, 2, 4, &[1, 0])
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Unsupported);
    let e = backend.central_read(a, 3).await.unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::NotFound,
        "the value handle (declaration + 1) is not a characteristic key"
    );

    // ── notifications via AcquireNotify ──
    let mut hub = backend.subscribe_notifications();
    backend
        .central_subscribe(a, 2, SubscribeMode::Notify)
        .await
        .expect("subscribe");
    let lvl_path = format!("{dev_a}/service0001/char0002");
    assert!(wait_for(|| mock.notify_fd(&lvl_path, &[86])).await);
    assert!(mock.notify_fd(&lvl_path, &[85]));
    assert!(wait_for(|| log.count(LogDir::Rx, LogOp::Notify, 2) == 2).await);
    let n = hub.recv().await.unwrap();
    assert_eq!(
        (n.handle, n.value.clone(), n.is_indication),
        (2, vec![86], false)
    );
    // A read's Value echo is not a notification on the acquired socket path.
    backend.central_read(a, 2).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(log.count(LogDir::Rx, LogOp::Notify, 2), 2);

    // ── StartNotify fallback (another client holds a session) + read echo filtered ──
    let rx_path = format!("{dev_a}/service0010/char0011");
    mock.st
        .lock()
        .unwrap()
        .acquire_in_progress
        .insert(rx_path.clone());
    backend
        .central_subscribe(a, 0x11, SubscribeMode::Notify)
        .await
        .expect("subscribe fallback");
    assert!(mock.st.lock().unwrap().started.contains(&rx_path));
    mock.notify_value(&rx_path, &[0xAA]).await;
    assert!(wait_for(|| log.count(LogDir::Rx, LogOp::Notify, 0x11) == 1).await);
    let v = backend.central_read(a, 0x11).await.unwrap();
    assert_eq!(v, vec![0xAA]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        log.count(LogDir::Rx, LogOp::Notify, 0x11),
        1,
        "the read's Value echo was reported as a notification"
    );
    mock.notify_value(&rx_path, &[0xAA]).await;
    assert!(wait_for(|| log.count(LogDir::Rx, LogOp::Notify, 0x11) == 2).await);
    backend
        .central_subscribe(a, 0x11, SubscribeMode::None)
        .await
        .unwrap();
    assert!(!mock.st.lock().unwrap().started.contains(&rx_path));

    // Indicate.
    let e = backend
        .central_subscribe(a, 0x14, SubscribeMode::Notify)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    backend
        .central_subscribe(a, 0x14, SubscribeMode::Indicate)
        .await
        .unwrap();
    let ind_path = format!("{dev_a}/service0010/char0014");
    assert!(mock.notify_fd(&ind_path, &[7]));
    assert!(wait_for(|| log.count(LogDir::Rx, LogOp::Indicate, 0x14) == 1).await);

    // ── MTU change ──
    mock.emit_changed(&lvl_path, CHR, vec![("MTU", ov(Variant::from(185u16)))])
        .await;
    assert!(wait_for(|| log.has_message(LogOp::Mtu, "MTU 185")).await);
    let conns = backend.central_connections().await.unwrap();
    assert_eq!(conns[0].mtu, Some(185));

    // ── discover (uncached note) ──
    let again = backend.central_discover(a, false).await.unwrap();
    assert_eq!(again, services);
    assert!(log.has_message(LogOp::Discover, "cannot be forced"));

    // ── pairing: passkey from the PIN, never logged ──
    mock.st
        .lock()
        .unwrap()
        .pair
        .insert(dev_a.clone(), PairMode::Passkey(123_456));
    backend
        .central_pair(a, Some("123456".into()))
        .await
        .expect("pair");
    assert!(log.has_message(LogOp::Pair, "pair (with PIN)"));
    assert!(log.has_message(LogOp::Pair, "paired"));
    assert!(
        !log.all()
            .iter()
            .any(|d| d.message.as_deref().is_some_and(|m| m.contains("123456"))),
        "the PIN was logged"
    );
    assert!(
        wait_for(|| backend_paired(&sink, a_str)).await,
        "no paired update"
    );
    assert_eq!(mock.st.lock().unwrap().agent, None, "agent left registered");
    // Already paired.
    backend.central_pair(a, None).await.unwrap();
    assert!(log.has_message(LogOp::Pair, "already paired"));

    // ── link loss with the Disconnected reason ──
    mock.link_down(
        &dev_a,
        "org.bluez.Reason.Remote",
        "Connection terminated by remote user",
    )
    .await;
    assert!(
        wait_for(|| log.has_message(
            LogOp::Disconnect,
            "link lost (Connection terminated by remote user)"
        ))
        .await
    );
    assert!(backend.central_connections().await.unwrap().is_empty());

    // ── reconnect without discovery, then discover ──
    let info = backend
        .central_connect(
            a,
            ConnectOptions {
                timeout_ms: None,
                discover: Some(false),
            },
        )
        .await
        .unwrap();
    assert!(info.services.is_none());
    assert!(info.paired);
    let e = backend.central_read(a, 2).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "no handles before discovery");
    backend.central_discover(a, true).await.unwrap();
    backend.central_read(a, 2).await.unwrap();

    // ── unpair removes the device (and its connection) ──
    backend.central_unpair(a).await.unwrap();
    assert!(log.has_message(LogOp::Pair, "unpaired"));
    assert!(log.has_message(LogOp::Pair, "scan again"));
    assert!(wait_for(|| log.has_message(LogOp::Disconnect, "(unpair)")).await);
    let e = backend
        .central_connect(a, ConnectOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "device object gone");

    // ── numeric comparison and a missing PIN (device B) ──
    mock.st
        .lock()
        .unwrap()
        .pair
        .insert(dev_b.clone(), PairMode::Confirm(4711));
    backend.central_pair(b, None).await.unwrap();
    assert!(log.has_message(LogOp::Pair, "numeric comparison 004711 (accepted)"));
    mock.emit_changed(&dev_b, DEVICE, vec![("Paired", ov(Variant::from(false)))])
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    mock.st
        .lock()
        .unwrap()
        .pair
        .insert(dev_b.clone(), PairMode::Passkey(1));
    let e = backend.central_pair(b, None).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument, "{e}");
    assert!(e.message.contains("pass a pin"), "{e}");

    // ── cancel a pending connect (B never answers Connect) ──
    let be = Arc::new(backend);
    let be2 = be.clone();
    let pending =
        tokio::spawn(async move { be2.central_connect(b, ConnectOptions::default()).await });
    assert!(wait_for(|| mock.st.lock().unwrap().held_connect.contains_key(&dev_b)).await);
    be.central_disconnect(b).await.unwrap();
    let e = pending.await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::Cancelled, "{e}");
    assert!(log.has_message(LogOp::Disconnect, "connect cancelled"));

    // ── timeout (B again) → BlueZ Disconnect cancels it ──
    let e = be
        .central_connect(
            b,
            ConnectOptions {
                timeout_ms: Some(300),
                discover: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Timeout);
    assert!(wait_for(|| !mock.st.lock().unwrap().held_connect.contains_key(&dev_b)).await);

    // ── bluetoothd restart: connections end, the adapter comes back ──
    mock.st.lock().unwrap().slow_connect.clear();
    be.central_connect(b, ConnectOptions::default())
        .await
        .unwrap();
    mock.conn.release_name("org.bluez").await.unwrap();
    assert!(
        wait_for(|| log.has_message(
            LogOp::Disconnect,
            "link lost (the Bluetooth service (bluetoothd) stopped)"
        ))
        .await
    );
    assert!(be.central_connections().await.unwrap().is_empty());
    mock.link_down(&dev_b, "org.bluez.Reason.Local", "").await;
    mock.conn.request_name("org.bluez").await.unwrap();
    assert!(wait_for(|| be_available(&sink)).await, "adapter not back");
    be.central_connect(b, ConnectOptions::default())
        .await
        .unwrap();

    // ── shutdown disconnects what we connected ──
    be.shutdown().await;
    assert!(log.has_message(LogOp::Disconnect, "disconnected (shutdown)"));
    assert!(!mock.bool_prop(&dev_b, DEVICE, "Connected"));

    for addr in [a_str, b_str] {
        let ev = sink.conn_events(addr);
        let states: Vec<_> = ev.iter().map(|e| e.state).collect();
        assert!(order_ok(&ev), "{addr}: {states:?}");
    }
    // Failures are logged as errors; nothing else is.
    assert!(log.all().iter().all(|d| d.ok == (d.dir != LogDir::Error)));
    if std::env::var("BLEWORKER_MOCK_VERBOSE").is_ok() {
        for d in log.all() {
            eprintln!(
                "{:?}/{:?}/{:?} h={:?} v={:?} {:?}",
                d.role, d.dir, d.op, d.handle, d.value, d.message
            );
        }
        eprintln!("agent: {:?}", mock.st.lock().unwrap().agent_answers);
    }
}

/// Links BlueZ already had (another client) are used without `Device1.Connect` and never
/// `Device1.Disconnect`ed by us; only links our `Connect` opened (Ok reply) are.
async fn adopt_scenario(mock: &Mock) {
    let c_str = "C0:11:22:33:44:03"; // already connected, services resolved
    let d_str = "C0:11:22:33:44:04"; // already connected, discovery never finishes
    let e_str = "C0:11:22:33:44:05"; // Connected=true arrives before the Connect reply
    let f_str = "C0:11:22:33:44:06"; // ordinary
    let g_str = "C0:11:22:33:44:07"; // Connect answers AlreadyConnected (after the link is up)
    let h_str = "C0:11:22:33:44:08"; // timeouts and a failing Connect
    let dev_c = mock.add_connected_device(c_str, "Mock C", true);
    let dev_d = mock.add_connected_device(d_str, "Mock D", false);
    let dev_e = mock.add_device(e_str, "Mock E");
    let dev_f = mock.add_device(f_str, "Mock F");
    let dev_g = mock.add_device(g_str, "Mock G");
    let dev_h = mock.add_device(h_str, "Mock H");
    {
        let mut st = mock.st.lock().unwrap();
        st.connect_mode
            .insert(dev_e.clone(), ConnectMode::SignalFirst);
        st.connect_mode
            .insert(dev_g.clone(), ConnectMode::AlreadyConnected);
    }
    let [c, d, e, f, g, h] =
        [c_str, d_str, e_str, f_str, g_str, h_str].map(|s| BtAddr::parse(s).unwrap());
    let kept_before = "link kept: it existed before BLEWorker connected";

    let sink = Arc::new(Sink::default());
    let log = Arc::new(Log::default());
    let be = Arc::new(LinuxBackend::new(BackendContext {
        events: sink.clone(),
        log: log.clone(),
    }));
    let info = be.adapter_info().await.unwrap();
    assert!(info.available, "{info:?}");

    // ── adopt an existing link: no Connect; tree, read, subscribe work ──
    let info = tokio::time::timeout(
        Duration::from_secs(5),
        be.central_connect(c, ConnectOptions::default()),
    )
    .await
    .expect("connect to a connected device hangs")
    .expect("adopt");
    assert_eq!(info.state, ConnectionState::Connected);
    assert_eq!(info.mtu, Some(247));
    let services = info.services.clone().expect("services");
    assert_eq!(services.len(), 2);
    assert_eq!(
        services[0].characteristics[0].user_description.as_deref(),
        Some("Battery Level")
    );
    assert_eq!(
        mock.device_calls("Connect", &dev_c),
        0,
        "Connect was called"
    );
    assert!(mock.st.lock().unwrap().stuck_connect.is_empty());
    assert_eq!(be.central_read(c, 2).await.unwrap(), vec![87]);
    be.central_subscribe(c, 2, SubscribeMode::Notify)
        .await
        .expect("subscribe");
    let lvl_c = format!("{dev_c}/service0001/char0002");
    assert!(wait_for(|| mock.notify_fd(&lvl_c, &[42])).await);
    assert!(wait_for(|| log.count(LogDir::Rx, LogOp::Notify, 2) == 1).await);

    // ── our disconnect keeps the link (and releases our notify socket) ──
    be.central_disconnect(c).await.unwrap();
    assert_eq!(
        mock.device_calls("Disconnect", &dev_c),
        0,
        "Disconnect was called"
    );
    assert!(mock.bool_prop(&dev_c, DEVICE, "Connected"));
    assert!(log.has_message(LogOp::Disconnect, kept_before));
    assert!(log.has_message(
        LogOp::Disconnect,
        &format!("run `bluetoothctl disconnect {c_str}` to drop it")
    ));
    assert!(
        wait_for(|| !mock.notify_fd(&lvl_c, &[1])).await,
        "notify socket still open"
    );
    assert!(be.central_connections().await.unwrap().is_empty());
    let last = sink.conn_events(c_str).last().cloned().unwrap();
    assert_eq!(last.state, ConnectionState::Disconnected);
    // Adopted again (the link is still up).
    be.central_connect(c, ConnectOptions::default())
        .await
        .expect("adopt again");
    assert_eq!(mock.device_calls("Connect", &dev_c), 0);

    // ── failure on an adopted link (discovery times out): no Disconnect ──
    let err = be
        .central_connect(
            d,
            ConnectOptions {
                timeout_ms: Some(300),
                discover: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Timeout, "{err}");
    assert_eq!(mock.device_calls("Connect", &dev_d), 0);
    assert_eq!(mock.device_calls("Disconnect", &dev_d), 0);
    assert!(mock.bool_prop(&dev_d, DEVICE, "Connected"));
    assert!(log.has_message(LogOp::Connect, kept_before));
    assert!(log.has_message(LogOp::Connect, &format!("bluetoothctl disconnect {d_str}")));
    // Cancelled while waiting for discovery on an adopted link: no Disconnect either.
    let be2 = be.clone();
    let pending =
        tokio::spawn(async move { be2.central_connect(d, ConnectOptions::default()).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    be.central_disconnect(d).await.unwrap();
    let err = pending.await.unwrap().unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled, "{err}");
    assert_eq!(mock.device_calls("Disconnect", &dev_d), 0);
    // Without discovery the adopted link connects at once.
    let info = be
        .central_connect(
            d,
            ConnectOptions {
                timeout_ms: None,
                discover: Some(false),
            },
        )
        .await
        .expect("adopt without discovery");
    assert!(info.services.is_none());
    be.central_disconnect(d).await.unwrap();
    assert_eq!(mock.device_calls("Disconnect", &dev_d), 0);

    // ── Connected=true while our Connect is pending: go on; the Ok reply makes it ours ──
    let info = tokio::time::timeout(
        Duration::from_secs(5),
        be.central_connect(e, ConnectOptions::default()),
    )
    .await
    .expect("did not go on at Connected=true")
    .expect("connect (signal first)");
    assert_eq!(info.services.map(|s| s.len()), Some(2));
    assert_eq!(mock.device_calls("Connect", &dev_e), 1);
    assert!(
        mock.st.lock().unwrap().held_reply.contains_key(&dev_e),
        "the reply was sent before the connect completed"
    );
    assert!(mock.release_connect(&dev_e).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    be.central_disconnect(e).await.unwrap();
    assert_eq!(
        mock.device_calls("Disconnect", &dev_e),
        1,
        "owned link not dropped"
    );
    assert!(!mock.bool_prop(&dev_e, DEVICE, "Connected"));
    // Disconnected before the reply came: the link came up for our Connect → ours.
    be.central_connect(e, ConnectOptions::default())
        .await
        .expect("connect (signal first) again");
    assert_eq!(mock.device_calls("Connect", &dev_e), 2);
    assert!(mock.st.lock().unwrap().held_reply.contains_key(&dev_e));
    be.central_disconnect(e).await.unwrap();
    assert_eq!(
        mock.device_calls("Disconnect", &dev_e),
        2,
        "own link left up"
    );
    assert!(!mock.bool_prop(&dev_e, DEVICE, "Connected"));
    assert!(
        !mock.st.lock().unwrap().held_reply.contains_key(&dev_e),
        "the pending Connect was not answered by the Disconnect"
    );

    // ── our timeout with Connect pending and no link yet → Disconnect (cancels it) ──
    mock.st.lock().unwrap().slow_connect.insert(dev_h.clone());
    let err = be
        .central_connect(
            h,
            ConnectOptions {
                timeout_ms: Some(300),
                discover: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Timeout, "{err}");
    assert_eq!(mock.device_calls("Connect", &dev_h), 1);
    assert_eq!(
        mock.device_calls("Disconnect", &dev_h),
        1,
        "attempt not cancelled"
    );
    assert!(!mock.st.lock().unwrap().held_connect.contains_key(&dev_h));
    mock.st.lock().unwrap().slow_connect.remove(&dev_h);

    // ── our timeout during discovery after the link came up (reply pending) → Disconnect ──
    mock.st
        .lock()
        .unwrap()
        .connect_mode
        .insert(dev_h.clone(), ConnectMode::NoDiscovery);
    let err = be
        .central_connect(
            h,
            ConnectOptions {
                timeout_ms: Some(300),
                discover: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Timeout, "{err}");
    assert_eq!(mock.device_calls("Connect", &dev_h), 2);
    assert_eq!(
        mock.device_calls("Disconnect", &dev_h),
        2,
        "own link left up"
    );
    assert!(!mock.bool_prop(&dev_h, DEVICE, "Connected"));

    // ── Connect fails (no link): no Disconnect ──
    mock.st
        .lock()
        .unwrap()
        .connect_mode
        .insert(dev_h.clone(), ConnectMode::Fail);
    let err = be
        .central_connect(h, ConnectOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotConnected, "{err}");
    assert_eq!(mock.device_calls("Connect", &dev_h), 3);
    assert_eq!(mock.device_calls("Disconnect", &dev_h), 2);

    // ── a late AlreadyConnected reply (we went ahead on Connected=true): adopted ──
    be.central_connect(g, ConnectOptions::default())
        .await
        .expect("connect (AlreadyConnected)");
    assert!(
        mock.st.lock().unwrap().held_reply.contains_key(&dev_g),
        "did not go on at Connected=true"
    );
    assert!(mock.release_connect(&dev_g).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    be.central_disconnect(g).await.unwrap();
    assert_eq!(mock.device_calls("Disconnect", &dev_g), 0);
    assert!(log.has_message(
        LogOp::Disconnect,
        &format!("run `bluetoothctl disconnect {g_str}`")
    ));

    // ── an ordinary (owned) connect and disconnect still Disconnect ──
    be.central_connect(f, ConnectOptions::default())
        .await
        .expect("connect");
    assert_eq!(mock.device_calls("Connect", &dev_f), 1);
    be.central_disconnect(f).await.unwrap();
    assert_eq!(mock.device_calls("Disconnect", &dev_f), 1);
    assert!(!mock.bool_prop(&dev_f, DEVICE, "Connected"));

    // ── shutdown keeps the adopted link (C is connected again) ──
    be.shutdown().await;
    assert_eq!(mock.device_calls("Disconnect", &dev_c), 0);
    assert!(mock.bool_prop(&dev_c, DEVICE, "Connected"));
    assert!(log.has_message(LogOp::Disconnect, "closed (shutdown); link kept"));
    assert!(
        !log.all().iter().any(|d| d
            .message
            .as_deref()
            .is_some_and(|m| m.contains("link kept") && !m.contains(kept_before))),
        "a kept link with another text"
    );
    assert!(mock.st.lock().unwrap().stuck_connect.is_empty());

    for addr in [c_str, d_str, e_str, f_str, g_str, h_str] {
        let ev = sink.conn_events(addr);
        let states: Vec<_> = ev.iter().map(|e| e.state).collect();
        assert!(order_ok(&ev), "{addr}: {states:?}");
    }
    assert!(log.all().iter().all(|d| d.ok == (d.dir != LogDir::Error)));
    if std::env::var("BLEWORKER_MOCK_VERBOSE").is_ok() {
        for d in log.all() {
            eprintln!("{:?}/{:?}/{:?} {:?}", d.role, d.dir, d.op, d.message);
        }
    }
}

fn backend_paired(sink: &Sink, addr: &str) -> bool {
    sink.conn_events(addr)
        .iter()
        .any(|e| e.state == ConnectionState::Connected && e.paired)
}

fn be_available(sink: &Sink) -> bool {
    sink.0.lock().unwrap().iter().rev().find_map(|e| match e {
        CoreEvent::AdapterState(i) => Some(i.available),
        _ => None,
    }) == Some(true)
}

// ───────────────────────────── peripheral ─────────────────────────────

const SVC_A: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
const RW: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e";
const WNR: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";
const BOTH: &str = "6e400004-b5a3-f393-e0a9-e50e24dcca9e";
const NTF: &str = "6e400005-b5a3-f393-e0a9-e50e24dcca9e";
const IND: &str = "6e400006-b5a3-f393-e0a9-e50e24dcca9e";
const SVC_HR: &str = "0000180d-0000-1000-8000-00805f9b34fb";
const HRM: &str = "00002a37-0000-1000-8000-00805f9b34fb";
const SVC_C: &str = "0000aaaa-1111-2222-3333-444455556666";
const CC: &str = "0000aaab-1111-2222-3333-444455556666";
const CLIENT_1: &str = "C0:11:22:33:44:A1";
const CLIENT_2: &str = "C0:11:22:33:44:A2";

fn chr(
    uuid: &str,
    properties: Vec<P>,
    initial: &str,
    desc: Option<&str>,
) -> PeripheralCharacteristic {
    PeripheralCharacteristic {
        uuid: uuid.into(),
        properties,
        initial_value: initial.into(),
        user_description: desc.map(str::to_owned),
    }
}

fn test_profile() -> PeripheralProfile {
    PeripheralProfile {
        id: "p-test".into(),
        name: "BW Mock".into(),
        services: vec![
            PeripheralService {
                uuid: SVC_A.into(),
                characteristics: vec![
                    chr(RW, vec![P::Read, P::Write], "48656C6C6F", Some("Rx")),
                    chr(WNR, vec![P::WriteWithoutResponse], "", None),
                    chr(BOTH, vec![P::Write, P::WriteWithoutResponse], "", None),
                    chr(NTF, vec![P::Read, P::Notify], "00", None),
                    chr(IND, vec![P::Indicate], "", None),
                ],
            },
            PeripheralService {
                uuid: SVC_HR.into(),
                characteristics: vec![chr(HRM, vec![P::Notify], "0040", None)],
            },
            // No room left in the advertisement for this one.
            PeripheralService {
                uuid: SVC_C.into(),
                characteristics: vec![chr(CC, vec![P::Read], "01", None)],
            },
        ],
        responders: vec![
            PeripheralResponder {
                on_write_char: RW.into(),
                r#match: Some("01*".into()),
                notify_char: NTF.into(),
                response: ResponderResponse::Fixed {
                    value: "AABB".into(),
                },
                delay_ms: 0,
            },
            PeripheralResponder {
                on_write_char: BOTH.into(),
                r#match: None,
                notify_char: IND.into(),
                response: ResponderResponse::Echo,
                delay_ms: 50,
            },
        ],
        connectable: true,
        discoverable: true,
    }
}

fn peri_state(sink: &Sink) -> Option<PeripheralState> {
    sink.0.lock().unwrap().iter().rev().find_map(|e| match e {
        CoreEvent::PeripheralState(s) => Some(s.clone()),
        _ => None,
    })
}

fn last_info(sink: &Sink) -> Option<ble_core::types::AdapterInfo> {
    sink.0.lock().unwrap().iter().rev().find_map(|e| match e {
        CoreEvent::AdapterState(i) => Some(i.clone()),
        _ => None,
    })
}

fn subscribers_of(s: &PeripheralState, uuid: &str) -> Vec<String> {
    s.subscribers
        .iter()
        .find(|x| x.char_uuid == uuid)
        .map(|x| x.clients.clone())
        .unwrap_or_default()
}

impl Log {
    fn entries(&self, op: LogOp) -> Vec<LogDraft> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d.op == op)
            .cloned()
            .collect()
    }
    fn count_message(&self, op: LogOp, needle: &str) -> usize {
        self.entries(op)
            .iter()
            .filter(|d| d.message.as_deref().is_some_and(|m| m.contains(needle)))
            .count()
    }
}

async fn recv_packet(s: &tokio::net::UnixDatagram) -> Option<Vec<u8>> {
    let mut b = [0u8; 600];
    let n = tokio::time::timeout(Duration::from_secs(2), s.recv(&mut b))
        .await
        .ok()?
        .ok()?;
    Some(b[..n].to_vec())
}

async fn peripheral_scenario(mock: &Mock, adapter: &str) {
    let sink = Arc::new(Sink::default());
    let log = Arc::new(Log::default());
    let be = LinuxBackend::with_options(
        BackendContext {
            events: sink.clone(),
            log: log.clone(),
        },
        LinuxOptions {
            adapter: Some(adapter.to_owned()),
            default_agent: false,
        },
    );
    let dev1 = format!("{}/dev_{}", mock.adapter, CLIENT_1.replace(':', "_"));
    let dev2 = format!("{}/dev_{}", mock.adapter, CLIENT_2.replace(':', "_"));

    // ── peripheral_supported: role + GattManager1 + LEAdvertisingManager1 ──
    let info = be.adapter_info().await.unwrap();
    assert!(info.available && info.peripheral_supported, "{info:?}");
    mock.remove_iface(&mock.adapter, GATT_MGR).await;
    assert!(wait_for(|| last_info(&sink).is_some_and(|i| !i.peripheral_supported)).await);
    let e = be.peripheral_start(test_profile()).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Unsupported, "{e}");
    assert!(e.message.contains("peripheral role"), "{e}");
    mock.add_iface(&mock.adapter, GATT_MGR, PropMap::new())
        .await;
    assert!(wait_for(|| last_info(&sink).is_some_and(|i| i.peripheral_supported)).await);

    // ── profile checks ──
    let mut reserved = test_profile();
    reserved.services[1].uuid = "00001800-0000-1000-8000-00805f9b34fb".into();
    let e = be.peripheral_start(reserved).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Unsupported);
    assert_eq!(
        e.message,
        "creating service 00001800-0000-1000-8000-00805f9b34fb: not supported"
    );
    let mut bad = test_profile();
    bad.responders[0].notify_char = RW.into();
    assert_eq!(
        be.peripheral_start(bad).await.unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    assert!(mock.st.lock().unwrap().apps.is_empty());

    // ── start: application, agent, advertisement ──
    be.peripheral_start(test_profile()).await.expect("start");
    let state = be.peripheral_state().await.unwrap();
    assert!(state.running);
    assert_eq!(
        state.advertising_status,
        "startedWithoutAllAdvertisementData"
    );
    assert_eq!(state.profile_id.as_deref(), Some("p-test"));
    assert_eq!(state.values.get(RW).map(String::as_str), Some("48656C6C6F"));
    assert_eq!(peri_state(&sink), Some(state.clone()));
    let e = be.peripheral_start(test_profile()).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy);

    // The object tree bluetoothd read.
    {
        let st = mock.st.lock().unwrap();
        assert_eq!(st.apps.len(), 1);
        let tree = &st.apps[0].2;
        let count = |iface: &str| tree.values().filter(|i| i.contains_key(iface)).count();
        assert_eq!((count(SVC), count(CHR), count(DSC)), (3, 7, 1));
        let desc = tree.values().find_map(|i| i.get(DSC)).unwrap();
        assert_eq!(
            Vec::<u8>::try_from(desc["Value"].clone()).unwrap(),
            b"Rx".to_vec()
        );
        let ntf = tree
            .values()
            .filter_map(|i| i.get(CHR))
            .find(|p| String::try_from(p["UUID"].clone()).unwrap() == NTF)
            .unwrap();
        assert_eq!(
            Vec::<String>::try_from(ntf["Flags"].clone()).unwrap(),
            vec!["read".to_owned(), "notify".to_owned()]
        );
        assert!(ntf.contains_key("NotifyAcquired"));
        assert!(!ntf.contains_key("Handle"), "handles are BlueZ' choice");
        assert_eq!(
            (st.agent.clone(), st.default_agent.clone()),
            (None, None),
            "incoming pairing stays with the desktop's agent"
        );
    }
    let svc_a = mock.app_object(SVC, SVC_A);
    let rw = mock.app_object(CHR, RW);
    assert!(rw.starts_with(&format!("{svc_a}/")));
    let wnr = mock.app_object(CHR, WNR);
    let both = mock.app_object(CHR, BOTH);
    let ntf = mock.app_object(CHR, NTF);
    let ind = mock.app_object(CHR, IND);
    let hrm = mock.app_object(CHR, HRM);
    // Advertisement: peripheral, the UUIDs that fit, the profile name, no interval (< 5.77).
    assert_eq!(
        mock.adv_prop::<String>("/peripheral", "Type").as_deref(),
        Some("peripheral")
    );
    assert_eq!(
        mock.adv_prop::<Vec<String>>("/peripheral", "ServiceUUIDs"),
        Some(vec![SVC_A.to_owned(), SVC_HR.to_owned()])
    );
    assert_eq!(
        mock.adv_prop::<String>("/peripheral", "LocalName")
            .as_deref(),
        Some("BW Mock")
    );
    assert_eq!(
        mock.adv_prop::<bool>("/peripheral", "Discoverable"),
        Some(true)
    );
    assert_eq!(mock.adv_prop::<u32>("/peripheral", "MinInterval"), None);
    assert_eq!(
        log.count_message(LogOp::AdvStart, "advertising interval: system default"),
        1
    );
    assert!(log.has_message(
        LogOp::AdvStart,
        &format!("service {SVC_A}: advertising started")
    ));
    assert!(log.has_message(
        LogOp::AdvStart,
        &format!("service {SVC_C}: advertising startedWithoutAllAdvertisementData")
    ));
    assert!(log.has_message(
        LogOp::AdvStart,
        &format!("not advertised (no room in a legacy advertisement): {SVC_C}")
    ));
    assert!(log.has_message(
        LogOp::Pair,
        "incoming pairing is answered by the system's pairing agent"
    ));

    // ── reads: value store, offsets, client address ──
    assert_eq!(
        mock.client_read(&rw, &dev1, 0).await.unwrap(),
        b"Hello".to_vec()
    );
    assert_eq!(
        mock.client_read(&rw, &dev1, 2).await.unwrap(),
        b"llo".to_vec()
    );
    let e = mock.client_read(&rw, &dev1, 6).await.unwrap_err();
    assert!(e.contains("org.bluez.Error.InvalidOffset"), "{e}");
    let reads = log.entries(LogOp::ReadRequest);
    assert_eq!(reads.len(), 3);
    assert_eq!(reads[0].address.as_deref(), Some(CLIENT_1));
    assert_eq!(reads[0].value.as_deref(), Some("48656C6C6F"));
    assert_eq!(reads[0].char_uuid.as_deref(), Some(RW));
    assert_eq!(reads[0].service_uuid.as_deref(), Some(SVC_A));
    assert_eq!(reads[1].message.as_deref(), Some("offset 2"));
    assert_eq!(reads[1].value.as_deref(), Some("6C6C6F"));
    assert!(
        !reads[2].ok
            && reads[2]
                .message
                .as_deref()
                .unwrap()
                .contains("Invalid Offset")
    );
    let desc = format!("{rw}/desc0");
    assert_eq!(
        mock.client_read(&desc, &dev1, 0).await.unwrap(),
        b"Rx".to_vec()
    );
    assert_eq!(
        log.entries(LogOp::ReadRequest).len(),
        3,
        "descriptor reads are not logged"
    );

    // ── writes: offsets, request/command, responders ──
    let (mut s1, mtu) = mock.client_acquire(&ntf, &dev1, 185).await;
    assert_eq!(mtu, 185);
    let (s2, _) = mock.client_acquire(&ntf, &dev2, 64).await;
    assert!(
        wait_for(|| peri_state(&sink).is_some_and(|s| subscribers_of(&s, NTF).len() == 2)).await
    );
    assert!(log.has_message(
        LogOp::Subscribers,
        &format!("1 subscribed client: {CLIENT_1}")
    ));
    assert!(log.has_message(
        LogOp::Subscribers,
        &format!("2 subscribed clients: {CLIENT_1}, {CLIENT_2}")
    ));
    mock.client_write(&rw, &dev1, 0, &[0x01, 0x02], false)
        .await
        .unwrap();
    assert_eq!(recv_packet(&s1).await, Some(vec![0xAA, 0xBB]), "responder");
    assert_eq!(recv_packet(&s2).await, Some(vec![0xAA, 0xBB]));
    assert!(wait_for(|| log.has_message(LogOp::NotifySent, "responder: sent to 2 clients")).await);
    mock.client_write(&rw, &dev1, 2, &[0x03], false)
        .await
        .unwrap();
    let e = mock
        .client_write(&rw, &dev1, 9, &[0x04], false)
        .await
        .unwrap_err();
    assert!(e.contains("InvalidOffset"), "{e}");
    mock.client_write(&wnr, &dev2, 0, &[9], true).await.unwrap();
    mock.client_write(&both, &dev2, 0, &[0x42], true)
        .await
        .unwrap();
    assert!(wait_for(|| log.entries(LogOp::WriteRequest).len() == 5).await);
    // The BOTH write's responder (echo to IND, 50 ms later) finds nobody subscribed yet.
    assert!(wait_for(|| log.has_message(LogOp::NotifySent, "responder: sent to 0 clients")).await);
    let w = log.entries(LogOp::WriteRequest);
    assert_eq!(
        (
            w[0].message.as_deref(),
            w[0].value.as_deref(),
            w[0].address.as_deref()
        ),
        (Some("write"), Some("0102"), Some(CLIENT_1))
    );
    assert_eq!(w[1].message.as_deref(), Some("write, offset 2"));
    assert!(!w[2].ok);
    assert_eq!(w[3].message.as_deref(), Some("write without response"));
    assert!(
        w[4].message
            .as_deref()
            .unwrap()
            .contains("BlueZ does not tell"),
        "{w:?}"
    );
    let st = be.peripheral_state().await.unwrap();
    assert_eq!(st.values.get(RW).map(String::as_str), Some("010203"));
    assert_eq!(st.values.get(BOTH).map(String::as_str), Some("42"));

    // ── notify through the sockets ──
    assert_eq!(be.peripheral_notify(NTF, &[5, 6]).await.unwrap(), 2);
    assert_eq!(recv_packet(&s1).await, Some(vec![5, 6]));
    assert_eq!(recv_packet(&s2).await, Some(vec![5, 6]));
    assert!(log.has_message(LogOp::NotifySent, "sent to 2 clients"));
    let e = be.peripheral_notify(RW, &[1]).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let e = be
        .peripheral_notify("0000beef-0000-1000-8000-00805f9b34fb", &[1])
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);

    // ── indication: counted once confirmed (BlueZ writes 0x01 back) ──
    let (si, _) = mock.client_acquire(&ind, &dev1, 185).await;
    let si = Arc::new(si);
    let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let confirmer = {
        let (si, got) = (si.clone(), got.clone());
        tokio::spawn(async move {
            let mut b = [0u8; 600];
            while let Ok(n) = si.recv(&mut b).await {
                if n == 0 {
                    break;
                }
                got.lock().unwrap().push(b[..n].to_vec());
                let _ = si.send(&[0x01]).await;
            }
        })
    };
    assert_eq!(be.peripheral_notify(IND, &[9]).await.unwrap(), 1);
    mock.client_write(&both, &dev2, 0, &[0x43], true)
        .await
        .unwrap();
    assert!(wait_for(|| got.lock().unwrap().len() == 2).await);
    assert_eq!(got.lock().unwrap()[1], vec![0x43]);
    assert!(
        wait_for(|| log.count_message(LogOp::NotifySent, "responder: sent to 1 client") == 1).await
    );

    // ── unsubscribe: the client closes its socket ──
    drop(s2);
    assert!(
        wait_for(|| peri_state(&sink)
            .is_some_and(|s| subscribers_of(&s, NTF) == vec![CLIENT_1.to_owned()]))
        .await
    );
    assert_eq!(be.peripheral_notify(NTF, &[7]).await.unwrap(), 1);
    assert_eq!(recv_packet(&s1).await, Some(vec![7]));

    // ── StartNotify fallback: Value signals reach every subscriber ──
    let rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .interface(PROPS)
        .member("PropertiesChanged")
        .path_namespace("/org/bleworker")
        .build()
        .unwrap();
    let mut sigs = Box::pin(
        MessageStream::for_match_rule(rule, &mock.conn, None)
            .await
            .unwrap(),
    );
    mock.client_call(&hrm, "StartNotify").await.unwrap();
    assert!(log.has_message(LogOp::Subscribers, "StartNotify"));
    assert_eq!(be.peripheral_notify(HRM, &[0x00, 0x48]).await.unwrap(), 1);
    let sig = tokio::time::timeout(Duration::from_secs(2), next(&mut sigs))
        .await
        .expect("Value signal")
        .unwrap()
        .unwrap();
    assert_eq!(sig.header().path().unwrap().as_str(), hrm);
    let (iface, changed, _): (String, HashMap<String, OwnedVariant>, Vec<String>) =
        sig.body().deserialize().unwrap();
    assert_eq!(iface, CHR);
    assert_eq!(
        Vec::<u8>::try_from(changed["Value"].clone()).unwrap(),
        vec![0x00, 0x48]
    );
    mock.client_call(&hrm, "StopNotify").await.unwrap();
    assert!(log.has_message(LogOp::Subscribers, "StopNotify"));
    assert_eq!(be.peripheral_notify(HRM, &[1]).await.unwrap(), 0);

    // ── set_value ──
    be.peripheral_set_value(RW, &[0x11]).await.unwrap();
    assert_eq!(mock.client_read(&rw, &dev2, 0).await.unwrap(), vec![0x11]);
    assert_eq!(
        be.peripheral_set_value("0000beef-0000-1000-8000-00805f9b34fb", &[1])
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );

    // ── beacon: length limit, replace, interval once supported, release ──
    let e = be.beacon_start(0x004C, &[0; 28]).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    be.beacon_start(0x004C, &[1, 2, 3]).await.unwrap();
    assert_eq!(
        mock.adv_prop::<String>("/beacon", "Type").as_deref(),
        Some("broadcast")
    );
    assert_eq!(mock.adv_prop::<bool>("/beacon", "Discoverable"), None);
    assert_eq!(mock.adv_prop::<u32>("/beacon", "MinInterval"), None);
    let md: HashMap<u16, OwnedVariant> = mock.adv_prop("/beacon", "ManufacturerData").unwrap();
    assert_eq!(
        Vec::<u8>::try_from(md[&0x004C].clone()).unwrap(),
        vec![1, 2, 3]
    );
    assert!(log.has_message(LogOp::AdvStart, "random (non-resolvable) address"));
    assert!(log.has_message(LogOp::AdvStart, "beacon started"));
    assert!(log.has_message(LogOp::AdvStart, "beacon, company 0x004C"));
    // BlueZ 5.77+: `SupportedFeatures` appears → intervals are set from now on.
    mock.emit_changed(
        &mock.adapter,
        ADV_MGR,
        vec![("SupportedFeatures", strs(&[]))],
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    be.beacon_start(0x0059, &[4]).await.unwrap();
    {
        let st = mock.st.lock().unwrap();
        assert_eq!(
            st.advs.iter().filter(|a| a.1.contains("/beacon")).count(),
            1,
            "replaced"
        );
    }
    assert_eq!(mock.adv_prop::<u32>("/beacon", "MinInterval"), Some(100));
    assert_eq!(mock.adv_prop::<u32>("/beacon", "MaxInterval"), Some(150));
    assert_eq!(
        log.count_message(LogOp::AdvStart, "advertising interval: system default"),
        1
    );
    let beacon_path = mock
        .st
        .lock()
        .unwrap()
        .advs
        .iter()
        .find(|a| a.1.contains("/beacon"))
        .unwrap()
        .1
        .clone();
    mock.release_adv(&beacon_path).await;
    assert!(
        wait_for(|| log.has_message(
            LogOp::AdvStart,
            "beacon aborted (BlueZ released the advertisement)"
        ))
        .await
    );
    be.beacon_stop().await.unwrap();
    assert!(log.has_message(LogOp::AdvStop, "beacon stopped"));
    be.beacon_stop().await.unwrap();
    assert_eq!(
        log.count_message(LogOp::AdvStop, "beacon stopped"),
        1,
        "idempotent"
    );

    // ── stop: everything unregistered, sockets closed, default agent released ──
    be.peripheral_stop().await.unwrap();
    {
        let st = mock.st.lock().unwrap();
        assert!(st.apps.is_empty() && st.advs.is_empty(), "left registered");
        assert_eq!((st.agent.clone(), st.default_agent.clone()), (None, None));
    }
    assert_eq!(peri_state(&sink), Some(PeripheralState::stopped()));
    assert!(log.has_message(LogOp::AdvStop, "GATT server stopped"));
    assert!(!log.has_message(LogOp::Pair, "no longer the default"));
    let mut b = [0u8; 8];
    let n = tokio::time::timeout(Duration::from_secs(2), s1.recv(&mut b))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n, 0, "notification socket hung up");
    assert!(
        tokio::time::timeout(Duration::from_secs(2), confirmer)
            .await
            .is_ok()
    );
    be.peripheral_stop().await.unwrap();
    assert_eq!(
        log.count_message(LogOp::AdvStop, "GATT server stopped"),
        1,
        "idempotent"
    );
    let _ = &mut s1;

    // ── non-connectable profile; bluetoothd restart → aborted; stop calls nothing ──
    let mut nc = test_profile();
    nc.connectable = false;
    nc.services.truncate(1);
    be.peripheral_start(nc).await.unwrap();
    assert_eq!(
        mock.adv_prop::<String>("/peripheral", "Type").as_deref(),
        Some("broadcast")
    );
    assert_eq!(mock.adv_prop::<bool>("/peripheral", "Discoverable"), None);
    assert_eq!(
        mock.adv_prop::<u32>("/peripheral", "MinInterval"),
        Some(100)
    );
    assert!(log.has_message(LogOp::AdvStart, "without the discoverable flag"));
    assert!(be.peripheral_state().await.unwrap().advertising_status == "started");
    mock.restart().await;
    assert!(
        wait_for(
            || peri_state(&sink).is_some_and(|s| s.running && s.advertising_status == "aborted")
        )
        .await
    );
    assert!(log.has_message(
        LogOp::AdvStart,
        "advertising aborted (the Bluetooth service (bluetoothd) stopped)"
    ));
    assert!(wait_for(|| last_info(&sink).is_some_and(|i| i.available)).await);
    let calls_before = mock.st.lock().unwrap().calls.len();
    be.peripheral_stop().await.unwrap();
    {
        let st = mock.st.lock().unwrap();
        let unreg = st.calls[calls_before..]
            .iter()
            .filter(|c| c.contains("Unregister"))
            .count();
        assert_eq!(
            unreg,
            0,
            "nothing to unregister after a bluetoothd restart: {:?}",
            &st.calls[calls_before..]
        );
    }

    // ── shutdown leaves nothing behind ──
    be.peripheral_start(test_profile()).await.unwrap();
    be.beacon_start(0x004C, &[1]).await.unwrap();
    {
        let st = mock.st.lock().unwrap();
        assert_eq!((st.apps.len(), st.advs.len()), (1, 2));
        assert_eq!(st.default_agent, None);
    }
    be.shutdown().await;
    {
        let st = mock.st.lock().unwrap();
        assert!(st.apps.is_empty() && st.advs.is_empty());
        assert_eq!((st.agent.clone(), st.default_agent.clone()), (None, None));
    }

    // ── the default-agent option (off by default): unsolicited requests are all rejected ──
    let log2 = Arc::new(Log::default());
    let be2 = LinuxBackend::with_options(
        BackendContext {
            events: Arc::new(Sink::default()),
            log: log2.clone(),
        },
        LinuxOptions {
            adapter: Some(adapter.to_owned()),
            default_agent: true,
        },
    );
    be2.peripheral_start(test_profile()).await.unwrap();
    {
        let st = mock.st.lock().unwrap();
        assert!(st.agent.is_some() && st.default_agent == st.agent);
    }
    let d1 = ObjectPath::try_from(dev1.as_str()).unwrap();
    let svc_uuid = "0000110b-0000-1000-8000-00805f9b34fb";
    for r in [
        mock.agent_call("RequestConfirmation", &(&d1, 123_456u32))
            .await,
        mock.agent_call("RequestAuthorization", &(&d1,)).await,
        mock.agent_call("RequestPasskey", &(&d1,)).await,
        mock.agent_call("AuthorizeService", &(&d1, svc_uuid)).await,
    ] {
        let e = r.unwrap_err();
        assert!(e.contains("org.bluez.Error.Rejected"), "{e}");
    }
    let rejected: Vec<LogDraft> = log2
        .entries(LogOp::Pair)
        .into_iter()
        .filter(|d| !d.ok)
        .collect();
    assert_eq!(rejected.len(), 4, "{rejected:#?}");
    assert!(
        rejected
            .iter()
            .all(|d| d.address.as_deref() == Some(CLIENT_1)
                && d.role == ble_core::types::LogRole::Peripheral
                && d.message.as_deref().unwrap().contains("rejected"))
    );
    assert!(
        !log2
            .all()
            .iter()
            .any(|d| d.message.as_deref().is_some_and(|m| m.contains("123456"))),
        "passkey logged"
    );
    be2.peripheral_stop().await.unwrap();
    {
        let st = mock.st.lock().unwrap();
        assert_eq!((st.agent.clone(), st.default_agent.clone()), (None, None));
        assert!(st.apps.is_empty() && st.advs.is_empty());
    }
    assert!(log2.has_message(LogOp::Pair, "no longer the default"));
    be2.shutdown().await;

    // Failures are logged as errors; nothing else is.
    for l in [&log, &log2] {
        assert!(l.all().iter().all(|d| d.ok == (d.dir != LogDir::Error)));
    }
    if std::env::var("BLEWORKER_MOCK_VERBOSE").is_ok() {
        for d in log.all() {
            eprintln!(
                "{:?}/{:?}/{:?} a={:?} c={:?} v={:?} {:?}",
                d.role, d.dir, d.op, d.address, d.char_uuid, d.value, d.message
            );
        }
    }
}
