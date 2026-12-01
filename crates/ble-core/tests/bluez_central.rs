//! Real-hardware loopback test of the BlueZ central (Linux), between two adapters of the same machine:
//! a **test fixture** registers on the fixture adapter (default `hci0`) a GATT application
//! with a random 128-bit test service and a connectable advertisement with a random local
//! name; `LinuxBackend` on `BLEWORKER_ADAPTER` (`hci1`) scans for it and connects **only** to
//! the fixture adapter's own address. Nothing else is connected to, paired with or written to;
//! no adapter setting is changed; nothing is paired (no bond is created).
//!
//! The fixture serves its D-Bus objects by hand (zbus without its object server) and
//! unregisters everything at the end — also when a check fails (the test body returns its
//! failures instead of panicking; closing the fixture's bus connection also makes BlueZ drop
//! its application and advertisement).
//!
//! Run (both adapters powered):
//! `BLEWORKER_BLUEZ_TEST=1 BLEWORKER_ADAPTER=hci1 cargo test -p ble-core --test bluez_central -- --ignored --nocapture`
//! (`BLEWORKER_FIXTURE_ADAPTER=hciN` picks another fixture adapter.)
//!
//! Hardware note: some older controllers (seen with a BT 4.1 one) get nothing onto the air: their
//! adverts (connectable or broadcast, 100 ms interval, `ActiveInstances` 1) never reach the other
//! adapter, and as a central they cannot connect to the other adapter's fixture
//! (`le-connection-abort-by-local` every time), while they do receive its adverts. Such a
//! controller cannot pass this test in either direction; the mock-BlueZ test (`bluez_mock.rs`)
//! covers the D-Bus flow meanwhile.
#![cfg(target_os = "linux")]

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ble_core::addr::BtAddr;
use ble_core::backend::{BackendContext, BleBackend};
use ble_core::events::{CoreEvent, EventSink};
use ble_core::linux::LinuxBackend;
use ble_core::macros::{BackendOps, MacroEngine};
use ble_core::packet_log::{LogDraft, PacketLog};
use ble_core::types::{
    ConnectOptions, ConnectionInfo, ConnectionState, ErrorCode, GattService, LogDir, LogOp,
    MacroDef, MacroRunState, ScanOptions, SubscribeMode,
};
use zbus::message::Type as MsgType;
use zbus::{
    Connection, Message, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant, Variant,
};

const BLUEZ: &str = "org.bluez";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const OM: &str = "org.freedesktop.DBus.ObjectManager";
const SVC_IFACE: &str = "org.bluez.GattService1";
const CHR_IFACE: &str = "org.bluez.GattCharacteristic1";
const DSC_IFACE: &str = "org.bluez.GattDescriptor1";
const ADV_IFACE: &str = "org.bluez.LEAdvertisement1";

/// Handles the fixture asks BlueZ for. For a server characteristic BlueZ treats `Handle` as
/// the *value* handle (`database_add_chrc`: declaration = `value_handle - 1`), and adds the CCCD
/// right after the value. The contract (and so `H_*`) keys a characteristic by its
/// *declaration* handle: declaration, value, then the descriptors.
const H_SVC: u16 = 0x0200;
const V_RW: u16 = 0x0202; // registered value handle
const V_NTF: u16 = 0x0205;
const V_IND: u16 = 0x0208;
const H_RW: u16 = V_RW - 1; // declaration 0x0201, value 0x0202
const H_RW_DESC: u16 = 0x0203; // 0x2901 user description
const H_NTF: u16 = V_NTF - 1; // declaration 0x0204, value 0x0205
const H_NTF_CCCD: u16 = 0x0206;
const H_IND: u16 = V_IND - 1; // declaration 0x0207, value 0x0208
const H_IND_CCCD: u16 = 0x0209;
const USER_DESC: &str = "BLEWorker test RW";

type Res<T = ()> = Result<T, String>;

macro_rules! check {
    ($cond:expr, $($fmt:tt)+) => {
        if !$cond {
            return Err(format!("{}:{}: {}", file!(), line!(), format!($($fmt)+)));
        }
    };
}

fn e2s<E: std::fmt::Display>(what: &'static str) -> impl FnOnce(E) -> String {
    move |e| format!("{what}: {e}")
}

#[derive(Default)]
struct Sink(Mutex<Vec<(Instant, CoreEvent)>>);
impl EventSink for Sink {
    fn emit(&self, ev: CoreEvent) {
        self.0.lock().unwrap().push((Instant::now(), ev));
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
    fn entries(&self) -> Vec<LogDraft> {
        self.0.lock().unwrap().clone()
    }
}

impl Sink {
    fn connection_events(&self, addr: &str) -> Vec<ConnectionInfo> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(_, e)| match e {
                CoreEvent::CentralConnection(c) if c.address == addr => Some(c.clone()),
                _ => None,
            })
            .collect()
    }
}

fn enabled() -> bool {
    if std::env::var("BLEWORKER_BLUEZ_TEST").as_deref() == Ok("1") {
        return true;
    }
    eprintln!("skipped: set BLEWORKER_BLUEZ_TEST=1 (and BLEWORKER_ADAPTER=hci1) to run");
    false
}

/// Pseudo-random bits (no RNG dependency): time and pid.
fn random_u64() -> u64 {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = t ^ (u64::from(std::process::id()) << 32) ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x
}

fn ov(v: Variant<'_>) -> OwnedVariant {
    OwnedVariant::try_from(v).expect("owned variant")
}

fn opath(p: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(p.to_owned()).expect("object path")
}

// ───────────────────────────── the fixture ─────────────────────────────

type PropMap = HashMap<String, OwnedVariant>;

struct Obj {
    path: String,
    iface: &'static str,
    props: PropMap,
}

#[derive(Default)]
struct FxState {
    values: HashMap<String, Vec<u8>>,
    /// (char path, value, write type option).
    writes: Vec<(String, Vec<u8>, Option<String>)>,
    notifying: HashSet<String>,
    confirms: u32,
    /// Properties.Set calls BlueZ made on our objects: (path, name).
    sets: Vec<(String, String)>,
    calls: Vec<String>,
}

struct Fixture {
    conn: Connection,
    adapter: String,
    app: String,
    adv: String,
    svc_uuid: String,
    name: String,
    rw: String,
    ntf: String,
    ind: String,
    state: Arc<Mutex<FxState>>,
    server: tokio::task::JoinHandle<()>,
    app_registered: bool,
    adv_registered: bool,
}

fn uuid_with(base: u64, low: u16) -> String {
    format!(
        "{:08x}-{:04x}-4{:03x}-8000-{:08x}{:04x}",
        (base >> 32) as u32,
        (base >> 16) as u16,
        base as u16 & 0x0fff,
        (base >> 8) as u32,
        low
    )
}

async fn next(s: &mut Pin<Box<MessageStream>>) -> Option<zbus::Result<Message>> {
    std::future::poll_fn(|cx| futures_core::Stream::poll_next(s.as_mut(), cx)).await
}

fn managed(objects: &[Obj], root: &str) -> HashMap<OwnedObjectPath, HashMap<String, PropMap>> {
    let mut out: HashMap<OwnedObjectPath, HashMap<String, PropMap>> = HashMap::new();
    for o in objects.iter().filter(|o| o.path.starts_with(root)) {
        out.entry(opath(&o.path))
            .or_default()
            .insert(o.iface.to_owned(), o.props.clone());
    }
    out
}

async fn serve(
    conn: Connection,
    mut stream: Pin<Box<MessageStream>>,
    objects: Arc<Vec<Obj>>,
    state: Arc<Mutex<FxState>>,
) {
    while let Some(m) = next(&mut stream).await {
        let Ok(msg) = m else { continue };
        if msg.message_type() != MsgType::MethodCall {
            continue;
        }
        let hdr = msg.header();
        let (Some(path), Some(member)) = (hdr.path(), hdr.member()) else {
            continue;
        };
        let path = path.as_str().to_owned();
        let member = member.as_str().to_owned();
        let iface = hdr
            .interface()
            .map(|i| i.as_str().to_owned())
            .unwrap_or_default();
        state
            .lock()
            .unwrap()
            .calls
            .push(format!("{iface}.{member} {path}"));
        let body = msg.body();
        let r = match (iface.as_str(), member.as_str()) {
            (OM, "GetManagedObjects") => conn.reply(&hdr, &(managed(&objects, &path),)).await,
            (PROPS, "GetAll") => {
                let want: String = body
                    .deserialize::<(String,)>()
                    .map(|x| x.0)
                    .unwrap_or_default();
                let p: PropMap = objects
                    .iter()
                    .find(|o| o.path == path && o.iface == want)
                    .map(|o| o.props.clone())
                    .unwrap_or_default();
                conn.reply(&hdr, &(p,)).await
            }
            (PROPS, "Get") => {
                let (want, name): (String, String) = body.deserialize().unwrap_or_default();
                match objects
                    .iter()
                    .find(|o| o.path == path && o.iface == want)
                    .and_then(|o| o.props.get(&name))
                {
                    Some(v) => conn.reply(&hdr, &(v,)).await,
                    None => {
                        conn.reply_error(
                            &hdr,
                            "org.freedesktop.DBus.Error.InvalidArgs",
                            &("no such property",),
                        )
                        .await
                    }
                }
            }
            (PROPS, "Set") => {
                if let Ok((_, name, _)) = body.deserialize::<(String, String, OwnedVariant)>() {
                    state.lock().unwrap().sets.push((path.clone(), name));
                }
                conn.reply(&hdr, &()).await
            }
            (CHR_IFACE, "ReadValue") | (DSC_IFACE, "ReadValue") => {
                let opts: HashMap<String, OwnedVariant> = body
                    .deserialize::<(HashMap<String, OwnedVariant>,)>()
                    .map(|x| x.0)
                    .unwrap_or_default();
                let offset = opts
                    .get("offset")
                    .and_then(|v| u16::try_from(v.try_clone().ok()?).ok())
                    .unwrap_or(0) as usize;
                let v = state
                    .lock()
                    .unwrap()
                    .values
                    .get(&path)
                    .cloned()
                    .unwrap_or_default();
                let v = v.get(offset..).unwrap_or_default().to_vec();
                conn.reply(&hdr, &(v,)).await
            }
            (CHR_IFACE, "WriteValue") => {
                let (v, opts): (Vec<u8>, HashMap<String, OwnedVariant>) =
                    body.deserialize().unwrap_or_default();
                let typ = opts
                    .get("type")
                    .and_then(|t| String::try_from(t.try_clone().ok()?).ok());
                {
                    let mut st = state.lock().unwrap();
                    st.values.insert(path.clone(), v.clone());
                    st.writes.push((path.clone(), v, typ));
                }
                conn.reply(&hdr, &()).await
            }
            (CHR_IFACE, "StartNotify") => {
                state.lock().unwrap().notifying.insert(path.clone());
                conn.reply(&hdr, &()).await
            }
            (CHR_IFACE, "StopNotify") => {
                state.lock().unwrap().notifying.remove(&path);
                conn.reply(&hdr, &()).await
            }
            // `[noreply]`: the client confirmed an indication.
            (CHR_IFACE, "Confirm") => {
                state.lock().unwrap().confirms += 1;
                Ok(())
            }
            (ADV_IFACE, "Release") => conn.reply(&hdr, &()).await,
            ("org.freedesktop.DBus.Introspectable", "Introspect") => {
                conn.reply(&hdr, &("<node></node>",)).await
            }
            _ => {
                conn.reply_error(
                    &hdr,
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    &("not handled by the fixture",),
                )
                .await
            }
        };
        if let Err(e) = r {
            eprintln!("fixture reply failed: {e}");
        }
    }
}

impl Fixture {
    async fn start(adapter_name: &str) -> Res<Self> {
        let conn = Connection::system().await.map_err(e2s("system bus"))?;
        let r = random_u64();
        let tag = format!("{:04x}", r as u16);
        let app = format!("/org/bleworker/test{tag}");
        let adv = format!("{app}/adv0");
        let svc_uuid = uuid_with(r, 0x0001);
        let (svc, rw, ntf, ind) = (
            format!("{app}/service0"),
            format!("{app}/service0/char0"),
            format!("{app}/service0/char1"),
            format!("{app}/service0/char2"),
        );
        let rw_desc = format!("{rw}/desc0");
        // Short enough for a legacy advert: flags (3) + 128-bit UUID (18) + name (2 + 6).
        let name = format!("BW{tag}");
        let path_v = |p: &str| {
            ov(Variant::from(
                ObjectPath::try_from(p.to_owned()).expect("path"),
            ))
        };
        let strs = |x: &[&str]| {
            ov(Variant::from(
                x.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>(),
            ))
        };
        let objects = vec![
            Obj {
                path: svc.clone(),
                iface: SVC_IFACE,
                props: [
                    ("UUID".to_owned(), ov(Variant::from(svc_uuid.clone()))),
                    ("Primary".to_owned(), ov(Variant::from(true))),
                    ("Handle".to_owned(), ov(Variant::from(H_SVC))),
                ]
                .into(),
            },
            Obj {
                path: rw.clone(),
                iface: CHR_IFACE,
                props: [
                    ("UUID".to_owned(), ov(Variant::from(uuid_with(r, 0x0002)))),
                    ("Service".to_owned(), path_v(&svc)),
                    (
                        "Flags".to_owned(),
                        strs(&["read", "write", "write-without-response"]),
                    ),
                    ("Handle".to_owned(), ov(Variant::from(V_RW))),
                ]
                .into(),
            },
            Obj {
                path: rw_desc.clone(),
                iface: DSC_IFACE,
                props: [
                    (
                        "UUID".to_owned(),
                        ov(Variant::from("00002901-0000-1000-8000-00805f9b34fb")),
                    ),
                    ("Characteristic".to_owned(), path_v(&rw)),
                    ("Flags".to_owned(), strs(&["read"])),
                    ("Handle".to_owned(), ov(Variant::from(H_RW_DESC))),
                ]
                .into(),
            },
            Obj {
                path: ntf.clone(),
                iface: CHR_IFACE,
                props: [
                    ("UUID".to_owned(), ov(Variant::from(uuid_with(r, 0x0003)))),
                    ("Service".to_owned(), path_v(&svc)),
                    ("Flags".to_owned(), strs(&["read", "notify"])),
                    ("Handle".to_owned(), ov(Variant::from(V_NTF))),
                ]
                .into(),
            },
            Obj {
                path: ind.clone(),
                iface: CHR_IFACE,
                props: [
                    ("UUID".to_owned(), ov(Variant::from(uuid_with(r, 0x0004)))),
                    ("Service".to_owned(), path_v(&svc)),
                    ("Flags".to_owned(), strs(&["indicate"])),
                    ("Handle".to_owned(), ov(Variant::from(V_IND))),
                ]
                .into(),
            },
            Obj {
                path: adv.clone(),
                iface: ADV_IFACE,
                props: [
                    ("Type".to_owned(), ov(Variant::from("peripheral"))),
                    ("ServiceUUIDs".to_owned(), strs(&[svc_uuid.as_str()])),
                    ("LocalName".to_owned(), ov(Variant::from(name.clone()))),
                ]
                .into(),
            },
        ];
        let state = Arc::new(Mutex::new(FxState::default()));
        {
            let mut st = state.lock().unwrap();
            st.values.insert(rw.clone(), b"hello".to_vec());
            st.values.insert(rw_desc, USER_DESC.as_bytes().to_vec());
            st.values.insert(ntf.clone(), vec![0]);
        }
        let objects = Arc::new(objects);
        let stream = MessageStream::from(&conn);
        let server = tokio::spawn(serve(
            conn.clone(),
            Box::pin(stream),
            objects.clone(),
            state.clone(),
        ));
        let mut fx = Fixture {
            conn,
            adapter: format!("/org/bluez/{adapter_name}"),
            app,
            adv,
            svc_uuid,
            name,
            rw,
            ntf,
            ind,
            state,
            server,
            app_registered: false,
            adv_registered: false,
        };
        let empty: HashMap<&str, Variant<'_>> = HashMap::new();
        // BlueZ frees the attribute range of an unregistered application a moment later, so
        // a rerun right after the previous one may find our fixed handles still taken.
        let mut tries = 0;
        loop {
            match fx
                .call(
                    &fx.adapter.clone(),
                    "org.bluez.GattManager1",
                    "RegisterApplication",
                    &(opath(&fx.app), &empty),
                )
                .await
            {
                Ok(_) => break,
                Err(e) if tries < 10 && e.to_string().contains("Failed to create entry") => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                Err(e) => return Err(format!("RegisterApplication: {e}")),
            }
        }
        fx.app_registered = true;
        fx.call(
            &fx.adapter.clone(),
            "org.bluez.LEAdvertisingManager1",
            "RegisterAdvertisement",
            &(opath(&fx.adv), &empty),
        )
        .await
        .map_err(|e| format!("RegisterAdvertisement: {e}"))?;
        fx.adv_registered = true;
        Ok(fx)
    }

    async fn call<B>(
        &self,
        path: &str,
        iface: &str,
        method: &str,
        body: &B,
    ) -> zbus::Result<Message>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        match tokio::time::timeout(
            Duration::from_secs(20),
            self.conn
                .call_method(Some(BLUEZ), path, Some(iface), method, body),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => Err(zbus::Error::Failure(format!("{method} timed out"))),
        }
    }

    async fn get_str(&self, path: &str, iface: &str, name: &str) -> Res<String> {
        let m = self
            .call(path, PROPS, "Get", &(iface, name))
            .await
            .map_err(|e| format!("Get {name}: {e}"))?;
        let v: OwnedVariant = m.body().deserialize().map_err(e2s("Get reply"))?;
        String::try_from(v).map_err(e2s("Get value"))
    }

    /// Send a notification/indication: a `Value` change on our characteristic object.
    async fn notify(&self, char_path: &str, value: &[u8]) -> Res {
        self.state
            .lock()
            .unwrap()
            .values
            .insert(char_path.to_owned(), value.to_vec());
        let changed: HashMap<&str, Variant<'_>> = [("Value", Variant::from(value.to_vec()))].into();
        let msg = Message::signal(char_path, PROPS, "PropertiesChanged")
            .build(&(CHR_IFACE, changed, Vec::<&str>::new()))
            .map_err(e2s("signal"))?;
        self.conn.send(&msg).await.map_err(e2s("send signal"))
    }

    fn notifying(&self, char_path: &str) -> bool {
        self.state.lock().unwrap().notifying.contains(char_path)
    }

    async fn unregister(&mut self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.adv_registered {
            match self
                .call(
                    &self.adapter.clone(),
                    "org.bluez.LEAdvertisingManager1",
                    "UnregisterAdvertisement",
                    &(opath(&self.adv),),
                )
                .await
            {
                Ok(_) => self.adv_registered = false,
                Err(e) => problems.push(format!("UnregisterAdvertisement: {e}")),
            }
        }
        if self.app_registered {
            match self
                .call(
                    &self.adapter.clone(),
                    "org.bluez.GattManager1",
                    "UnregisterApplication",
                    &(opath(&self.app),),
                )
                .await
            {
                Ok(_) => self.app_registered = false,
                Err(e) => problems.push(format!("UnregisterApplication: {e}")),
            }
        }
        problems
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Our bus connection closes with the last clone: BlueZ then drops the application and
        // the advertisement of this client by itself.
        self.server.abort();
        if self.app_registered || self.adv_registered {
            eprintln!(
                "fixture dropped while registered: BlueZ releases it when the bus connection closes"
            );
        }
    }
}

// ───────────────────────────── helpers ─────────────────────────────

async fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut f: F) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    f()
}

fn find_char(
    services: &[GattService],
    handle: u16,
) -> Option<&ble_core::types::GattCharacteristic> {
    services
        .iter()
        .flat_map(|s| s.characteristics.iter())
        .find(|c| c.handle == handle)
}

/// Per address: `(connecting (connected update*)? disconnected)*`.
fn order_ok(events: &[ConnectionInfo]) -> bool {
    #[derive(PartialEq)]
    enum S {
        Idle,
        Connecting,
        Connected,
    }
    let mut s = S::Idle;
    for e in events {
        s = match (s, e.state) {
            (S::Idle, ConnectionState::Connecting) => S::Connecting,
            (S::Connecting, ConnectionState::Connected) => S::Connected,
            (S::Connected, ConnectionState::Connected) => S::Connected,
            (S::Connecting | S::Connected, ConnectionState::Disconnected) => S::Idle,
            _ => return false,
        };
    }
    s == S::Idle
}

fn rx_values(log: &Log, op: LogOp, handle: u16) -> Vec<String> {
    log.entries()
        .iter()
        .filter(|d| d.dir == LogDir::Rx && d.op == op && d.handle == Some(handle))
        .filter_map(|d| d.value.clone())
        .collect()
}

/// Print BlueZ' client-side objects of the fixture device (handle evidence).
async fn dump_client_objects(fx: &Fixture, dev_path: &str) -> Res<Vec<(String, Option<u16>)>> {
    let m = fx
        .call("/", OM, "GetManagedObjects", &())
        .await
        .map_err(e2s("GetManagedObjects"))?;
    let objects: HashMap<OwnedObjectPath, HashMap<String, PropMap>> =
        m.body().deserialize().map_err(e2s("objects"))?;
    let mut out = Vec::new();
    for (p, ifaces) in &objects {
        let p = p.as_str();
        if !p.starts_with(&format!("{dev_path}/")) {
            continue;
        }
        for (iface, props) in ifaces {
            if iface.starts_with("org.bluez.Gatt") {
                let h = props
                    .get("Handle")
                    .and_then(|v| u16::try_from(v.try_clone().ok()?).ok());
                out.push((format!("{p} [{iface}]"), h));
            }
        }
    }
    out.sort();
    Ok(out)
}

// ───────────────────────────── the test ─────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs two powered adapters, BLEWORKER_BLUEZ_TEST=1 and BLEWORKER_ADAPTER=hci1"]
async fn central_loopback() {
    if !enabled() {
        return;
    }
    let central_name = std::env::var("BLEWORKER_ADAPTER").unwrap_or_default();
    let fixture_name = std::env::var("BLEWORKER_FIXTURE_ADAPTER").unwrap_or_else(|_| "hci0".into());
    assert!(
        !central_name.is_empty() && central_name != fixture_name,
        "set BLEWORKER_ADAPTER to the central adapter (not the fixture adapter {fixture_name})"
    );

    let mut fx = match Fixture::start(&fixture_name).await {
        Ok(f) => f,
        Err(e) => panic!("fixture: {e}"),
    };
    let sink = Arc::new(Sink::default());
    let log = Arc::new(Log::default());
    let backend: Arc<dyn BleBackend> = Arc::new(LinuxBackend::new(BackendContext {
        events: sink.clone(),
        log: log.clone(),
    }));

    let result = run(&mut fx, &backend, &sink, &log, &central_name).await;

    // Cleanup, whatever happened: our connections, then the fixture.
    backend.shutdown().await;
    let problems = fx.unregister().await;
    let sets = fx.state.lock().unwrap().sets.clone();
    eprintln!("BlueZ Properties.Set on fixture objects: {sets:?}");
    if let Err(e) = &result {
        let calls = fx.state.lock().unwrap().calls.clone();
        eprintln!("fixture calls: {calls:#?}");
        eprintln!("log entries:");
        for d in log.entries() {
            eprintln!(
                "  {:?}/{:?}/{:?} h={:?} ok={} {:?} {:?}",
                d.role, d.dir, d.op, d.handle, d.ok, d.value, d.message
            );
        }
        eprintln!("FAILED: {e}");
    }
    drop(fx);
    assert!(problems.is_empty(), "fixture cleanup: {problems:?}");
    if let Err(e) = result {
        panic!("{e}");
    }
}

async fn op<T>(f: impl Future<Output = ble_core::CoreResult<T>>, what: &'static str) -> Res<T> {
    f.await.map_err(|e| format!("{what}: {e}"))
}

async fn run(
    fx: &mut Fixture,
    backend: &Arc<dyn BleBackend>,
    sink: &Arc<Sink>,
    log: &Arc<Log>,
    central_name: &str,
) -> Res {
    // ── adapters ──
    let fixture_addr = fx
        .get_str(&fx.adapter, "org.bluez.Adapter1", "Address")
        .await?;
    let central_addr = fx
        .get_str(
            &format!("/org/bluez/{central_name}"),
            "org.bluez.Adapter1",
            "Address",
        )
        .await?;
    let fixture_addr = BtAddr::parse(&fixture_addr).map_err(e2s("fixture address"))?;
    let info = op(backend.adapter_info(), "adapter_info").await?;
    eprintln!(
        "central {central_name} {central_addr}, fixture {} {fixture_addr}; service {} name {}",
        fx.adapter, fx.svc_uuid, fx.name
    );
    check!(
        info.available && info.radio_on,
        "central adapter not usable: {info:?}"
    );
    check!(
        info.address.as_deref() == Some(central_addr.to_uppercase().as_str()),
        "backend uses {:?}, not {central_name}",
        info.address
    );

    // Not seen yet → notFound (only scanned devices can be connected), unless a cached
    // object from an earlier run exists.
    let unknown = BtAddr::parse("00:00:5E:00:53:09").map_err(e2s("addr"))?;
    let e = backend
        .central_connect(unknown, ConnectOptions::default())
        .await
        .err()
        .ok_or("connect to an unknown device succeeded")?;
    check!(e.code == ErrorCode::NotFound, "unknown device: {e}");

    // ── scan for the fixture ──
    backend
        .scan_start(ScanOptions {
            active: true,
            extended: false,
        })
        .await
        .map_err(e2s("scan_start"))?;
    let found = wait_until(Duration::from_secs(20), || {
        sink.0.lock().unwrap().iter().any(|(_, e)| match e {
            CoreEvent::ScanBatch(b) => b.iter().any(|r| {
                r.service_uuids.contains(&fx.svc_uuid)
                    || r.local_name.as_deref() == Some(fx.name.as_str())
            }),
            _ => false,
        })
    })
    .await;
    let seen: Vec<String> = sink
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(_, e)| match e {
            CoreEvent::ScanBatch(b) => Some(
                b.iter()
                    .filter(|r| {
                        r.service_uuids.contains(&fx.svc_uuid)
                            || r.local_name.as_deref() == Some(fx.name.as_str())
                    })
                    .map(|r| r.address.clone())
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .flatten()
        .collect();
    backend.scan_stop().await.map_err(e2s("scan_stop"))?;
    if !found {
        let mut all: Vec<String> = sink
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(_, e)| match e {
                CoreEvent::ScanBatch(b) => Some(
                    b.iter()
                        .map(|r| format!("{} {:?} {:?}", r.address, r.local_name, r.service_uuids))
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .collect();
        all.sort();
        all.dedup();
        eprintln!("seen while scanning: {} distinct reports", all.len());
        let m = fx
            .call("/", OM, "GetManagedObjects", &())
            .await
            .map_err(e2s("objects"))?;
        let objects: HashMap<OwnedObjectPath, HashMap<String, PropMap>> =
            m.body().deserialize().map_err(e2s("objects"))?;
        let want = format!("dev_{}", fixture_addr.to_string().replace(':', "_"));
        for (p, i) in &objects {
            if p.as_str().ends_with(&want) {
                eprintln!(
                    "{p}: {:?}",
                    i.get("org.bluez.Device1")
                        .map(|d| d.keys().collect::<Vec<_>>())
                );
                if let Some(d) = i.get("org.bluez.Device1") {
                    for k in [
                        "RSSI",
                        "Connected",
                        "Paired",
                        "Name",
                        "UUIDs",
                        "AddressType",
                    ] {
                        eprintln!("   {k} = {:?}", d.get(k));
                    }
                }
            }
        }
        let n = fx
            .call(
                &fx.adapter,
                PROPS,
                "Get",
                &("org.bluez.LEAdvertisingManager1", "ActiveInstances"),
            )
            .await;
        eprintln!(
            "fixture ActiveInstances: {:?}",
            n.map(|m| m
                .body()
                .deserialize::<OwnedVariant>()
                .map(|v| format!("{v:?}")))
        );
    }
    check!(found, "fixture advertisement not seen within 20 s");
    // Safety: connect only to the machine's own fixture adapter.
    check!(
        seen.iter().all(|a| *a == fixture_addr.to_string()),
        "the fixture advert came from {seen:?}, not from the fixture adapter {fixture_addr}: not connecting"
    );
    let addr = fixture_addr;
    let a = addr.to_string();
    let dev_path = format!("/org/bluez/{central_name}/dev_{}", a.replace(':', "_"));

    // ── connect + discover ──
    let t0 = Instant::now();
    let info = op(
        backend.central_connect(addr, ConnectOptions::default()),
        "connect",
    )
    .await?;
    eprintln!(
        "connected in {:.0} ms: mtu {:?}, paired {}, name {:?}",
        t0.elapsed().as_secs_f64() * 1000.0,
        info.mtu,
        info.paired,
        info.name
    );
    check!(
        info.state == ConnectionState::Connected,
        "state {:?}",
        info.state
    );
    check!(!info.paired, "must not be paired");
    check!(info.mtu.is_some(), "no MTU (BlueZ 5.62+ reports it)");
    let services = info
        .services
        .clone()
        .ok_or("no services after connect + discover")?;
    for s in &services {
        eprintln!("service {} @0x{:04X}", s.uuid, s.handle);
        for c in &s.characteristics {
            eprintln!(
                "  char {} @0x{:04X} {:?} desc {:?} ud {:?}",
                c.uuid,
                c.handle,
                c.properties,
                c.descriptors
                    .iter()
                    .map(|d| format!("{}@0x{:04X}", &d.uuid[4..8], d.handle))
                    .collect::<Vec<_>>(),
                c.user_description
            );
        }
    }
    for (p, h) in dump_client_objects(&*fx, &dev_path).await? {
        eprintln!("BlueZ client object {p}: Handle {h:?}");
    }

    // ── handles ──
    let svc = services
        .iter()
        .find(|s| s.uuid == fx.svc_uuid)
        .ok_or("test service not discovered")?;
    check!(
        svc.handle == H_SVC,
        "service handle 0x{:04X}, fixture registered 0x{H_SVC:04X}",
        svc.handle
    );
    let rw = find_char(&services, H_RW).ok_or(format!(
        "no characteristic at declaration handle 0x{H_RW:04X}"
    ))?;
    check!(
        rw.user_description.as_deref() == Some(USER_DESC),
        "user description {:?}",
        rw.user_description
    );
    check!(
        rw.descriptors
            .iter()
            .any(|d| d.handle == H_RW_DESC && d.uuid.starts_with("00002901")),
        "0x2901 at 0x{H_RW_DESC:04X}: {:?}",
        rw.descriptors
    );
    let ntf = find_char(&services, H_NTF).ok_or("no notify characteristic")?;
    check!(
        ntf.descriptors
            .iter()
            .any(|d| d.handle == H_NTF_CCCD && d.uuid.starts_with("00002902")),
        "CCCD right after the value attribute: {:?}",
        ntf.descriptors
    );
    let ind = find_char(&services, H_IND).ok_or("no indicate characteristic")?;
    check!(
        ind.descriptors.iter().any(|d| d.handle == H_IND_CCCD),
        "indicate CCCD: {:?}",
        ind.descriptors
    );
    let entries = log.entries();
    let connect_msg = entries
        .iter()
        .rev()
        .find(|d| d.op == LogOp::Connect && d.dir == LogDir::Info)
        .and_then(|d| d.message.clone())
        .unwrap_or_default();
    eprintln!("connect log: {connect_msg}");
    check!(
        connect_msg.starts_with("connected, MTU "),
        "connect outcome {connect_msg:?}"
    );

    // Already connected → the same info, no error.
    let again = op(
        backend.central_connect(addr, ConnectOptions::default()),
        "connect again",
    )
    .await?;
    check!(
        again.state == ConnectionState::Connected,
        "reconnect while connected"
    );

    // ── read / write ──
    let v = op(backend.central_read(addr, H_RW), "read").await?;
    check!(v == b"hello", "read {v:?}");
    op(backend.central_write(addr, H_RW, &[1, 2, 3], true), "write").await?;
    op(
        backend.central_write(addr, H_RW, &[4, 5], false),
        "write without response",
    )
    .await?;
    check!(
        wait_until(Duration::from_secs(3), || fx
            .state
            .lock()
            .unwrap()
            .writes
            .len()
            >= 2)
        .await,
        "fixture did not get both writes"
    );
    {
        let w = fx.state.lock().unwrap().writes.clone();
        eprintln!("fixture writes: {w:?}");
        check!(
            w[0].1 == [1, 2, 3] && w[0].2.as_deref() == Some("request"),
            "write request: {:?}",
            w[0]
        );
        check!(
            w[1].1 == [4, 5] && w[1].2.as_deref() == Some("command"),
            "write command: {:?}",
            w[1]
        );
        check!(w.iter().all(|x| x.0 == fx.rw), "writes went elsewhere");
    }
    let v = op(backend.central_read(addr, H_RW), "read back").await?;
    check!(v == [4, 5], "read back {v:?}");
    let e = backend
        .central_read(addr, 0x0001)
        .await
        .err()
        .ok_or("read of an unknown handle succeeded")?;
    check!(e.code == ErrorCode::NotFound, "unknown handle: {e}");

    // ── descriptors ──
    let v = op(
        backend.central_read_descriptor(addr, H_RW, H_RW_DESC),
        "descriptor read",
    )
    .await?;
    check!(v == USER_DESC.as_bytes(), "descriptor read {v:?}");
    let e = backend
        .central_write_descriptor(addr, H_NTF, H_NTF_CCCD, &[1, 0])
        .await
        .err()
        .ok_or("CCCD write succeeded")?;
    check!(e.code == ErrorCode::Unsupported, "CCCD write: {e}");
    let cccd = op(
        backend.central_read_descriptor(addr, H_NTF, H_NTF_CCCD),
        "CCCD read",
    )
    .await?;
    check!(cccd == [0, 0], "CCCD before subscribing {cccd:?}");

    // ── notifications ──
    let mut hub = backend.subscribe_notifications();
    op(
        backend.central_subscribe(addr, H_NTF, SubscribeMode::Notify),
        "subscribe notify",
    )
    .await?;
    check!(
        wait_until(Duration::from_secs(5), || fx.notifying(&fx.ntf)).await,
        "fixture not notifying"
    );
    let cccd = op(
        backend.central_read_descriptor(addr, H_NTF, H_NTF_CCCD),
        "CCCD read",
    )
    .await?;
    check!(cccd == [1, 0], "CCCD after subscribing {cccd:?}");
    for b in [0xA1u8, 0xA2, 0xA3] {
        fx.notify(&fx.ntf, &[b, 0x00, b]).await?;
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    check!(
        wait_until(Duration::from_secs(5), || rx_values(
            log,
            LogOp::Notify,
            H_NTF
        )
        .len()
            >= 3)
        .await,
        "notifications not received: {:?}",
        rx_values(log, LogOp::Notify, H_NTF)
    );
    let mut got = Vec::new();
    while let Ok(n) = hub.try_recv() {
        got.push(n);
    }
    check!(got.len() == 3, "hub got {} notifications", got.len());
    check!(
        got.iter().all(|n| n.handle == H_NTF
            && !n.is_indication
            && n.address == addr
            && n.char_uuid == ntf.uuid),
        "hub notifications {got:?}"
    );
    check!(
        got[0].value == [0xA1, 0, 0xA1] && got[2].value == [0xA3, 0, 0xA3],
        "values {got:?}"
    );
    // A read while subscribed is not a notification.
    let v = op(backend.central_read(addr, H_NTF), "read notify char").await?;
    check!(v == [0xA3, 0, 0xA3], "read {v:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    check!(
        rx_values(log, LogOp::Notify, H_NTF).len() == 3,
        "read echoed as notification"
    );

    // Indicate-only characteristic.
    let e = backend
        .central_subscribe(addr, H_IND, SubscribeMode::Notify)
        .await
        .err()
        .ok_or("notify on an indicate-only char")?;
    check!(e.code == ErrorCode::InvalidArgument, "{e}");
    let e = backend
        .central_subscribe(addr, H_NTF, SubscribeMode::Indicate)
        .await
        .err()
        .ok_or("indicate on a notify-only char")?;
    check!(e.code == ErrorCode::InvalidArgument, "{e}");
    op(
        backend.central_subscribe(addr, H_IND, SubscribeMode::Indicate),
        "subscribe indicate",
    )
    .await?;
    check!(
        wait_until(Duration::from_secs(5), || fx.notifying(&fx.ind)).await,
        "fixture not indicating"
    );
    fx.notify(&fx.ind, &[0xB1]).await?;
    check!(
        wait_until(Duration::from_secs(5), || !rx_values(
            log,
            LogOp::Indicate,
            H_IND
        )
        .is_empty())
        .await,
        "indication not received"
    );
    let n = hub.recv().await.map_err(e2s("hub"))?;
    check!(
        n.is_indication && n.handle == H_IND && n.value == [0xB1],
        "indication {n:?}"
    );
    check!(
        wait_until(Duration::from_secs(3), || fx.state.lock().unwrap().confirms
            >= 1)
        .await,
        "indication not confirmed"
    );

    // Unsubscribe.
    op(
        backend.central_subscribe(addr, H_NTF, SubscribeMode::None),
        "unsubscribe",
    )
    .await?;
    op(
        backend.central_subscribe(addr, H_IND, SubscribeMode::None),
        "unsubscribe indicate",
    )
    .await?;
    check!(
        wait_until(Duration::from_secs(5), || !fx.notifying(&fx.ntf)
            && !fx.notifying(&fx.ind))
        .await,
        "fixture still notifying after unsubscribe"
    );
    fx.notify(&fx.ntf, &[0xEE]).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    check!(
        rx_values(log, LogOp::Notify, H_NTF).len() == 3,
        "notification after unsubscribe"
    );

    // ── discover (uncached → BlueZ' result + note) ──
    let before = log.0.lock().unwrap().len();
    let again = op(backend.central_discover(addr, false), "discover").await?;
    check!(again == services, "rediscovered tree differs");
    let note = log.entries()[before..].iter().any(|d| {
        d.op == LogOp::Discover
            && d.dir == LogDir::Info
            && d.message
                .as_deref()
                .is_some_and(|m| m.contains("cannot be forced"))
    });
    check!(note, "no info entry about uncached discovery");
    let conns = op(backend.central_connections(), "connections").await?;
    check!(
        conns.len() == 1 && conns[0].address == a,
        "connections {conns:?}"
    );

    // ── disconnect ──
    op(backend.central_disconnect(addr), "disconnect").await?;
    check!(
        op(backend.central_connections(), "connections")
            .await?
            .is_empty(),
        "still listed"
    );
    let e = backend
        .central_disconnect(addr)
        .await
        .err()
        .ok_or("second disconnect succeeded")?;
    check!(e.code == ErrorCode::NotConnected, "{e}");

    // ── the macro engine through CentralOps (connect without discover, then discover) ──
    let engine = MacroEngine::new(
        Arc::new(BackendOps(backend.clone())),
        sink.clone(),
        log.clone(),
    );
    let def: MacroDef = serde_json::from_value(serde_json::json!({
        "id": "m1", "name": "loopback", "description": "", "repeat": 1, "stopOnError": true,
        "steps": [
            { "type": "connect" },
            { "type": "discover" },
            { "type": "write", "charUuid": rw.uuid, "value": "C0FFEE", "withResponse": true },
            { "type": "read", "charUuid": rw.uuid, "expect": "C0FFEE" },
            { "type": "disconnect" }
        ]
    }))
    .map_err(e2s("macro json"))?;
    let run_id = op(engine.run(def, addr), "macro run").await?;
    let finished = wait_until(Duration::from_secs(30), || {
        sink.0.lock().unwrap().iter().any(|(_, e)| {
            matches!(e, CoreEvent::MacroProgress(p) if p.run_id == run_id
                && matches!(p.state, MacroRunState::Done | MacroRunState::Failed | MacroRunState::Stopped))
        })
    })
    .await;
    let states: Vec<(MacroRunState, Option<String>)> = sink
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(_, e)| match e {
            CoreEvent::MacroProgress(p) if p.run_id == run_id => Some((p.state, p.message.clone())),
            _ => None,
        })
        .collect();
    check!(finished, "macro did not finish: {states:?}");
    check!(
        states.last().is_some_and(|s| s.0 == MacroRunState::Done),
        "macro: {states:?}"
    );

    // ── link loss: the fixture goes away and drops the link from its side ──
    let info = op(
        backend.central_connect(addr, ConnectOptions::default()),
        "connect for link loss",
    )
    .await?;
    check!(info.services.is_some(), "no services on reconnect");
    let notes = log.0.lock().unwrap().len();
    let fx_unreg = fx.unregister().await;
    check!(fx_unreg.is_empty(), "fixture unregister: {fx_unreg:?}");
    let peer = format!(
        "{}/dev_{}",
        fx.adapter,
        central_addr.to_uppercase().replace(':', "_")
    );
    let t_drop = Instant::now();
    fx.call(&peer, "org.bluez.Device1", "Disconnect", &())
        .await
        .map_err(|e| format!("fixture-side Disconnect of {peer}: {e}"))?;
    let lost = wait_until(Duration::from_secs(10), || {
        op_found(log, notes, |d| {
            d.op == LogOp::Disconnect
                && d.dir == LogDir::Info
                && d.message
                    .as_deref()
                    .is_some_and(|m| m.starts_with("link lost"))
        })
    })
    .await;
    check!(lost, "link loss not detected");
    let msg = log.entries()[notes..]
        .iter()
        .find(|d| {
            d.op == LogOp::Disconnect
                && d.message
                    .as_deref()
                    .is_some_and(|m| m.starts_with("link lost"))
        })
        .and_then(|d| d.message.clone())
        .unwrap_or_default();
    eprintln!(
        "link loss after {:.0} ms: {msg}",
        t_drop.elapsed().as_secs_f64() * 1000.0
    );
    check!(
        op(backend.central_connections(), "connections")
            .await?
            .is_empty(),
        "lost link still listed"
    );

    // ── events ──
    let events = sink.connection_events(&a);
    let states: Vec<ConnectionState> = events.iter().map(|e| e.state).collect();
    eprintln!("central:connection states: {states:?}");
    check!(order_ok(&events), "event order {states:?}");
    let entries = log.entries();
    check!(
        entries.iter().all(|d| d.ok || d.dir == LogDir::Error),
        "failed entry not marked as error"
    );
    check!(
        entries.iter().filter(|d| d.op == LogOp::Pair).count() == 0,
        "nothing may be paired in this test"
    );
    Ok(())
}

fn op_found(log: &Log, from: usize, f: impl Fn(&LogDraft) -> bool) -> bool {
    log.0
        .lock()
        .unwrap()
        .get(from..)
        .is_some_and(|x| x.iter().any(f))
}
