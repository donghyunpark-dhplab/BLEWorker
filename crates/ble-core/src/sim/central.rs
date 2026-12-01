//! Simulated central / GATT client with the event, log and error semantics of
//! `win/central.rs`:
//! - per address the `central:connection` events read
//!   `(connecting (connected update*)? disconnected)*`: every emit happens under the table
//!   lock, and whoever removes an entry from the table emits its `disconnected`;
//! - characteristics/descriptors are addressed by handle and only known after discovery
//!   (connect with `discover`, or `central_discover`);
//! - every operation logs its request and outcome (`durationMs`; failures `ok:false`);
//! - notifications/indications are delivered only while the host is subscribed
//!   (`central_subscribe`) *and* the device's CCCD enables them; each one is logged as
//!   `central/rx/notify|indicate` and published on the [`NotificationHub`].
//!
//! Device behaviour (virtual GATT, value generators, UART echo/stream, MTU exchange, pairing)
//! is defined in [`super::gatt`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::addr::BtAddr;
use crate::backend::{BackendContext, Notification, NotificationHub};
use crate::error::{CoreError, CoreResult};
use crate::events::CoreEvent;
use crate::packet_log::{LogDraft, PacketLog, now_ms};
use crate::types::{
    ConnectOptions, ConnectionInfo, ConnectionState, ErrorCode, GattService, LogDir, LogOp,
    SubscribeMode,
};

use super::devices::DeviceDef;
use super::gatt::{
    CharKind, DEFAULT_MTU, PROP_INDICATE, PROP_NOTIFY, PROP_READ, PROP_WRITE, PROP_WRITE_NO_RSP,
    PairingKind, Profile, SIM_PIN, UUID_CCCD, UUID_PRESENTATION, UUID_USER_DESCRIPTION, att_error,
    no_char_error,
};
use super::rng::{Rng, SimClock};

/// How long `central_disconnect` waits for a cancelled connect to finish.
const CANCEL_WAIT: Duration = Duration::from_secs(5);
/// Range check period of devices that can walk out of range.
const LINK_CHECK: Duration = Duration::from_millis(500);
/// UART stream tick.
const STREAM_TICK: Duration = Duration::from_millis(10);
const LINK_LOST: &str = "link lost (remote disconnected or out of range)";

pub(crate) struct CentralArea {
    sh: Arc<CentralShared>,
}

struct CentralShared {
    ctx: BackendContext,
    hub: NotificationHub,
    catalog: Arc<[DeviceDef]>,
    clock: SimClock,
    /// Connections and connects in progress. Lock order: `table` → `Conn::st`.
    table: Mutex<BTreeMap<BtAddr, Entry>>,
    /// Bonds survive disconnects (like Windows pairing).
    bonded: Mutex<HashSet<BtAddr>>,
    rng: Mutex<Rng>,
    next_id: AtomicU64,
}

enum Entry {
    Pending(Pending),
    Connected(Arc<Conn>),
}

struct Pending {
    id: u64,
    cancel: Option<oneshot::Sender<()>>,
    /// Resolves when the connect call has returned.
    finished: Option<oneshot::Receiver<()>>,
}

struct Conn {
    addr: BtAddr,
    name: Option<String>,
    flaky: bool,
    log: Arc<dyn PacketLog>,
    hub: NotificationHub,
    clock: SimClock,
    st: Mutex<ConnState>,
}

struct ConnState {
    /// False once torn down (late timers do nothing).
    alive: bool,
    mtu: u16,
    paired: bool,
    discovered: bool,
    profile: Profile,
    /// Host-side subscriptions (registered `ValueChanged`): handle → is indication.
    subs: HashMap<u16, bool>,
    /// Device-side value generators, running while the CCCD is enabled.
    gens: HashMap<u16, JoinHandle<()>>,
    stream: Option<JoinHandle<()>>,
    /// MTU exchange, range monitor.
    aux: Vec<JoinHandle<()>>,
    rng: Rng,
    hr: u8,
    env_counter: u32,
    stream_counter: u32,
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

fn not_found_device(addr: BtAddr) -> CoreError {
    CoreError::not_found(format!(
        "device {addr} not found (is it advertising and in range?)"
    ))
}

fn unreachable(what: &str) -> CoreError {
    CoreError::not_connected(format!("{what}: device unreachable"))
}

fn cancelled_error(addr: BtAddr) -> CoreError {
    CoreError::cancelled(format!("connect to {addr} cancelled"))
}

fn is_current(t: &BTreeMap<BtAddr, Entry>, conn: &Arc<Conn>) -> bool {
    matches!(t.get(&conn.addr), Some(Entry::Connected(c)) if Arc::ptr_eq(c, conn))
}

impl Conn {
    fn info(&self) -> ConnectionInfo {
        let st = self.st.lock();
        ConnectionInfo {
            address: self.addr.to_string(),
            name: self.name.clone(),
            state: ConnectionState::Connected,
            mtu: Some(st.mtu),
            paired: st.paired,
            services: st.discovered.then(|| st.profile.to_services()),
        }
    }

    fn disconnected_info(&self) -> ConnectionInfo {
        disconnected_info(self.addr, self.name.clone(), self.st.lock().paired)
    }

    /// Stop everything of this connection (the device forgets its CCCDs).
    fn kill(&self) {
        let mut st = self.st.lock();
        st.alive = false;
        for (_, h) in st.gens.drain() {
            h.abort();
        }
        if let Some(h) = st.stream.take() {
            h.abort();
        }
        for h in st.aux.drain(..) {
            h.abort();
        }
        st.subs.clear();
        for c in st.profile.chars_mut() {
            c.set_cccd(0);
        }
    }

    fn latency(&self, lo_ms: f64, hi_ms: f64) -> Duration {
        self.st.lock().rng.millis(lo_ms, hi_ms)
    }

    /// Keep `h` with the connection (aborted on teardown).
    fn adopt(&self, h: JoinHandle<()>) {
        let mut st = self.st.lock();
        if st.alive {
            st.aux.push(h);
        } else {
            h.abort();
        }
    }
}

/// A value change on the device: logged and published if the host listens.
fn deliver(conn: &Conn, handle: u16, bytes: Vec<u8>) {
    let (service, char_uuid, is_indication) = {
        let mut st = conn.st.lock();
        if !st.alive {
            return;
        }
        let host = st.subs.get(&handle).copied();
        let Some(ch) = st.profile.char_mut(handle) else {
            return;
        };
        ch.value = bytes.clone();
        let (Some(ind), true) = (host, ch.cccd() != 0) else {
            return;
        };
        (ch.service_uuid.clone(), ch.uuid.clone(), ind)
    };
    let ts = now_ms();
    let op = if is_indication {
        LogOp::Indicate
    } else {
        LogOp::Notify
    };
    conn.log.log(
        LogDraft::central(LogDir::Rx, op)
            .ts(ts)
            .address(conn.addr)
            .service(service)
            .char_uuid(char_uuid.clone())
            .handle(handle)
            .value_bytes(&bytes),
    );
    conn.hub.publish(Notification {
        address: conn.addr,
        handle,
        char_uuid,
        value: bytes,
        is_indication,
        ts_ms: ts,
    });
}

fn generator_period(kind: CharKind) -> Option<Duration> {
    match kind {
        CharKind::Battery => Some(Duration::from_millis(4000)),
        CharKind::HrMeasurement => Some(Duration::from_millis(1000)),
        CharKind::Environment => Some(Duration::from_millis(500)),
        // TX / Service Changed: event driven only.
        _ => None,
    }
}

fn spawn_generator(
    conn: Weak<Conn>,
    handle: u16,
    kind: CharKind,
    period: Duration,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval_at(Instant::now() + period, period);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let Some(c) = conn.upgrade() else { break };
            let v = {
                let mut st = c.st.lock();
                st.alive.then(|| st.generate(handle, kind, &c.clock))
            };
            match v {
                Some(v) => deliver(&c, handle, v),
                None => break,
            }
        }
    })
}

impl ConnState {
    fn environment_value(&mut self, clock: &SimClock) -> Vec<u8> {
        let t = clock.wall_ms(Instant::now()) / 1000.0;
        let temp =
            ((22.5 + 2.5 * (t / 30.0).sin() + self.rng.range(-0.2, 0.2)) * 100.0).round() as i16;
        let hum =
            ((45.0 + 8.0 * (t / 47.0).sin() + self.rng.range(-0.5, 0.5)) * 100.0).round() as u16;
        self.env_counter = self.env_counter.wrapping_add(1);
        let mut v = temp.to_le_bytes().to_vec();
        v.extend(hum.to_le_bytes());
        v.extend(self.env_counter.to_le_bytes());
        v
    }

    fn hr_value(&mut self) -> Vec<u8> {
        let step = self.rng.range(-3.0, 3.0).round() as i16;
        self.hr = (i16::from(self.hr) + step).clamp(55, 165) as u8;
        let rr = ((60.0 / f64::from(self.hr)) * 1024.0).round() as u16;
        let mut v = vec![0x10, self.hr];
        v.extend(rr.to_le_bytes());
        v
    }

    /// Next value of a periodically notifying characteristic.
    fn generate(&mut self, handle: u16, kind: CharKind, clock: &SimClock) -> Vec<u8> {
        match kind {
            CharKind::Environment => self.environment_value(clock),
            CharKind::HrMeasurement => self.hr_value(),
            _ => {
                let cur = self
                    .profile
                    .char_by_handle(handle)
                    .and_then(|c| c.value.first().copied())
                    .unwrap_or(80);
                let drop_one = self.rng.chance(0.6);
                vec![if cur <= 5 {
                    100
                } else {
                    cur - u8::from(drop_one)
                }]
            }
        }
    }

    /// Value returned by a read (sensor characteristics sample a fresh value).
    fn read_value(&mut self, handle: u16, kind: CharKind, clock: &SimClock) -> Vec<u8> {
        let fresh = match kind {
            CharKind::Environment => Some(self.environment_value(clock)),
            CharKind::HrMeasurement => Some(self.hr_value()),
            _ => None,
        };
        match self.profile.char_mut(handle) {
            Some(ch) => {
                if let Some(v) = fresh {
                    ch.value = v;
                }
                ch.value.clone()
            }
            None => Vec::new(),
        }
    }

    /// Device-side CCCD change: start/stop the value generator.
    fn apply_cccd(&mut self, conn: &Weak<Conn>, handle: u16, value: u16) {
        let Some(ch) = self.profile.char_mut(handle) else {
            return;
        };
        ch.set_cccd(value);
        let kind = ch.kind;
        if value == 0 {
            if let Some(h) = self.gens.remove(&handle) {
                h.abort();
            }
            if kind == CharKind::UartTx {
                self.stop_stream();
            }
        } else if let Some(p) = generator_period(kind) {
            self.gens
                .entry(handle)
                .or_insert_with(|| spawn_generator(conn.clone(), handle, kind, p));
        }
    }

    fn stop_stream(&mut self) {
        if let Some(h) = self.stream.take() {
            h.abort();
        }
    }

    fn start_stream(&mut self, conn: &Weak<Conn>, per_second: u32) {
        self.stop_stream();
        let Some(tx) = self.profile.handle_of(CharKind::UartTx) else {
            return;
        };
        let conn = conn.clone();
        self.stream = Some(tokio::spawn(async move {
            let started = Instant::now();
            let mut sent: u64 = 0;
            let mut tick = tokio::time::interval_at(started + STREAM_TICK, STREAM_TICK);
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(c) = conn.upgrade() else { return };
                // Emit what is due since the start rather than a fixed count per tick: a coarse
                // timer (Windows ~15.6 ms) makes ticks late, and a fixed count would then fall
                // short of `per_second`. The catch-up is capped (200 ms worth per tick) so a
                // long stall does not turn into a huge burst.
                let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                let due = elapsed_us.saturating_mul(u64::from(per_second)) / 1_000_000;
                let due = due.clamp(sent, sent + u64::from(per_second / 5));
                let count = due - sent;
                sent = due;
                for _ in 0..count {
                    let bytes = {
                        let mut st = c.st.lock();
                        if !st.alive {
                            return;
                        }
                        st.stream_counter = st.stream_counter.wrapping_add(1);
                        let n = st.stream_counter;
                        let len = usize::from(st.mtu.saturating_sub(3)).clamp(4, 20);
                        let mut b = n.to_le_bytes().to_vec();
                        b.extend((4..len).map(|k| (n as usize + k) as u8));
                        b
                    };
                    deliver(&c, tx, bytes);
                }
            }
        }));
    }

    /// UART RX: `AA01`/`AA02` start a 100/1000 Hz stream on TX, `AA00` stops it, anything
    /// else is echoed on TX (truncated to MTU-3) after a few ms.
    fn uart_write(&mut self, conn: &Weak<Conn>, value: &[u8]) {
        match value {
            [0xAA, 0x01] => self.start_stream(conn, 100),
            [0xAA, 0x02] => self.start_stream(conn, 1000),
            [0xAA, 0x00] => self.stop_stream(),
            _ => {
                let Some(tx) = self.profile.handle_of(CharKind::UartTx) else {
                    return;
                };
                let n = value
                    .len()
                    .min(usize::from(self.mtu.saturating_sub(3)).max(1));
                let bytes = value[..n].to_vec();
                let delay = self.rng.millis(8.0, 30.0);
                let conn = conn.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    if let Some(c) = conn.upgrade() {
                        deliver(&c, tx, bytes);
                    }
                });
            }
        }
    }
}

impl CentralShared {
    fn device(&self, addr: BtAddr) -> Option<&DeviceDef> {
        self.catalog.iter().find(|d| d.address == addr)
    }

    fn device_name(&self, addr: BtAddr) -> Option<String> {
        self.device(addr).and_then(DeviceDef::name)
    }

    fn emit(&self, info: ConnectionInfo) {
        self.ctx.events.emit(CoreEvent::CentralConnection(info));
    }

    fn get(&self, addr: BtAddr) -> CoreResult<Arc<Conn>> {
        match self.table.lock().get(&addr) {
            Some(Entry::Connected(c)) => Ok(c.clone()),
            _ => Err(CoreError::not_connected(format!("{addr} is not connected"))),
        }
    }

    /// Current state of `conn`, unless it was torn down.
    fn emit_update(&self, conn: &Arc<Conn>) {
        let t = self.table.lock();
        if is_current(&t, conn) {
            self.emit(conn.info());
        }
    }

    /// Remote disconnect / out of range.
    fn drop_link(&self, conn: &Arc<Conn>, reason: &str) {
        {
            let mut t = self.table.lock();
            if !is_current(&t, conn) {
                return;
            }
            t.remove(&conn.addr);
            conn.kill();
            self.emit(conn.disconnected_info());
        }
        self.ctx.log.log(
            LogDraft::central(LogDir::Info, LogOp::Disconnect)
                .address(conn.addr)
                .message(reason),
        );
    }

    /// MTU exchange finished (`MaxPduSizeChanged`).
    fn mtu_changed(&self, conn: &Arc<Conn>, mtu: u16) {
        let t = self.table.lock();
        if !is_current(&t, conn) {
            return;
        }
        let changed = std::mem::replace(&mut conn.st.lock().mtu, mtu) != mtu;
        if changed {
            self.ctx.log.log(
                LogDraft::central(LogDir::Info, LogOp::Mtu)
                    .address(conn.addr)
                    .message(format!("MTU {mtu}")),
            );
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

    /// Store a finished discovery and announce it.
    fn finish_discovery(&self, conn: &Arc<Conn>) -> CoreResult<(Vec<GattService>, String)> {
        let t = self.table.lock();
        if !is_current(&t, conn) {
            return Err(CoreError::not_connected(format!(
                "{} disconnected during discovery",
                conn.addr
            )));
        }
        let (services, chars) = {
            let mut st = conn.st.lock();
            st.discovered = true;
            (st.profile.to_services(), st.profile.char_count())
        };
        self.emit(conn.info());
        let summary = format!("{} services, {chars} chars", services.len());
        Ok((services, summary))
    }
}

/// A connect in progress. Answers its `connecting` with `disconnected` if it fails or is
/// dropped while its pending entry is still in the table.
struct Attempt<'a> {
    sh: &'a CentralShared,
    addr: BtAddr,
    id: u64,
    name: Option<String>,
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
        if self.owns(&t) {
            t.remove(&self.addr);
            self.sh
                .emit(disconnected_info(self.addr, self.name.clone(), false));
        }
    }

    /// Enter the table as connected and announce it; `None` if the attempt was cancelled
    /// (whoever removed it has emitted `disconnected`).
    fn commit(&mut self, conn: &Arc<Conn>) -> Option<ConnectionInfo> {
        self.armed = false;
        let mut t = self.sh.table.lock();
        if !self.owns(&t) {
            return None;
        }
        t.insert(self.addr, Entry::Connected(conn.clone()));
        let info = conn.info();
        self.sh.emit(info.clone());
        Some(info)
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        self.fail();
    }
}

/// Random parts of one connect, drawn up front.
struct Plan {
    open: Duration,
    link: Duration,
    discovery: Duration,
    flaky_fail: bool,
    mtu_delay: Duration,
    conn_rng: Rng,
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

/// A connection and one of its discovered characteristics.
struct CharRef {
    conn: Arc<Conn>,
    handle: u16,
    props: u32,
    kind: CharKind,
}

/// A connection and one of its discovered descriptors.
struct DescRef {
    conn: Arc<Conn>,
    char_handle: u16,
    desc_handle: u16,
    desc_uuid: String,
    desc_short: u16,
    char_props: u32,
}

impl CentralArea {
    pub(crate) fn new(
        ctx: &BackendContext,
        hub: NotificationHub,
        catalog: Arc<[DeviceDef]>,
        clock: SimClock,
        rng: Rng,
    ) -> Self {
        Self {
            sh: Arc::new(CentralShared {
                ctx: ctx.clone(),
                hub,
                catalog,
                clock,
                table: Mutex::new(BTreeMap::new()),
                bonded: Mutex::new(HashSet::new()),
                rng: Mutex::new(rng),
                next_id: AtomicU64::new(1),
            }),
        }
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
        let def = sh.device(address).cloned();
        let mut attempt = Attempt {
            sh,
            addr: address,
            id,
            name: def.as_ref().and_then(DeviceDef::name),
            armed: true,
        };
        let plan = {
            let mut r = sh.rng.lock();
            Plan {
                open: r.millis(20.0, 60.0),
                link: r.millis(250.0, 900.0),
                discovery: r.millis(150.0, 400.0),
                flaky_fail: r.chance(0.25),
                mtu_delay: r.millis(150.0, 400.0),
                conn_rng: r.fork(address.as_u64()),
            }
        };
        let clock = sh.clock;
        let steps = async {
            tokio::time::sleep(plan.open).await;
            let def = def.ok_or_else(|| not_found_device(address))?;
            tokio::time::sleep(plan.link).await;
            let what = if discover {
                "service discovery"
            } else {
                "connect"
            };
            if !def.connectable || !def.in_range(clock.now_s()) || (def.flaky && plan.flaky_fail) {
                return Err(unreachable(what));
            }
            if discover {
                tokio::time::sleep(plan.discovery).await;
            }
            Ok(def)
        };
        let r = tokio::select! {
            biased;
            _ = &mut cancel_rx => Err(cancelled_error(address)),
            r = tokio::time::timeout(timeout, steps) => r.unwrap_or_else(|_| {
                Err(CoreError::timeout(format!(
                    "connect timed out after {} ms",
                    timeout.as_millis()
                )))
            }),
        };
        let done = LogDraft::central(LogDir::Info, LogOp::Connect)
            .address(address)
            .duration(t0.elapsed());
        let def = match r {
            Ok(d) => d,
            Err(e) => {
                attempt.fail();
                self.log(done.failed(&e));
                return Err(e);
            }
        };

        let profile = Profile::build(address, def.name());
        let target_mtu = profile.mtu;
        let paired = sh.bonded.lock().contains(&address);
        let conn = Arc::new(Conn {
            addr: address,
            name: Some(profile.name.clone()),
            flaky: def.flaky,
            log: sh.ctx.log.clone(),
            hub: sh.hub.clone(),
            clock,
            st: Mutex::new(ConnState {
                alive: true,
                mtu: DEFAULT_MTU,
                paired,
                discovered: discover,
                profile,
                subs: HashMap::new(),
                gens: HashMap::new(),
                stream: None,
                aux: Vec::new(),
                rng: plan.conn_rng,
                hr: 72,
                env_counter: 0,
                stream_counter: 0,
            }),
        });
        let summary = discover.then(|| {
            let st = conn.st.lock();
            format!(
                "{} services, {} chars",
                st.profile.services.len(),
                st.profile.char_count()
            )
        });
        let Some(info) = attempt.commit(&conn) else {
            conn.kill();
            let e = cancelled_error(address);
            self.log(done.failed(&e));
            return Err(e);
        };

        // MTU exchange completes shortly after the link is up (MaxPduSizeChanged).
        if target_mtu != DEFAULT_MTU {
            let (wsh, wc) = (Arc::downgrade(&self.sh), Arc::downgrade(&conn));
            let delay = plan.mtu_delay;
            conn.adopt(tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                if let (Some(sh), Some(c)) = (wsh.upgrade(), wc.upgrade()) {
                    sh.mtu_changed(&c, target_mtu);
                }
            }));
        }
        if def.link_range_m.is_some() {
            let (wsh, wc) = (Arc::downgrade(&self.sh), Arc::downgrade(&conn));
            conn.adopt(tokio::spawn(async move {
                let mut tick = tokio::time::interval_at(Instant::now() + LINK_CHECK, LINK_CHECK);
                loop {
                    tick.tick().await;
                    let (Some(sh), Some(c)) = (wsh.upgrade(), wc.upgrade()) else {
                        break;
                    };
                    if !def.in_range(sh.clock.now_s()) {
                        sh.drop_link(&c, LINK_LOST);
                        break;
                    }
                }
            }));
        }

        let mut msg = format!("connected, MTU {DEFAULT_MTU}");
        if let Some(s) = summary {
            msg.push_str(", ");
            msg.push_str(&s);
        }
        self.log(done.message(msg));
        Ok(info)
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
        let taken = {
            let mut t = sh.table.lock();
            let e = t.remove(&address);
            match &e {
                Some(Entry::Pending(_)) => {
                    sh.emit(disconnected_info(address, sh.device_name(address), false))
                }
                Some(Entry::Connected(c)) => {
                    c.kill();
                    sh.emit(c.disconnected_info());
                }
                None => {}
            }
            e
        };
        match taken {
            Some(Entry::Pending(mut p)) => {
                if let Some(tx) = p.cancel.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = p.finished.take() {
                    let _ = tokio::time::timeout(CANCEL_WAIT, rx).await;
                }
                self.log(done(t0.elapsed()).message("connect cancelled"));
                Ok(())
            }
            Some(Entry::Connected(_)) => {
                // Best-effort CCCD resets and link teardown take a moment.
                let d = sh.rng.lock().millis(20.0, 60.0);
                tokio::time::sleep(d).await;
                self.log(done(t0.elapsed()).message("disconnected"));
                Ok(())
            }
            None => {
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
            let d = if cached {
                conn.latency(15.0, 60.0)
            } else {
                conn.latency(200.0, 600.0)
            };
            tokio::time::sleep(d).await;
            sh.finish_discovery(&conn)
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

    fn lookup_char(&self, address: BtAddr, handle: u16) -> (CoreResult<CharRef>, Target) {
        let r = self.sh.get(address).and_then(|conn| {
            let (target, props, kind) = {
                let st = conn.st.lock();
                let ch = if st.discovered {
                    st.profile.char(handle)?
                } else {
                    return Err(no_char_error(handle));
                };
                let target = Target {
                    service: Some(ch.service_uuid.clone()),
                    char_uuid: Some(ch.uuid.clone()),
                    handle: Some(handle),
                };
                (target, ch.props, ch.kind)
            };
            Ok((
                CharRef {
                    conn,
                    handle,
                    props,
                    kind,
                },
                target,
            ))
        });
        match r {
            Ok((c, t)) => (Ok(c), t),
            Err(e) => (Err(e), Target::handle(handle)),
        }
    }

    pub(crate) async fn read(&self, address: BtAddr, handle: u16) -> CoreResult<Vec<u8>> {
        let (lookup, target) = self.lookup_char(address, handle);
        self.log(target.draft(LogDir::Tx, LogOp::Read, address));
        let t0 = Instant::now();
        let r = match lookup {
            Ok(c) => read_steps(&c).await,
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
            Ok(c) => write_steps(&c, value, with_response).await,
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
            Ok(c) => subscribe_steps(&c, mode).await,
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

    // ───────────────────────────── descriptors ─────────────────────────────

    fn lookup_desc(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
    ) -> (CoreResult<DescRef>, Target) {
        let r = self.sh.get(address).and_then(|conn| {
            let (target, desc_uuid, desc_short, char_props) = {
                let st = conn.st.lock();
                if !st.discovered {
                    return Err(no_char_error(char_handle));
                }
                let (ch, d) = st.profile.desc(char_handle, desc_handle)?;
                let target = Target {
                    service: Some(ch.service_uuid.clone()),
                    char_uuid: Some(ch.uuid.clone()),
                    handle: Some(desc_handle),
                };
                (target, d.uuid.clone(), d.short, ch.props)
            };
            Ok((
                DescRef {
                    conn,
                    char_handle,
                    desc_handle,
                    desc_uuid,
                    desc_short,
                    char_props,
                },
                target,
            ))
        });
        match r {
            Ok((d, t)) => (Ok(d), t),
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
            .map(|d| format!("descriptor {}", d.desc_uuid));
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
            Ok(d) => read_desc_steps(&d).await,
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
            .map(|d| format!("descriptor {}", d.desc_uuid));
        let with_name = |d: LogDraft| match &name {
            Some(n) => d.message(n.clone()),
            None => d,
        };
        self.log(with_name(target.draft(LogDir::Tx, LogOp::DescWrite, address)).value_bytes(value));
        let t0 = Instant::now();
        let r = match lookup {
            Ok(d) => write_desc_steps(&d, value).await,
            Err(e) => Err(e),
        };
        let d =
            with_name(target.draft(LogDir::Info, LogOp::DescWrite, address)).duration(t0.elapsed());
        self.log(d.result(&r));
        r
    }

    // ───────────────────────────── pairing ─────────────────────────────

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
        let r = self.pair_steps(address, pin.as_deref()).await;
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

    async fn pair_steps(
        &self,
        address: BtAddr,
        pin: Option<&str>,
    ) -> CoreResult<(&'static str, Option<Arc<Conn>>)> {
        let sh = &*self.sh;
        let conn = sh.get(address).ok();
        let def = sh
            .device(address)
            .ok_or_else(|| not_found_device(address))?;
        if !def.connectable {
            return Err(CoreError::unsupported(
                "this device cannot be paired (it is not connectable)",
            ));
        }
        if sh.bonded.lock().contains(&address) {
            return Ok(("already paired", conn));
        }
        let kind = match &conn {
            Some(c) => c.st.lock().profile.pairing,
            None => Profile::build(address, def.name()).pairing,
        };
        let (delay, code) = {
            let mut r = sh.rng.lock();
            (r.millis(500.0, 1200.0), r.below(1_000_000))
        };
        tokio::time::sleep(delay).await;
        match kind {
            PairingKind::ProvidePin => match pin {
                None => {
                    return Err(CoreError::invalid_argument(
                        "pairing failed: required handler not registered (the device asks for input such as a PIN; pass a pin)",
                    ));
                }
                Some(p) if p != SIM_PIN => {
                    return Err(CoreError::new(
                        ErrorCode::GattError,
                        "pairing failed: authentication failure",
                    ));
                }
                Some(_) => {}
            },
            PairingKind::NumericComparison => self.log(
                LogDraft::central(LogDir::Info, LogOp::Pair)
                    .address(address)
                    .message(format!("pairing: numeric comparison {code:06} (accepted)")),
            ),
            PairingKind::ConfirmOnly => {}
        }
        sh.bonded.lock().insert(address);
        Ok(("paired", conn))
    }

    pub(crate) async fn unpair(&self, address: BtAddr) -> CoreResult<()> {
        let sh = &*self.sh;
        self.log(
            LogDraft::central(LogDir::Tx, LogOp::Pair)
                .address(address)
                .message("unpair"),
        );
        let t0 = Instant::now();
        let r = async {
            let conn = sh.get(address).ok();
            sh.device(address)
                .ok_or_else(|| not_found_device(address))?;
            let d = sh.rng.lock().millis(100.0, 300.0);
            tokio::time::sleep(d).await;
            let was = sh.bonded.lock().remove(&address);
            Ok((if was { "unpaired" } else { "already unpaired" }, conn))
        }
        .await;
        let done = LogDraft::central(LogDir::Info, LogOp::Pair)
            .address(address)
            .duration(t0.elapsed());
        match r {
            Ok((status, conn)) => {
                sh.set_paired(conn, false);
                self.log(done.message(status));
                Ok(())
            }
            Err(e) => {
                self.log(done.failed(&e));
                Err(e)
            }
        }
    }

    // ───────────────────────────── lifecycle ─────────────────────────────

    /// Disconnect everything and cancel pending connects (app exit).
    pub(crate) async fn shutdown(&self) {
        let sh = &*self.sh;
        let (pending, closed) = {
            let mut t = sh.table.lock();
            let mut pending = Vec::new();
            let mut closed = Vec::new();
            for (addr, e) in std::mem::take(&mut *t) {
                match e {
                    Entry::Pending(mut p) => {
                        sh.emit(disconnected_info(addr, sh.device_name(addr), false));
                        if let Some(tx) = p.cancel.take() {
                            let _ = tx.send(());
                        }
                        pending.extend(p.finished.take());
                    }
                    Entry::Connected(c) => {
                        c.kill();
                        sh.emit(c.disconnected_info());
                        closed.push(addr);
                    }
                }
            }
            (pending, closed)
        };
        for addr in closed {
            self.log(
                LogDraft::central(LogDir::Info, LogOp::Disconnect)
                    .address(addr)
                    .message("disconnected (shutdown)"),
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

// ───────────────────────────── device side of each request ─────────────────────────────

async fn read_steps(c: &CharRef) -> CoreResult<Vec<u8>> {
    tokio::time::sleep(c.conn.latency(12.0, 60.0)).await;
    let conn = &c.conn;
    let mut st = conn.st.lock();
    if !st.alive {
        return Err(unreachable("read"));
    }
    if c.props & PROP_READ == 0 {
        return Err(att_error("read", 0x02));
    }
    if c.kind == CharKind::Secure && !st.paired {
        return Err(att_error("read", 0x05));
    }
    if conn.flaky && st.rng.chance(0.03) {
        return Err(att_error("read", 0x0E));
    }
    Ok(st.read_value(c.handle, c.kind, &conn.clock))
}

async fn write_steps(c: &CharRef, value: &[u8], with_response: bool) -> CoreResult<()> {
    let what = if with_response {
        "write"
    } else {
        "write without response"
    };
    let mtu = c.conn.st.lock().mtu;
    if with_response && c.props & PROP_WRITE == 0 {
        return Err(att_error(what, 0x03));
    }
    if !with_response && c.props & PROP_WRITE_NO_RSP == 0 {
        return Err(CoreError::invalid_argument(format!(
            "characteristic 0x{:04X} does not support write without response",
            c.handle
        )));
    }
    let max_no_rsp = usize::from(mtu.saturating_sub(3));
    if !with_response && value.len() > max_no_rsp {
        return Err(CoreError::invalid_argument(format!(
            "value is {} bytes, exceeds MTU-3 ({max_no_rsp})",
            value.len()
        )));
    }
    if value.len() > 512 {
        return Err(att_error(what, 0x0D));
    }
    let d = if with_response {
        c.conn.latency(10.0, 45.0)
    } else {
        c.conn.latency(1.0, 4.0)
    };
    tokio::time::sleep(d).await;
    let weak = Arc::downgrade(&c.conn);
    let mut st = c.conn.st.lock();
    if !st.alive {
        return Err(unreachable(what));
    }
    if c.kind == CharKind::Secure && !st.paired {
        return Err(att_error(what, 0x05));
    }
    if with_response && c.conn.flaky && st.rng.chance(0.03) {
        return Err(att_error(what, 0x0E));
    }
    if c.kind == CharKind::HrControlPoint && value != [0x01] {
        return Err(att_error(what, 0x80));
    }
    if let Some(ch) = st.profile.char_mut(c.handle) {
        ch.value = value.to_vec();
    }
    if c.kind == CharKind::UartRx {
        st.uart_write(&weak, value);
    }
    Ok(())
}

async fn subscribe_steps(c: &CharRef, mode: SubscribeMode) -> CoreResult<()> {
    let needed = match mode {
        SubscribeMode::None => 0,
        SubscribeMode::Notify => PROP_NOTIFY,
        SubscribeMode::Indicate => PROP_INDICATE,
    };
    if needed != 0 && c.props & needed == 0 {
        return Err(CoreError::invalid_argument(format!(
            "characteristic 0x{:04X} does not support {}",
            c.handle,
            mode_name(mode)
        )));
    }
    if needed == 0 && c.props & (PROP_NOTIFY | PROP_INDICATE) == 0 {
        return Err(CoreError::invalid_argument(format!(
            "characteristic 0x{:04X} has no CCCD",
            c.handle
        )));
    }
    tokio::time::sleep(c.conn.latency(15.0, 60.0)).await;
    let weak = Arc::downgrade(&c.conn);
    let mut st = c.conn.st.lock();
    if !st.alive {
        return Err(unreachable("subscribe"));
    }
    match mode {
        SubscribeMode::None => {
            st.subs.remove(&c.handle);
            st.apply_cccd(&weak, c.handle, 0);
        }
        SubscribeMode::Notify => {
            st.subs.insert(c.handle, false);
            st.apply_cccd(&weak, c.handle, 1);
        }
        SubscribeMode::Indicate => {
            st.subs.insert(c.handle, true);
            st.apply_cccd(&weak, c.handle, 2);
        }
    }
    Ok(())
}

async fn read_desc_steps(d: &DescRef) -> CoreResult<Vec<u8>> {
    tokio::time::sleep(d.conn.latency(10.0, 40.0)).await;
    let st = d.conn.st.lock();
    if !st.alive {
        return Err(unreachable("descriptor read"));
    }
    st.profile
        .desc(d.char_handle, d.desc_handle)
        .map(|(_, desc)| desc.value.clone())
}

async fn write_desc_steps(d: &DescRef, value: &[u8]) -> CoreResult<()> {
    const WHAT: &str = "descriptor write";
    tokio::time::sleep(d.conn.latency(10.0, 45.0)).await;
    let weak = Arc::downgrade(&d.conn);
    let mut st = d.conn.st.lock();
    if !st.alive {
        return Err(unreachable(WHAT));
    }
    match d.desc_short {
        UUID_CCCD => {
            // Device side only: values reach the log only while the host is subscribed.
            let v = match value {
                [0, 0] => 0,
                [1, 0] if d.char_props & PROP_NOTIFY != 0 => 1,
                [2, 0] if d.char_props & PROP_INDICATE != 0 => 2,
                _ => return Err(att_error(WHAT, 0xFD)),
            };
            st.apply_cccd(&weak, d.char_handle, v);
        }
        UUID_USER_DESCRIPTION | UUID_PRESENTATION => return Err(att_error(WHAT, 0x03)),
        _ => {
            if let Some(desc) = st
                .profile
                .char_mut(d.char_handle)
                .and_then(|ch| ch.descs.iter_mut().find(|x| x.handle == d.desc_handle))
            {
                desc.value = value.to_vec();
            }
        }
    }
    Ok(())
}
