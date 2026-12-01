//! JSON persistence of user data (ARCHITECTURE §3.9, §9.4).
//!
//! Files under `data_dir`: [`DEFINITIONS_FILE`], [`MACROS_FILE`], [`PROFILES_FILE`]. Each is a
//! versioned envelope `{ "schemaVersion": 1, "data": ... }` ([`Envelope`]), pretty-printed.
//! - Writes: temp file in the same dir → fsync → rename (atomic) ([`atomic_write`]). A mutation
//!   is committed to memory only after the file was written, so memory and disk never
//!   diverge; mutations are serialized so the file always reflects the latest state.
//! - Missing file → default value. Corrupt/unparseable file → default value and the bad file
//!   is preserved as `<name>.bak` (or `<name>.<unix-ms>.bak` if that exists already) — never
//!   silently overwritten. A bare document without envelope is accepted (hand-written files).
//! - A file from a *newer* schema version is loaded best-effort (unknown fields ignored) and a
//!   copy is kept as `.bak` before it can be overwritten.
//! - Methods are synchronous and do blocking file I/O on mutation: the facade calls the
//!   mutating ones from `spawn_blocking`. Getters only touch memory.

use std::io::Write;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::macros;
use crate::parser;
use crate::pattern;
use crate::types::{Definitions, MacroDef, PeripheralProfile};

pub const SCHEMA_VERSION: u32 = 1;
pub const DEFINITIONS_FILE: &str = "definitions.json";
pub const MACROS_FILE: &str = "macros.json";
pub const PROFILES_FILE: &str = "peripheral_profiles.json";

/// On-disk wrapper carrying `schemaVersion` for future migrations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Envelope<T> {
    pub schema_version: u32,
    pub data: T,
}

#[derive(Default)]
struct Data {
    definitions: Definitions,
    macros: Vec<MacroDef>,
    profiles: Vec<PeripheralProfile>,
}

pub struct Store {
    data_dir: PathBuf,
    data: Mutex<Data>,
    /// Serializes mutations (read-modify-write-commit), held across the file write only —
    /// never by getters, never across an `.await`.
    write_lock: Mutex<()>,
}

/// Outcome of loading one file (for diagnostics and tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadStatus {
    Loaded,
    Missing,
    /// Unreadable/corrupt; defaults used. `backup` is where the bad file was moved.
    Corrupt {
        backup: Option<PathBuf>,
    },
    /// Written by a newer schema; loaded best-effort, a copy kept at `backup`.
    Newer {
        version: u32,
        backup: Option<PathBuf>,
    },
}

impl Store {
    /// Open the store: create `data_dir` if needed and load all files (missing → defaults,
    /// corrupt → defaults + `.bak`). Never fails; problems are logged with `tracing`.
    pub fn open(data_dir: PathBuf) -> Self {
        if let Err(e) = std::fs::create_dir_all(&data_dir) {
            tracing::error!(dir = %data_dir.display(), "cannot create data dir: {e}");
        }
        let (mut definitions, s1) = load::<Definitions>(&data_dir.join(DEFINITIONS_FILE));
        let (macros, s2) = load::<Vec<MacroDef>>(&data_dir.join(MACROS_FILE));
        let (profiles, s3) = load::<Vec<PeripheralProfile>>(&data_dir.join(PROFILES_FILE));
        // Canonicalize stored definitions (UUIDs) when they validate; keep them as-is
        // otherwise (the user fixes them in the editor).
        let mut canonical = definitions.clone();
        match parser::validate(&mut canonical) {
            Ok(()) => definitions = canonical,
            Err(e) => tracing::warn!("stored definitions do not validate: {e}"),
        }
        tracing::info!(
            definitions = ?s1,
            macros = ?s2,
            profiles = ?s3,
            dir = %data_dir.display(),
            "store opened"
        );
        Self {
            data_dir,
            data: Mutex::new(Data {
                definitions,
                macros,
                profiles,
            }),
            write_lock: Mutex::new(()),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Persist `value` as `file` (envelope, pretty JSON, atomic).
    fn persist<T: Serialize>(&self, file: &str, value: &T) -> CoreResult<()> {
        let path = self.data_dir.join(file);
        let env = Envelope {
            schema_version: SCHEMA_VERSION,
            data: value,
        };
        let mut bytes = serde_json::to_vec_pretty(&env)
            .map_err(|e| CoreError::internal(format!("serialize {file}: {e}")))?;
        bytes.push(b'\n');
        atomic_write(&path, &bytes)
    }

    /// Read-modify-write-commit for one collection.
    fn mutate<T, R>(
        &self,
        file: &str,
        get: impl Fn(&Data) -> T,
        set: impl FnOnce(&mut Data, T),
        change: impl FnOnce(&mut T) -> CoreResult<R>,
    ) -> CoreResult<R>
    where
        T: Serialize,
    {
        let _w = self.write_lock.lock();
        let mut next = get(&self.data.lock());
        let r = change(&mut next)?;
        self.persist(file, &next)?;
        set(&mut self.data.lock(), next);
        Ok(r)
    }

    // ── definitions ──

    pub fn definitions(&self) -> Definitions {
        self.data.lock().definitions.clone()
    }

    /// Replace and persist the definitions document (validate with `parser::validate` first).
    pub fn set_definitions(&self, defs: Definitions) -> CoreResult<()> {
        self.mutate(
            DEFINITIONS_FILE,
            |d| d.definitions.clone(),
            |d, v| d.definitions = v,
            |cur| {
                *cur = defs;
                Ok(())
            },
        )
    }

    // ── macros ──

    pub fn macros(&self) -> Vec<MacroDef> {
        self.data.lock().macros.clone()
    }

    /// `notFound` if no macro has this id.
    pub fn macro_by_id(&self, id: &str) -> CoreResult<MacroDef> {
        self.data
            .lock()
            .macros
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .ok_or_else(|| CoreError::not_found(format!("macro {id:?} not found")))
    }

    /// Insert or replace (by `id`) and persist. Validates and canonicalizes
    /// ([`macros::validate`]: `repeat >= 1`, non-empty id, UUID/HEX/patterns).
    pub fn save_macro(&self, def: MacroDef) -> CoreResult<()> {
        let mut def = def;
        macros::validate(&mut def)?;
        self.mutate(
            MACROS_FILE,
            |d| d.macros.clone(),
            |d, v| d.macros = v,
            |list| {
                upsert(list, def, |m| &m.id);
                Ok(())
            },
        )
    }

    /// Delete by id and persist; `notFound` if absent.
    pub fn delete_macro(&self, id: &str) -> CoreResult<()> {
        self.mutate(
            MACROS_FILE,
            |d| d.macros.clone(),
            |d, v| d.macros = v,
            |list| remove_by_id(list, id, |m| &m.id, "macro"),
        )
    }

    // ── peripheral profiles ──

    pub fn peripheral_profiles(&self) -> Vec<PeripheralProfile> {
        self.data.lock().profiles.clone()
    }

    /// Insert or replace (by `id`) and persist. Requires a non-empty id and valid responder
    /// patterns (UUID/HEX canonicalization is done by the facade).
    pub fn save_peripheral_profile(&self, profile: PeripheralProfile) -> CoreResult<()> {
        let mut profile = profile;
        let id = profile.id.trim();
        if id.is_empty() {
            return Err(CoreError::invalid_argument("profile id is empty"));
        }
        profile.id = id.to_owned();
        for (i, r) in profile.responders.iter().enumerate() {
            pattern::validate_opt(r.r#match.as_deref()).map_err(|e| {
                e.context(format!("profile {:?}, responder {}", profile.name, i + 1))
            })?;
        }
        self.mutate(
            PROFILES_FILE,
            |d| d.profiles.clone(),
            |d, v| d.profiles = v,
            |list| {
                upsert(list, profile, |p| &p.id);
                Ok(())
            },
        )
    }

    /// Delete by id and persist; `notFound` if absent.
    pub fn delete_peripheral_profile(&self, id: &str) -> CoreResult<()> {
        self.mutate(
            PROFILES_FILE,
            |d| d.profiles.clone(),
            |d, v| d.profiles = v,
            |list| remove_by_id(list, id, |p| &p.id, "peripheral profile"),
        )
    }
}

fn upsert<T>(list: &mut Vec<T>, item: T, id: impl Fn(&T) -> &String) {
    match list.iter().position(|x| id(x) == id(&item)) {
        Some(i) => list[i] = item,
        None => list.push(item),
    }
}

fn remove_by_id<T>(
    list: &mut Vec<T>,
    want: &str,
    id: impl Fn(&T) -> &String,
    what: &str,
) -> CoreResult<()> {
    let before = list.len();
    list.retain(|x| id(x) != want);
    if list.len() == before {
        Err(CoreError::not_found(format!("{what} {want:?} not found")))
    } else {
        Ok(())
    }
}

/// Parse a stored document: envelope first, then a bare document. Returns the data and the
/// envelope's schema version (`SCHEMA_VERSION` for bare documents).
fn parse_doc<T: DeserializeOwned>(bytes: &[u8]) -> Result<(T, u32), String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if let Some(obj) = value.as_object()
        && let (Some(v), Some(data)) = (obj.get("schemaVersion"), obj.get("data"))
    {
        let version = v
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| format!("invalid schemaVersion {v}"))?;
        let data = T::deserialize(data).map_err(|e| e.to_string())?;
        return Ok((data, version));
    }
    T::deserialize(&value)
        .map(|d| (d, SCHEMA_VERSION))
        .map_err(|e| e.to_string())
}

/// Load one file (see the module docs for the policy). Never fails.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> (T, LoadStatus) {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (T::default(), LoadStatus::Missing);
        }
        Err(e) => {
            tracing::error!(path = %path.display(), "cannot read store file: {e}");
            let backup = preserve(path, true);
            return (T::default(), LoadStatus::Corrupt { backup });
        }
    };
    match parse_doc::<T>(&bytes) {
        Ok((data, v)) if v <= SCHEMA_VERSION => (data, LoadStatus::Loaded),
        Ok((data, v)) => {
            tracing::warn!(path = %path.display(), version = v, "store file from a newer version");
            let backup = preserve(path, false);
            (data, LoadStatus::Newer { version: v, backup })
        }
        Err(e) => {
            tracing::error!(path = %path.display(), "corrupt store file, using defaults: {e}");
            let backup = preserve(path, true);
            (T::default(), LoadStatus::Corrupt { backup })
        }
    }
}

/// A `.bak` path next to `path` that does not exist yet.
fn backup_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "store".into());
    let first = path.with_file_name(format!("{name}.bak"));
    if !first.exists() {
        return first;
    }
    let ms = crate::packet_log::now_ms() as u64;
    for i in 0..1000u32 {
        let suffix = if i == 0 {
            format!("{ms}")
        } else {
            format!("{ms}-{i}")
        };
        let p = path.with_file_name(format!("{name}.{suffix}.bak"));
        if !p.exists() {
            return p;
        }
    }
    path.with_file_name(format!("{name}.{ms}.last.bak"))
}

/// Keep the current file as a backup: moved away (`rename = true`, so it is not overwritten
/// later) or copied (newer-version files stay usable in place).
fn preserve(path: &Path, rename: bool) -> Option<PathBuf> {
    let bak = backup_path(path);
    let r = if rename {
        std::fs::rename(path, &bak)
    } else {
        std::fs::copy(path, &bak).map(|_| ())
    };
    match r {
        Ok(()) => {
            tracing::warn!(from = %path.display(), to = %bak.display(), "store file preserved");
            Some(bak)
        }
        Err(e) => {
            tracing::error!(path = %path.display(), "cannot preserve store file: {e}");
            None
        }
    }
}

/// Atomically replace `path` with `bytes` (temp file `<file>.tmp` in the same directory,
/// write + fsync, then rename over the target; on Windows `rename` replaces the existing
/// file). A transient sharing violation (antivirus/indexer holding the target) is retried a
/// few times. On failure the target is untouched and the temp file removed. Errors → `io`.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> CoreResult<()> {
    let name = path
        .file_name()
        .ok_or_else(|| CoreError::invalid_argument(format!("{} has no file name", path.display())))?
        .to_string_lossy()
        .into_owned();
    let tmp = path.with_file_name(format!("{name}.tmp"));
    let ctx =
        |what: &str, e: std::io::Error| CoreError::io(format!("{what} {}: {e}", path.display()));
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    };
    if let Err(e) = write() {
        let _ = std::fs::remove_file(&tmp);
        return Err(ctx("write", e));
    }
    let mut attempt = 0;
    loop {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 5 && e.kind() == std::io::ErrorKind::PermissionDenied => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(20 * attempt));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(ctx("replace", e));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        Endian, ErrorCode, FieldType, MacroStep, ParserDef, ParserField, PeripheralResponder,
        ResponderResponse, UuidKind, UuidName,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!(
            "ble-store-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn defs() -> Definitions {
        Definitions {
            uuid_names: vec![UuidName {
                uuid: "0000fff0-0000-1000-8000-00805f9b34fb".into(),
                name: "Vendor".into(),
                kind: UuidKind::Service,
            }],
            parsers: vec![ParserDef {
                id: "p".into(),
                name: "Temp".into(),
                char_uuid: "0000fff1-0000-1000-8000-00805f9b34fb".into(),
                ops: vec![],
                endian: Endian::Le,
                fields: vec![ParserField {
                    name: "t".into(),
                    field_type: FieldType::I16,
                    at: None,
                    length: None,
                    endian: None,
                    mask: None,
                    shift: None,
                    scale: Some(0.01),
                    offset: None,
                    unit: Some("°C".into()),
                    enum_map: None,
                }],
            }],
        }
    }

    fn mac(id: &str, name: &str) -> MacroDef {
        MacroDef {
            id: id.into(),
            name: name.into(),
            description: String::new(),
            repeat: 1,
            stop_on_error: true,
            steps: vec![MacroStep::Write {
                char_uuid: "fff1".into(),
                value: "01 02".into(),
                with_response: true,
            }],
        }
    }

    fn profile(id: &str) -> PeripheralProfile {
        PeripheralProfile {
            id: id.into(),
            name: "HR".into(),
            services: vec![],
            responders: vec![],
            connectable: true,
            discoverable: true,
        }
    }

    fn baks(dir: &Path, prefix: &str) -> Vec<PathBuf> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy();
                n.starts_with(prefix) && n.ends_with(".bak")
            })
            .collect();
        v.sort();
        v
    }

    #[test]
    fn missing_dir_and_files_give_defaults() {
        let dir = temp_dir("missing").join("nested");
        let s = Store::open(dir.clone());
        assert!(dir.is_dir());
        assert_eq!(s.definitions(), Definitions::default());
        assert!(s.macros().is_empty() && s.peripheral_profiles().is_empty());
        // Nothing is written just by opening.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn round_trip_with_schema_version() {
        let dir = temp_dir("rt");
        let s = Store::open(dir.clone());
        s.set_definitions(defs()).unwrap();
        s.save_macro(mac("m1", "A")).unwrap();
        s.save_macro(mac("m2", "B")).unwrap();
        s.save_macro(mac("m1", "A2")).unwrap(); // replace keeps position
        s.save_peripheral_profile(profile("p1")).unwrap();

        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join(MACROS_FILE)).unwrap()).unwrap();
        assert_eq!(raw["schemaVersion"], 1);
        assert_eq!(raw["data"][0]["name"], "A2");
        // Saved canonical.
        assert_eq!(
            raw["data"][0]["steps"][0]["charUuid"],
            "0000fff1-0000-1000-8000-00805f9b34fb"
        );
        assert_eq!(raw["data"][0]["steps"][0]["value"], "0102");
        for f in [DEFINITIONS_FILE, PROFILES_FILE] {
            let v: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.join(f)).unwrap()).unwrap();
            assert_eq!(v["schemaVersion"], SCHEMA_VERSION, "{f}");
        }
        assert!(!dir.join(format!("{MACROS_FILE}.tmp")).exists());

        let s2 = Store::open(dir.clone());
        assert_eq!(s2.definitions(), defs());
        let names: Vec<_> = s2.macros().into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["A2", "B"]);
        assert_eq!(s2.macro_by_id("m2").unwrap().name, "B");
        assert_eq!(s2.peripheral_profiles(), vec![profile("p1")]);

        s2.delete_macro("m1").unwrap();
        assert_eq!(s2.delete_macro("m1").unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(s2.macro_by_id("m1").unwrap_err().code, ErrorCode::NotFound);
        s2.delete_peripheral_profile("p1").unwrap();
        assert_eq!(
            s2.delete_peripheral_profile("p1").unwrap_err().code,
            ErrorCode::NotFound
        );
        let s3 = Store::open(dir.clone());
        assert_eq!(s3.macros().len(), 1);
        assert!(s3.peripheral_profiles().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_files_are_preserved_as_bak() {
        let dir = temp_dir("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(DEFINITIONS_FILE), b"{ not json").unwrap();
        // Valid JSON, wrong shape.
        std::fs::write(
            dir.join(MACROS_FILE),
            br#"{"schemaVersion":1,"data":{"x":1}}"#,
        )
        .unwrap();
        let s = Store::open(dir.clone());
        assert_eq!(s.definitions(), Definitions::default());
        assert!(s.macros().is_empty());
        assert!(!dir.join(DEFINITIONS_FILE).exists());
        assert_eq!(
            std::fs::read(dir.join(format!("{DEFINITIONS_FILE}.bak"))).unwrap(),
            b"{ not json"
        );
        assert!(dir.join(format!("{MACROS_FILE}.bak")).exists());
        // Saving afterwards does not touch the backup.
        s.set_definitions(defs()).unwrap();
        assert_eq!(
            std::fs::read(dir.join(format!("{DEFINITIONS_FILE}.bak"))).unwrap(),
            b"{ not json"
        );
        // A second corruption gets its own backup; the first one is kept.
        std::fs::write(dir.join(DEFINITIONS_FILE), b"garbage 2").unwrap();
        let s = Store::open(dir.clone());
        assert_eq!(s.definitions(), Definitions::default());
        let b = baks(&dir, DEFINITIONS_FILE);
        assert_eq!(b.len(), 2, "{b:?}");
        let contents: Vec<Vec<u8>> = b.iter().map(|p| std::fs::read(p).unwrap()).collect();
        assert!(contents.contains(&b"{ not json".to_vec()));
        assert!(contents.contains(&b"garbage 2".to_vec()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bare_documents_bom_and_newer_versions() {
        let dir = temp_dir("compat");
        std::fs::create_dir_all(&dir).unwrap();
        // Bare array (no envelope) with a BOM: accepted.
        let bare = serde_json::to_string(&vec![mac("m1", "X")]).unwrap();
        std::fs::write(dir.join(MACROS_FILE), format!("\u{FEFF}{bare}")).unwrap();
        // Newer schema with an unknown extra field: loaded, a copy kept.
        let newer = serde_json::json!({
            "schemaVersion": 7,
            "data": [{ "id": "p1", "name": "HR", "services": [], "responders": [],
                       "connectable": true, "discoverable": true, "future": 1 }]
        });
        std::fs::write(dir.join(PROFILES_FILE), newer.to_string()).unwrap();
        // Envelope with non-canonical UUIDs is canonicalized on load.
        let mut d = defs();
        d.parsers[0].char_uuid = "FFF1".into();
        std::fs::write(
            dir.join(DEFINITIONS_FILE),
            serde_json::to_string(&Envelope {
                schema_version: 1,
                data: d,
            })
            .unwrap(),
        )
        .unwrap();

        let s = Store::open(dir.clone());
        assert_eq!(s.macros()[0].name, "X");
        assert_eq!(s.peripheral_profiles()[0].id, "p1");
        assert!(dir.join(PROFILES_FILE).exists());
        assert!(dir.join(format!("{PROFILES_FILE}.bak")).exists());
        assert_eq!(s.definitions(), defs());

        let (_, st) = load::<Vec<MacroDef>>(&dir.join(MACROS_FILE));
        assert_eq!(st, LoadStatus::Loaded);
        let (v, st) = load::<Vec<MacroDef>>(&dir.join("nope.json"));
        assert!(v.is_empty());
        assert_eq!(st, LoadStatus::Missing);
        std::fs::write(dir.join("bad.json"), br#"{"schemaVersion":"x","data":[]}"#).unwrap();
        let (_, st) = load::<Vec<MacroDef>>(&dir.join("bad.json"));
        assert!(
            matches!(st, LoadStatus::Corrupt { backup: Some(_) }),
            "{st:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validation_on_save() {
        let dir = temp_dir("validate");
        let s = Store::open(dir.clone());
        let mut m = mac("m", "x");
        m.repeat = 0;
        assert_eq!(
            s.save_macro(m).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            s.save_macro(mac(" ", "x")).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        let mut p = profile(" ");
        assert_eq!(
            s.save_peripheral_profile(p.clone()).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        p.id = "p".into();
        p.responders.push(PeripheralResponder {
            on_write_char: "0000fff1-0000-1000-8000-00805f9b34fb".into(),
            r#match: Some("0?".into()),
            notify_char: "0000fff2-0000-1000-8000-00805f9b34fb".into(),
            response: ResponderResponse::Echo,
            delay_ms: 0,
        });
        let e = s.save_peripheral_profile(p).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        assert!(e.message.contains("responder 1"), "{}", e.message);
        // Nothing was persisted.
        assert!(!dir.join(MACROS_FILE).exists());
        assert!(!dir.join(PROFILES_FILE).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_write_keeps_memory_and_disk_unchanged() {
        let dir = temp_dir("failwrite");
        let s = Store::open(dir.clone());
        s.save_macro(mac("m1", "A")).unwrap();
        // Block the temp file name with a directory: the write fails before the rename.
        std::fs::create_dir_all(dir.join(format!("{MACROS_FILE}.tmp"))).unwrap();
        let e = s.save_macro(mac("m2", "B")).unwrap_err();
        assert_eq!(e.code, ErrorCode::Io);
        assert_eq!(s.macros().len(), 1, "memory not committed on failure");
        assert_eq!(Store::open(dir.clone()).macros().len(), 1);
        std::fs::remove_dir_all(dir.join(format!("{MACROS_FILE}.tmp"))).unwrap();
        s.save_macro(mac("m2", "B")).unwrap();
        assert_eq!(Store::open(dir.clone()).macros().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_replaces_and_cleans_up() {
        let dir = temp_dir("atomic");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("f.json");
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        assert!(!dir.join("f.json.tmp").exists());
        // A stale temp file from a crash is simply overwritten.
        std::fs::write(dir.join("f.json.tmp"), b"stale").unwrap();
        atomic_write(&p, b"three").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"three");
        // Missing directory → io error, nothing created.
        let e = atomic_write(&dir.join("no").join("x.json"), b"x").unwrap_err();
        assert_eq!(e.code, ErrorCode::Io);
        // Target is a directory → rename fails, temp file removed, target untouched.
        let d = dir.join("adir");
        std::fs::create_dir_all(&d).unwrap();
        assert!(atomic_write(&d, b"x").is_err());
        assert!(d.is_dir());
        assert!(!dir.join("adir.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_saves_are_all_persisted() {
        let dir = temp_dir("concurrent");
        let s = std::sync::Arc::new(Store::open(dir.clone()));
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let s = s.clone();
                std::thread::spawn(move || {
                    for i in 0..10 {
                        s.save_macro(mac(&format!("m{t}-{i}"), "x")).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(s.macros().len(), 80);
        assert_eq!(Store::open(dir.clone()).macros().len(), 80);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
