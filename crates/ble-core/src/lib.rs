//! BLEWorker core library (UI-independent).
//!
//! [`BleCore`] is the facade the app (`crates/app-egui`) uses: its public async methods are 1:1
//! with the commands of the contract (see [`types`]; same snake_case names, args in contract
//! order) and return `Result<T, CoreError>` where `CoreError` serializes to `IpcError`.
//!
//! Module groups: `win/*` is the Windows backend; `logbook`, `export`, `parser`, `pattern`,
//! `store`, `macros` are platform-independent logic. Shared contract modules: `types`, `error`,
//! `events`, `packet_log`, `backend`, `hex`, `uuid`, `addr`, this file.

pub mod addr;
pub mod backend;
pub mod error;
pub mod events;
pub mod export;
pub mod hex;
pub mod logbook;
pub mod macros;
pub mod packet_log;
pub mod parser;
pub mod pattern;
// Shared by the peripheral backends (win, sim, linux).
#[cfg_attr(not(any(windows, feature = "sim")), allow(dead_code))]
pub(crate) mod peripheral_logic;
pub mod store;
pub mod types;
pub mod uuid;

#[cfg(windows)]
pub mod win;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(feature = "sim")]
pub mod sim;

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use addr::BtAddr;
pub use backend::{BackendContext, BleBackend, Notification, NotificationHub, NullBackend};
pub use error::{CoreError, CoreResult};
pub use events::{CoreEvent, EventSink};
pub use logbook::Logbook;
pub use macros::{BackendOps, CentralOps, MacroEngine};
pub use packet_log::{LogDraft, PacketLog, now_ms};
pub use store::Store;

use types::*;

/// Largest file `fs_read_text` accepts (import files are small JSON documents).
pub const FS_READ_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The facade. Create once per app with [`BleCore::new`].
pub struct BleCore {
    data_dir: PathBuf,
    events: Arc<dyn EventSink>,
    logbook: Arc<Logbook>,
    store: Arc<Store>,
    backend: Arc<dyn BleBackend>,
    macros: MacroEngine,
}

/// The platform backend for this build target.
fn default_backend(ctx: BackendContext) -> Arc<dyn BleBackend> {
    #[cfg(windows)]
    {
        Arc::new(win::WinBackend::new(ctx))
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux::LinuxBackend::new(ctx))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Arc::new(NullBackend::new(ctx))
    }
}

impl BleCore {
    /// Build the core with the platform backend. Must be called inside a tokio runtime
    /// context (the logbook and backend spawn background tasks). Never fails: store problems
    /// are logged and fall back to defaults.
    pub fn new(data_dir: PathBuf, sink: Arc<dyn EventSink>) -> Arc<Self> {
        Self::with_backend(data_dir, sink, default_backend)
    }

    /// Like [`BleCore::new`] with a custom backend (fakes for integration tests, other OSes).
    pub fn with_backend<F>(
        data_dir: PathBuf,
        sink: Arc<dyn EventSink>,
        make_backend: F,
    ) -> Arc<Self>
    where
        F: FnOnce(BackendContext) -> Arc<dyn BleBackend>,
    {
        let logbook = Logbook::new(sink.clone(), logbook::DEFAULT_CAPACITY);
        let store = Arc::new(Store::open(data_dir.clone()));
        logbook.set_definitions(Arc::new(store.definitions()));
        let packet_log: Arc<dyn PacketLog> = logbook.clone();
        let backend = make_backend(BackendContext {
            events: sink.clone(),
            log: packet_log.clone(),
        });
        let ops: Arc<dyn CentralOps> = Arc::new(BackendOps(backend.clone()));
        let macros = MacroEngine::new(ops, sink.clone(), packet_log);
        tracing::info!(backend = backend.name(), data_dir = %data_dir.display(), "ble-core ready");
        Arc::new(Self {
            data_dir,
            events: sink,
            logbook,
            store,
            backend,
            macros,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }
    pub fn backend(&self) -> &Arc<dyn BleBackend> {
        &self.backend
    }
    pub fn logbook(&self) -> &Arc<Logbook> {
        &self.logbook
    }
    pub fn store(&self) -> &Store {
        &self.store
    }
    pub fn events(&self) -> &Arc<dyn EventSink> {
        &self.events
    }

    /// Run a mutating store operation (blocking file I/O) on the blocking pool.
    async fn store_blocking<T, F>(&self, f: F) -> CoreResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> CoreResult<T> + Send + 'static,
    {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || f(&store)).await?
    }

    /// Best-effort cleanup on app exit (stop macros, radio activity; flush logs).
    pub async fn shutdown(&self) {
        self.macros.stop_all().await;
        self.backend.shutdown().await;
        self.logbook.flush();
    }

    // ───────────────────────────── adapter ─────────────────────────────

    pub async fn adapter_info(&self) -> CoreResult<AdapterInfo> {
        self.backend.adapter_info().await
    }

    // ───────────────────────────── scan ─────────────────────────────

    pub async fn scan_start(&self, options: ScanOptions) -> CoreResult<()> {
        self.backend.scan_start(options).await
    }

    pub async fn scan_stop(&self) -> CoreResult<()> {
        self.backend.scan_stop().await
    }

    pub async fn scan_is_running(&self) -> CoreResult<bool> {
        self.backend.scan_is_running().await
    }

    // ───────────────────────────── central ─────────────────────────────

    pub async fn central_connect(
        &self,
        address: Address,
        options: Option<ConnectOptions>,
    ) -> CoreResult<ConnectionInfo> {
        let a = BtAddr::parse(&address)?;
        self.backend
            .central_connect(a, options.unwrap_or_default())
            .await
    }

    pub async fn central_disconnect(&self, address: Address) -> CoreResult<()> {
        self.backend
            .central_disconnect(BtAddr::parse(&address)?)
            .await
    }

    pub async fn central_connections(&self) -> CoreResult<Vec<ConnectionInfo>> {
        self.backend.central_connections().await
    }

    pub async fn central_discover(
        &self,
        address: Address,
        cached: bool,
    ) -> CoreResult<Vec<GattService>> {
        self.backend
            .central_discover(BtAddr::parse(&address)?, cached)
            .await
    }

    pub async fn central_read(&self, address: Address, handle: u16) -> CoreResult<Hex> {
        let v = self
            .backend
            .central_read(BtAddr::parse(&address)?, handle)
            .await?;
        Ok(hex::encode(&v))
    }

    pub async fn central_write(
        &self,
        address: Address,
        handle: u16,
        value: Hex,
        with_response: bool,
    ) -> CoreResult<()> {
        let a = BtAddr::parse(&address)?;
        let bytes = hex::decode(&value)?;
        self.backend
            .central_write(a, handle, &bytes, with_response)
            .await
    }

    pub async fn central_subscribe(
        &self,
        address: Address,
        handle: u16,
        mode: SubscribeMode,
    ) -> CoreResult<()> {
        self.backend
            .central_subscribe(BtAddr::parse(&address)?, handle, mode)
            .await
    }

    pub async fn central_read_descriptor(
        &self,
        address: Address,
        char_handle: u16,
        desc_handle: u16,
    ) -> CoreResult<Hex> {
        let a = BtAddr::parse(&address)?;
        let v = self
            .backend
            .central_read_descriptor(a, char_handle, desc_handle)
            .await?;
        Ok(hex::encode(&v))
    }

    pub async fn central_write_descriptor(
        &self,
        address: Address,
        char_handle: u16,
        desc_handle: u16,
        value: Hex,
    ) -> CoreResult<()> {
        let a = BtAddr::parse(&address)?;
        let bytes = hex::decode(&value)?;
        self.backend
            .central_write_descriptor(a, char_handle, desc_handle, &bytes)
            .await
    }

    pub async fn central_pair(&self, address: Address, pin: Option<String>) -> CoreResult<()> {
        let pin = pin.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
        self.backend
            .central_pair(BtAddr::parse(&address)?, pin)
            .await
    }

    pub async fn central_unpair(&self, address: Address) -> CoreResult<()> {
        self.backend.central_unpair(BtAddr::parse(&address)?).await
    }

    // ───────────────────────────── log ─────────────────────────────

    pub async fn log_query(
        &self,
        after_seq: Option<u64>,
        limit: u32,
        filter: Option<LogFilter>,
    ) -> CoreResult<Vec<LogEntry>> {
        self.logbook
            .query(after_seq, limit as usize, filter.as_ref())
    }

    pub async fn log_clear(&self) -> CoreResult<()> {
        self.logbook.clear();
        Ok(())
    }

    /// Returns the number of exported entries. Runs on the blocking pool.
    pub async fn log_export(
        &self,
        path: String,
        format: LogExportFormat,
        filter: Option<LogFilter>,
    ) -> CoreResult<u64> {
        let path = non_empty_path(&path)?;
        let lb = self.logbook.clone();
        tokio::task::spawn_blocking(move || lb.export(&path, format, filter.as_ref())).await?
    }

    /// `None` stops recording.
    pub async fn log_set_recording(&self, path: Option<String>) -> CoreResult<()> {
        let path = path.as_deref().map(non_empty_path).transpose()?;
        let lb = self.logbook.clone();
        tokio::task::spawn_blocking(move || lb.set_recording(path)).await?
    }

    pub async fn log_note(&self, text: String) -> CoreResult<()> {
        self.logbook.note(&text);
        Ok(())
    }

    /// Ring-buffer capacity (entries), `1..=logbook::MAX_CAPACITY`. Shrinking drops the
    /// oldest entries.
    pub async fn log_set_capacity(&self, capacity: u32) -> CoreResult<()> {
        let c = usize::try_from(capacity).unwrap_or(usize::MAX);
        if c == 0 || c > logbook::MAX_CAPACITY {
            return Err(CoreError::invalid_argument(format!(
                "log capacity must be between 1 and {}, got {capacity}",
                logbook::MAX_CAPACITY
            )));
        }
        self.logbook.set_capacity(c);
        Ok(())
    }

    // ───────────────────────────── app ─────────────────────────────

    /// Absolute path of the app data folder.
    pub async fn app_data_dir(&self) -> CoreResult<String> {
        let p = std::path::absolute(&self.data_dir).unwrap_or_else(|_| self.data_dir.clone());
        Ok(p.to_string_lossy().into_owned())
    }

    // ───────────────────────────── definitions ─────────────────────────────

    pub async fn defs_get(&self) -> CoreResult<Definitions> {
        Ok(self.store.definitions())
    }

    pub async fn defs_set(&self, defs: Definitions) -> CoreResult<()> {
        let mut defs = defs;
        parser::validate(&mut defs)?;
        let stored = defs.clone();
        self.store_blocking(move |s| s.set_definitions(stored))
            .await?;
        self.logbook.set_definitions(Arc::new(defs));
        Ok(())
    }

    // ───────────────────────────── macros ─────────────────────────────

    pub async fn macros_list(&self) -> CoreResult<Vec<MacroDef>> {
        Ok(self.store.macros())
    }

    pub async fn macros_save(&self, def: MacroDef) -> CoreResult<()> {
        self.store_blocking(move |s| s.save_macro(def)).await
    }

    pub async fn macros_delete(&self, id: String) -> CoreResult<()> {
        self.store_blocking(move |s| s.delete_macro(&id)).await
    }

    /// Returns the runId.
    pub async fn macro_run(&self, id: String, address: Address) -> CoreResult<String> {
        let a = BtAddr::parse(&address)?;
        let def = self.store.macro_by_id(&id)?;
        self.macros.run(def, a).await
    }

    pub async fn macro_stop(&self, run_id: String) -> CoreResult<()> {
        self.macros.stop(&run_id).await
    }

    // ───────────────────────────── peripheral ─────────────────────────────

    pub async fn peripheral_profiles_list(&self) -> CoreResult<Vec<PeripheralProfile>> {
        Ok(self.store.peripheral_profiles())
    }

    pub async fn peripheral_profiles_save(&self, profile: PeripheralProfile) -> CoreResult<()> {
        let mut profile = profile;
        normalize_profile(&mut profile)?;
        self.store_blocking(move |s| s.save_peripheral_profile(profile))
            .await
    }

    pub async fn peripheral_profiles_delete(&self, id: String) -> CoreResult<()> {
        self.store_blocking(move |s| s.delete_peripheral_profile(&id))
            .await
    }

    pub async fn peripheral_start(&self, profile: PeripheralProfile) -> CoreResult<()> {
        let mut profile = profile;
        normalize_profile(&mut profile)?;
        self.backend.peripheral_start(profile).await
    }

    pub async fn peripheral_stop(&self) -> CoreResult<()> {
        self.backend.peripheral_stop().await
    }

    pub async fn peripheral_state(&self) -> CoreResult<PeripheralState> {
        self.backend.peripheral_state().await
    }

    pub async fn peripheral_set_value(&self, char_uuid: Uuid, value: Hex) -> CoreResult<()> {
        let u = uuid::normalize(&char_uuid)?;
        let bytes = hex::decode(&value)?;
        self.backend.peripheral_set_value(&u, &bytes).await
    }

    /// Returns the number of clients notified.
    pub async fn peripheral_notify(&self, char_uuid: Uuid, value: Hex) -> CoreResult<u32> {
        let u = uuid::normalize(&char_uuid)?;
        let bytes = hex::decode(&value)?;
        self.backend.peripheral_notify(&u, &bytes).await
    }

    pub async fn beacon_start(&self, config: BeaconConfig) -> CoreResult<()> {
        let data = hex::decode(&config.data)?;
        self.backend.beacon_start(config.company_id, &data).await
    }

    pub async fn beacon_stop(&self) -> CoreResult<()> {
        self.backend.beacon_stop().await
    }

    // ───────────────────────────── files ─────────────────────────────

    /// Read a UTF-8 text file chosen by the user (import).
    pub async fn fs_read_text(&self, path: String) -> CoreResult<String> {
        let path = non_empty_path(&path)?;
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| io_error(e, "read", &path))?;
        if !meta.is_file() {
            return Err(CoreError::invalid_argument(format!(
                "{} is not a file",
                path.display()
            )));
        }
        if meta.len() > FS_READ_MAX_BYTES {
            return Err(CoreError::invalid_argument(format!(
                "{} is too large ({} bytes, max {FS_READ_MAX_BYTES})",
                path.display(),
                meta.len()
            )));
        }
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|e| io_error(e, "read", &path))?;
        let text = String::from_utf8(bytes).map_err(|_| {
            CoreError::invalid_argument(format!("{} is not valid UTF-8", path.display()))
        })?;
        // Tolerate a UTF-8 BOM (files saved by Windows editors).
        Ok(text
            .strip_prefix('\u{FEFF}')
            .map(str::to_owned)
            .unwrap_or(text))
    }

    /// Write a UTF-8 text file chosen by the user (export). Creates/truncates.
    pub async fn fs_write_text(&self, path: String, content: String) -> CoreResult<()> {
        let path = non_empty_path(&path)?;
        tokio::fs::write(&path, content.as_bytes())
            .await
            .map_err(|e| io_error(e, "write", &path))
    }
}

fn non_empty_path(p: &str) -> CoreResult<PathBuf> {
    if p.trim().is_empty() {
        Err(CoreError::invalid_argument("empty path"))
    } else {
        Ok(PathBuf::from(p))
    }
}

fn io_error(e: std::io::Error, what: &str, path: &Path) -> CoreError {
    let code = match e.kind() {
        std::io::ErrorKind::NotFound => types::ErrorCode::NotFound,
        _ => types::ErrorCode::Io,
    };
    CoreError::new(code, format!("{what} {}: {e}", path.display()))
}

/// Canonicalize UUIDs and HEX in a profile (facade-level validation before the backend /
/// store see it). Byte patterns are validated by their consumers (`pattern` module).
fn normalize_profile(p: &mut PeripheralProfile) -> CoreResult<()> {
    for s in &mut p.services {
        s.uuid = uuid::normalize(&s.uuid).map_err(|e| e.context("service uuid"))?;
        for c in &mut s.characteristics {
            c.uuid = uuid::normalize(&c.uuid).map_err(|e| e.context("characteristic uuid"))?;
            c.initial_value =
                hex::normalize(&c.initial_value).map_err(|e| e.context("initialValue"))?;
        }
    }
    for r in &mut p.responders {
        r.on_write_char =
            uuid::normalize(&r.on_write_char).map_err(|e| e.context("onWriteChar"))?;
        r.notify_char = uuid::normalize(&r.notify_char).map_err(|e| e.context("notifyChar"))?;
        if let ResponderResponse::Fixed { value } = &mut r.response {
            *value = hex::normalize(value).map_err(|e| e.context("responder value"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::CollectSink;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ble-core-test-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn core_with_null_backend(name: &str) -> Arc<BleCore> {
        BleCore::with_backend(temp_dir(name), CollectSink::new(), |ctx| {
            Arc::new(NullBackend::new(ctx))
        })
    }

    #[tokio::test]
    async fn facade_validates_arguments() {
        let core = core_with_null_backend("validate");
        let e = core.central_read("nope".into(), 1).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        let e = core
            .central_write("AA:BB:CC:DD:EE:FF".into(), 1, "0".into(), true)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        // Valid args reach the (null) backend.
        let e = core
            .central_read("aa:bb:cc:dd:ee:ff".into(), 1)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::AdapterUnavailable);
        assert!(!core.adapter_info().await.unwrap().available);
    }

    #[tokio::test]
    async fn fs_text_round_trip() {
        let core = core_with_null_backend("fs");
        let p = core.data_dir().join("x.json");
        let ps = p.to_string_lossy().into_owned();
        core.fs_write_text(ps.clone(), "{\"a\":1} 한글".into())
            .await
            .unwrap();
        assert_eq!(
            core.fs_read_text(ps.clone()).await.unwrap(),
            "{\"a\":1} 한글"
        );
        std::fs::write(&p, "\u{FEFF}bom").unwrap();
        assert_eq!(core.fs_read_text(ps).await.unwrap(), "bom");
        let missing = core
            .data_dir()
            .join("missing.json")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            core.fs_read_text(missing).await.unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            core.fs_read_text(" ".into()).await.unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }

    #[tokio::test]
    async fn note_goes_to_log() {
        let core = core_with_null_backend("note");
        core.log_note("hello".into()).await.unwrap();
        let entries = core.log_query(None, 10, None).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].op, LogOp::Note);
        assert_eq!(entries[0].message.as_deref(), Some("hello"));
    }

    fn fresh_core(name: &str) -> (Arc<BleCore>, PathBuf) {
        let d = std::env::temp_dir().join(format!(
            "ble-core-facade-{name}-{}-{}",
            std::process::id(),
            now_ms() as u64
        ));
        let _ = std::fs::remove_dir_all(&d);
        let core = BleCore::with_backend(d.clone(), CollectSink::new(), |ctx| {
            Arc::new(NullBackend::new(ctx))
        });
        (core, d)
    }

    #[tokio::test]
    async fn log_capacity_and_data_dir() {
        let (core, dir) = fresh_core("cap");
        for i in 0..10 {
            core.log_note(format!("n{i}")).await.unwrap();
        }
        core.log_set_capacity(3).await.unwrap();
        let q = core.log_query(None, 100, None).await.unwrap();
        assert_eq!(q.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![8, 9, 10]);
        for bad in [0, u32::MAX] {
            assert_eq!(
                core.log_set_capacity(bad).await.unwrap_err().code,
                ErrorCode::InvalidArgument
            );
        }
        assert_eq!(core.logbook().capacity(), 3);
        let p = core.app_data_dir().await.unwrap();
        assert!(Path::new(&p).is_absolute(), "{p}");
        assert_eq!(PathBuf::from(&p), std::path::absolute(&dir).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn definitions_persist_and_drive_decoding() {
        let (core, dir) = fresh_core("defs");
        let defs: Definitions = serde_json::from_value(serde_json::json!({
            "uuidNames": [],
            "parsers": [{ "id": "p", "name": "Level", "charUuid": "2A19", "ops": [],
                          "endian": "le", "fields": [{ "name": "pct", "type": "u8", "unit": "%" }] }]
        }))
        .unwrap();
        core.defs_set(defs).await.unwrap();
        // Canonicalized + persisted.
        let got = core.defs_get().await.unwrap();
        assert_eq!(
            got.parsers[0].char_uuid,
            "00002a19-0000-1000-8000-00805f9b34fb"
        );
        assert!(dir.join(store::DEFINITIONS_FILE).exists());
        // Applies to the log immediately.
        core.logbook().push(
            LogDraft::central(LogDir::Rx, LogOp::Read)
                .char_uuid("00002a19-0000-1000-8000-00805f9b34fb")
                .value_hex("64"),
        );
        let q = core.log_query(None, 1, None).await.unwrap();
        assert_eq!(q[0].decoded.as_ref().unwrap()[0].value, "100");
        // Invalid documents are rejected and change nothing.
        let mut bad = got.clone();
        bad.parsers[0].char_uuid = "zz".into();
        assert_eq!(
            core.defs_set(bad).await.unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(core.defs_get().await.unwrap(), got);
        // A new core over the same dir loads them.
        drop(core);
        let core2 = BleCore::with_backend(dir.clone(), CollectSink::new(), |ctx| {
            Arc::new(NullBackend::new(ctx))
        });
        assert_eq!(core2.defs_get().await.unwrap(), got);
        assert_eq!(core2.logbook().definitions().parsers.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn macros_and_profiles_crud_via_facade() {
        let (core, dir) = fresh_core("crud");
        let m: MacroDef = serde_json::from_value(serde_json::json!({
            "id": "m1", "name": "Ping", "description": "", "repeat": 1, "stopOnError": true,
            "steps": [{ "type": "write", "charUuid": "fff1", "value": "01", "withResponse": true }]
        }))
        .unwrap();
        core.macros_save(m).await.unwrap();
        assert_eq!(core.macros_list().await.unwrap().len(), 1);
        // Running needs a backend: the null backend fails the step, the run still finishes.
        let run = core
            .macro_run("m1".into(), "aa:bb:cc:dd:ee:ff".into())
            .await
            .unwrap();
        assert!(run.starts_with("run-"));
        assert_eq!(
            core.macro_run("nope".into(), "AA:BB:CC:DD:EE:FF".into())
                .await
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        core.macros_delete("m1".into()).await.unwrap();
        assert_eq!(
            core.macros_delete("m1".into()).await.unwrap_err().code,
            ErrorCode::NotFound
        );
        let p: PeripheralProfile = serde_json::from_value(serde_json::json!({
            "id": "p", "name": "n", "connectable": true, "discoverable": true,
            "services": [{ "uuid": "180D", "characteristics": [] }], "responders": []
        }))
        .unwrap();
        core.peripheral_profiles_save(p).await.unwrap();
        let list = core.peripheral_profiles_list().await.unwrap();
        assert_eq!(
            list[0].services[0].uuid,
            "0000180d-0000-1000-8000-00805f9b34fb"
        );
        core.peripheral_profiles_delete("p".into()).await.unwrap();
        assert!(core.peripheral_profiles_list().await.unwrap().is_empty());
        core.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_normalization() {
        let mut p: PeripheralProfile = serde_json::from_value(serde_json::json!({
            "id": "p", "name": "n", "connectable": true, "discoverable": true,
            "services": [{ "uuid": "180D", "characteristics": [{
                "uuid": "2A37", "properties": ["notify"], "initialValue": "00 48", "userDescription": null
            }]}],
            "responders": [{ "onWriteChar": "fff1", "match": null, "notifyChar": "FFF2",
                "response": { "kind": "fixed", "value": "0a0b" }, "delayMs": 0 }]
        }))
        .unwrap();
        normalize_profile(&mut p).unwrap();
        assert_eq!(p.services[0].uuid, "0000180d-0000-1000-8000-00805f9b34fb");
        assert_eq!(p.services[0].characteristics[0].initial_value, "0048");
        assert_eq!(
            p.responders[0].notify_char,
            "0000fff2-0000-1000-8000-00805f9b34fb"
        );
        assert_eq!(
            p.responders[0].response,
            ResponderResponse::Fixed {
                value: "0A0B".into()
            }
        );
    }
}
