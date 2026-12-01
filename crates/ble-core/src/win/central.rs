//! Central / GATT client (ARCHITECTURE §3.4).
//!
//! Connection table `HashMap<BtAddr, Arc<Conn>>`; `Conn` = `BluetoothLEDevice` +
//! `GattSession` (`MaintainConnection = true`) + handle → characteristic/descriptor map
//! ([`HandleMap`]) + subscriptions. Characteristics are addressed by attribute handle.
//!
//! Link events (`ConnectionStatusChanged`, `MaxPduSizeChanged`, `SessionStatusChanged`) are
//! sent by the WinRT handlers to a dispatcher task, which emits `central:connection`, logs
//! MTU changes and tears connections down on link loss. Each connection has a generation
//! number so late events of an earlier connection to the same address are ignored.
//! Each connection's `central:connection` events pass its [`EmitGate`], which guarantees the
//! order `connected` → updates → `disconnected` and drops anything after `disconnected`,
//! whichever thread (connect, dispatcher, disconnect, discover, pair) emits.
//! Across successive connections to one address, the [`Table`] keeps the address reserved
//! until the previous connection (or attempt) has emitted its `disconnected`, so per address
//! the events always read `(connecting (connected update*)? disconnected)*` (see
//! [`Attempt`], [`Teardown`] and the lock order there).
//! Incoming notifications: the `ValueChanged` handler logs `central/rx/notify|indicate`
//! and publishes a [`Notification`] on the hub.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic as WinChar, GattClientCharacteristicConfigurationDescriptorValue as Cccd,
    GattCommunicationStatus, GattDescriptor as WinDesc, GattDeviceService, GattReadResult,
    GattSession, GattSessionStatus, GattSessionStatusChangedEventArgs, GattValueChangedEventArgs,
    GattWriteOption,
};
use windows::Devices::Bluetooth::{
    BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
};
use windows::Devices::Enumeration::{
    DeviceInformationCustomPairing, DevicePairingKinds, DevicePairingProtectionLevel,
    DevicePairingRequestedEventArgs,
};
use windows::Foundation::TypedEventHandler;
use windows::core::{HSTRING, IInspectable};

use crate::addr::BtAddr;
use crate::backend::{BackendContext, Notification, NotificationHub};
use crate::error::{CoreError, CoreResult};
use crate::events::{CoreEvent, EventSink};
use crate::packet_log::{LogDraft, PacketLog};
use crate::types::{
    ConnectOptions, ConnectionInfo, ConnectionState, GattCharacteristic, GattDescriptor,
    GattService, LogDir, LogOp, SubscribeMode,
};
use crate::uuid;

use super::WinBackend;
use super::gatt_map::{CharSlot, DescSlot, HandleMap, PROP_INDICATE, PROP_NOTIFY, char_properties};
use super::util::{
    EventToken, bluetooth_error_name, buffer_to_vec, gatt_status, is_null_result, non_empty,
    opt_u8, pairing_result, timed, ts_or_now, unpairing_result, vec_to_buffer, wait,
};

/// Single GATT operation (read/write/CCCD/descriptor).
const GATT_OP_TIMEOUT: Duration = Duration::from_secs(30);
/// Full discovery (many round trips).
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);
/// Pairing may wait for the user on the device side.
const PAIR_TIMEOUT: Duration = Duration::from_secs(60);
/// Best-effort CCCD reset per subscription on disconnect/shutdown.
const TEARDOWN_CCCD_TIMEOUT: Duration = Duration::from_secs(2);
/// After connecting, a link that is not up yet gets this long before it counts as lost.
const LINK_GRACE: Duration = Duration::from_secs(1);

/// Central-area state.
pub(crate) struct CentralArea {
    shared: Arc<CentralShared>,
    dispatcher: Mutex<Option<JoinHandle<()>>>,
}

struct CentralShared {
    ctx: BackendContext,
    hub: NotificationHub,
    /// Connections and connects in progress (one lock: see [`Table`]).
    table: Mutex<Table<Arc<Conn>>>,
    next_epoch: AtomicU64,
    link_tx: mpsc::UnboundedSender<LinkEvent>,
    /// Taken by the dispatcher when it starts.
    link_rx: Mutex<Option<mpsc::UnboundedReceiver<LinkEvent>>>,
}

#[derive(Debug)]
enum LinkEvent {
    Status {
        addr: BtAddr,
        epoch: u64,
        connected: bool,
    },
    Mtu {
        addr: BtAddr,
        epoch: u64,
        mtu: u16,
    },
    SessionClosed {
        addr: BtAddr,
        epoch: u64,
        error: Option<&'static str>,
    },
}

struct Conn {
    addr: BtAddr,
    epoch: u64,
    device: BluetoothLEDevice,
    session: GattSession,
    name: Option<String>,
    st: Mutex<ConnState>,
    /// ConnectionStatusChanged / MaxPduSizeChanged / SessionStatusChanged.
    link_tokens: Mutex<Vec<EventToken>>,
    /// Orders this connection's `central:connection` events (see [`EmitGate`]).
    gate: EmitGate,
}

#[derive(Default)]
struct ConnState {
    connected: bool,
    mtu: Option<u16>,
    paired: bool,
    services: Option<Vec<GattService>>,
    map: HandleMap<WinChar, WinDesc>,
    /// Every `GattDeviceService` obtained on this connection (closed on teardown).
    win_services: Vec<GattDeviceService>,
    /// By characteristic handle.
    subs: HashMap<u16, Sub>,
}

struct Sub {
    ch: WinChar,
    indication: Arc<AtomicBool>,
    /// `ValueChanged` registration.
    _token: EventToken,
}

impl Conn {
    fn info(&self) -> ConnectionInfo {
        let st = self.st.lock();
        ConnectionInfo {
            address: self.addr.to_string(),
            name: self.name.clone(),
            state: if st.connected {
                ConnectionState::Connected
            } else {
                ConnectionState::Connecting
            },
            mtu: st.mtu,
            paired: st.paired,
            services: st.services.clone(),
        }
    }

    fn disconnected_info(&self) -> ConnectionInfo {
        let paired = self.st.lock().paired;
        disconnected_info(self.addr, self.name.clone(), paired)
    }

    fn char_slot(&self, handle: u16) -> CoreResult<CharSlot<WinChar>> {
        self.st.lock().map.char(handle).cloned()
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

impl Link for Arc<Conn> {
    fn gate(&self) -> &EmitGate {
        &self.gate
    }
    fn closed_info(&self) -> ConnectionInfo {
        Conn::disconnected_info(self)
    }
    fn release(&self) {
        close_conn(self);
    }
}

/// Drop subscriptions and handlers, close services, session and device (sync, no I/O).
fn close_conn(conn: &Conn) {
    let (subs, services) = {
        let mut st = conn.st.lock();
        st.map = HandleMap::default();
        (
            std::mem::take(&mut st.subs),
            std::mem::take(&mut st.win_services),
        )
    };
    drop(subs);
    conn.link_tokens.lock().clear();
    for s in services {
        let _ = s.Close();
    }
    let _ = conn.session.Close();
    let _ = conn.device.Close();
}

// ───────────────────────────── event ordering ─────────────────────────────

/// Orders the `central:connection` events of one connection (one epoch): `connected` at most
/// once and first, then updates (link status, MTU, services, paired), then `disconnected` at
/// most once, and nothing after it. If the connection is torn down before `connected` was
/// announced, `disconnected` is emitted and the late `connected` (and any update) is dropped.
///
/// Every event is built and handed to the sink while the gate's own lock is held, so two
/// threads emitting for the same connection cannot overtake each other between the check and
/// the emit. That lock is a leaf: callers take it holding no other lock; the `emit` closure
/// may lock `Conn::st` (order gate → st) but never the table and never awaits; the event sink
/// only enqueues (backend.rs threading rules), so it cannot call back into this module.
///
/// Free of WinRT types so the ordering is unit-tested without a radio.
#[derive(Default)]
struct EmitGate {
    phase: Mutex<GatePhase>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum GatePhase {
    /// Committed (or still being set up); `connected` not announced yet. Updates are dropped:
    /// the `connected` event is built later and carries the state they changed.
    #[default]
    Pending,
    /// `connected` was emitted; updates go out.
    Open,
    /// `disconnected` was emitted; nothing more for this connection.
    Closed,
}

impl EmitGate {
    /// Emit the `connected` event unless it was already announced or the connection is gone.
    fn announce(&self, emit: impl FnOnce()) -> bool {
        let mut phase = self.phase.lock();
        if *phase != GatePhase::Pending {
            return false;
        }
        *phase = GatePhase::Open;
        emit();
        true
    }

    /// Emit a state update, only between `connected` and `disconnected`.
    fn update(&self, emit: impl FnOnce()) -> bool {
        let phase = self.phase.lock();
        if *phase != GatePhase::Open {
            return false;
        }
        emit();
        true
    }

    /// Emit the final `disconnected` event (once); closes the gate.
    fn close(&self, emit: impl FnOnce()) -> bool {
        let mut phase = self.phase.lock();
        if *phase == GatePhase::Closed {
            return false;
        }
        *phase = GatePhase::Closed;
        emit();
        true
    }
}

// ───────────────────────────── connection table ─────────────────────────────

/// Connection table plus the connect attempts in progress and the connections being torn
/// down, kept under **one** lock so that "connected / connecting?" checks, the pending →
/// connected hand-over, cancellation and the start/end of a teardown are atomic with respect
/// to each other.
///
/// Invariants: an address is never in both `conns` and `pending`, and never in both `conns`
/// and `closing` (a connection moves `conns` → `closing`, and [`Table::commit`] refuses while
/// the address is closing). `pending` and `closing` may coexist: a new attempt then waits for
/// the teardown before it announces anything ([`Ticket::after`]).
///
/// # Per-address event order
/// `central:connection` events of one address are emitted only by the current *owner* of the
/// address, and ownership passes on only after the previous owner's last event:
/// - an attempt ([`Attempt`]) owns it from [`Table::begin`] until [`Table::commit`] (it emits
///   `connecting` after any earlier teardown has ended) or until it frees its pending slot
///   (after emitting its own `disconnected`, if it had emitted `connecting`);
/// - a connection owns it from the commit until its [`Teardown`] has emitted `disconnected`
///   and ended the closing entry ([`Table::end_closing`]); the connection's own events are
///   ordered by its [`EmitGate`].
///
/// So per address the stream is `(connecting (connected update*)? disconnected)*`, in the same
/// order as the table transitions. The table is only ever *waited for* per address, so a slow
/// teardown never holds up other addresses.
///
/// # Lock order
/// The table lock is a leaf: it is never held while calling the event sink, taking a gate or
/// `Conn::st`, or across an `.await` (every user takes it for one statement). Emitting happens
/// either under a connection's gate lock (gate → `Conn::st` → sink) or under no lock at all
/// (an attempt's `connecting` / `disconnected`). The sink only enqueues (backend.rs threading
/// rules), so it can never call back into this module.
///
/// Generic over the connection type so the bookkeeping is unit-tested without a radio.
struct Table<C> {
    conns: HashMap<BtAddr, C>,
    pending: HashMap<BtAddr, PendingSlot>,
    /// Connections taken out of `conns` whose teardown has not emitted `disconnected` yet.
    closing: HashMap<BtAddr, ClosingSlot>,
    next_id: u64,
}

/// The table's side of a teardown in progress.
struct ClosingSlot {
    id: u64,
    /// Attempts waiting for this teardown; dropped (which wakes them) by [`Table::end_closing`].
    waiters: Vec<oneshot::Sender<()>>,
}

/// A connection taken out of `conns` for teardown. The address stays reserved until
/// [`Table::end_closing`] with this `id` (done by [`Teardown`]).
struct Closing<C> {
    addr: BtAddr,
    id: u64,
    conn: C,
}

/// The table's side of a connect attempt.
struct PendingSlot {
    id: u64,
    /// `Some` until the attempt is cancelled (sending wakes the attempt).
    cancel: Option<oneshot::Sender<()>>,
    /// Resolves (its sender is dropped) once the attempt has cleaned up and left the table.
    finished: Option<oneshot::Receiver<()>>,
}

/// The connect attempt's side of its [`PendingSlot`].
struct Ticket {
    id: u64,
    /// Resolves when the attempt is cancelled.
    cancel: oneshot::Receiver<()>,
    /// Dropped after the attempt has removed its slot ([`Table::finish`]).
    finished: oneshot::Sender<()>,
    /// `Some` if the address was still being torn down: resolves once that teardown has
    /// emitted its `disconnected`. The attempt must await it before emitting `connecting`.
    after: Option<oneshot::Receiver<()>>,
}

enum Begin<C> {
    /// Already connected: no new attempt.
    Connected(C),
    /// Another attempt (possibly being cancelled) holds the address.
    Busy,
    Started(Ticket),
}

enum Stop<C> {
    /// A pending attempt was cancelled. Await the receiver (if this call was the one that
    /// cancelled it) to know when it has cleaned up.
    Cancelled(Option<oneshot::Receiver<()>>),
    /// Taken out of `conns` (now closing); the caller tears it down ([`Teardown`]).
    Connected(Closing<C>),
    /// Not connected (an address whose teardown is still running counts as not connected).
    NotFound,
}

impl<C> Table<C> {
    fn new() -> Self {
        Self {
            conns: HashMap::new(),
            pending: HashMap::new(),
            closing: HashMap::new(),
            next_id: 1,
        }
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Start a connect attempt unless the address is connected or already connecting. If the
    /// address is still being torn down the attempt starts anyway (so it can be cancelled)
    /// but must wait for [`Ticket::after`] before emitting anything.
    fn begin(&mut self, addr: BtAddr) -> Begin<C>
    where
        C: Clone,
    {
        if let Some(c) = self.conns.get(&addr) {
            return Begin::Connected(c.clone());
        }
        if self.pending.contains_key(&addr) {
            return Begin::Busy;
        }
        let id = self.next_id();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (finished_tx, finished_rx) = oneshot::channel();
        self.pending.insert(
            addr,
            PendingSlot {
                id,
                cancel: Some(cancel_tx),
                finished: Some(finished_rx),
            },
        );
        let after = self.closing.get_mut(&addr).map(|slot| {
            let (tx, rx) = oneshot::channel();
            slot.waiters.push(tx);
            rx
        });
        Begin::Started(Ticket {
            id,
            cancel: cancel_rx,
            finished: finished_tx,
            after,
        })
    }

    /// Hand a successful attempt over to the connection table. `Err(conn)` if the attempt was
    /// cancelled (or is not the current one, or the address is still closing — impossible
    /// for an attempt that awaited [`Ticket::after`]): the caller must tear `conn` down.
    /// `Ok(Some(old))` returns an entry that was replaced (cannot happen while the invariant
    /// holds; the caller closes it so nothing leaks).
    fn commit(&mut self, addr: BtAddr, id: u64, conn: C) -> Result<Option<C>, C> {
        match self.pending.get(&addr) {
            Some(slot) if slot.id == id && slot.cancel.is_some() => {}
            _ => return Err(conn),
        }
        if self.closing.contains_key(&addr) {
            return Err(conn);
        }
        self.pending.remove(&addr);
        Ok(self.conns.insert(addr, conn))
    }

    /// Move `addr`'s connection to `closing` (its address stays reserved until
    /// [`Self::end_closing`]).
    fn start_closing(&mut self, addr: BtAddr, conn: C) -> Closing<C> {
        let id = self.next_id();
        let old = self.closing.insert(
            addr,
            ClosingSlot {
                id,
                waiters: Vec::new(),
            },
        );
        // `conns` and `closing` are exclusive, so there is never an earlier teardown here.
        debug_assert!(old.is_none(), "two teardowns of {addr}");
        Closing { addr, id, conn }
    }

    /// Take the connection of `addr` out for teardown if `matches` accepts it (e.g. the
    /// right epoch).
    fn take_for_teardown(
        &mut self,
        addr: BtAddr,
        matches: impl FnOnce(&C) -> bool,
    ) -> Option<Closing<C>> {
        if !self.conns.get(&addr).is_some_and(matches) {
            return None;
        }
        let conn = self.conns.remove(&addr)?;
        Some(self.start_closing(addr, conn))
    }

    /// The teardown `id` has emitted its `disconnected`: free the address and wake the attempt
    /// waiting for it, if any.
    fn end_closing(&mut self, addr: BtAddr, id: u64) {
        if self.closing.get(&addr).is_some_and(|s| s.id == id) {
            // Dropping the slot drops the waiters' senders, which wakes them.
            self.closing.remove(&addr);
        }
    }

    /// Every connection, taken out for teardown (shutdown).
    fn close_all(&mut self) -> Vec<Closing<C>> {
        let conns: Vec<(BtAddr, C)> = self.conns.drain().collect();
        conns
            .into_iter()
            .map(|(addr, c)| self.start_closing(addr, c))
            .collect()
    }

    /// The attempt `id` has ended (any way): free the address.
    fn finish(&mut self, addr: BtAddr, id: u64) {
        if self.pending.get(&addr).is_some_and(|s| s.id == id) {
            self.pending.remove(&addr);
        }
    }

    /// `central_disconnect`: cancel a pending attempt, or remove the connection.
    fn stop(&mut self, addr: BtAddr) -> Stop<C> {
        if let Some(slot) = self.pending.get_mut(&addr) {
            return match slot.cancel.take() {
                Some(tx) => {
                    let _ = tx.send(());
                    Stop::Cancelled(slot.finished.take())
                }
                None => Stop::Cancelled(None),
            };
        }
        match self.conns.remove(&addr) {
            Some(c) => Stop::Connected(self.start_closing(addr, c)),
            None => Stop::NotFound,
        }
    }

    /// Cancel every pending attempt; returns the receivers to await their cleanup.
    fn cancel_all(&mut self) -> Vec<oneshot::Receiver<()>> {
        let mut out = Vec::new();
        for slot in self.pending.values_mut() {
            if let Some(tx) = slot.cancel.take() {
                let _ = tx.send(());
                out.extend(slot.finished.take());
            }
        }
        out
    }

    /// Remove every connection without a teardown (the area is being dropped: no events).
    fn drain_conns(&mut self) -> Vec<C> {
        self.conns.drain().map(|(_, c)| c).collect()
    }
}

/// What the ordering logic needs from a connection (implemented by `Arc<Conn>`; tests use a
/// fake without WinRT).
trait Link: Clone {
    fn gate(&self) -> &EmitGate;
    /// The final `disconnected` event.
    fn closed_info(&self) -> ConnectionInfo;
    /// Release OS resources (sync, no I/O; harmless to repeat).
    fn release(&self);
}

/// A connect attempt's hold on its address (the RAII side of [`PendingSlot`]). Emits the
/// attempt's `connecting` and, if the attempt fails, its `disconnected` — both while the
/// pending slot is still held, so nothing of a later connection to the address can come in
/// between. On drop (any way, including the connect future being dropped) it emits the
/// `disconnected` still owed for a `connecting`, frees the slot, then drops `_finished` to
/// wake a `central_disconnect` waiting on the cancel.
struct Attempt<'a, C> {
    table: &'a Mutex<Table<C>>,
    sink: &'a dyn EventSink,
    addr: BtAddr,
    id: u64,
    /// `connecting` went out and neither a `disconnected` nor the hand-over answered it yet.
    owes_disconnected: bool,
    _finished: oneshot::Sender<()>,
}

impl<'a, C> Attempt<'a, C> {
    fn new(
        table: &'a Mutex<Table<C>>,
        sink: &'a dyn EventSink,
        addr: BtAddr,
        id: u64,
        finished: oneshot::Sender<()>,
    ) -> Self {
        Self {
            table,
            sink,
            addr,
            id,
            owes_disconnected: false,
            _finished: finished,
        }
    }

    /// Emit `connecting`. Only after [`Ticket::after`] (if any) has resolved.
    fn connecting(&mut self) {
        self.sink
            .emit(CoreEvent::CentralConnection(connecting_info(self.addr)));
        self.owes_disconnected = true;
    }

    /// The attempt failed: emit its `disconnected` (if `connecting` went out).
    fn fail(&mut self, info: ConnectionInfo) {
        if std::mem::take(&mut self.owes_disconnected) {
            self.sink.emit(CoreEvent::CentralConnection(info));
        }
    }

    /// [`Table::commit`] succeeded: from now on the connection's gate owns the address.
    fn committed(&mut self) {
        self.owes_disconnected = false;
    }
}

impl<C> Drop for Attempt<'_, C> {
    fn drop(&mut self) {
        self.fail(disconnected_info(self.addr, None, false));
        self.table.lock().finish(self.addr, self.id);
        // `_finished` is dropped after this body, i.e. after the slot is gone.
    }
}

/// Tears down a connection taken out of the table ([`Closing`]). On drop: release the OS
/// resources, emit `disconnected` through the connection's gate (dropped if it already went
/// out), and only then end the closing entry, which lets the next attempt to the address emit
/// its `connecting`. Async cleanup (CCCD resets) runs while the guard is alive; dropping the
/// future mid-way still completes the teardown, so an address is never left reserved.
struct Teardown<'a, C: Link> {
    table: &'a Mutex<Table<C>>,
    sink: &'a dyn EventSink,
    closing: Closing<C>,
}

impl<'a, C: Link> Teardown<'a, C> {
    fn new(table: &'a Mutex<Table<C>>, sink: &'a dyn EventSink, closing: Closing<C>) -> Self {
        Self {
            table,
            sink,
            closing,
        }
    }

    fn conn(&self) -> &C {
        &self.closing.conn
    }
}

impl<C: Link> Drop for Teardown<'_, C> {
    fn drop(&mut self) {
        let c = &self.closing;
        c.conn.release();
        // Gate lock → `Conn::st` (closed_info) → sink; no other lock held.
        c.conn.gate().close(|| {
            self.sink
                .emit(CoreEvent::CentralConnection(c.conn.closed_info()))
        });
        self.table.lock().end_closing(c.addr, c.id);
    }
}

/// Wait (cancellable, bounded by `timeout` → `busy`) until the previous connection to `addr`
/// has emitted its `disconnected` ([`Ticket::after`]).
async fn wait_turn(
    after: Option<oneshot::Receiver<()>>,
    cancel: &mut oneshot::Receiver<()>,
    timeout: Duration,
    addr: BtAddr,
) -> CoreResult<()> {
    let Some(after) = after else { return Ok(()) };
    unless_cancelled(cancel, cancelled_error(addr), async move {
        // `Err(RecvError)` is the normal wake-up (the closing slot dropped its sender).
        tokio::time::timeout(timeout, after)
            .await
            .map(|_| ())
            .map_err(|_| {
                CoreError::busy(format!(
                    "the previous connection to {addr} is still being closed"
                ))
            })
    })
    .await
}

/// Run `fut` unless the attempt is cancelled first (→ `on_cancel`). Cancellation wins ties.
async fn unless_cancelled<T, F>(
    cancel: &mut oneshot::Receiver<()>,
    on_cancel: CoreError,
    fut: F,
) -> CoreResult<T>
where
    F: Future<Output = CoreResult<T>>,
{
    tokio::select! {
        biased;
        // `Err` (sender dropped) also means the slot is gone: treat as cancelled.
        _ = cancel => Err(on_cancel),
        r = fut => r,
    }
}

fn cancelled_error(addr: BtAddr) -> CoreError {
    CoreError::cancelled(format!("connect to {addr} cancelled"))
}

/// How long `central_disconnect` / shutdown wait for a cancelled connect to clean up.
const CANCEL_WAIT: Duration = Duration::from_secs(5);

impl CentralShared {
    /// Raw emit, only called through a connection's [`EmitGate`] ([`Self::announce`],
    /// [`Self::emit_update`]). An attempt's `connecting` / failure `disconnected` go through
    /// its [`Attempt`], a connection's final `disconnected` through its [`Teardown`].
    fn emit(&self, info: ConnectionInfo) {
        self.ctx.events.emit(CoreEvent::CentralConnection(info));
    }

    fn attempt(
        &self,
        addr: BtAddr,
        id: u64,
        finished: oneshot::Sender<()>,
    ) -> Attempt<'_, Arc<Conn>> {
        Attempt::new(&self.table, &*self.ctx.events, addr, id, finished)
    }

    fn teardown(&self, closing: Closing<Arc<Conn>>) -> Teardown<'_, Arc<Conn>> {
        Teardown::new(&self.table, &*self.ctx.events, closing)
    }

    /// `connected` for `conn`, returning the info emitted; `None` if the connection was already
    /// torn down (`disconnected` emitted) or announced.
    fn announce(&self, conn: &Conn) -> Option<ConnectionInfo> {
        let mut out = None;
        conn.gate.announce(|| {
            let info = conn.info();
            self.emit(info.clone());
            out = Some(info);
        });
        out
    }

    /// Current state of `conn`, if it was announced and is not torn down yet.
    fn emit_update(&self, conn: &Conn) {
        conn.gate.update(|| self.emit(conn.info()));
    }

    fn get(&self, addr: BtAddr) -> CoreResult<Arc<Conn>> {
        self.table
            .lock()
            .conns
            .get(&addr)
            .cloned()
            .ok_or_else(|| CoreError::not_connected(format!("{addr} is not connected")))
    }

    fn get_epoch(&self, addr: BtAddr, epoch: u64) -> Option<Arc<Conn>> {
        self.table
            .lock()
            .conns
            .get(&addr)
            .filter(|c| c.epoch == epoch)
            .cloned()
    }

    fn is_current(&self, conn: &Conn) -> bool {
        self.get_epoch(conn.addr, conn.epoch).is_some()
    }

    /// Link loss: remove from the table, clean up, emit `disconnected`, log the reason.
    fn drop_link(&self, addr: BtAddr, epoch: u64, reason: &str) {
        let closing = self
            .table
            .lock()
            .take_for_teardown(addr, |c| c.epoch == epoch);
        let Some(closing) = closing else { return };
        drop(self.teardown(closing));
        self.ctx.log.log(
            LogDraft::central(LogDir::Info, LogOp::Disconnect)
                .address(addr)
                .message(reason),
        );
    }

    fn on_link_event(&self, ev: LinkEvent) {
        match ev {
            LinkEvent::Status {
                addr,
                epoch,
                connected: true,
            } => {
                let Some(conn) = self.get_epoch(addr, epoch) else {
                    return;
                };
                let changed = {
                    let mut st = conn.st.lock();
                    !std::mem::replace(&mut st.connected, true)
                };
                if changed {
                    self.emit_update(&conn);
                }
            }
            LinkEvent::Status {
                addr,
                epoch,
                connected: false,
            } => self.drop_link(
                addr,
                epoch,
                "link lost (remote disconnected or out of range)",
            ),
            LinkEvent::Mtu { addr, epoch, mtu } => {
                let Some(conn) = self.get_epoch(addr, epoch) else {
                    return;
                };
                let changed = {
                    let mut st = conn.st.lock();
                    st.mtu.replace(mtu) != Some(mtu)
                };
                if changed {
                    self.ctx.log.log(
                        LogDraft::central(LogDir::Info, LogOp::Mtu)
                            .address(addr)
                            .message(format!("MTU {mtu}")),
                    );
                    self.emit_update(&conn);
                }
            }
            LinkEvent::SessionClosed { addr, epoch, error } => {
                let reason = match error {
                    Some(e) => format!("GATT session closed ({e})"),
                    None => "GATT session closed".to_owned(),
                };
                self.drop_link(addr, epoch, &reason);
            }
        }
    }
}

async fn dispatcher_loop(weak: Weak<CentralShared>, mut rx: mpsc::UnboundedReceiver<LinkEvent>) {
    while let Some(ev) = rx.recv().await {
        let Some(shared) = weak.upgrade() else { break };
        shared.on_link_event(ev);
    }
}

impl CentralArea {
    pub(crate) fn new(ctx: &BackendContext, hub: NotificationHub) -> Self {
        let (link_tx, link_rx) = mpsc::unbounded_channel();
        let area = Self {
            shared: Arc::new(CentralShared {
                ctx: ctx.clone(),
                hub,
                table: Mutex::new(Table::new()),
                next_epoch: AtomicU64::new(1),
                link_tx,
                link_rx: Mutex::new(Some(link_rx)),
            }),
            dispatcher: Mutex::new(None),
        };
        area.ensure_dispatcher();
        area
    }

    /// Start the link-event dispatcher (needs a tokio runtime context).
    fn ensure_dispatcher(&self) {
        let mut d = self.dispatcher.lock();
        if d.is_some() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(rx) = self.shared.link_rx.lock().take() else {
            return;
        };
        *d = Some(rt.spawn(dispatcher_loop(Arc::downgrade(&self.shared), rx)));
    }
}

impl Drop for CentralArea {
    fn drop(&mut self) {
        if let Some(t) = self.dispatcher.lock().take() {
            t.abort();
        }
        let conns = self.shared.table.lock().drain_conns();
        for c in conns {
            close_conn(&c);
        }
    }
}

// ───────────────────────────── log helpers ─────────────────────────────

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

    fn of_char(slot: &CharSlot<WinChar>, handle: u16) -> Self {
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

fn mode_name(m: SubscribeMode) -> &'static str {
    match m {
        SubscribeMode::None => "none",
        SubscribeMode::Notify => "notify",
        SubscribeMode::Indicate => "indicate",
    }
}

// ───────────────────────────── WinRT steps ─────────────────────────────

async fn open_device(addr: BtAddr) -> CoreResult<BluetoothLEDevice> {
    match wait(BluetoothLEDevice::FromBluetoothAddressAsync(addr.as_u64())?).await {
        Ok(d) => Ok(d),
        Err(e) if is_null_result(&e) => Err(CoreError::not_found(format!(
            "device {addr} not found (is it advertising and in range?)"
        ))),
        Err(e) => Err(CoreError::from(e).context("opening device")),
    }
}

fn register_link_handlers(
    device: &BluetoothLEDevice,
    session: &GattSession,
    addr: BtAddr,
    epoch: u64,
    tx: &mpsc::UnboundedSender<LinkEvent>,
) -> CoreResult<Vec<EventToken>> {
    let mut tokens = Vec::new();

    let t = tx.clone();
    let tok = device.ConnectionStatusChanged(&TypedEventHandler::<
        BluetoothLEDevice,
        IInspectable,
    >::new(move |dev, _| {
        if let Some(dev) = dev.as_ref() {
            let connected = dev
                .ConnectionStatus()
                .is_ok_and(|s| s == BluetoothConnectionStatus::Connected);
            let _ = t.send(LinkEvent::Status {
                addr,
                epoch,
                connected,
            });
        }
        Ok(())
    }))?;
    let d = device.clone();
    tokens.push(EventToken::new("ConnectionStatusChanged", move || {
        d.RemoveConnectionStatusChanged(tok)
    }));

    let t = tx.clone();
    let tok = session.MaxPduSizeChanged(&TypedEventHandler::<GattSession, IInspectable>::new(
        move |s, _| {
            if let Some(mtu) = s.as_ref().and_then(|s| s.MaxPduSize().ok()) {
                let _ = t.send(LinkEvent::Mtu { addr, epoch, mtu });
            }
            Ok(())
        },
    ))?;
    let s = session.clone();
    tokens.push(EventToken::new("MaxPduSizeChanged", move || {
        s.RemoveMaxPduSizeChanged(tok)
    }));

    let t = tx.clone();
    let tok = session.SessionStatusChanged(&TypedEventHandler::<
        GattSession,
        GattSessionStatusChangedEventArgs,
    >::new(move |_, args| {
        if let Some(a) = args.as_ref()
            && a.Status().is_ok_and(|s| s == GattSessionStatus::Closed)
        {
            let error = a
                .Error()
                .ok()
                .map(|e| e.0)
                .filter(|&c| c != 0)
                .map(bluetooth_error_name);
            let _ = t.send(LinkEvent::SessionClosed { addr, epoch, error });
        }
        Ok(())
    }))?;
    let s = session.clone();
    tokens.push(EventToken::new("SessionStatusChanged", move || {
        s.RemoveSessionStatusChanged(tok)
    }));
    Ok(tokens)
}

/// Without discovery the link is established by `MaintainConnection`; wait until it is up
/// (bounded by the caller's connect timeout).
async fn wait_connected(device: &BluetoothLEDevice) -> CoreResult<()> {
    loop {
        if device.ConnectionStatus()? == BluetoothConnectionStatus::Connected {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[derive(Default)]
struct Discovery {
    services: Vec<GattService>,
    map: HandleMap<WinChar, WinDesc>,
    win_services: Vec<GattDeviceService>,
    /// Non-fatal problems (services Windows denies access to, unreadable descriptors).
    notes: Vec<String>,
}

impl Discovery {
    fn close(self) {
        for s in self.win_services {
            let _ = s.Close();
        }
    }
}

const UUID_USER_DESCRIPTION: u16 = 0x2901;

/// What a 0x2901 (Characteristic User Description) read during discovery came back with
/// (WinRT-free, so it is unit-tested). The label is optional: on real hardware a BLE-MIDI
/// 0x2901 that needs encryption answered Insufficient Encryption (0x0F); that only drops the
/// label, with a discovery note.
#[derive(Debug)]
enum UserDescRead {
    /// `Success` with the value bytes.
    Value(Vec<u8>),
    /// A non-`Success` `GattCommunicationStatus` (raw) and the ATT error, if any.
    Status {
        status: i32,
        protocol_error: Option<u8>,
    },
    /// The WinRT call itself failed.
    Error(String),
}

/// A 0x2901 read → (user description, discovery note). An unreadable label is dropped with a
/// note naming the descriptor, its characteristic and the reason; an empty one silently.
fn user_description_outcome(
    r: UserDescRead,
    char_uuid: &str,
    desc_handle: u16,
) -> (Option<String>, Option<String>) {
    let what = format!("user description (0x{desc_handle:04X}) of {char_uuid}");
    let reason = match r {
        UserDescRead::Value(v) => {
            let s = String::from_utf8_lossy(&v);
            let s = s.trim_end_matches('\0');
            return ((!s.trim().is_empty()).then(|| s.to_owned()), None);
        }
        UserDescRead::Status {
            status,
            protocol_error,
        } => match gatt_status(status, protocol_error, &what) {
            Ok(()) => return (None, None),
            Err(e) => e.message,
        },
        UserDescRead::Error(msg) => format!("{what}: {msg}"),
    };
    (None, Some(format!("{reason}, skipped")))
}

/// `GattReadResult` → [`UserDescRead`] (synchronous: `IBuffer` is not `Send`).
fn user_desc_result(r: &GattReadResult) -> UserDescRead {
    let status = match r.Status() {
        Ok(s) => s,
        Err(e) => return UserDescRead::Error(CoreError::from(e).message),
    };
    if status != GattCommunicationStatus::Success {
        return UserDescRead::Status {
            status: status.0,
            protocol_error: opt_u8(r.ProtocolError()),
        };
    }
    match r.Value().and_then(|b| buffer_to_vec(&b)) {
        Ok(v) => UserDescRead::Value(v),
        Err(e) => UserDescRead::Error(CoreError::from(e).message),
    }
}

/// Read a 0x2901 descriptor (no timeout of its own: see [`discover_all`]).
async fn read_user_description(d: &WinDesc, mode: BluetoothCacheMode) -> UserDescRead {
    let op = match d.ReadValueWithCacheModeAsync(mode) {
        Ok(op) => op,
        Err(e) => return UserDescRead::Error(CoreError::from(e).message),
    };
    match wait(op).await {
        Ok(r) => user_desc_result(&r),
        Err(e) => UserDescRead::Error(CoreError::from(e).message),
    }
}

/// Full GATT discovery of `device` in `mode`.
///
/// No WinRT call in here is cancelled or retried, on purpose. Real hardware (Windows central,
/// BlueZ peripheral) showed a host-side stall of ~18 s inside Windows during discovery
/// (btsnoop: nothing on air). With a per-call timeout, cancelling the stalled call and issuing
/// another GATT call on the device blocked the calling thread for minutes, so even the outer
/// connect timeout never fired. The outer timeout (connect / [`DISCOVERY_TIMEOUT`]) is the
/// only bound. The `debug!` lines time each step.
async fn discover_all(
    device: &BluetoothLEDevice,
    mode: BluetoothCacheMode,
) -> CoreResult<Discovery> {
    let t_all = Instant::now();
    let t = Instant::now();
    let res = wait(device.GetGattServicesWithCacheModeAsync(mode)?).await?;
    gatt_status(
        res.Status()?.0,
        opt_u8(res.ProtocolError()),
        "service discovery",
    )?;
    let services: Vec<GattDeviceService> = res.Services()?.into_iter().collect();
    tracing::debug!(
        mode = if mode == BluetoothCacheMode::Uncached {
            "Uncached"
        } else {
            "Cached"
        },
        count = services.len(),
        ms = ms(t),
        "discovery: GetGattServicesWithCacheModeAsync"
    );
    let mut d = Discovery::default();
    for svc in services {
        let suuid = uuid::guid_to_string(&svc.Uuid()?);
        let shandle = svc.AttributeHandle()?;
        d.win_services.push(svc.clone());
        let mut chars_out = Vec::new();

        let t = Instant::now();
        let cres = wait(svc.GetCharacteristicsWithCacheModeAsync(mode)?).await?;
        let cstatus = cres.Status()?;
        tracing::debug!(
            service = %suuid,
            handle = format_args!("0x{shandle:04X}"),
            status = cstatus.0,
            count = cres.Characteristics().and_then(|c| c.Size()).ok(),
            ms = ms(t),
            "discovery: GetCharacteristicsWithCacheModeAsync"
        );
        if cstatus == GattCommunicationStatus::AccessDenied {
            // e.g. HID: Windows keeps it to itself. Report the service, without characteristics.
            d.notes
                .push(format!("service {suuid}: access denied by Windows"));
            d.services.push(GattService {
                uuid: suuid,
                handle: shandle,
                characteristics: chars_out,
            });
            continue;
        }
        gatt_status(
            cstatus.0,
            opt_u8(cres.ProtocolError()),
            &format!("characteristic discovery in service {suuid}"),
        )?;
        let chars: Vec<WinChar> = cres.Characteristics()?.into_iter().collect();
        for ch in chars {
            let cuuid = uuid::guid_to_string(&ch.Uuid()?);
            let handle = ch.AttributeHandle()?;
            let props = ch.CharacteristicProperties()?.0;
            let mut descriptors = Vec::new();
            let mut user_description = None;

            let t = Instant::now();
            let dr = wait(ch.GetDescriptorsWithCacheModeAsync(mode)?).await;
            tracing::debug!(
                char_handle = format_args!("0x{handle:04X}"),
                status = dr.as_ref().ok().and_then(|r| r.Status().ok()).map(|s| s.0),
                count = dr
                    .as_ref()
                    .ok()
                    .and_then(|r| r.Descriptors().and_then(|v| v.Size()).ok()),
                ms = ms(t),
                "discovery: GetDescriptorsWithCacheModeAsync"
            );
            match dr {
                Ok(dres)
                    if dres
                        .Status()
                        .is_ok_and(|s| s == GattCommunicationStatus::Success) =>
                {
                    let descs: Vec<WinDesc> = dres.Descriptors()?.into_iter().collect();
                    for de in descs {
                        let g = de.Uuid()?;
                        let dh = de.AttributeHandle()?;
                        if user_description.is_none()
                            && uuid::to_u16(uuid::from_guid(&g)) == Some(UUID_USER_DESCRIPTION)
                        {
                            let t = Instant::now();
                            let r = read_user_description(&de, mode).await;
                            let elapsed = ms(t);
                            let (desc, note) = user_description_outcome(r, &cuuid, dh);
                            tracing::debug!(
                                desc_handle = format_args!("0x{dh:04X}"),
                                outcome = note.as_deref().unwrap_or(if desc.is_some() {
                                    "ok"
                                } else {
                                    "empty"
                                }),
                                ms = elapsed,
                                "discovery: 0x2901 read"
                            );
                            user_description = desc;
                            d.notes.extend(note);
                        }
                        let duuid = uuid::guid_to_string(&g);
                        descriptors.push(GattDescriptor {
                            uuid: duuid.clone(),
                            handle: dh,
                        });
                        d.map.insert_desc(
                            dh,
                            DescSlot {
                                char_handle: handle,
                                desc_uuid: duuid,
                                obj: de,
                            },
                        );
                    }
                }
                Ok(dres) => d.notes.push(format!(
                    "descriptors of {cuuid}: {}",
                    gatt_status(
                        dres.Status().map(|s| s.0).unwrap_or(-1),
                        opt_u8(dres.ProtocolError()),
                        "discovery"
                    )
                    .err()
                    .map(|e| e.message)
                    .unwrap_or_default()
                )),
                Err(e) => d.notes.push(format!(
                    "descriptors of {cuuid}: {}",
                    CoreError::from(e).message
                )),
            }

            d.map.insert_char(
                handle,
                CharSlot {
                    service_uuid: suuid.clone(),
                    char_uuid: cuuid.clone(),
                    properties: props,
                    obj: ch,
                },
            );
            chars_out.push(GattCharacteristic {
                uuid: cuuid,
                handle,
                properties: char_properties(props),
                descriptors,
                user_description,
            });
        }
        d.services.push(GattService {
            uuid: suuid,
            handle: shandle,
            characteristics: chars_out,
        });
    }
    tracing::debug!(
        services = d.services.len(),
        chars = d.map.char_count(),
        notes = d.notes.len(),
        ms = ms(t_all),
        "discovery: total"
    );
    Ok(d)
}

/// Milliseconds since `t0` (debug timing of the WinRT steps).
fn ms(t0: Instant) -> u64 {
    u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn discovery_summary(d: &Discovery) -> String {
    let mut s = format!(
        "{} services, {} chars",
        d.services.len(),
        d.map.char_count()
    );
    if !d.notes.is_empty() {
        s.push_str("; ");
        s.push_str(&d.notes.join("; "));
    }
    s
}

async fn read_char(ch: &WinChar) -> CoreResult<Vec<u8>> {
    let res = wait(ch.ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)?).await?;
    gatt_status(res.Status()?.0, opt_u8(res.ProtocolError()), "read")?;
    Ok(buffer_to_vec(&res.Value()?)?)
}

async fn write_char(ch: &WinChar, value: &[u8], with_response: bool) -> CoreResult<()> {
    let option = if with_response {
        GattWriteOption::WriteWithResponse
    } else {
        GattWriteOption::WriteWithoutResponse
    };
    // `IBuffer` is not `Send`: keep it out of the await.
    let op = {
        let buf = vec_to_buffer(value)?;
        ch.WriteValueWithResultAndOptionAsync(&buf, option)?
    };
    let res = wait(op).await?;
    gatt_status(
        res.Status()?.0,
        opt_u8(res.ProtocolError()),
        if with_response {
            "write"
        } else {
            "write without response"
        },
    )
}

async fn write_cccd(ch: &WinChar, value: Cccd) -> CoreResult<()> {
    let res =
        wait(ch.WriteClientCharacteristicConfigurationDescriptorWithResultAsync(value)?).await?;
    gatt_status(res.Status()?.0, opt_u8(res.ProtocolError()), "CCCD write")
}

async fn read_desc(d: &WinDesc) -> CoreResult<Vec<u8>> {
    let res = wait(d.ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)?).await?;
    gatt_status(
        res.Status()?.0,
        opt_u8(res.ProtocolError()),
        "descriptor read",
    )?;
    Ok(buffer_to_vec(&res.Value()?)?)
}

async fn write_desc(d: &WinDesc, value: &[u8]) -> CoreResult<()> {
    let op = {
        let buf = vec_to_buffer(value)?;
        d.WriteValueWithResultAsync(&buf)?
    };
    let res = wait(op).await?;
    gatt_status(
        res.Status()?.0,
        opt_u8(res.ProtocolError()),
        "descriptor write",
    )
}

/// Everything the `ValueChanged` handler needs (no reference to the connection itself, so
/// there is no ownership cycle).
struct NotifyCtx {
    log: Arc<dyn PacketLog>,
    hub: NotificationHub,
    addr: BtAddr,
    handle: u16,
    service: String,
    char_uuid: String,
    indication: Arc<AtomicBool>,
}

fn register_value_changed(ch: &WinChar, ctx: NotifyCtx) -> CoreResult<EventToken> {
    let handler = TypedEventHandler::<WinChar, GattValueChangedEventArgs>::new(move |_, args| {
        let Some(args) = args.as_ref() else {
            return Ok(());
        };
        let value = args
            .CharacteristicValue()
            .and_then(|b| buffer_to_vec(&b))
            .unwrap_or_default();
        let ts = ts_or_now(args.Timestamp().ok().map(|t| t.UniversalTime));
        let is_indication = ctx.indication.load(Ordering::Relaxed);
        let op = if is_indication {
            LogOp::Indicate
        } else {
            LogOp::Notify
        };
        ctx.log.log(
            LogDraft::central(LogDir::Rx, op)
                .ts(ts)
                .address(ctx.addr)
                .service(ctx.service.clone())
                .char_uuid(ctx.char_uuid.clone())
                .handle(ctx.handle)
                .value_bytes(&value),
        );
        ctx.hub.publish(Notification {
            address: ctx.addr,
            handle: ctx.handle,
            char_uuid: ctx.char_uuid.clone(),
            value,
            is_indication,
            ts_ms: ts,
        });
        Ok(())
    });
    let token = ch.ValueChanged(&handler)?;
    let c = ch.clone();
    Ok(EventToken::new("ValueChanged", move || {
        c.RemoveValueChanged(token)
    }))
}

/// Best effort: reset the CCCD of every subscription before closing.
async fn unsubscribe_all(conn: &Conn) {
    let chars: Vec<WinChar> = conn.st.lock().subs.values().map(|s| s.ch.clone()).collect();
    for ch in chars {
        let _ = timed(
            TEARDOWN_CCCD_TIMEOUT,
            "unsubscribe",
            write_cccd(&ch, Cccd::None),
        )
        .await;
    }
}

/// Objects created by a connect attempt so far (cleaned up if it fails or times out).
#[derive(Default)]
struct Partial {
    device: Option<BluetoothLEDevice>,
    session: Option<GattSession>,
    name: Option<String>,
    tokens: Vec<EventToken>,
    discovery: Option<Discovery>,
}

impl Partial {
    fn cleanup(self) {
        drop(self.tokens);
        if let Some(d) = self.discovery {
            d.close();
        }
        if let Some(s) = self.session {
            let _ = s.Close();
        }
        if let Some(d) = self.device {
            let _ = d.Close();
        }
    }
}

async fn connect_steps(
    sh: &CentralShared,
    addr: BtAddr,
    epoch: u64,
    discover: bool,
    p: &mut Partial,
) -> CoreResult<()> {
    let t = Instant::now();
    let device = open_device(addr).await?;
    tracing::debug!(%addr, ms = ms(t), "connect: FromBluetoothAddressAsync");
    p.name = non_empty(device.Name());
    p.device = Some(device.clone());
    let t = Instant::now();
    let session = wait(GattSession::FromDeviceIdAsync(
        &device.BluetoothDeviceId()?,
    )?)
    .await
    .map_err(|e| CoreError::from(e).context("opening GATT session"))?;
    tracing::debug!(%addr, ms = ms(t), "connect: GattSession::FromDeviceIdAsync");
    p.session = Some(session.clone());
    if session.CanMaintainConnection().unwrap_or(true) {
        session.SetMaintainConnection(true)?;
    }
    p.tokens = register_link_handlers(&device, &session, addr, epoch, &sh.link_tx)?;
    let t = Instant::now();
    if discover {
        // Uncached discovery forces the link up.
        p.discovery = Some(discover_all(&device, BluetoothCacheMode::Uncached).await?);
        tracing::debug!(%addr, ms = ms(t), "connect: discovery");
    } else {
        wait_connected(&device).await?;
        tracing::debug!(%addr, ms = ms(t), "connect: link up (no discovery)");
    }
    Ok(())
}

async fn pair_device(
    device: &BluetoothLEDevice,
    pin: Option<&str>,
    log: &Arc<dyn PacketLog>,
    addr: BtAddr,
) -> CoreResult<&'static str> {
    let pairing = device.DeviceInformation()?.Pairing()?;
    if pairing.IsPaired()? {
        return Ok("already paired");
    }
    if !pairing.CanPair().unwrap_or(true) {
        return Err(CoreError::unsupported(
            "Windows reports that this device cannot be paired",
        ));
    }
    let custom = pairing.Custom()?;
    let mut kinds = DevicePairingKinds::ConfirmOnly
        | DevicePairingKinds::ConfirmPinMatch
        | DevicePairingKinds::DisplayPin;
    if pin.is_some() {
        kinds |= DevicePairingKinds::ProvidePin;
    }
    let pin_h: Option<HSTRING> = pin.map(HSTRING::from);
    let log = log.clone();
    // The delegate is not `Send`: register it in a scope that ends before the await.
    let token = {
        let handler = TypedEventHandler::<
            DeviceInformationCustomPairing,
            DevicePairingRequestedEventArgs,
        >::new(move |_, args| {
            let Some(args) = args.as_ref() else {
                return Ok(());
            };
            let kind = args.PairingKind()?;
            if kind == DevicePairingKinds::ConfirmOnly {
                args.Accept()?;
            } else if kind == DevicePairingKinds::ProvidePin {
                // Without a PIN we do not accept; the pairing then fails with a clear status.
                if let Some(p) = &pin_h {
                    args.AcceptWithPin(p)?;
                }
            } else if kind == DevicePairingKinds::ConfirmPinMatch
                || kind == DevicePairingKinds::DisplayPin
            {
                let shown = non_empty(args.Pin()).unwrap_or_default();
                let message = if kind == DevicePairingKinds::DisplayPin {
                    format!("pairing: enter PIN {shown} on the device")
                } else {
                    format!("pairing: numeric comparison {shown} (accepted)")
                };
                log.log(
                    LogDraft::central(LogDir::Info, LogOp::Pair)
                        .address(addr)
                        .message(message),
                );
                args.Accept()?;
            }
            Ok(())
        });
        custom.PairingRequested(&handler)?
    };
    let c = custom.clone();
    let _registration =
        EventToken::new("PairingRequested", move || c.RemovePairingRequested(token));
    let op = custom.PairWithProtectionLevelAsync(kinds, DevicePairingProtectionLevel::Default)?;
    let res = timed(PAIR_TIMEOUT, "pairing", async { Ok(wait(op).await?) }).await?;
    pairing_result(res.Status()?.0)
}

async fn unpair_device(device: &BluetoothLEDevice) -> CoreResult<&'static str> {
    let pairing = device.DeviceInformation()?.Pairing()?;
    let op = pairing.UnpairAsync()?;
    let res = timed(PAIR_TIMEOUT, "unpairing", async { Ok(wait(op).await?) }).await?;
    unpairing_result(res.Status()?.0)
}

// ───────────────────────────── backend methods ─────────────────────────────

/// A connection and one of its cached characteristics.
type CharLookup = (Arc<Conn>, CharSlot<WinChar>);

impl WinBackend {
    fn sh(&self) -> &Arc<CentralShared> {
        &self.central.shared
    }

    pub(crate) async fn central_connect_impl(
        &self,
        address: BtAddr,
        options: ConnectOptions,
    ) -> CoreResult<ConnectionInfo> {
        self.central.ensure_dispatcher();
        let sh = self.sh().clone();
        let discover = options.discover_or_default();
        let timeout = Duration::from_millis(options.timeout_ms_or_default().max(1));
        // Connected check and pending-slot acquisition are one atomic step (no window in
        // which a finishing connect could be overwritten by a second one).
        let begun = sh.table.lock().begin(address);
        if let Begin::Connected(c) = &begun {
            return Ok(c.info());
        }
        self.ctx.log.log(
            LogDraft::central(LogDir::Tx, LogOp::Connect)
                .address(address)
                .message(if discover {
                    "connect + discover"
                } else {
                    "connect"
                }),
        );
        let t0 = Instant::now();
        let ticket = match begun {
            Begin::Started(t) => t,
            Begin::Busy | Begin::Connected(_) => {
                let e = CoreError::busy(format!("a connect to {address} is already in progress"));
                self.ctx.log.log(
                    LogDraft::central(LogDir::Info, LogOp::Connect)
                        .address(address)
                        .failed(&e),
                );
                return Err(e);
            }
        };
        let Ticket {
            id,
            cancel: mut cancel_rx,
            finished,
            after,
        } = ticket;
        // Holds the address until commit / failure; owes `disconnected` once `connecting` is out.
        let mut attempt = sh.attempt(address, id, finished);
        // The previous connection to this address may still be tearing down: its
        // `disconnected` must go out before this attempt's `connecting`.
        if let Err(e) = wait_turn(after, &mut cancel_rx, timeout, address).await {
            self.ctx.log.log(
                LogDraft::central(LogDir::Info, LogOp::Connect)
                    .address(address)
                    .duration(t0.elapsed())
                    .failed(&e),
            );
            return Err(e);
        }
        attempt.connecting();
        let timeout = timeout
            .saturating_sub(t0.elapsed())
            .max(Duration::from_millis(1));

        let epoch = sh.next_epoch.fetch_add(1, Ordering::Relaxed);
        let mut partial = Partial::default();
        // `central_disconnect` / shutdown cancel through the pending slot; dropping the
        // steps future cancels the WinRT operation in flight (`wait`).
        let r = unless_cancelled(
            &mut cancel_rx,
            cancelled_error(address),
            timed(
                timeout,
                "connect",
                connect_steps(&sh, address, epoch, discover, &mut partial),
            ),
        )
        .await;
        let done = LogDraft::central(LogDir::Info, LogOp::Connect)
            .address(address)
            .duration(t0.elapsed());

        let (device, session) = match (r, partial.device.take(), partial.session.take()) {
            (Ok(()), Some(d), Some(s)) => (d, s),
            (r, device, session) => {
                let e = r
                    .err()
                    .unwrap_or_else(|| CoreError::internal("connect: missing device"));
                let name = partial.name.clone();
                partial.device = device;
                partial.session = session;
                partial.cleanup();
                attempt.fail(disconnected_info(address, name, false));
                self.ctx.log.log(done.failed(&e));
                return Err(e);
            }
        };

        let discovery = partial.discovery.take();
        let summary = discovery.as_ref().map(discovery_summary);
        let paired = device
            .DeviceInformation()
            .and_then(|i| i.Pairing())
            .and_then(|p| p.IsPaired())
            .unwrap_or(false);
        let mtu = session.MaxPduSize().ok().filter(|&m| m > 0);
        let mut st = ConnState {
            connected: true,
            mtu,
            paired,
            ..ConnState::default()
        };
        if let Some(d) = discovery {
            st.services = Some(d.services);
            st.map = d.map;
            st.win_services = d.win_services;
        }
        let conn = Arc::new(Conn {
            addr: address,
            epoch,
            device: device.clone(),
            session,
            name: partial.name.take(),
            st: Mutex::new(st),
            link_tokens: Mutex::new(std::mem::take(&mut partial.tokens)),
            gate: EmitGate::default(),
        });
        // Atomic with cancellation: a cancel that lost the race above still wins here.
        let committed = sh.table.lock().commit(address, id, conn.clone());
        match committed {
            Ok(old) => {
                attempt.committed();
                if let Some(old) = old {
                    // Unreachable while the table invariant holds; never leak the old link.
                    tracing::warn!(%address, "connection entry replaced; closing the old one");
                    close_conn(&old);
                }
            }
            Err(conn) => {
                // Never entered the table: the attempt (still holding the address) answers
                // its `connecting` itself.
                let e = cancelled_error(address);
                close_conn(&conn);
                attempt.fail(conn.disconnected_info());
                self.ctx.log.log(done.failed(&e));
                return Err(e);
            }
        }

        // A status change between the last step and the insert above would have been
        // ignored; re-check once after a short grace period.
        if !device
            .ConnectionStatus()
            .is_ok_and(|s| s == BluetoothConnectionStatus::Connected)
        {
            let tx = sh.link_tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(LINK_GRACE).await;
                if !device
                    .ConnectionStatus()
                    .is_ok_and(|s| s == BluetoothConnectionStatus::Connected)
                {
                    let _ = tx.send(LinkEvent::Status {
                        addr: address,
                        epoch,
                        connected: false,
                    });
                }
            });
        }

        // A link loss, `central_disconnect` or shutdown may have taken the connection out of
        // the table since the commit; whichever emits first wins the gate, so `connected` is
        // never emitted after that teardown's `disconnected`.
        let Some(info) = sh.announce(&conn) else {
            let e = CoreError::not_connected(format!(
                "{address} disconnected before the connection was established"
            ));
            self.ctx.log.log(done.failed(&e));
            return Err(e);
        };
        let mut msg = String::from("connected");
        if let Some(m) = mtu {
            msg.push_str(&format!(", MTU {m}"));
        }
        if let Some(s) = summary {
            msg.push_str(&format!(", {s}"));
        }
        self.ctx.log.log(done.message(msg));
        Ok(info)
    }

    pub(crate) async fn central_disconnect_impl(&self, address: BtAddr) -> CoreResult<()> {
        let sh = self.sh();
        self.ctx
            .log
            .log(LogDraft::central(LogDir::Tx, LogOp::Disconnect).address(address));
        let t0 = Instant::now();
        let stop = sh.table.lock().stop(address);
        let done = |d: Duration| {
            LogDraft::central(LogDir::Info, LogOp::Disconnect)
                .address(address)
                .duration(d)
        };
        let closing = match stop {
            Stop::Connected(closing) => closing,
            Stop::Cancelled(finished) => {
                // The attempt rejects with `cancelled`, emits `disconnected` and logs its
                // outcome; wait (bounded) for that so this returns after the cleanup.
                if let Some(rx) = finished {
                    let _ = tokio::time::timeout(CANCEL_WAIT, rx).await;
                }
                self.ctx
                    .log
                    .log(done(t0.elapsed()).message("connect cancelled"));
                return Ok(());
            }
            Stop::NotFound => {
                let e = CoreError::not_connected(format!("{address} is not connected"));
                self.ctx.log.log(done(t0.elapsed()).failed(&e));
                return Err(e);
            }
        };
        // A new connect to this address waits until the teardown below has emitted
        // `disconnected`; other addresses are not affected.
        let teardown = sh.teardown(closing);
        unsubscribe_all(teardown.conn()).await;
        drop(teardown);
        self.ctx.log.log(done(t0.elapsed()).message("disconnected"));
        Ok(())
    }

    pub(crate) async fn central_connections_impl(&self) -> CoreResult<Vec<ConnectionInfo>> {
        let conns: Vec<Arc<Conn>> = self.sh().table.lock().conns.values().cloned().collect();
        let mut out: Vec<ConnectionInfo> = conns.iter().map(|c| c.info()).collect();
        out.sort_by(|a, b| a.address.cmp(&b.address));
        Ok(out)
    }

    pub(crate) async fn central_discover_impl(
        &self,
        address: BtAddr,
        cached: bool,
    ) -> CoreResult<Vec<GattService>> {
        let sh = self.sh();
        self.ctx.log.log(
            LogDraft::central(LogDir::Tx, LogOp::Discover)
                .address(address)
                .message(if cached { "cached" } else { "uncached" }),
        );
        let t0 = Instant::now();
        let mode = if cached {
            BluetoothCacheMode::Cached
        } else {
            BluetoothCacheMode::Uncached
        };
        let r = async {
            let conn = sh.get(address)?;
            let d = timed(
                DISCOVERY_TIMEOUT,
                "discovery",
                discover_all(&conn.device, mode),
            )
            .await?;
            if !sh.is_current(&conn) {
                d.close();
                return Err(CoreError::not_connected(format!(
                    "{address} disconnected during discovery"
                )));
            }
            let summary = discovery_summary(&d);
            let services = d.services.clone();
            {
                let mut st = conn.st.lock();
                st.services = Some(d.services);
                st.map = d.map;
                st.win_services.extend(d.win_services);
            }
            sh.emit_update(&conn);
            Ok((services, summary))
        }
        .await;
        let done = LogDraft::central(LogDir::Info, LogOp::Discover)
            .address(address)
            .duration(t0.elapsed());
        match r {
            Ok((services, summary)) => {
                self.ctx.log.log(done.message(summary));
                Ok(services)
            }
            Err(e) => {
                self.ctx.log.log(done.failed(&e));
                Err(e)
            }
        }
    }

    /// Connection + characteristic for `handle`, and the log target describing it.
    fn lookup_char(&self, address: BtAddr, handle: u16) -> (CoreResult<CharLookup>, Target) {
        let r = self
            .sh()
            .get(address)
            .and_then(|c| c.char_slot(handle).map(|s| (c, s)));
        let target = match &r {
            Ok((_, s)) => Target::of_char(s, handle),
            Err(_) => Target::handle(handle),
        };
        (r, target)
    }

    pub(crate) async fn central_read_impl(
        &self,
        address: BtAddr,
        handle: u16,
    ) -> CoreResult<Vec<u8>> {
        let (lookup, target) = self.lookup_char(address, handle);
        self.ctx
            .log
            .log(target.draft(LogDir::Tx, LogOp::Read, address));
        let t0 = Instant::now();
        let r = match lookup {
            Ok((_, slot)) => timed(GATT_OP_TIMEOUT, "read", read_char(&slot.obj)).await,
            Err(e) => Err(e),
        };
        let d = target
            .draft(LogDir::Rx, LogOp::Read, address)
            .duration(t0.elapsed());
        self.ctx.log.log(match &r {
            Ok(v) => d.value_bytes(v),
            Err(e) => d.failed(e),
        });
        r
    }

    pub(crate) async fn central_write_impl(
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
        self.ctx
            .log
            .log(target.draft(LogDir::Tx, op, address).value_bytes(value));
        let t0 = Instant::now();
        let r = match lookup {
            Ok((_, slot)) => {
                timed(
                    GATT_OP_TIMEOUT,
                    "write",
                    write_char(&slot.obj, value, with_response),
                )
                .await
            }
            Err(e) => Err(e),
        };
        let d = target
            .draft(LogDir::Info, op, address)
            .duration(t0.elapsed());
        self.ctx.log.log(d.result(&r));
        r
    }

    pub(crate) async fn central_subscribe_impl(
        &self,
        address: BtAddr,
        handle: u16,
        mode: SubscribeMode,
    ) -> CoreResult<()> {
        let (lookup, target) = self.lookup_char(address, handle);
        self.ctx.log.log(
            target
                .draft(LogDir::Tx, LogOp::Subscribe, address)
                .message(mode_name(mode)),
        );
        let t0 = Instant::now();
        let r = match lookup {
            Ok((conn, slot)) => self.subscribe_steps(&conn, handle, &slot, mode).await,
            Err(e) => Err(e),
        };
        let d = target
            .draft(LogDir::Info, LogOp::Subscribe, address)
            .message(mode_name(mode))
            .duration(t0.elapsed());
        self.ctx.log.log(d.result(&r));
        r
    }

    async fn subscribe_steps(
        &self,
        conn: &Arc<Conn>,
        handle: u16,
        slot: &CharSlot<WinChar>,
        mode: SubscribeMode,
    ) -> CoreResult<()> {
        let (needed, cccd) = match mode {
            SubscribeMode::None => (0, Cccd::None),
            SubscribeMode::Notify => (PROP_NOTIFY, Cccd::Notify),
            SubscribeMode::Indicate => (PROP_INDICATE, Cccd::Indicate),
        };
        if needed != 0 && slot.properties & needed == 0 {
            return Err(CoreError::invalid_argument(format!(
                "characteristic 0x{handle:04X} does not support {}",
                mode_name(mode)
            )));
        }
        let write = |ch: WinChar| async move {
            timed(GATT_OP_TIMEOUT, "subscribe", write_cccd(&ch, cccd)).await
        };

        if mode == SubscribeMode::None {
            let sub = conn.st.lock().subs.remove(&handle);
            let r = write(slot.obj.clone()).await;
            drop(sub); // handler removed even if the CCCD write failed
            return r;
        }

        let existing = conn
            .st
            .lock()
            .subs
            .get(&handle)
            .map(|s| s.indication.clone());
        let indication = mode == SubscribeMode::Indicate;
        match existing {
            Some(flag) => {
                write(slot.obj.clone()).await?;
                flag.store(indication, Ordering::Relaxed);
            }
            None => {
                // Handler first, so values sent right after the CCCD write are not lost.
                let flag = Arc::new(AtomicBool::new(indication));
                let token = register_value_changed(
                    &slot.obj,
                    NotifyCtx {
                        log: self.ctx.log.clone(),
                        hub: self.central.shared.hub.clone(),
                        addr: conn.addr,
                        handle,
                        service: slot.service_uuid.clone(),
                        char_uuid: slot.char_uuid.clone(),
                        indication: flag.clone(),
                    },
                )?;
                conn.st.lock().subs.insert(
                    handle,
                    Sub {
                        ch: slot.obj.clone(),
                        indication: flag,
                        _token: token,
                    },
                );
                if let Err(e) = write(slot.obj.clone()).await {
                    conn.st.lock().subs.remove(&handle);
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Connection + descriptor, and the log target (handle = descriptor handle, charUuid =
    /// owning characteristic).
    fn lookup_desc(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
    ) -> (CoreResult<DescSlot<WinDesc>>, Target) {
        let r = self.sh().get(address).and_then(|c| {
            let st = c.st.lock();
            st.map
                .desc(char_handle, desc_handle)
                .map(|(ch, d)| (ch.clone(), d.clone()))
        });
        let target = match &r {
            Ok((ch, _)) => Target {
                service: Some(ch.service_uuid.clone()),
                char_uuid: Some(ch.char_uuid.clone()),
                handle: Some(desc_handle),
            },
            Err(_) => Target::handle(desc_handle),
        };
        (r.map(|(_, d)| d), target)
    }

    pub(crate) async fn central_read_descriptor_impl(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
    ) -> CoreResult<Vec<u8>> {
        let (lookup, target) = self.lookup_desc(address, char_handle, desc_handle);
        let desc_name = lookup
            .as_ref()
            .ok()
            .map(|d| format!("descriptor {}", d.desc_uuid));
        let with_name = |d: LogDraft| match &desc_name {
            Some(n) => d.message(n.clone()),
            None => d,
        };
        self.ctx.log.log(with_name(target.draft(
            LogDir::Tx,
            LogOp::DescRead,
            address,
        )));
        let t0 = Instant::now();
        let r = match lookup {
            Ok(d) => timed(GATT_OP_TIMEOUT, "descriptor read", read_desc(&d.obj)).await,
            Err(e) => Err(e),
        };
        let d =
            with_name(target.draft(LogDir::Rx, LogOp::DescRead, address)).duration(t0.elapsed());
        self.ctx.log.log(match &r {
            Ok(v) => d.value_bytes(v),
            Err(e) => d.failed(e),
        });
        r
    }

    pub(crate) async fn central_write_descriptor_impl(
        &self,
        address: BtAddr,
        char_handle: u16,
        desc_handle: u16,
        value: &[u8],
    ) -> CoreResult<()> {
        let (lookup, target) = self.lookup_desc(address, char_handle, desc_handle);
        let desc_name = lookup
            .as_ref()
            .ok()
            .map(|d| format!("descriptor {}", d.desc_uuid));
        let with_name = |d: LogDraft| match &desc_name {
            Some(n) => d.message(n.clone()),
            None => d,
        };
        self.ctx
            .log
            .log(with_name(target.draft(LogDir::Tx, LogOp::DescWrite, address)).value_bytes(value));
        let t0 = Instant::now();
        let r = match lookup {
            Ok(d) => {
                timed(
                    GATT_OP_TIMEOUT,
                    "descriptor write",
                    write_desc(&d.obj, value),
                )
                .await
            }
            Err(e) => Err(e),
        };
        let d =
            with_name(target.draft(LogDir::Info, LogOp::DescWrite, address)).duration(t0.elapsed());
        self.ctx.log.log(d.result(&r));
        r
    }

    /// The connected device for `address`, or a temporary device object (closed by caller).
    async fn device_for(
        &self,
        address: BtAddr,
    ) -> CoreResult<(BluetoothLEDevice, Option<Arc<Conn>>)> {
        match self.sh().get(address) {
            Ok(c) => Ok((c.device.clone(), Some(c))),
            Err(_) => Ok((open_device(address).await?, None)),
        }
    }

    fn set_paired(&self, conn: Option<Arc<Conn>>, paired: bool) {
        if let Some(c) = conn {
            let changed = {
                let mut st = c.st.lock();
                std::mem::replace(&mut st.paired, paired) != paired
            };
            if changed {
                // Dropped once the connection is torn down (the gate is closed by then).
                self.sh().emit_update(&c);
            }
        }
    }

    pub(crate) async fn central_pair_impl(
        &self,
        address: BtAddr,
        pin: Option<String>,
    ) -> CoreResult<()> {
        // The PIN itself is never logged.
        self.ctx.log.log(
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
            let (device, conn) = self.device_for(address).await?;
            let r = pair_device(&device, pin.as_deref(), &self.ctx.log, address).await;
            if conn.is_none() {
                let _ = device.Close();
            }
            r.map(|status| (status, conn))
        }
        .await;
        let done = LogDraft::central(LogDir::Info, LogOp::Pair)
            .address(address)
            .duration(t0.elapsed());
        match r {
            Ok((status, conn)) => {
                self.set_paired(conn, true);
                self.ctx.log.log(done.message(status));
                Ok(())
            }
            Err(e) => {
                self.ctx.log.log(done.failed(&e));
                Err(e)
            }
        }
    }

    pub(crate) async fn central_unpair_impl(&self, address: BtAddr) -> CoreResult<()> {
        self.ctx.log.log(
            LogDraft::central(LogDir::Tx, LogOp::Pair)
                .address(address)
                .message("unpair"),
        );
        let t0 = Instant::now();
        let r = async {
            let (device, conn) = self.device_for(address).await?;
            let r = unpair_device(&device).await;
            if conn.is_none() {
                let _ = device.Close();
            }
            r.map(|status| (status, conn))
        }
        .await;
        let done = LogDraft::central(LogDir::Info, LogOp::Pair)
            .address(address)
            .duration(t0.elapsed());
        match r {
            Ok((status, conn)) => {
                self.set_paired(conn, false);
                self.ctx.log.log(done.message(status));
                Ok(())
            }
            Err(e) => {
                self.ctx.log.log(done.failed(&e));
                Err(e)
            }
        }
    }

    /// Disconnect everything and cancel pending connects on app exit (best effort, no
    /// errors). Cancelled connects reject with `cancelled` and clean up themselves.
    pub(crate) async fn central_shutdown_impl(&self) {
        let sh = self.sh();
        let (cancelled, closing) = {
            let mut t = sh.table.lock();
            (t.cancel_all(), t.close_all())
        };
        // Guards for all of them up front: if this future is dropped half-way, the remaining
        // teardowns still complete (and free their addresses) when the iterator is dropped.
        let teardowns: Vec<_> = closing.into_iter().map(|c| sh.teardown(c)).collect();
        for teardown in teardowns {
            unsubscribe_all(teardown.conn()).await;
            let addr = teardown.conn().addr;
            drop(teardown);
            self.ctx.log.log(
                LogDraft::central(LogDir::Info, LogOp::Disconnect)
                    .address(addr)
                    .message("disconnected (shutdown)"),
            );
        }
        let _ = tokio::time::timeout(CANCEL_WAIT, async {
            for rx in cancelled {
                let _ = rx.await;
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::CollectSink;
    use crate::types::ErrorCode;

    fn addr(last: u8) -> BtAddr {
        BtAddr::parse(&format!("C0:11:22:33:44:{last:02X}")).unwrap()
    }

    fn started<C>(b: Begin<C>) -> Ticket {
        match b {
            Begin::Started(t) => t,
            Begin::Busy => panic!("unexpected busy"),
            Begin::Connected(_) => panic!("unexpected connected"),
        }
    }

    #[test]
    fn begin_is_exclusive_and_commit_hands_over() {
        let mut t = Table::<u32>::new();
        let a = addr(1);
        let tk = started(t.begin(a));
        assert!(matches!(t.begin(a), Begin::Busy));
        // Other addresses are independent.
        let _other = started(t.begin(addr(2)));
        assert_eq!(t.commit(a, tk.id, 7), Ok(None));
        assert!(!t.pending.contains_key(&a));
        // A second connect sees the connection instead of opening another one.
        assert!(matches!(t.begin(a), Begin::Connected(7)));
        // The finished attempt's guard does not touch the table any more.
        t.finish(a, tk.id);
        assert_eq!(t.conns.get(&a), Some(&7));
    }

    #[test]
    fn cancel_pending_attempt() {
        let mut t = Table::<u32>::new();
        let a = addr(1);
        let mut tk = started(t.begin(a));
        let finished = match t.stop(a) {
            Stop::Cancelled(Some(rx)) => rx,
            _ => panic!("expected a fresh cancel"),
        };
        assert_eq!(tk.cancel.try_recv(), Ok(()));
        // Second disconnect while the attempt cleans up: nothing more to cancel.
        assert!(matches!(t.stop(a), Stop::Cancelled(None)));
        // The slot is held until the attempt finishes: no new attempt meanwhile.
        assert!(matches!(t.begin(a), Begin::Busy));
        // An attempt that completed anyway cannot enter the table.
        assert_eq!(t.commit(a, tk.id, 9), Err(9));
        assert!(t.conns.is_empty());
        t.finish(a, tk.id);
        drop(tk.finished);
        let mut finished = finished;
        assert!(matches!(
            finished.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        let _again = started(t.begin(a));
    }

    #[test]
    fn stop_connected_and_unknown() {
        let mut t = Table::<u32>::new();
        let a = addr(1);
        assert!(matches!(t.stop(a), Stop::NotFound));
        let tk = started(t.begin(a));
        assert_eq!(t.commit(a, tk.id, 3), Ok(None));
        let closing = match t.stop(a) {
            Stop::Connected(c) => c,
            _ => panic!("expected connected"),
        };
        assert_eq!((closing.addr, closing.conn), (a, 3));
        // Being torn down counts as not connected.
        assert!(matches!(t.stop(a), Stop::NotFound));
        t.end_closing(a, closing.id);
        assert!(matches!(t.stop(a), Stop::NotFound));
        assert!(t.closing.is_empty());
    }

    #[test]
    fn stale_attempt_cannot_touch_a_newer_slot() {
        let mut t = Table::<u32>::new();
        let a = addr(1);
        let old = started(t.begin(a));
        t.finish(a, old.id);
        let new = started(t.begin(a));
        t.finish(a, old.id);
        assert!(matches!(t.begin(a), Begin::Busy), "newer slot kept");
        assert_eq!(t.commit(a, old.id, 1), Err(1));
        assert_eq!(t.commit(a, new.id, 2), Ok(None));
    }

    #[test]
    fn replaced_entry_is_returned_for_closing() {
        let mut t = Table::<u32>::new();
        let a = addr(1);
        let tk = started(t.begin(a));
        // Break the invariant on purpose: the old entry must come back, not vanish.
        t.conns.insert(a, 1);
        assert_eq!(t.commit(a, tk.id, 2), Ok(Some(1)));
        assert_eq!(t.conns.get(&a), Some(&2));
    }

    #[test]
    fn cancel_all_and_drain() {
        let mut t = Table::<u32>::new();
        let mut a = started(t.begin(addr(1)));
        let mut b = started(t.begin(addr(2)));
        let c = started(t.begin(addr(3)));
        assert_eq!(t.commit(addr(3), c.id, 30), Ok(None));
        let waits = t.cancel_all();
        assert_eq!(waits.len(), 2);
        assert_eq!(a.cancel.try_recv(), Ok(()));
        assert_eq!(b.cancel.try_recv(), Ok(()));
        assert!(t.cancel_all().is_empty(), "already cancelled");
        assert_eq!(t.drain_conns(), vec![30]);
    }

    /// Simulated attempt: cancel wakes a connect that would otherwise wait for its timeout,
    /// and the disconnect side is released once the attempt has left the table.
    #[tokio::test(start_paused = true)]
    async fn cancel_interrupts_a_running_attempt() {
        let table = Arc::new(Mutex::new(Table::<u32>::new()));
        let a = addr(1);
        let tk = started(table.lock().begin(a));
        let tbl = table.clone();
        let attempt = tokio::spawn(async move {
            let Ticket {
                id,
                mut cancel,
                finished,
                after: _,
            } = tk;
            let r: CoreResult<()> = unless_cancelled(
                &mut cancel,
                cancelled_error(a),
                timed(Duration::from_secs(30), "connect", std::future::pending()),
            )
            .await;
            tbl.lock().finish(a, id);
            drop(finished);
            r
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        let finished = match table.lock().stop(a) {
            Stop::Cancelled(Some(rx)) => rx,
            _ => panic!("expected cancel"),
        };
        let t0 = tokio::time::Instant::now();
        let _ = finished.await;
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "did not wait for timeout"
        );
        assert!(table.lock().pending.is_empty());
        let e = attempt.await.unwrap().unwrap_err();
        assert_eq!(e.code, ErrorCode::Cancelled);
    }

    #[tokio::test]
    async fn cancellation_wins_ties() {
        let (tx, mut rx) = oneshot::channel();
        tx.send(()).unwrap();
        let r = unless_cancelled(&mut rx, cancelled_error(addr(1)), async { Ok(5) }).await;
        assert_eq!(r.unwrap_err().code, ErrorCode::Cancelled);
        let (_tx, mut rx) = oneshot::channel::<()>();
        let r = unless_cancelled(&mut rx, cancelled_error(addr(1)), async { Ok(5) }).await;
        assert_eq!(r.unwrap(), 5);
    }

    // ── EmitGate: per-connection event order ──

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Ev {
        Connected,
        Update,
        Disconnected,
    }

    /// Gate + the events it let through, in emit order (recorded inside the gate's lock,
    /// exactly where the real code calls the sink).
    #[derive(Default)]
    struct Recorder {
        gate: EmitGate,
        out: Mutex<Vec<Ev>>,
    }

    impl Recorder {
        fn announce(&self) -> bool {
            self.gate.announce(|| self.out.lock().push(Ev::Connected))
        }
        fn update(&self) -> bool {
            self.gate.update(|| self.out.lock().push(Ev::Update))
        }
        fn close(&self) -> bool {
            self.gate.close(|| self.out.lock().push(Ev::Disconnected))
        }
        fn events(&self) -> Vec<Ev> {
            self.out.lock().clone()
        }
    }

    /// `connected`? `update`* `disconnected`? — and `update` only after `connected`.
    fn assert_well_ordered(evs: &[Ev]) {
        let mut connected = false;
        let mut closed = false;
        for (i, e) in evs.iter().enumerate() {
            assert!(!closed, "{e:?} after disconnected at #{i}: {evs:?}");
            match e {
                Ev::Connected => {
                    assert!(!connected, "second connected: {evs:?}");
                    connected = true;
                }
                Ev::Update => assert!(connected, "update before connected: {evs:?}"),
                Ev::Disconnected => closed = true,
            }
        }
    }

    #[test]
    fn gate_normal_lifecycle() {
        let r = Recorder::default();
        assert!(!r.update(), "updates before connected are dropped");
        assert!(r.announce());
        assert!(!r.announce(), "connected only once");
        assert!(r.update());
        assert!(r.update());
        assert!(r.close());
        // Late events of the dead connection (MTU, discover, paired, link status) are dropped.
        assert!(!r.update());
        assert!(!r.announce());
        assert!(!r.close(), "disconnected only once");
        assert_eq!(
            r.events(),
            [Ev::Connected, Ev::Update, Ev::Update, Ev::Disconnected]
        );
    }

    /// The reported race: link loss / `central_disconnect` lands between the table commit
    /// and the `connected` emit. Its `disconnected` wins; the late `connected` is suppressed.
    #[test]
    fn gate_teardown_before_connected_suppresses_it() {
        let r = Recorder::default();
        assert!(r.close());
        assert!(!r.announce());
        assert!(!r.update());
        assert_eq!(r.events(), [Ev::Disconnected]);
    }

    /// Hammer one gate from a connect thread (announce, then updates such as discover),
    /// a dispatcher thread (MTU/status updates, then link loss) and a disconnect thread; every
    /// interleaving must produce a well-ordered event stream with exactly one `disconnected`.
    #[test]
    fn gate_concurrent_emitters_stay_ordered() {
        use std::sync::Barrier;
        for round in 0..300 {
            let r = Arc::new(Recorder::default());
            let start = Arc::new(Barrier::new(3));
            let spawn = |f: Box<dyn FnOnce(&Recorder) + Send>| {
                let (r, start) = (r.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    f(&r);
                })
            };
            let connect = spawn(Box::new(|r| {
                r.announce();
                for _ in 0..20 {
                    r.update();
                }
            }));
            let dispatcher = spawn(Box::new(move |r| {
                for _ in 0..(round % 25) {
                    r.update();
                }
                r.close();
            }));
            let disconnect = spawn(Box::new(move |r| {
                for _ in 0..(round % 7) {
                    std::hint::spin_loop();
                }
                r.close();
            }));
            for h in [connect, dispatcher, disconnect] {
                h.join().unwrap();
            }
            let evs = r.events();
            assert_well_ordered(&evs);
            assert_eq!(evs.last(), Some(&Ev::Disconnected), "{evs:?}");
            assert_eq!(
                evs.iter().filter(|e| **e == Ev::Disconnected).count(),
                1,
                "{evs:?}"
            );
        }
    }

    // ── per-address order across successive connections ──

    /// A connection without WinRT: just the gate the real `Conn` has.
    struct FakeConn {
        addr: BtAddr,
        gate: EmitGate,
        released: AtomicBool,
    }

    type Fake = Arc<FakeConn>;

    impl Link for Arc<FakeConn> {
        fn gate(&self) -> &EmitGate {
            &self.gate
        }
        fn closed_info(&self) -> ConnectionInfo {
            disconnected_info(self.addr, None, false)
        }
        fn release(&self) {
            self.released.store(true, Ordering::Relaxed);
        }
    }

    fn fake(a: BtAddr) -> Fake {
        Arc::new(FakeConn {
            addr: a,
            gate: EmitGate::default(),
            released: AtomicBool::new(false),
        })
    }

    /// `connected` carries no MTU, updates carry one, so the two can be told apart.
    fn connected_info(a: BtAddr, mtu: Option<u16>) -> ConnectionInfo {
        ConnectionInfo {
            address: a.to_string(),
            name: None,
            state: ConnectionState::Connected,
            mtu,
            paired: false,
            services: None,
        }
    }

    /// What `CentralShared::announce` does for a real connection.
    fn fake_announce(sink: &dyn EventSink, c: &Fake) -> bool {
        c.gate
            .announce(|| sink.emit(CoreEvent::CentralConnection(connected_info(c.addr, None))))
    }

    /// What `CentralShared::emit_update` does (MTU / status / discover / paired).
    fn fake_update(sink: &dyn EventSink, c: &Fake) -> bool {
        c.gate.update(|| {
            sink.emit(CoreEvent::CentralConnection(connected_info(
                c.addr,
                Some(23),
            )))
        })
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Tok {
        Connecting,
        Connected,
        Update,
        Disconnected,
    }

    /// The `central:connection` events, split by address, in emit order.
    fn per_address(events: Vec<CoreEvent>) -> HashMap<String, Vec<Tok>> {
        let mut out: HashMap<String, Vec<Tok>> = HashMap::new();
        for ev in events {
            let i = match ev {
                CoreEvent::CentralConnection(i) => i,
                other => panic!("unexpected event {other:?}"),
            };
            let tok = match (i.state, i.mtu) {
                (ConnectionState::Connecting, _) => Tok::Connecting,
                (ConnectionState::Connected, None) => Tok::Connected,
                (ConnectionState::Connected, Some(_)) => Tok::Update,
                (ConnectionState::Disconnected, _) => Tok::Disconnected,
            };
            out.entry(i.address).or_default().push(tok);
        }
        out
    }

    /// The required grammar per address: `(connecting (connected update*)? disconnected)*`.
    fn assert_sessions(addr: &str, toks: &[Tok]) {
        #[derive(PartialEq, Debug)]
        enum S {
            Idle,
            Connecting,
            Open,
        }
        let mut s = S::Idle;
        for (i, t) in toks.iter().enumerate() {
            s = match (s, t) {
                (S::Idle, Tok::Connecting) => S::Connecting,
                (S::Connecting, Tok::Connected) | (S::Open, Tok::Update) => S::Open,
                (S::Connecting | S::Open, Tok::Disconnected) => S::Idle,
                (s, t) => panic!(
                    "{addr}: {t:?} in state {s:?} at #{i}; context {:?}",
                    &toks[i.saturating_sub(8)..=i]
                ),
            };
        }
        assert_eq!(s, S::Idle, "{addr}: stream does not end with disconnected");
    }

    fn tokens_of(sink: &CollectSink, a: BtAddr) -> Vec<Tok> {
        per_address(sink.take())
            .remove(&a.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn closing_reserves_the_address_until_its_teardown_ends() {
        let mut t = Table::<u32>::new();
        let a = addr(1);
        let tk = started(t.begin(a));
        assert!(tk.after.is_none(), "nothing to wait for");
        assert_eq!(t.commit(a, tk.id, 1), Ok(None));
        assert!(
            t.take_for_teardown(a, |c| *c == 99).is_none(),
            "wrong epoch"
        );
        let closing = t.take_for_teardown(a, |c| *c == 1).expect("taken");
        assert!(t.conns.is_empty());
        // A new attempt may start (and be cancelled) but must wait for the teardown.
        let next = started(t.begin(a));
        let mut after = next.after.expect("must wait for the teardown");
        assert!(matches!(t.begin(a), Begin::Busy));
        // Other addresses are not held up by it.
        assert!(started(t.begin(addr(2))).after.is_none());
        // An attempt that did not wait cannot enter the table while the address is closing.
        assert_eq!(t.commit(a, next.id, 2), Err(2));
        assert_eq!(
            after.try_recv(),
            Err(oneshot::error::TryRecvError::Empty),
            "still closing"
        );
        t.end_closing(a, closing.id + 1000); // someone else's id: no effect
        assert_eq!(after.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        t.end_closing(a, closing.id);
        assert_eq!(after.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert_eq!(t.commit(a, next.id, 2), Ok(None));
    }

    /// The reported race, step by step: the old connection is out of the table but its
    /// `disconnected` is not out yet when the next connect arrives.
    #[test]
    fn reconnect_during_teardown_waits_for_disconnected() {
        let table = Mutex::new(Table::<Fake>::new());
        let sink = CollectSink::new();
        let a = addr(1);

        let tk = started(table.lock().begin(a));
        let mut attempt = Attempt::new(&table, &*sink, a, tk.id, tk.finished);
        attempt.connecting();
        let conn = fake(a);
        assert!(table.lock().commit(a, tk.id, conn.clone()).is_ok());
        attempt.committed();
        drop(attempt);
        assert!(fake_announce(&*sink, &conn));

        // `central_disconnect` takes it out and starts its slow CCCD resets...
        let closing = match table.lock().stop(a) {
            Stop::Connected(c) => c,
            _ => panic!("expected connected"),
        };
        let teardown = Teardown::new(&table, &*sink, closing);
        // ...meanwhile a new `central_connect` arrives.
        let next = started(table.lock().begin(a));
        let mut after = next.after.expect("must wait");
        assert_eq!(after.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        assert_eq!(
            tokens_of(&sink, a),
            [Tok::Connecting, Tok::Connected],
            "nothing for the new attempt yet"
        );
        drop(teardown);
        assert!(conn.released.load(Ordering::Relaxed));
        assert_eq!(after.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        let mut attempt = Attempt::new(&table, &*sink, a, next.id, next.finished);
        attempt.connecting();
        assert!(
            !fake_update(&*sink, &conn),
            "late update of the old connection"
        );
        assert_eq!(tokens_of(&sink, a), [Tok::Disconnected, Tok::Connecting]);
    }

    #[test]
    fn attempt_answers_its_connecting_exactly_once() {
        let table = Mutex::new(Table::<Fake>::new());
        let sink = CollectSink::new();
        let a = addr(1);

        // Dropped before `connecting` (e.g. cancelled while waiting for a teardown): silent.
        let tk = started(table.lock().begin(a));
        let mut finished = table
            .lock()
            .pending
            .get_mut(&a)
            .and_then(|s| s.finished.take())
            .unwrap();
        drop(Attempt::new(&table, &*sink, a, tk.id, tk.finished));
        assert!(tokens_of(&sink, a).is_empty());
        assert!(table.lock().pending.is_empty(), "slot freed");
        assert_eq!(
            finished.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );

        // Failed: one `disconnected`, the guard adds none.
        let tk = started(table.lock().begin(a));
        let mut attempt = Attempt::new(&table, &*sink, a, tk.id, tk.finished);
        attempt.connecting();
        attempt.fail(disconnected_info(a, Some("dev".into()), false));
        attempt.fail(disconnected_info(a, None, false));
        drop(attempt);
        assert_eq!(tokens_of(&sink, a), [Tok::Connecting, Tok::Disconnected]);

        // Future dropped mid-connect: the guard emits the owed `disconnected`.
        let tk = started(table.lock().begin(a));
        let mut attempt = Attempt::new(&table, &*sink, a, tk.id, tk.finished);
        attempt.connecting();
        drop(attempt);
        assert_eq!(tokens_of(&sink, a), [Tok::Connecting, Tok::Disconnected]);
        assert!(table.lock().pending.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn wait_turn_is_cancellable_and_bounded() {
        let a = addr(1);
        let long = Duration::from_secs(10);
        let (_cancel_tx, mut cancel) = oneshot::channel::<()>();
        // Nothing to wait for.
        assert!(wait_turn(None, &mut cancel, long, a).await.is_ok());
        // Teardown ends.
        let (done_tx, done_rx) = oneshot::channel::<()>();
        drop(done_tx);
        assert!(wait_turn(Some(done_rx), &mut cancel, long, a).await.is_ok());
        // Teardown never ends: bounded by the connect timeout.
        let (_stuck_tx, stuck_rx) = oneshot::channel::<()>();
        let e = wait_turn(Some(stuck_rx), &mut cancel, long, a)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Busy);
        // `central_disconnect` cancels a waiting attempt.
        let (cancel_tx, mut cancel) = oneshot::channel::<()>();
        let (_stuck_tx, stuck_rx) = oneshot::channel::<()>();
        let waiting =
            tokio::spawn(async move { wait_turn(Some(stuck_rx), &mut cancel, long, a).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        cancel_tx.send(()).unwrap();
        assert_eq!(
            waiting.await.unwrap().unwrap_err().code,
            ErrorCode::Cancelled
        );
    }

    /// Tiny deterministic PRNG (xorshift64) for the stress test.
    struct Xs(u64);

    impl Xs {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        /// Some work between steps, sometimes a reschedule, to vary the interleavings.
        fn spin(&mut self) {
            for _ in 0..self.next() % 64 {
                std::hint::spin_loop();
            }
            if self.next().is_multiple_of(8) {
                std::thread::yield_now();
            }
        }
    }

    /// The real protocol (same `Table`, `Attempt`, `Teardown`, `EmitGate`) driven by threads
    /// that play `central_connect`, `central_disconnect`, link loss and the update emitters.
    /// Blocking waits stand in for the awaits of the async code.
    struct Sim {
        table: Mutex<Table<Fake>>,
        sink: Arc<CollectSink>,
        /// Attempts that had to wait for a teardown (the race under test happened).
        waited: std::sync::atomic::AtomicUsize,
    }

    type Role = fn(&Sim, BtAddr, &mut Xs);

    impl Sim {
        fn cancelled(c: &mut oneshot::Receiver<()>) -> bool {
            !matches!(c.try_recv(), Err(oneshot::error::TryRecvError::Empty))
        }

        fn connect(&self, a: BtAddr, rng: &mut Xs) {
            let begun = self.table.lock().begin(a);
            let Begin::Started(Ticket {
                id,
                mut cancel,
                finished,
                after,
            }) = begun
            else {
                return;
            };
            let mut attempt = Attempt::new(&self.table, &*self.sink, a, id, finished);
            if let Some(after) = after {
                self.waited.fetch_add(1, Ordering::Relaxed);
                let _ = after.blocking_recv(); // `wait_turn`
            }
            if Self::cancelled(&mut cancel) {
                return; // cancelled while waiting: nothing was emitted
            }
            attempt.connecting();
            rng.spin();
            match rng.next() % 6 {
                0 => {
                    attempt.fail(disconnected_info(a, None, false));
                    return;
                }
                1 => return, // future dropped mid-connect: the guard answers `connecting`
                _ => {}
            }
            if Self::cancelled(&mut cancel) {
                attempt.fail(disconnected_info(a, None, false));
                return;
            }
            let conn = fake(a);
            let committed = self.table.lock().commit(a, id, conn.clone());
            match committed {
                Ok(old) => {
                    assert!(old.is_none(), "table invariant broken");
                    attempt.committed();
                }
                Err(c) => {
                    c.release();
                    attempt.fail(c.closed_info());
                    return;
                }
            }
            rng.spin();
            fake_announce(&*self.sink, &conn);
            for _ in 0..rng.next() % 3 {
                fake_update(&*self.sink, &conn); // e.g. discover / pair right after connect
            }
        }

        fn disconnect(&self, a: BtAddr, rng: &mut Xs) {
            let stop = self.table.lock().stop(a);
            match stop {
                Stop::Connected(closing) => {
                    let teardown = Teardown::new(&self.table, &*self.sink, closing);
                    rng.spin(); // CCCD resets
                    drop(teardown);
                }
                Stop::Cancelled(Some(finished)) => {
                    let _ = finished.blocking_recv();
                }
                Stop::Cancelled(None) | Stop::NotFound => {}
            }
        }

        fn link_loss(&self, a: BtAddr, rng: &mut Xs) {
            let closing = self.table.lock().take_for_teardown(a, |_| true);
            if let Some(c) = closing {
                let teardown = Teardown::new(&self.table, &*self.sink, c);
                rng.spin();
                drop(teardown);
            }
        }

        /// Dispatcher MTU/status events, discover and pair results: they hold an `Arc` of the
        /// connection that may be stale by the time they emit.
        fn update(&self, a: BtAddr, rng: &mut Xs) {
            let conn = self.table.lock().conns.get(&a).cloned();
            if let Some(c) = conn {
                rng.spin();
                fake_update(&*self.sink, &c);
            }
        }
    }

    #[test]
    fn per_address_order_holds_under_concurrency() {
        use std::sync::Barrier;
        const ROUNDS: u64 = 4;
        const ITERS: usize = 1500;
        let addrs = [addr(1), addr(2)];
        let roles: [Role; 5] = [
            Sim::connect,
            Sim::connect,
            Sim::disconnect,
            Sim::link_loss,
            Sim::update,
        ];
        let mut waited = 0;
        for round in 0..ROUNDS {
            let sim = Arc::new(Sim {
                table: Mutex::new(Table::new()),
                sink: CollectSink::new(),
                waited: Default::default(),
            });
            let start = Arc::new(Barrier::new(addrs.len() * roles.len()));
            let mut handles = Vec::new();
            for (ai, &a) in addrs.iter().enumerate() {
                for (ri, &role) in roles.iter().enumerate() {
                    let (sim, start) = (sim.clone(), start.clone());
                    let seed = (round * 100 + ai as u64 * 10 + ri as u64 + 1)
                        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                        | 1;
                    handles.push(std::thread::spawn(move || {
                        let mut rng = Xs(seed);
                        start.wait();
                        for _ in 0..ITERS {
                            role(&sim, a, &mut rng);
                        }
                    }));
                }
            }
            for h in handles {
                h.join().unwrap();
            }
            // Shutdown: tear down whatever is still connected.
            let rest = sim.table.lock().close_all();
            for c in rest {
                drop(Teardown::new(&sim.table, &*sim.sink, c));
            }
            {
                let t = sim.table.lock();
                assert!(t.conns.is_empty() && t.pending.is_empty() && t.closing.is_empty());
            }
            waited += sim.waited.load(Ordering::Relaxed);
            let per = per_address(sim.sink.take());
            for a in addrs {
                let key = a.to_string();
                let toks = per.get(&key).map(Vec::as_slice).unwrap_or(&[]);
                assert_sessions(&key, toks);
                assert!(
                    toks.contains(&Tok::Connected) && toks.contains(&Tok::Update),
                    "{key}: round {round} never got connected/updated"
                );
            }
        }
        assert!(waited > 0, "no connect ever overlapped a teardown");
    }

    #[test]
    fn user_description_outcomes() {
        // Arbitrary 128-bit characteristic UUID.
        const MIDI: &str = "12345678-1234-5678-1234-56789abcdef0";
        let out = |r| user_description_outcome(r, MIDI, 0x001C);

        // Readable label: kept (trailing NULs dropped), no note.
        assert_eq!(
            out(UserDescRead::Value(b"MIDI out\0".to_vec())),
            (Some("MIDI out".to_owned()), None)
        );
        // Empty / blank label: dropped silently.
        assert_eq!(out(UserDescRead::Value(Vec::new())), (None, None));
        assert_eq!(out(UserDescRead::Value(b"  \0\0".to_vec())), (None, None));

        // ATT errors: dropped with a note naming descriptor, characteristic and error.
        for (code, name) in [
            (0x0F, "Insufficient Encryption"),
            (0x05, "Insufficient Authentication"),
            (0x08, "Insufficient Authorization"),
        ] {
            let (desc, note) = out(UserDescRead::Status {
                status: 2,
                protocol_error: Some(code),
            });
            assert_eq!(desc, None);
            assert_eq!(
                note.unwrap(),
                format!(
                    "user description (0x001C) of {MIDI}: ATT error 0x{code:02X} ({name}), skipped"
                )
            );
        }
        // Other non-success statuses.
        let (desc, note) = out(UserDescRead::Status {
            status: 3,
            protocol_error: None,
        });
        assert_eq!(desc, None);
        assert!(note.unwrap().contains("access denied"));
        let (_, note) = out(UserDescRead::Status {
            status: 1,
            protocol_error: None,
        });
        assert_eq!(
            note.unwrap(),
            format!("user description (0x001C) of {MIDI}: device unreachable, skipped")
        );

        // WinRT failure.
        assert_eq!(
            out(UserDescRead::Error("operation aborted".into())),
            (
                None,
                Some(format!(
                    "user description (0x001C) of {MIDI}: operation aborted, skipped"
                ))
            )
        );
    }
}
