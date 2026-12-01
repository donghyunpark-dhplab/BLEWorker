//! Our pairing agent (`org.bluez.Agent1`): one object, one registration per process (BlueZ
//! keeps one agent per D-Bus client), shared by `central_pair` and the GATT server.
//!
//! **Lifetime.** The agent is registered while it is needed — during a `central_pair` call
//! and while the peripheral runs — and unregistered when neither needs it. BlueZ asks the agent
//! of the client that called `Device1.Pair`, so pairing from our side never needs the default
//! agent. Becoming the default agent while the peripheral runs (`RequestDefaultAgent`) exists
//! behind `LinuxOptions::default_agent`, **off** (docs/ARCHITECTURE.md §12.1):
//! incoming pairing is left to the desktop's agent, which asks the user — as Windows
//! does — until the UI can confirm requests itself.
//!
//! **Previous default agent.** BlueZ has no call to give default status back. In bluetoothd
//! (`src/agent.c`) all agents sit in one queue whose head is the default: `RequestDefaultAgent`
//! moves ours to the head, and when ours is unregistered (or our bus connection closes) it is
//! removed and the next one — normally the desktop's agent that was the default before —
//! becomes the default again, with the adapters' IO capability reset to it. If no other agent
//! is registered, an agent registered for `central_pair` is the default by itself until it is
//! unregistered (bluetoothd makes the first agent the default).
//!
//! **Answers.** Requests for the device of a `central_pair` in progress mirror the WinRT custom
//! pairing in `win/central.rs` ([`decide`]): a PIN/passkey request is answered with the
//! caller's `pin` (none → rejected, and the pairing then fails with the same error as on
//! Windows), numeric comparison is accepted and logged, Just Works is accepted, displayed
//! passkeys are logged. The caller's PIN is never logged. **Every other request** — incoming
//! pairing (LE or BR/EDR), service authorization, a request for another device or after our
//! pairing ended — is rejected and logged as a failure ([`decide_unsolicited`]): nothing pairs
//! with this machine through us without the user having asked for it on our side.
//!
//! zbus is used without its object-server feature: the agent's method calls are read from a
//! `MessageStream` and answered by hand. The decision logic is pure and tested.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::task::JoinHandle;
use zbus::message::Type as MsgType;
use zbus::{Connection, Message, OwnedObjectPath};

use crate::addr::BtAddr;
use crate::error::{CoreError, CoreResult};
use crate::packet_log::{LogDraft, PacketLog};
use crate::types::{ErrorCode, LogDir, LogOp};

use super::adapter;
use super::bus::{BLUEZ, Bus};
use super::error_map;
use super::server;

pub(crate) const AGENT_PATH: &str = "/org/bleworker/agent";
const AGENT_IFACE: &str = "org.bluez.Agent1";
const AGENT_MANAGER_IFACE: &str = "org.bluez.AgentManager1";
const AGENT_MANAGER_PATH: &str = "/org/bluez";
/// We can show and type: BlueZ then picks the association model the remote side allows.
const CAPABILITY: &str = "KeyboardDisplay";
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// The pairing in progress.
#[derive(Debug, Clone)]
pub(crate) struct PairContext {
    /// Device1 path being paired.
    pub device_path: String,
    /// PIN / passkey given by the caller.
    pub pin: Option<String>,
}

/// What happened during the pairing, for mapping BlueZ' final error.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PairFlags {
    /// A PIN/passkey was requested but none was given.
    pub needed_pin: bool,
    /// The given PIN was not usable as a 6-digit passkey.
    pub bad_pin: bool,
    /// BlueZ cancelled the request.
    pub cancelled: bool,
}

/// One `org.bluez.Agent1` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentRequest {
    Release,
    RequestPinCode {
        device: String,
    },
    DisplayPinCode {
        device: String,
        pincode: String,
    },
    RequestPasskey {
        device: String,
    },
    DisplayPasskey {
        device: String,
        passkey: u32,
        entered: u16,
    },
    RequestConfirmation {
        device: String,
        passkey: u32,
    },
    RequestAuthorization {
        device: String,
    },
    AuthorizeService {
        device: String,
        uuid: String,
    },
    Cancel,
}

/// The reply to an agent call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reply {
    Empty,
    Str(String),
    U32(u32),
    /// `org.bluez.Error.Rejected` with this message.
    Rejected(&'static str),
}

/// [`decide`]'s answer: the reply, a log message (`central/info/pair`) and flag updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decision {
    pub reply: Reply,
    pub log: Option<String>,
    pub flags: PairFlags,
}

impl Decision {
    fn reply(reply: Reply) -> Self {
        Self {
            reply,
            log: None,
            flags: PairFlags::default(),
        }
    }
}

/// How to answer `req` for the pairing `ctx` (pure).
pub(crate) fn decide(req: &AgentRequest, ctx: &PairContext) -> Decision {
    let ours = |device: &str| device == ctx.device_path;
    match req {
        AgentRequest::Release => Decision::reply(Reply::Empty),
        AgentRequest::Cancel => Decision {
            flags: PairFlags {
                cancelled: true,
                ..PairFlags::default()
            },
            ..Decision::reply(Reply::Empty)
        },
        AgentRequest::RequestPinCode { device } if ours(device) => match &ctx.pin {
            Some(p) if !p.is_empty() && p.len() <= 16 => Decision::reply(Reply::Str(p.clone())),
            Some(_) => Decision {
                flags: PairFlags {
                    bad_pin: true,
                    ..PairFlags::default()
                },
                ..Decision::reply(Reply::Rejected("the PIN must be 1 to 16 characters"))
            },
            None => Decision {
                flags: PairFlags {
                    needed_pin: true,
                    ..PairFlags::default()
                },
                ..Decision::reply(Reply::Rejected("no PIN given"))
            },
        },
        AgentRequest::RequestPasskey { device } if ours(device) => match &ctx.pin {
            Some(p) => match p.trim().parse::<u32>() {
                Ok(n) if n <= 999_999 => Decision::reply(Reply::U32(n)),
                _ => Decision {
                    flags: PairFlags {
                        bad_pin: true,
                        ..PairFlags::default()
                    },
                    ..Decision::reply(Reply::Rejected(
                        "the passkey must be a number from 0 to 999999",
                    ))
                },
            },
            None => Decision {
                flags: PairFlags {
                    needed_pin: true,
                    ..PairFlags::default()
                },
                ..Decision::reply(Reply::Rejected("no PIN given"))
            },
        },
        AgentRequest::DisplayPinCode { device, pincode } if ours(device) => Decision {
            log: Some(format!("pairing: enter PIN {pincode} on the device")),
            ..Decision::reply(Reply::Empty)
        },
        // Called again for every key typed on the remote side: log the first call only.
        AgentRequest::DisplayPasskey {
            device,
            passkey,
            entered,
        } if ours(device) => Decision {
            log: (*entered == 0).then(|| format!("pairing: enter PIN {passkey:06} on the device")),
            ..Decision::reply(Reply::Empty)
        },
        AgentRequest::RequestConfirmation { device, passkey } if ours(device) => Decision {
            log: Some(format!(
                "pairing: numeric comparison {passkey:06} (accepted)"
            )),
            ..Decision::reply(Reply::Empty)
        },
        // Just Works.
        AgentRequest::RequestAuthorization { device } if ours(device) => {
            Decision::reply(Reply::Empty)
        }
        // Incoming service connections are not ours to authorize.
        AgentRequest::AuthorizeService { .. } => Decision::reply(Reply::Rejected(
            "service authorization is not handled by BLEWorker",
        )),
        // A request for another device than the one being paired.
        _ => Decision::reply(Reply::Rejected("not the device being paired")),
    }
}

/// `/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF` → (adapter path, address).
pub(crate) fn device_address(path: &str) -> Option<(&str, BtAddr)> {
    let (adapter, dev) = path.rsplit_once("/dev_")?;
    let addr = BtAddr::parse(&dev.replace('_', ":")).ok()?;
    Some((adapter, addr))
}

/// A request that is not part of a `central_pair` in progress: always rejected (pure). The
/// failure message for the log, `None` for `Release`/`Cancel` (nothing to answer or log).
pub(crate) fn decide_unsolicited(req: &AgentRequest) -> Option<String> {
    let (what, device) = match req {
        AgentRequest::Release | AgentRequest::Cancel => return None,
        AgentRequest::RequestPinCode { device } => ("asks for a PIN code".to_owned(), device),
        AgentRequest::RequestPasskey { device } => ("asks for a passkey".to_owned(), device),
        AgentRequest::DisplayPinCode { device, .. }
        | AgentRequest::DisplayPasskey { device, .. } => {
            ("asks to display a passkey".to_owned(), device)
        }
        AgentRequest::RequestConfirmation { device, .. } => (
            "asks to confirm a passkey (numeric comparison)".to_owned(),
            device,
        ),
        AgentRequest::RequestAuthorization { device } => {
            ("asks to authorize pairing (Just Works)".to_owned(), device)
        }
        AgentRequest::AuthorizeService { device, uuid } => (
            format!("asks to authorize a connection to service {uuid}"),
            device,
        ),
    };
    let on = device_address(device)
        .map(|(a, _)| format!(" on {}", adapter::adapter_name(a)))
        .unwrap_or_default();
    Some(format!(
        "pairing request{on} not started by BLEWorker {what}: rejected (BLEWorker only answers \
         pairing it started; incoming pairing is for the system's pairing agent)"
    ))
}

/// Decode an agent method call (`None`: not an agent call or a malformed one).
pub(crate) fn parse_request(msg: &Message) -> Option<AgentRequest> {
    if msg.message_type() != MsgType::MethodCall {
        return None;
    }
    let hdr = msg.header();
    if hdr.interface().map(|i| i.as_str()) != Some(AGENT_IFACE) {
        return None;
    }
    let member = hdr.member()?.as_str().to_owned();
    let body = msg.body();
    let dev = |p: OwnedObjectPath| p.as_str().to_owned();
    Some(match member.as_str() {
        "Release" => AgentRequest::Release,
        "Cancel" => AgentRequest::Cancel,
        "RequestPinCode" => AgentRequest::RequestPinCode {
            device: dev(body.deserialize::<(OwnedObjectPath,)>().ok()?.0),
        },
        "RequestPasskey" => AgentRequest::RequestPasskey {
            device: dev(body.deserialize::<(OwnedObjectPath,)>().ok()?.0),
        },
        "RequestAuthorization" => AgentRequest::RequestAuthorization {
            device: dev(body.deserialize::<(OwnedObjectPath,)>().ok()?.0),
        },
        "DisplayPinCode" => {
            let (d, pincode) = body.deserialize::<(OwnedObjectPath, String)>().ok()?;
            AgentRequest::DisplayPinCode {
                device: dev(d),
                pincode,
            }
        }
        "DisplayPasskey" => {
            let (d, passkey, entered) = body.deserialize::<(OwnedObjectPath, u32, u16)>().ok()?;
            AgentRequest::DisplayPasskey {
                device: dev(d),
                passkey,
                entered,
            }
        }
        "RequestConfirmation" => {
            let (d, passkey) = body.deserialize::<(OwnedObjectPath, u32)>().ok()?;
            AgentRequest::RequestConfirmation {
                device: dev(d),
                passkey,
            }
        }
        "AuthorizeService" => {
            let (d, uuid) = body.deserialize::<(OwnedObjectPath, String)>().ok()?;
            AgentRequest::AuthorizeService {
                device: dev(d),
                uuid,
            }
        }
        _ => return None,
    })
}

/// `Device1.Pair` outcome → contract result (status text like `win/util.rs::pairing_result`).
pub(crate) fn pairing_result(
    error: Option<(&str, Option<&str>)>,
    flags: PairFlags,
) -> CoreResult<&'static str> {
    let Some((name, desc)) = error else {
        return Ok("paired");
    };
    if flags.needed_pin {
        return Err(CoreError::invalid_argument(
            "pairing failed: required handler not registered (the device asks for input such as a PIN; pass a pin)",
        ));
    }
    if flags.bad_pin {
        return Err(CoreError::invalid_argument(
            "pairing failed: the PIN is not valid for this device (a passkey is a number from 0 to 999999)",
        ));
    }
    let (text, code) = match name {
        "org.bluez.Error.AlreadyExists" => return Ok("already paired"),
        "org.bluez.Error.AuthenticationFailed" => ("authentication failure", ErrorCode::GattError),
        "org.bluez.Error.AuthenticationRejected" => ("rejected by handler", ErrorCode::GattError),
        "org.bluez.Error.AuthenticationCanceled" => ("pairing canceled", ErrorCode::Cancelled),
        "org.bluez.Error.AuthenticationTimeout" => ("authentication timeout", ErrorCode::Timeout),
        "org.bluez.Error.ConnectionAttemptFailed" => {
            ("connection rejected", ErrorCode::NotConnected)
        }
        "org.bluez.Error.InProgress" => ("operation already in progress", ErrorCode::Busy),
        _ if flags.cancelled => ("pairing canceled", ErrorCode::Cancelled),
        "org.bluez.Error.Failed" => {
            let d = desc
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .unwrap_or("failed");
            return Err(CoreError::gatt(format!("pairing failed: {d}"), None));
        }
        _ => {
            return Err(error_map::from_error_name(name, desc, "pairing failed"));
        }
    };
    Err(CoreError::new(code, format!("pairing failed: {text}")))
}

// ───────────────────────────── runtime ─────────────────────────────

/// Who the agent currently answers for (read by the serving task).
#[derive(Default)]
struct Roles {
    /// The `central_pair` in progress.
    pair: Option<PairState>,
    /// Adapter path of the running GATT server when it registered the agent (only with
    /// `LinuxOptions::default_agent`); unsolicited requests are then logged under it.
    incoming: Option<String>,
}

struct PairState {
    ctx: PairContext,
    addr: BtAddr,
    flags: PairFlags,
}

/// The live registration.
struct Live {
    conn: Connection,
    /// [`Bus::generation`] when registered: a later value means bluetoothd forgot us.
    generation: u64,
    task: JoinHandle<()>,
    /// `RequestDefaultAgent` succeeded.
    default: bool,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
struct Reg {
    live: Option<Live>,
    pairing: bool,
    peripheral: bool,
}

/// The process' pairing agent (see the module docs).
pub(crate) struct AgentService {
    bus: Arc<Bus>,
    log: Arc<dyn PacketLog>,
    roles: Arc<Mutex<Roles>>,
    /// Serializes (un)registration; held only across those calls.
    reg: tokio::sync::Mutex<Reg>,
}

async fn manager_call(conn: &Connection, method: &str) -> CoreResult<()> {
    let path = server::object_path(AGENT_PATH)?;
    let call = async {
        if method == "RegisterAgent" {
            conn.call_method(
                Some(BLUEZ),
                AGENT_MANAGER_PATH,
                Some(AGENT_MANAGER_IFACE),
                method,
                &(&path, CAPABILITY),
            )
            .await
        } else {
            conn.call_method(
                Some(BLUEZ),
                AGENT_MANAGER_PATH,
                Some(AGENT_MANAGER_IFACE),
                method,
                &(&path,),
            )
            .await
        }
    };
    match tokio::time::timeout(CALL_TIMEOUT, call).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(error_map::from_zbus(&e, method)),
        Err(_) => Err(CoreError::timeout(format!(
            "{method} timed out after {} ms",
            CALL_TIMEOUT.as_millis()
        ))),
    }
}

async fn answer(conn: &Connection, msg: &Message, reply: &Reply) -> zbus::Result<()> {
    let hdr = msg.header();
    match reply {
        Reply::Empty => conn.reply(&hdr, &()).await,
        Reply::Str(s) => conn.reply(&hdr, &(s.as_str(),)).await,
        Reply::U32(n) => conn.reply(&hdr, &(*n,)).await,
        Reply::Rejected(why) => {
            conn.reply_error(&hdr, "org.bluez.Error.Rejected", &(*why,))
                .await
        }
    }
}

/// Route one request to the pairing in progress, the GATT server, or nobody; returns the
/// reply and logs what is to be logged.
fn route(roles: &Mutex<Roles>, log: &dyn PacketLog, req: &AgentRequest) -> Reply {
    let mut r = roles.lock();
    let device = match req {
        AgentRequest::Release | AgentRequest::Cancel => None,
        AgentRequest::RequestPinCode { device }
        | AgentRequest::DisplayPinCode { device, .. }
        | AgentRequest::RequestPasskey { device }
        | AgentRequest::DisplayPasskey { device, .. }
        | AgentRequest::RequestConfirmation { device, .. }
        | AgentRequest::RequestAuthorization { device }
        | AgentRequest::AuthorizeService { device, .. } => Some(device.as_str()),
    };
    let ours = |p: &PairState| device.is_none_or(|d| d == p.ctx.device_path);
    if let Some(p) = r.pair.as_mut().filter(|p| ours(p)) {
        let d = decide(req, &p.ctx);
        p.flags.needed_pin |= d.flags.needed_pin;
        p.flags.bad_pin |= d.flags.bad_pin;
        p.flags.cancelled |= d.flags.cancelled;
        if let Some(m) = d.log {
            log.log(
                LogDraft::central(LogDir::Info, LogOp::Pair)
                    .address(p.addr)
                    .message(m),
            );
        }
        return d.reply;
    }
    // Not ours: rejected and logged (under the peripheral while it runs).
    if let Some(m) = decide_unsolicited(req) {
        let mut e = if r.incoming.is_some() {
            LogDraft::peripheral(LogDir::Info, LogOp::Pair)
        } else {
            LogDraft::central(LogDir::Info, LogOp::Pair)
        };
        if let Some((_, a)) = device.and_then(device_address) {
            e = e.address(a);
        }
        log.log(e.failed(&CoreError::unsupported(m)));
    }
    Reply::Rejected("not a pairing started by BLEWorker")
}

async fn serve(
    mut stream: std::pin::Pin<Box<zbus::MessageStream>>,
    conn: Connection,
    roles: Arc<Mutex<Roles>>,
    log: Arc<dyn PacketLog>,
) {
    while let Some(m) = server::next(&mut stream).await {
        let msg = match m {
            Ok(m) => m,
            Err(e) => {
                tracing::debug!(error = %e, "agent stream error");
                continue;
            }
        };
        let Some(req) = parse_request(&msg) else {
            if msg.message_type() == MsgType::MethodCall {
                let hdr = msg.header();
                if let Err(e) = conn
                    .reply_error(&hdr, server::UNKNOWN_METHOD, &("unknown agent method",))
                    .await
                {
                    tracing::debug!(error = %e, "agent error reply failed");
                }
            }
            continue;
        };
        tracing::debug!(request = ?std::mem::discriminant(&req), "pairing agent request");
        let reply = route(&roles, log.as_ref(), &req);
        // `Release` and `Cancel` are `[noreply]`-like: BlueZ does not wait for them.
        if !matches!(req, AgentRequest::Release | AgentRequest::Cancel)
            && let Err(e) = answer(&conn, &msg, &reply).await
        {
            tracing::warn!(error = %e, "pairing agent reply failed");
        }
    }
}

/// Ends a pairing begun with [`AgentService::pair_begin`]: [`PairEnd::finish`], or on drop
/// (the `central_pair` future was dropped) in a spawned task.
pub(crate) struct PairEnd {
    agent: Option<Arc<AgentService>>,
}

impl PairEnd {
    pub(crate) fn new(agent: Arc<AgentService>) -> Self {
        Self { agent: Some(agent) }
    }

    pub(crate) async fn finish(mut self) -> PairFlags {
        match self.agent.take() {
            Some(a) => a.pair_end().await,
            None => PairFlags::default(),
        }
    }
}

impl Drop for PairEnd {
    fn drop(&mut self) {
        if let Some(a) = self.agent.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(async move {
                a.pair_end().await;
            });
        }
    }
}

impl AgentService {
    pub(crate) fn new(bus: Arc<Bus>, log: Arc<dyn PacketLog>) -> Self {
        Self {
            bus,
            log,
            roles: Arc::new(Mutex::new(Roles::default())),
            reg: tokio::sync::Mutex::new(Reg::default()),
        }
    }

    /// Register on `conn` unless a registration from this bluetoothd generation exists.
    async fn ensure(&self, reg: &mut Reg, conn: &Connection) -> CoreResult<()> {
        let generation = self.bus.generation();
        if reg
            .live
            .as_ref()
            .is_some_and(|l| l.generation == generation)
        {
            return Ok(());
        }
        // Stale (bluetoothd restarted, bus reconnected): BlueZ no longer knows it.
        reg.live = None;
        // Listening before registering, so that no request is missed.
        let stream = server::call_stream(conn, AGENT_PATH).await?;
        let task = tokio::spawn(serve(
            stream,
            conn.clone(),
            self.roles.clone(),
            self.log.clone(),
        ));
        let live = Live {
            conn: conn.clone(),
            generation,
            task,
            default: false,
        };
        match manager_call(conn, "RegisterAgent").await {
            Ok(()) => {}
            // Left registered by an earlier run whose cleanup did not finish.
            Err(e) if e.message.contains("AlreadyExists") => {
                tracing::debug!("pairing agent already registered");
            }
            Err(e) => return Err(e),
        }
        reg.live = Some(live);
        Ok(())
    }

    /// Unregister when neither a pairing nor the peripheral needs the agent. Unregistering
    /// also ends our default status (see the module docs).
    async fn release_if_unused(&self, reg: &mut Reg) {
        if reg.pairing || reg.peripheral {
            return;
        }
        if let Some(l) = reg.live.take()
            && l.generation == self.bus.generation()
            && let Err(e) = manager_call(&l.conn, "UnregisterAgent").await
        {
            tracing::debug!(error = %e, "UnregisterAgent failed");
        }
    }

    /// Answer the requests of the pairing `ctx` of `addr` (registers the agent if needed).
    pub(crate) async fn pair_begin(
        &self,
        conn: &Connection,
        ctx: PairContext,
        addr: BtAddr,
    ) -> CoreResult<()> {
        let mut reg = self.reg.lock().await;
        self.roles.lock().pair = Some(PairState {
            ctx,
            addr,
            flags: PairFlags::default(),
        });
        if let Err(e) = self.ensure(&mut reg, conn).await {
            self.roles.lock().pair = None;
            self.release_if_unused(&mut reg).await;
            return Err(e.context("registering the pairing agent"));
        }
        reg.pairing = true;
        Ok(())
    }

    /// The pairing ended: what happened during it. Unregisters if nothing else needs the
    /// agent.
    pub(crate) async fn pair_end(&self) -> PairFlags {
        let mut reg = self.reg.lock().await;
        reg.pairing = false;
        let flags = self
            .roles
            .lock()
            .pair
            .take()
            .map(|p| p.flags)
            .unwrap_or_default();
        self.release_if_unused(&mut reg).await;
        flags
    }

    /// The GATT server on `adapter_path` starts (only with `LinuxOptions::default_agent`):
    /// register and, with
    /// `request_default`, become the default agent. An error leaves the agent registered for
    /// the peripheral (requests that still reach us are answered).
    pub(crate) async fn peripheral_begin(
        &self,
        conn: &Connection,
        adapter_path: &str,
        request_default: bool,
    ) -> CoreResult<()> {
        let mut reg = self.reg.lock().await;
        self.roles.lock().incoming = Some(adapter_path.to_owned());
        if let Err(e) = self.ensure(&mut reg, conn).await {
            self.roles.lock().incoming = None;
            self.release_if_unused(&mut reg).await;
            return Err(e.context("registering the pairing agent"));
        }
        reg.peripheral = true;
        if request_default && let Some(l) = reg.live.as_mut() {
            manager_call(&l.conn, "RequestDefaultAgent")
                .await
                .map_err(|e| e.context("becoming the default pairing agent"))?;
            l.default = true;
        }
        Ok(())
    }

    /// The GATT server stopped: no more incoming requests. Returns true if we gave up the
    /// default status now (a pairing still in progress keeps the registration, and with it
    /// the default status, until it ends).
    pub(crate) async fn peripheral_end(&self) -> bool {
        let mut reg = self.reg.lock().await;
        self.roles.lock().incoming = None;
        reg.peripheral = false;
        let current = self.bus.generation();
        let was_default = reg
            .live
            .as_ref()
            .is_some_and(|l| l.default && l.generation == current);
        self.release_if_unused(&mut reg).await;
        was_default && reg.live.is_none()
    }

    /// App exit: unregister whatever is left.
    pub(crate) async fn shutdown(&self) {
        let mut reg = self.reg.lock().await;
        {
            let mut r = self.roles.lock();
            r.pair = None;
            r.incoming = None;
        }
        reg.pairing = false;
        reg.peripheral = false;
        self.release_if_unused(&mut reg).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = "/org/bluez/hci1/dev_00_00_5E_00_53_08";

    fn ctx(pin: Option<&str>) -> PairContext {
        PairContext {
            device_path: DEV.into(),
            pin: pin.map(str::to_owned),
        }
    }

    #[test]
    fn pin_and_passkey_requests() {
        let dev = DEV.to_owned();
        let d = decide(
            &AgentRequest::RequestPasskey {
                device: dev.clone(),
            },
            &ctx(Some("012345")),
        );
        assert_eq!(d.reply, Reply::U32(12345));
        assert_eq!(d.log, None, "the PIN is never logged");
        let d = decide(
            &AgentRequest::RequestPinCode {
                device: dev.clone(),
            },
            &ctx(Some("0000")),
        );
        assert_eq!(d.reply, Reply::Str("0000".into()));
        assert_eq!(d.log, None);

        // No PIN: rejected, and the pairing error says to pass one.
        let d = decide(
            &AgentRequest::RequestPasskey {
                device: dev.clone(),
            },
            &ctx(None),
        );
        assert!(matches!(d.reply, Reply::Rejected(_)));
        assert!(d.flags.needed_pin);
        let d = decide(
            &AgentRequest::RequestPinCode {
                device: dev.clone(),
            },
            &ctx(None),
        );
        assert!(d.flags.needed_pin);

        // Unusable PIN for a passkey.
        let d = decide(
            &AgentRequest::RequestPasskey {
                device: dev.clone(),
            },
            &ctx(Some("1234567")),
        );
        assert!(d.flags.bad_pin && matches!(d.reply, Reply::Rejected(_)));
        let d = decide(
            &AgentRequest::RequestPasskey { device: dev },
            &ctx(Some("abc")),
        );
        assert!(d.flags.bad_pin);
        let d = decide(
            &AgentRequest::RequestPinCode { device: DEV.into() },
            &ctx(Some("12345678901234567")),
        );
        assert!(d.flags.bad_pin);
    }

    #[test]
    fn confirmation_display_and_just_works() {
        let dev = DEV.to_owned();
        let d = decide(
            &AgentRequest::RequestConfirmation {
                device: dev.clone(),
                passkey: 4711,
            },
            &ctx(None),
        );
        assert_eq!(d.reply, Reply::Empty);
        assert_eq!(
            d.log.as_deref(),
            Some("pairing: numeric comparison 004711 (accepted)")
        );
        let d = decide(
            &AgentRequest::DisplayPasskey {
                device: dev.clone(),
                passkey: 123456,
                entered: 0,
            },
            &ctx(None),
        );
        assert_eq!(
            d.log.as_deref(),
            Some("pairing: enter PIN 123456 on the device")
        );
        let d = decide(
            &AgentRequest::DisplayPasskey {
                device: dev.clone(),
                passkey: 123456,
                entered: 3,
            },
            &ctx(None),
        );
        assert_eq!(d.log, None);
        let d = decide(
            &AgentRequest::DisplayPinCode {
                device: dev.clone(),
                pincode: "000042".into(),
            },
            &ctx(None),
        );
        assert_eq!(
            d.log.as_deref(),
            Some("pairing: enter PIN 000042 on the device")
        );
        let d = decide(
            &AgentRequest::RequestAuthorization {
                device: dev.clone(),
            },
            &ctx(None),
        );
        assert_eq!(d, Decision::reply(Reply::Empty));
        let d = decide(
            &AgentRequest::AuthorizeService {
                device: dev,
                uuid: "x".into(),
            },
            &ctx(None),
        );
        assert!(matches!(d.reply, Reply::Rejected(_)));
        let d = decide(&AgentRequest::Cancel, &ctx(None));
        assert!(d.flags.cancelled);
    }

    #[test]
    fn other_devices_are_rejected() {
        let other = "/org/bluez/hci1/dev_11_22_33_44_55_66".to_owned();
        for req in [
            AgentRequest::RequestPasskey {
                device: other.clone(),
            },
            AgentRequest::RequestPinCode {
                device: other.clone(),
            },
            AgentRequest::RequestConfirmation {
                device: other.clone(),
                passkey: 1,
            },
            AgentRequest::RequestAuthorization {
                device: other.clone(),
            },
        ] {
            let d = decide(&req, &ctx(Some("123456")));
            assert!(matches!(d.reply, Reply::Rejected(_)), "{req:?}");
            assert_eq!(d.log, None);
        }
    }

    #[test]
    fn parses_wire_calls() {
        let dev = zbus::ObjectPath::try_from(DEV).unwrap();
        let msg = Message::method_call(AGENT_PATH, "RequestConfirmation")
            .interface(AGENT_IFACE)
            .build(&(&dev, 999u32))
            .unwrap();
        assert_eq!(
            parse_request(&msg),
            Some(AgentRequest::RequestConfirmation {
                device: DEV.into(),
                passkey: 999
            })
        );
        let msg = Message::method_call(AGENT_PATH, "DisplayPasskey")
            .interface(AGENT_IFACE)
            .build(&(&dev, 5u32, 2u16))
            .unwrap();
        assert_eq!(
            parse_request(&msg),
            Some(AgentRequest::DisplayPasskey {
                device: DEV.into(),
                passkey: 5,
                entered: 2
            })
        );
        let msg = Message::method_call(AGENT_PATH, "Release")
            .interface(AGENT_IFACE)
            .build(&())
            .unwrap();
        assert_eq!(parse_request(&msg), Some(AgentRequest::Release));
        let msg = Message::method_call(AGENT_PATH, "Nope")
            .interface(AGENT_IFACE)
            .build(&())
            .unwrap();
        assert_eq!(parse_request(&msg), None);
    }

    #[test]
    fn unsolicited_requests_are_rejected() {
        let dev = DEV.to_owned();
        let reqs = [
            AgentRequest::RequestConfirmation {
                device: dev.clone(),
                passkey: 42,
            },
            AgentRequest::RequestAuthorization {
                device: dev.clone(),
            },
            AgentRequest::RequestPasskey {
                device: dev.clone(),
            },
            AgentRequest::RequestPinCode {
                device: dev.clone(),
            },
            AgentRequest::DisplayPasskey {
                device: dev.clone(),
                passkey: 7,
                entered: 0,
            },
            AgentRequest::AuthorizeService {
                device: dev.clone(),
                uuid: "0000110b-0000-1000-8000-00805f9b34fb".into(),
            },
        ];
        for req in &reqs {
            let m = decide_unsolicited(req).expect("logged");
            assert!(m.contains("rejected") && m.contains("on hci1"), "{m}");
            assert!(!m.contains("000042"), "no passkey in the log");
        }
        assert_eq!(decide_unsolicited(&AgentRequest::Release), None);
        assert_eq!(decide_unsolicited(&AgentRequest::Cancel), None);

        // `route`: without a pairing in progress everything is rejected and logged.
        #[derive(Default)]
        struct L(Mutex<Vec<LogDraft>>);
        impl PacketLog for L {
            fn log(&self, d: LogDraft) {
                self.0.lock().push(d);
            }
        }
        let log = L::default();
        let roles = Mutex::new(Roles::default());
        for req in &reqs {
            assert!(matches!(route(&roles, &log, req), Reply::Rejected(_)));
        }
        assert_eq!(log.0.lock().len(), reqs.len());
        assert!(log.0.lock().iter().all(|d| !d.ok
            && d.role == crate::types::LogRole::Central
            && d.address.as_deref() == Some("00:00:5E:00:53:08")));
        // During a pairing, requests for another device are rejected too.
        roles.lock().pair = Some(PairState {
            ctx: ctx(Some("123456")),
            addr: BtAddr::parse("00:00:5E:00:53:08").unwrap(),
            flags: PairFlags::default(),
        });
        let other = AgentRequest::RequestConfirmation {
            device: "/org/bluez/hci1/dev_11_22_33_44_55_66".into(),
            passkey: 1,
        };
        assert!(matches!(route(&roles, &log, &other), Reply::Rejected(_)));
        assert_eq!(
            route(&roles, &log, &AgentRequest::RequestPasskey { device: dev }),
            Reply::U32(123_456)
        );
        assert_eq!(
            device_address(DEV).map(|(a, b)| (a, b.to_string())),
            Some(("/org/bluez/hci1", "00:00:5E:00:53:08".to_owned()))
        );
        assert_eq!(device_address("/org/bluez/hci1"), None);
    }

    #[test]
    fn pairing_results() {
        let none = PairFlags::default();
        assert_eq!(pairing_result(None, none), Ok("paired"));
        assert_eq!(
            pairing_result(
                Some(("org.bluez.Error.AlreadyExists", Some("Already Paired"))),
                none
            ),
            Ok("already paired")
        );
        let e =
            pairing_result(Some(("org.bluez.Error.AuthenticationFailed", None)), none).unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (
                ErrorCode::GattError,
                "pairing failed: authentication failure"
            )
        );
        let e = pairing_result(
            Some(("org.bluez.Error.AuthenticationRejected", None)),
            PairFlags {
                needed_pin: true,
                ..none
            },
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        assert!(e.message.contains("pass a pin"));
        let e = pairing_result(
            Some(("org.bluez.Error.AuthenticationFailed", None)),
            PairFlags {
                bad_pin: true,
                ..none
            },
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        let e = pairing_result(Some(("org.bluez.Error.AuthenticationCanceled", None)), none)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Cancelled);
        let e = pairing_result(Some(("org.bluez.Error.AuthenticationTimeout", None)), none)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Timeout);
        let e = pairing_result(
            Some(("org.bluez.Error.ConnectionAttemptFailed", None)),
            none,
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotConnected);
        let e = pairing_result(Some(("org.bluez.Error.InProgress", None)), none).unwrap_err();
        assert_eq!(e.code, ErrorCode::Busy);
        let e =
            pairing_result(Some(("org.bluez.Error.Failed", Some("No agent"))), none).unwrap_err();
        assert_eq!(e.message, "pairing failed: No agent");
        let e = pairing_result(
            Some(("org.bluez.Error.Failed", None)),
            PairFlags {
                cancelled: true,
                ..none
            },
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Cancelled);
    }
}
