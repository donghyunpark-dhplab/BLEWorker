//! Adapter info + radio state monitoring.
//!
//! `BluetoothAdapter::GetDefaultAsync()` (null → `available:false`), role/feature flags,
//! `BluetoothAddress`, name via `DeviceInformation::CreateFromIdAsync(adapter.DeviceId())`,
//! radio via `GetRadioAsync()`.
//!
//! A background monitor emits `adapter:state` whenever the snapshot changes. Triggers:
//! `Radio.StateChanged` (radio toggled) and a `DeviceWatcher` over adapter devices
//! (adapter plugged in / removed). Handlers only send a wake-up on a channel; the monitor
//! task re-queries, debounces and emits.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use windows::Devices::Bluetooth::BluetoothAdapter;
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DeviceWatcher,
};
use windows::Devices::Radios::{Radio, RadioState};
use windows::Foundation::{IPropertyValue, TypedEventHandler};
use windows::core::{HSTRING, IInspectable, Interface};
use windows_collections::IIterable;

use crate::addr;
use crate::backend::BackendContext;
use crate::error::{CoreError, CoreResult};
use crate::events::{CoreEvent, EventSink};
use crate::types::{AdapterInfo, BackendKind};

use super::WinBackend;
use super::util::{EventToken, is_null_result, non_empty, timed, wait};

/// Upper bound for each adapter query step (they normally take a few ms).
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
/// Coalescing window for bursts of radio/adapter events.
const DEBOUNCE: Duration = Duration::from_millis(200);

/// Adapter-area state: the monitor task and its WinRT registrations.
pub(crate) struct AdapterArea {
    events: Arc<dyn EventSink>,
    monitor: Mutex<Option<Monitor>>,
}

struct Monitor {
    task: JoinHandle<()>,
    regs: Arc<Mutex<MonitorRegs>>,
}

#[derive(Default)]
struct MonitorRegs {
    /// Adapter `DeviceWatcher` handlers + its `Stop()`.
    watcher: Vec<EventToken>,
    /// `Radio.StateChanged` of the current default adapter, keyed by adapter device id.
    radio: Option<(String, EventToken)>,
}

impl AdapterArea {
    pub(crate) fn new(ctx: &BackendContext) -> Self {
        let area = Self {
            events: ctx.events.clone(),
            monitor: Mutex::new(None),
        };
        area.ensure_monitor();
        area
    }

    /// Start the monitor if it is not running (needs a tokio runtime context; if `new` ran
    /// outside one, the first `adapter_info` call starts it).
    fn ensure_monitor(&self) {
        let mut m = self.monitor.lock();
        if m.is_some() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            tracing::debug!("adapter monitor deferred: no tokio runtime yet");
            return;
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let regs = Arc::new(Mutex::new(MonitorRegs::default()));
        let task = rt.spawn(monitor_loop(self.events.clone(), tx, rx, regs.clone()));
        *m = Some(Monitor { task, regs });
    }
}

impl Drop for AdapterArea {
    fn drop(&mut self) {
        if let Some(m) = self.monitor.lock().take() {
            m.task.abort();
            let mut regs = m.regs.lock();
            regs.radio = None;
            regs.watcher.clear();
        }
    }
}

/// What one adapter query found.
struct Snapshot {
    info: AdapterInfo,
    adapter_id: Option<String>,
    radio: Option<Radio>,
}

impl Snapshot {
    fn unavailable() -> Self {
        Self {
            info: AdapterInfo::unavailable_for(BackendKind::Winrt),
            adapter_id: None,
            radio: None,
        }
    }
}

/// Default adapter; `Ok(None)` when there is none (null result).
pub(crate) async fn default_adapter() -> CoreResult<Option<BluetoothAdapter>> {
    let op = BluetoothAdapter::GetDefaultAsync()?;
    let r = timed(QUERY_TIMEOUT, "adapter query", async { Ok(wait(op).await) }).await?;
    match r {
        Ok(a) => Ok(Some(a)),
        Err(e) if is_null_result(&e) => Ok(None),
        Err(e) => Err(CoreError::from(e).context("adapter query")),
    }
}

/// Default adapter or `adapterUnavailable`.
pub(crate) async fn require_adapter() -> CoreResult<BluetoothAdapter> {
    default_adapter()
        .await?
        .ok_or_else(|| CoreError::adapter_unavailable("no Bluetooth adapter found"))
}

async fn radio_of(adapter: &BluetoothAdapter) -> Option<Radio> {
    let op = adapter.GetRadioAsync().ok()?;
    timed(QUERY_TIMEOUT, "radio query", async {
        Ok(wait(op).await.ok())
    })
    .await
    .ok()
    .flatten()
}

/// `radioOff` if the adapter's radio is known to be off/disabled. An unknown radio state is
/// not treated as off (the subsequent operation reports the real failure).
pub(crate) async fn require_radio_on(adapter: &BluetoothAdapter) -> CoreResult<()> {
    match radio_of(adapter).await.map(|r| r.State()) {
        Some(Ok(s)) if s == RadioState::Off || s == RadioState::Disabled => Err(
            CoreError::radio_off("Bluetooth radio is off (turn Bluetooth on in Windows settings)"),
        ),
        _ => Ok(()),
    }
}

/// Friendly name of the adapter's device node (e.g. "<vendor> Bluetooth Adapter"). The
/// adapter id is a device *interface* whose own name is driver-defined (often
/// "<computer name> - <label>"), so we look up the parent device through its instance id.
async fn device_node_name(interface: &DeviceInformation) -> CoreResult<Option<String>> {
    let instance_id = {
        let v = interface
            .Properties()?
            .Lookup(&HSTRING::from("System.Devices.DeviceInstanceId"))?;
        v.cast::<IPropertyValue>()?.GetString()?
    };
    let op = DeviceInformation::CreateFromIdAsyncWithKindAndAdditionalProperties(
        &instance_id,
        None::<&IIterable<HSTRING>>,
        DeviceInformationKind::Device,
    )?;
    let dev = timed(QUERY_TIMEOUT, "adapter device", async {
        Ok(wait(op).await?)
    })
    .await?;
    Ok(non_empty(dev.Name()))
}

async fn adapter_name(adapter: &BluetoothAdapter, radio: Option<&Radio>) -> Option<String> {
    let interface = async {
        let id = adapter.DeviceId()?;
        let op = DeviceInformation::CreateFromIdAsync(&id)?;
        timed(QUERY_TIMEOUT, "adapter name", async { Ok(wait(op).await?) }).await
    }
    .await
    .ok();
    if let Some(i) = &interface
        && let Ok(Some(n)) = device_node_name(i).await
    {
        return Some(n);
    }
    interface
        .and_then(|i| non_empty(i.Name()))
        .or_else(|| radio.and_then(|r| non_empty(r.Name())))
}

async fn query() -> CoreResult<Snapshot> {
    let Some(adapter) = default_adapter().await? else {
        return Ok(Snapshot::unavailable());
    };
    let radio = radio_of(&adapter).await;
    // Unknown radio state (no Radio object) counts as on; see `require_radio_on`.
    let radio_on = match radio.as_ref().map(Radio::State) {
        Some(Ok(s)) => s == RadioState::On,
        _ => true,
    };
    let name = adapter_name(&adapter, radio.as_ref()).await;
    let info = AdapterInfo {
        available: adapter.IsLowEnergySupported().unwrap_or(true),
        radio_on,
        address: adapter.BluetoothAddress().ok().map(addr::format_u64),
        name,
        central_supported: adapter.IsCentralRoleSupported().unwrap_or(false),
        peripheral_supported: adapter.IsPeripheralRoleSupported().unwrap_or(false),
        extended_advertising_supported: adapter.IsExtendedAdvertisingSupported().unwrap_or(false),
        backend: BackendKind::Winrt,
        // No WinRT API reports the Bluetooth stack version.
        backend_version: None,
        passive_scan_supported: BackendKind::Winrt.passive_scan_supported(),
        raw_advertising_supported: BackendKind::Winrt.raw_advertising_supported(),
    };
    Ok(Snapshot {
        info,
        adapter_id: non_empty(adapter.DeviceId()),
        radio,
    })
}

fn register_radio(
    radio: &Radio,
    tx: mpsc::UnboundedSender<()>,
) -> windows::core::Result<EventToken> {
    let handler = TypedEventHandler::<Radio, IInspectable>::new(move |_, _| {
        let _ = tx.send(());
        Ok(())
    });
    let token = radio.StateChanged(&handler)?;
    let r = radio.clone();
    Ok(EventToken::new("Radio.StateChanged", move || {
        r.RemoveStateChanged(token)
    }))
}

/// Watch adapter devices appearing/disappearing (USB dongles, driver restarts).
fn start_adapter_watcher(tx: mpsc::UnboundedSender<()>) -> CoreResult<Vec<EventToken>> {
    let selector = BluetoothAdapter::GetDeviceSelector()?;
    let watcher = DeviceInformation::CreateWatcherAqsFilter(&selector)?;
    let mut tokens = Vec::new();

    let t = tx.clone();
    let added = watcher.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(
        move |_, _| {
            let _ = t.send(());
            Ok(())
        },
    ))?;
    let w = watcher.clone();
    tokens.push(EventToken::new("DeviceWatcher.Added", move || {
        w.RemoveAdded(added)
    }));

    let t = tx.clone();
    let removed = watcher.Removed(
        &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, _| {
            let _ = t.send(());
            Ok(())
        }),
    )?;
    let w = watcher.clone();
    tokens.push(EventToken::new("DeviceWatcher.Removed", move || {
        w.RemoveRemoved(removed)
    }));

    // Required for Added/Removed to be raised at all; also covers enable/disable.
    let updated = watcher.Updated(
        &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, _| {
            let _ = tx.send(());
            Ok(())
        }),
    )?;
    let w = watcher.clone();
    tokens.push(EventToken::new("DeviceWatcher.Updated", move || {
        w.RemoveUpdated(updated)
    }));

    watcher.Start()?;
    // Vec elements drop front to back: `Stop()` first, then the handler removals.
    let w = watcher.clone();
    tokens.insert(0, EventToken::new("DeviceWatcher.Stop", move || w.Stop()));
    Ok(tokens)
}

async fn monitor_loop(
    events: Arc<dyn EventSink>,
    tx: mpsc::UnboundedSender<()>,
    mut rx: mpsc::UnboundedReceiver<()>,
    regs: Arc<Mutex<MonitorRegs>>,
) {
    match start_adapter_watcher(tx.clone()) {
        Ok(tokens) => regs.lock().watcher = tokens,
        Err(e) => {
            tracing::warn!(error = %e, "adapter watcher unavailable; only radio changes are tracked")
        }
    }
    let mut last: Option<AdapterInfo> = None;
    loop {
        let snap = match query().await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "adapter query failed");
                Snapshot::unavailable()
            }
        };
        {
            let mut r = regs.lock();
            let same =
                matches!((&r.radio, &snap.adapter_id), (Some((id, _)), Some(cur)) if id == cur);
            if !same {
                r.radio = None;
                if let (Some(id), Some(radio)) = (&snap.adapter_id, &snap.radio) {
                    match register_radio(radio, tx.clone()) {
                        Ok(tok) => r.radio = Some((id.clone(), tok)),
                        Err(e) => {
                            tracing::warn!(error = %e, "Radio.StateChanged registration failed")
                        }
                    }
                }
            }
        }
        if let Some(prev) = &last
            && *prev != snap.info
        {
            events.emit(CoreEvent::AdapterState(snap.info.clone()));
        }
        last = Some(snap.info);

        if rx.recv().await.is_none() {
            break;
        }
        tokio::time::sleep(DEBOUNCE).await;
        while rx.try_recv().is_ok() {}
    }
}

impl WinBackend {
    pub(crate) async fn adapter_info_impl(&self) -> CoreResult<AdapterInfo> {
        self.adapter.ensure_monitor();
        query().await.map(|s| s.info)
    }
}
