//! Peripheral / GATT server (ARCHITECTURE §3.5).
//!
//! `GattServiceProvider` per profile service, `GattLocalCharacteristic` with
//! Read/Write/SubscribedClientsChanged handlers, value store (char UUID → bytes), responders
//! evaluated with `crate::pattern::BytePattern` (see `crate::peripheral_logic`). Checks
//! `BluetoothAdapter.IsPeripheralRoleSupported` first (→ `unsupported`).
//!
//! Requests arrive on WinRT threads: the handler takes a deferral and hands the request to
//! a tokio task (which awaits `GetRequestAsync`, answers from the store, logs, completes the
//! deferral). Each running session has a generation number; handlers of a stopped session
//! answer with an ATT error and change nothing.
//!
//! Windows limits (cannot be fixed; UI explains): local name = computer name, no control over adv
//! interval/payload, some 16-bit SIG services may be refused by the OS.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristicProperties, GattClientNotificationResult, GattLocalCharacteristic,
    GattLocalCharacteristicParameters, GattProtectionLevel, GattReadRequestedEventArgs,
    GattServiceProvider, GattServiceProviderAdvertisementStatusChangedEventArgs,
    GattServiceProviderAdvertisingParameters, GattSession, GattWriteOption,
    GattWriteRequestedEventArgs,
};
use windows::Foundation::TypedEventHandler;
use windows::core::{HSTRING, IInspectable};

use crate::backend::BackendContext;
use crate::error::{CoreError, CoreResult};
use crate::events::CoreEvent;
use crate::hex;
use crate::packet_log::LogDraft;
use crate::peripheral_logic::{
    ATT_UNLIKELY, AdvSettle, CompiledResponder, adv_settle, adv_status_name, apply_write,
    compile_responders, notify_sent_message, origin_prefix, read_slice, running_state,
    subscribers_message, triggered, write_request_message,
};
use crate::types::{LogDir, LogOp, PeripheralProfile, PeripheralState};
use crate::uuid;

use super::WinBackend;
use super::adapter::{require_adapter, require_radio_on};
use super::gatt_map::{
    PROP_INDICATE, PROP_NOTIFY, PROP_READ, PROP_WRITE, PROP_WRITE_NO_RSP, peripheral_property_bits,
};
use super::util::{
    EventToken, address_from_device_id, att_error_name, bluetooth_error, buffer_to_vec,
    check_bluetooth_error, gatt_status, opt_u8, timed, vec_to_buffer, wait,
};

const NOTIFY_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `peripheral_start` waits for the providers to leave the "created" state.
const ADV_SETTLE: Duration = Duration::from_millis(1500);

/// Peripheral-area state. The tokio mutex serializes start/stop.
pub(crate) struct PeripheralArea {
    shared: Arc<PeriShared>,
    op: tokio::sync::Mutex<()>,
}

struct PeriShared {
    ctx: BackendContext,
    inner: Mutex<Option<PeriSession>>,
    next_epoch: AtomicU64,
}

struct PeriSession {
    epoch: u64,
    profile_id: String,
    providers: Vec<ProviderSlot>,
    chars: Vec<LocalChar>,
    /// Char UUID → value (first match wins for duplicate UUIDs, contract limitation).
    values: BTreeMap<String, Vec<u8>>,
    /// Char UUID → subscribed client addresses.
    subscribers: BTreeMap<String, Vec<String>>,
    responders: Arc<Vec<CompiledResponder>>,
    tokens: Vec<EventToken>,
    /// When advertising was started, while `start_session` still waits for it to settle;
    /// `None` once the start finished. Read and cleared under the session lock only.
    adv_starting: Option<Instant>,
}

struct ProviderSlot {
    service_uuid: String,
    provider: GattServiceProvider,
    /// `GattServiceProviderAdvertisementStatus`.
    status: i32,
    /// Last non-success `BluetoothError` reported with a status change.
    error: Option<i32>,
}

#[derive(Clone)]
struct LocalChar {
    uuid: String,
    service_uuid: String,
    ch: GattLocalCharacteristic,
    props: u32,
}

impl PeriSession {
    fn state(&self) -> PeripheralState {
        let statuses: Vec<i32> = self.providers.iter().map(|p| p.status).collect();
        running_state(&self.profile_id, &statuses, &self.subscribers, &self.values)
    }

    fn char(&self, uuid: &str) -> Option<&LocalChar> {
        self.chars.iter().find(|c| c.uuid == uuid)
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
            Some(s) if epoch.is_none_or(|g| g == s.epoch) => Some(f(s)),
            _ => None,
        }
    }
}

/// Stop advertising and drop every handler of a session.
fn teardown(s: PeriSession) {
    // Nothing waits for the status to read "stopped" (Windows keeps reporting "started").
    for p in &s.providers {
        if let Err(e) = p.provider.StopAdvertising() {
            tracing::debug!(service = %p.service_uuid, error = %e, "StopAdvertising failed");
        }
    }
    drop(s.tokens);
}

impl PeripheralArea {
    pub(crate) fn new(ctx: &BackendContext) -> Self {
        Self {
            shared: Arc::new(PeriShared {
                ctx: ctx.clone(),
                inner: Mutex::new(None),
                next_epoch: AtomicU64::new(1),
            }),
            op: tokio::sync::Mutex::new(()),
        }
    }
}

impl Drop for PeripheralArea {
    fn drop(&mut self) {
        if let Some(s) = self.shared.inner.lock().take() {
            teardown(s);
        }
    }
}

/// Remote client address of a GATT session.
fn client_address(session: &GattSession) -> Option<String> {
    let id = session.DeviceId().ok()?.Id().ok()?.to_string_lossy();
    address_from_device_id(&id).map(|a| a.to_string())
}

fn session_client(r: windows::core::Result<GattSession>) -> Option<String> {
    r.ok().as_ref().and_then(client_address)
}

// ───────────────────────────── handlers ─────────────────────────────

/// Context captured by every handler of one characteristic / provider.
#[derive(Clone)]
struct HCtx {
    shared: Weak<PeriShared>,
    epoch: u64,
    char_uuid: String,
    service_uuid: String,
    rt: tokio::runtime::Handle,
}

impl HCtx {
    fn draft(&self, dir: LogDir, op: LogOp, client: &Option<String>) -> LogDraft {
        let d = LogDraft::peripheral(dir, op)
            .service(self.service_uuid.clone())
            .char_uuid(self.char_uuid.clone());
        match client {
            Some(a) => d.address_str(a.clone()),
            None => d,
        }
    }
}

async fn handle_read(h: &HCtx, args: &GattReadRequestedEventArgs) -> CoreResult<()> {
    let req = wait(args.GetRequestAsync()?).await?;
    let client = session_client(args.Session());
    let Some(shared) = h.shared.upgrade() else {
        req.RespondWithProtocolError(ATT_UNLIKELY)?;
        return Ok(());
    };
    let offset = req.Offset().unwrap_or(0);
    let value = shared
        .with_session(Some(h.epoch), |s| s.values.get(&h.char_uuid).cloned())
        .flatten();
    let mut d = h.draft(LogDir::Rx, LogOp::ReadRequest, &client);
    if offset > 0 {
        d = d.message(format!("offset {offset}"));
    }
    match value.as_deref().map(|v| read_slice(v, offset)) {
        Some(Ok(slice)) => {
            req.RespondWithValue(&vec_to_buffer(slice)?)?;
            shared.ctx.log.log(d.value_bytes(slice));
        }
        Some(Err(att)) => {
            req.RespondWithProtocolError(att)?;
            let e = CoreError::gatt(
                format!("read at offset {offset}: {}", att_error_name(att)),
                Some(att),
            );
            shared.ctx.log.log(d.failed(&e));
        }
        // Session stopped/replaced meanwhile.
        None => req.RespondWithProtocolError(ATT_UNLIKELY)?,
    }
    Ok(())
}

async fn handle_write(h: &HCtx, args: &GattWriteRequestedEventArgs) -> CoreResult<()> {
    let req = wait(args.GetRequestAsync()?).await?;
    let data = buffer_to_vec(&req.Value()?)?;
    let offset = req.Offset().unwrap_or(0);
    let with_rsp = req
        .Option()
        .is_ok_and(|o| o == GattWriteOption::WriteWithResponse);
    let client = session_client(args.Session());
    let reject = |att: u8| -> CoreResult<()> {
        if with_rsp {
            req.RespondWithProtocolError(att)?;
        }
        Ok(())
    };
    let Some(shared) = h.shared.upgrade() else {
        return reject(ATT_UNLIKELY);
    };
    let outcome = shared.with_session(Some(h.epoch), |s| {
        let r = {
            let stored = s.values.entry(h.char_uuid.clone()).or_default();
            apply_write(stored, offset, &data)
        };
        r.map(|()| (s.state(), s.responders.clone()))
    });
    let msg = write_request_message(with_rsp, offset);
    let d = h
        .draft(LogDir::Rx, LogOp::WriteRequest, &client)
        .value_bytes(&data)
        .message(msg);
    match outcome {
        Some(Ok((state, responders))) => {
            if with_rsp {
                req.Respond()?;
            }
            shared.ctx.log.log(d);
            shared.emit_state(state);
            for t in triggered(responders.as_slice(), &h.char_uuid, &data) {
                let shared = shared.clone();
                let epoch = h.epoch;
                h.rt.spawn(async move {
                    if t.delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(t.delay_ms)).await;
                    }
                    // Logged (and failures reported) by `notify` itself.
                    let _ = notify(
                        &shared,
                        Some(epoch),
                        &t.notify_char,
                        &t.value,
                        Some("responder"),
                    )
                    .await;
                });
            }
        }
        Some(Err(att)) => {
            reject(att)?;
            let e = CoreError::gatt(
                format!("write rejected: {}", att_error_name(att)),
                Some(att),
            );
            shared.ctx.log.log(d.failed(&e));
        }
        None => reject(ATT_UNLIKELY)?,
    }
    Ok(())
}

fn update_subscribers(h: &HCtx, ch: &GattLocalCharacteristic) {
    let clients: Vec<String> = match ch.SubscribedClients() {
        Ok(v) => v
            .into_iter()
            .filter_map(|c| session_client(c.Session()))
            .collect(),
        Err(e) => {
            tracing::debug!(error = %e, "SubscribedClients failed");
            return;
        }
    };
    let Some(shared) = h.shared.upgrade() else {
        return;
    };
    let state = shared.with_session(Some(h.epoch), |s| {
        s.subscribers.insert(h.char_uuid.clone(), clients.clone());
        s.state()
    });
    let Some(state) = state else { return };
    let msg = subscribers_message(&clients);
    shared.ctx.log.log(
        h.draft(LogDir::Info, LogOp::Subscribers, &None)
            .message(msg),
    );
    shared.emit_state(state);
}

fn register_char_handlers(
    ch: &GattLocalCharacteristic,
    props: u32,
    h: &HCtx,
    tokens: &mut Vec<EventToken>,
) -> CoreResult<()> {
    if props & PROP_READ != 0 {
        let hc = h.clone();
        let tok = ch.ReadRequested(&TypedEventHandler::<
            GattLocalCharacteristic,
            GattReadRequestedEventArgs,
        >::new(move |_, args| {
            let Some(args) = args.cloned() else {
                return Ok(());
            };
            let deferral = args.GetDeferral()?;
            let h = hc.clone();
            hc.rt.spawn(async move {
                if let Err(e) = handle_read(&h, &args).await {
                    tracing::debug!(char = %h.char_uuid, error = %e, "read request failed");
                }
                let _ = deferral.Complete();
            });
            Ok(())
        }))?;
        let c = ch.clone();
        tokens.push(EventToken::new("ReadRequested", move || {
            c.RemoveReadRequested(tok)
        }));
    }
    if props & (PROP_WRITE | PROP_WRITE_NO_RSP) != 0 {
        let hc = h.clone();
        let tok = ch.WriteRequested(&TypedEventHandler::<
            GattLocalCharacteristic,
            GattWriteRequestedEventArgs,
        >::new(move |_, args| {
            let Some(args) = args.cloned() else {
                return Ok(());
            };
            let deferral = args.GetDeferral()?;
            let h = hc.clone();
            hc.rt.spawn(async move {
                if let Err(e) = handle_write(&h, &args).await {
                    tracing::debug!(char = %h.char_uuid, error = %e, "write request failed");
                }
                let _ = deferral.Complete();
            });
            Ok(())
        }))?;
        let c = ch.clone();
        tokens.push(EventToken::new("WriteRequested", move || {
            c.RemoveWriteRequested(tok)
        }));
    }
    if props & (PROP_NOTIFY | PROP_INDICATE) != 0 {
        let hc = h.clone();
        let tok = ch.SubscribedClientsChanged(&TypedEventHandler::<
            GattLocalCharacteristic,
            IInspectable,
        >::new(move |sender, _| {
            if let Some(ch) = sender.cloned() {
                let h = hc.clone();
                hc.rt.spawn(async move { update_subscribers(&h, &ch) });
            }
            Ok(())
        }))?;
        let c = ch.clone();
        tokens.push(EventToken::new("SubscribedClientsChanged", move || {
            c.RemoveSubscribedClientsChanged(tok)
        }));
    }
    Ok(())
}

fn register_adv_status(
    provider: &GattServiceProvider,
    idx: usize,
    h: &HCtx,
) -> CoreResult<EventToken> {
    let hc = h.clone();
    let tok = provider.AdvertisementStatusChanged(&TypedEventHandler::<
        GattServiceProvider,
        GattServiceProviderAdvertisementStatusChangedEventArgs,
    >::new(move |_, args| {
        let Some(args) = args.as_ref() else {
            return Ok(());
        };
        let status = args.Status().map(|s| s.0).unwrap_or(0);
        let err = args.Error().map(|e| e.0).unwrap_or(0);
        let Some(shared) = hc.shared.upgrade() else {
            return Ok(());
        };
        let announce = shared.with_session(Some(hc.epoch), |s| {
            if let Some(p) = s.providers.get_mut(idx) {
                p.status = status;
                p.error = (err != 0).then_some(err);
            }
            tracing::debug!(
                elapsed_ms = s.adv_starting.map(|t0| t0.elapsed().as_millis() as u64),
                service = %hc.service_uuid,
                status,
                name = adv_status_name(status),
                error = err,
                "AdvertisementStatusChanged"
            );
            // While starting, `start_session` judges every status (`adv_settle`) and emits the
            // final state once (or only returns the error), so nothing is announced here.
            // Emitting under the lock keeps the order with that final state.
            if s.adv_starting.is_some() {
                return false;
            }
            shared.emit_state(s.state());
            true
        });
        if announce == Some(true) {
            let what = format!(
                "service {}: advertising {}",
                hc.service_uuid,
                adv_status_name(status)
            );
            let d = LogDraft::peripheral(LogDir::Info, LogOp::AdvStart)
                .service(hc.service_uuid.clone());
            shared.ctx.log.log(match bluetooth_error(err, &what) {
                Some(e) => d.failed(&e),
                None => d.message(what),
            });
        }
        Ok(())
    }))?;
    let p = provider.clone();
    Ok(EventToken::new("AdvertisementStatusChanged", move || {
        p.RemoveAdvertisementStatusChanged(tok)
    }))
}

// ───────────────────────────── operations ─────────────────────────────

/// Update the value and notify subscribers; logs `peripheral/tx/notifySent`. `epoch` pins the
/// session (responders); `origin` prefixes the log message.
async fn notify(
    shared: &Arc<PeriShared>,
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
    let prep = shared
        .with_session(epoch, |s| {
            let ch = s.char(uuid).cloned().ok_or_else(|| {
                CoreError::not_found(format!(
                    "characteristic {uuid} is not in the running profile"
                ))
            })?;
            if ch.props & (PROP_NOTIFY | PROP_INDICATE) == 0 {
                return Err(CoreError::invalid_argument(format!(
                    "characteristic {uuid} has neither notify nor indicate"
                )));
            }
            s.values.insert(uuid.to_owned(), value.to_vec());
            Ok((ch, s.state()))
        })
        .unwrap_or_else(|| Err(CoreError::invalid_argument("peripheral not running")));
    let (ch, state) = match prep {
        Ok(x) => x,
        Err(e) => {
            let d = base.failed(&e);
            let m = format!("{prefix}{}", d.message.clone().unwrap_or_default());
            shared.ctx.log.log(d.message(m));
            return Err(e);
        }
    };
    shared.emit_state(state);

    let r = timed(NOTIFY_TIMEOUT, "notify", async {
        // `IBuffer` is not `Send`: keep it out of the await.
        let op = {
            let buf = vec_to_buffer(value)?;
            ch.ch.NotifyValueAsync(&buf)?
        };
        let results: Vec<GattClientNotificationResult> = wait(op).await?.into_iter().collect();
        let mut sent = 0u32;
        let mut failures = Vec::new();
        for r in results {
            let status = r.Status().map(|s| s.0).unwrap_or(-1);
            if status == 0 {
                sent += 1;
            } else {
                let client = r
                    .SubscribedClient()
                    .ok()
                    .and_then(|c| session_client(c.Session()))
                    .unwrap_or_else(|| "unknown client".to_owned());
                let why = gatt_status(status, opt_u8(r.ProtocolError()), &client)
                    .err()
                    .map(|e| e.message)
                    .unwrap_or(client);
                failures.push(why);
            }
        }
        Ok((sent, failures))
    })
    .await;

    let d = base.service(ch.service_uuid.clone()).duration(t0.elapsed());
    match r {
        Ok((sent, failures)) => {
            let msg = notify_sent_message(&prefix, sent, &failures);
            if sent == 0 && !failures.is_empty() {
                let e = CoreError::gatt(msg, None);
                shared.ctx.log.log(d.failed(&e).message(e.message.clone()));
                return Err(e);
            }
            shared.ctx.log.log(d.message(msg));
            Ok(sent)
        }
        Err(e) => {
            shared.ctx.log.log(d.failed(&e));
            Err(e)
        }
    }
}

/// Create providers + characteristics + handlers for `profile` into `session`.
async fn build_providers(
    shared: &Arc<PeriShared>,
    profile: &PeripheralProfile,
    rt: &tokio::runtime::Handle,
    session: &mut PeriSession,
) -> CoreResult<()> {
    for svc in &profile.services {
        let res = wait(GattServiceProvider::CreateAsync(uuid::guid_from_str(
            &svc.uuid,
        )?)?)
        .await
        .map_err(|e| CoreError::from(e).context(format!("creating service {}", svc.uuid)))?;
        check_bluetooth_error(res.Error(), &format!("creating service {}", svc.uuid))?;
        let provider = res.ServiceProvider()?;
        let local = provider.Service()?;
        let idx = session.providers.len();
        let base = HCtx {
            shared: Arc::downgrade(shared),
            epoch: session.epoch,
            char_uuid: String::new(),
            service_uuid: svc.uuid.clone(),
            rt: rt.clone(),
        };
        session
            .tokens
            .push(register_adv_status(&provider, idx, &base)?);
        session.providers.push(ProviderSlot {
            service_uuid: svc.uuid.clone(),
            provider,
            status: 0,
            error: None,
        });

        for c in &svc.characteristics {
            let what = format!("creating characteristic {}", c.uuid);
            let props = peripheral_property_bits(&c.properties);
            let params = GattLocalCharacteristicParameters::new()?;
            params.SetCharacteristicProperties(GattCharacteristicProperties(props))?;
            params.SetReadProtectionLevel(GattProtectionLevel::Plain)?;
            params.SetWriteProtectionLevel(GattProtectionLevel::Plain)?;
            if let Some(d) = c
                .user_description
                .as_deref()
                .filter(|d| !d.trim().is_empty())
            {
                params.SetUserDescription(&HSTRING::from(d))?;
            }
            let cres =
                wait(local.CreateCharacteristicAsync(uuid::guid_from_str(&c.uuid)?, &params)?)
                    .await
                    .map_err(|e| CoreError::from(e).context(what.clone()))?;
            check_bluetooth_error(cres.Error(), &what)?;
            let ch = cres.Characteristic()?;
            let h = HCtx {
                char_uuid: c.uuid.clone(),
                ..base.clone()
            };
            register_char_handlers(&ch, props, &h, &mut session.tokens)?;
            let initial = hex::decode(&c.initial_value)?;
            session.values.entry(c.uuid.clone()).or_insert(initial);
            session.chars.push(LocalChar {
                uuid: c.uuid.clone(),
                service_uuid: svc.uuid.clone(),
                ch,
                props,
            });
        }
    }
    Ok(())
}

/// Validate, build, publish the session, start advertising and wait for it to settle.
/// Emits the final state itself (under the session lock).
async fn start_session(
    shared: &Arc<PeriShared>,
    profile: &PeripheralProfile,
) -> CoreResult<PeripheralState> {
    if profile.services.is_empty() {
        return Err(CoreError::invalid_argument("profile has no services"));
    }
    let responders = Arc::new(compile_responders(profile)?);
    let adapter = require_adapter().await?;
    if !adapter.IsPeripheralRoleSupported().unwrap_or(false) {
        return Err(CoreError::unsupported(
            "this Bluetooth adapter does not support the peripheral role (GATT server)",
        ));
    }
    require_radio_on(&adapter).await?;

    let rt = tokio::runtime::Handle::current();
    let epoch = shared.next_epoch.fetch_add(1, Ordering::Relaxed);
    let mut session = PeriSession {
        epoch,
        profile_id: profile.id.clone(),
        providers: Vec::new(),
        chars: Vec::new(),
        values: BTreeMap::new(),
        subscribers: BTreeMap::new(),
        responders,
        tokens: Vec::new(),
        adv_starting: None,
    };
    if let Err(e) = build_providers(shared, profile, &rt, &mut session).await {
        teardown(session);
        return Err(e);
    }
    let providers: Vec<GattServiceProvider> = session
        .providers
        .iter()
        .map(|p| p.provider.clone())
        .collect();
    // Publish before advertising so the first requests already find the session.
    let t0 = Instant::now();
    session.adv_starting = Some(t0);
    *shared.inner.lock() = Some(session);

    let fail = |e: CoreError| {
        if let Some(s) = shared.inner.lock().take() {
            teardown(s);
        }
        Err(e)
    };
    let params = match GattServiceProviderAdvertisingParameters::new().and_then(|p| {
        p.SetIsConnectable(profile.connectable)?;
        p.SetIsDiscoverable(profile.discoverable)?;
        Ok(p)
    }) {
        Ok(p) => p,
        Err(e) => return fail(e.into()),
    };
    for p in &providers {
        if let Err(e) = p.StartAdvertisingWithParameters(&params) {
            return fail(CoreError::from(e).context("starting advertising"));
        }
    }

    // Statuses usually move created → (aborted →) started within ~120 ms; refresh them from
    // the providers (the change events may race with publishing the session) and judge them
    // with the errors the change events reported.
    let deadline = Instant::now() + ADV_SETTLE;
    let mut seen: Vec<Option<(i32, Option<i32>)>> = vec![None; providers.len()];
    loop {
        let polled: Vec<i32> = providers
            .iter()
            .map(|p| p.AdvertisementStatus().map(|s| s.0).unwrap_or(0))
            .collect();
        let deadline_passed = Instant::now() >= deadline;
        let verdict = shared.with_session(Some(epoch), |s| {
            for ((slot, st), last) in s.providers.iter_mut().zip(&polled).zip(&mut seen) {
                slot.status = *st;
                let now = (slot.status, slot.error);
                if *last != Some(now) {
                    *last = Some(now);
                    tracing::debug!(
                        elapsed_ms = t0.elapsed().as_millis() as u64,
                        service = %slot.service_uuid,
                        status = now.0,
                        name = adv_status_name(now.0),
                        error = ?now.1,
                        "advertising status while starting"
                    );
                }
            }
            let statuses: Vec<(i32, Option<i32>)> =
                s.providers.iter().map(|p| (p.status, p.error)).collect();
            match adv_settle(&statuses, deadline_passed) {
                AdvSettle::Wait => None,
                AdvSettle::Ready => {
                    // Same lock as the status-change handler: no event slips in between
                    // leaving the starting phase and emitting the final state.
                    s.adv_starting = None;
                    let state = s.state();
                    shared.emit_state(state.clone());
                    Some(Ok(state))
                }
                AdvSettle::Failed(i) => {
                    let p = &s.providers[i];
                    Some(Err((p.service_uuid.clone(), p.error)))
                }
            }
        });
        match verdict {
            None => return Err(CoreError::cancelled("peripheral stopped while starting")),
            Some(None) => tokio::time::sleep(Duration::from_millis(50)).await,
            Some(Some(Ok(state))) => return Ok(state),
            Some(Some(Err((svc, err)))) => {
                let what = format!("advertising aborted for service {svc}");
                return fail(bluetooth_error(err.unwrap_or(0), &what).unwrap_or_else(|| {
                    CoreError::internal(format!(
                        "{what} (still aborted after {} ms)",
                        ADV_SETTLE.as_millis()
                    ))
                }));
            }
        }
    }
}

impl WinBackend {
    pub(crate) async fn peripheral_start_impl(&self, profile: PeripheralProfile) -> CoreResult<()> {
        let _op = self.peripheral.op.lock().await;
        let shared = self.peripheral.shared.clone();
        self.ctx.log.log(
            LogDraft::peripheral(LogDir::Tx, LogOp::AdvStart)
                .message(format!("GATT server, profile \"{}\"", profile.name)),
        );
        let t0 = Instant::now();
        let r = if shared.inner.lock().is_some() {
            Err(CoreError::busy(
                "peripheral already running (stop it first)",
            ))
        } else {
            start_session(&shared, &profile).await
        };
        let done = LogDraft::peripheral(LogDir::Info, LogOp::AdvStart).duration(t0.elapsed());
        match r {
            Ok(state) => {
                self.ctx
                    .log
                    .log(done.message(state.advertising_status.clone()));
                Ok(())
            }
            Err(e) => {
                self.ctx.log.log(done.failed(&e));
                Err(e)
            }
        }
    }

    pub(crate) async fn peripheral_stop_impl(&self) -> CoreResult<()> {
        let _op = self.peripheral.op.lock().await;
        let shared = &self.peripheral.shared;
        let Some(session) = shared.inner.lock().take() else {
            return Ok(());
        };
        let t0 = Instant::now();
        teardown(session);
        self.ctx.log.log(
            LogDraft::peripheral(LogDir::Tx, LogOp::AdvStop)
                .message("GATT server stopped")
                .duration(t0.elapsed()),
        );
        shared.emit_state(PeripheralState::stopped());
        Ok(())
    }

    pub(crate) async fn peripheral_state_impl(&self) -> CoreResult<PeripheralState> {
        Ok(self
            .peripheral
            .shared
            .with_session(None, |s| s.state())
            .unwrap_or_else(PeripheralState::stopped))
    }

    pub(crate) async fn peripheral_set_value_impl(
        &self,
        char_uuid: &str,
        value: &[u8],
    ) -> CoreResult<()> {
        let shared = &self.peripheral.shared;
        let state = shared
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
        shared.emit_state(state);
        Ok(())
    }

    pub(crate) async fn peripheral_notify_impl(
        &self,
        char_uuid: &str,
        value: &[u8],
    ) -> CoreResult<u32> {
        notify(&self.peripheral.shared, None, char_uuid, value, None).await
    }
}
