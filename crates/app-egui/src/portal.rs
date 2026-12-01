//! Minimal XDG Desktop Portal client (Linux) on zbus 6 — no libdbus, no GTK, no zenity:
//! `org.freedesktop.portal.FileChooser.SaveFile` / `.OpenFile` for the save and open dialogs and
//! `org.freedesktop.portal.OpenURI.OpenDirectory` for "open data folder".
//!
//! Portal calls are asynchronous requests: the method returns the object path of an
//! `org.freedesktop.portal.Request`, and the result arrives later as that object's `Response`
//! signal (`u response, a{sv} results`; 0 = success, 1 = cancelled by the user, 2 = other).
//! We pass our own `handle_token`, so the request path is known in advance and the signal
//! subscription is in place before the call (no race with a fast portal).
//!
//! Everything takes the [`Connection`] to use, so tests run against a private bus with a fake
//! portal and never reach the desktop session.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use futures_core::Stream;
use zbus::message::Type as MsgType;
use zbus::{
    Connection, DBusError, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant,
    Variant,
};

pub const DESKTOP_NAME: &str = "org.freedesktop.portal.Desktop";
pub const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";
pub const FILE_CHOOSER_IFACE: &str = "org.freedesktop.portal.FileChooser";
pub const OPEN_URI_IFACE: &str = "org.freedesktop.portal.OpenURI";
pub const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";

/// Connecting to the bus and the portal method call itself (not the user's time in the dialog).
const CALL_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortalError {
    /// No session bus or no portal (or no such portal interface): use another way.
    Unavailable(String),
    /// The portal answered but the request failed.
    Failed(String),
}

impl std::fmt::Display for PortalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PortalError::Unavailable(m) => write!(f, "desktop portal unavailable: {m}"),
            PortalError::Failed(m) => write!(f, "desktop portal request failed: {m}"),
        }
    }
}

/// `SaveFile` options we use.
#[derive(Debug, Clone, Default)]
pub struct SaveFileOptions {
    pub title: String,
    /// Suggested file name (`current_name`).
    pub current_name: String,
    /// Folder to start in (`current_folder`); `None` lets the portal pick (usually the last one).
    pub current_folder: Option<PathBuf>,
    /// `(name, glob patterns)`, e.g. `("CSV", ["*.csv"])`; the first one is preselected.
    pub filters: Vec<(String, Vec<String>)>,
}

/// `OpenFile` options we use (single file).
#[derive(Debug, Clone, Default)]
pub struct OpenFileOptions {
    pub title: String,
    /// Folder to start in (`current_folder`); `None` lets the portal pick (usually the last one).
    pub current_folder: Option<PathBuf>,
    /// `(name, glob patterns)`, e.g. `("JSON", ["*.json"])`; the first one is preselected.
    pub filters: Vec<(String, Vec<String>)>,
}

/// The user's session bus.
pub async fn session() -> Result<Connection, PortalError> {
    match tokio::time::timeout(CALL_TIMEOUT, Connection::session()).await {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(e)) => Err(PortalError::Unavailable(format!("session bus: {e}"))),
        Err(_) => Err(PortalError::Unavailable(
            "connecting to the session bus timed out".to_owned(),
        )),
    }
}

/// Asks for a file to save to. `Ok(None)` = the user cancelled.
pub async fn save_file(
    conn: &Connection,
    opts: &SaveFileOptions,
) -> Result<Option<PathBuf>, PortalError> {
    let token = next_token();
    let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
    options.insert("handle_token", Variant::from(token.as_str()));
    options.insert("modal", Variant::from(true));
    options.insert("current_name", Variant::from(opts.current_name.as_str()));
    if let Some(dir) = &opts.current_folder {
        options.insert("current_folder", Variant::from(nul_terminated(dir)));
    }
    put_filters(&mut options, &opts.filters);
    let body = ("", opts.title.as_str(), options);
    let (code, results) = request(conn, FILE_CHOOSER_IFACE, "SaveFile", &token, &body).await?;
    chosen_file(code, &results)
}

/// Asks for an existing file to read. `Ok(None)` = the user cancelled.
pub async fn open_file(
    conn: &Connection,
    opts: &OpenFileOptions,
) -> Result<Option<PathBuf>, PortalError> {
    let token = next_token();
    let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
    options.insert("handle_token", Variant::from(token.as_str()));
    options.insert("modal", Variant::from(true));
    options.insert("multiple", Variant::from(false));
    if let Some(dir) = &opts.current_folder {
        options.insert("current_folder", Variant::from(nul_terminated(dir)));
    }
    put_filters(&mut options, &opts.filters);
    let body = ("", opts.title.as_str(), options);
    let (code, results) = request(conn, FILE_CHOOSER_IFACE, "OpenFile", &token, &body).await?;
    chosen_file(code, &results)
}

/// `filters` / `current_filter` of a FileChooser call (the first filter is preselected).
fn put_filters<'a>(options: &mut HashMap<&'a str, Variant<'a>>, filters: &[(String, Vec<String>)]) {
    let filters: Vec<(String, Vec<(u32, String)>)> = filters
        .iter()
        .map(|(name, globs)| {
            (
                name.clone(),
                globs.iter().map(|g| (0u32, g.clone())).collect(),
            )
        })
        .collect();
    if let Some(first) = filters.first().cloned() {
        options.insert("current_filter", Variant::from(first));
    }
    if !filters.is_empty() {
        options.insert("filters", Variant::from(filters));
    }
}

/// The file of a FileChooser `Response` (`uris`), `None` when the user cancelled.
fn chosen_file(
    code: u32,
    results: &HashMap<String, OwnedVariant>,
) -> Result<Option<PathBuf>, PortalError> {
    match code {
        0 => {
            let uri = results
                .get("uris")
                .and_then(|v| first_string(v))
                .ok_or_else(|| PortalError::Failed("no file in the response".to_owned()))?;
            file_uri_to_path(&uri)
                .map(Some)
                .ok_or_else(|| PortalError::Failed(format!("not a local file: {uri}")))
        }
        1 => Ok(None),
        n => Err(PortalError::Failed(format!("response code {n}"))),
    }
}

/// Shows `dir` in the file manager (`OpenDirectory`; the portal gets the folder as an fd).
pub async fn open_directory(conn: &Connection, dir: &Path) -> Result<(), PortalError> {
    let file = std::fs::File::open(dir)
        .map_err(|e| PortalError::Failed(format!("{}: {e}", dir.display())))?;
    let token = next_token();
    let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
    options.insert("handle_token", Variant::from(token.as_str()));
    let body = ("", zbus::Fd::from(std::os::fd::AsFd::as_fd(&file)), options);
    let (code, _) = request(conn, OPEN_URI_IFACE, "OpenDirectory", &token, &body).await?;
    match code {
        0 | 1 => Ok(()),
        n => Err(PortalError::Failed(format!("response code {n}"))),
    }
}

/// Unique `handle_token` (object-path element: `[A-Za-z0-9_]`).
fn next_token() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    format!(
        "bleworker_{}_{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// `/org/freedesktop/portal/desktop/request/SENDER/TOKEN` where SENDER is our unique name
/// without the leading ':' and with '.' replaced by '_'.
pub fn request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{DESKTOP_PATH}/request/{sender}/{token}")
}

async fn response_stream(conn: &Connection, path: &str) -> Result<MessageStream, PortalError> {
    let rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .interface(REQUEST_IFACE)
        .member("Response")
        .path(path.to_owned())
        .build()
        .map_err(|e| PortalError::Failed(format!("match rule: {e}")))?;
    MessageStream::for_match_rule(rule, conn, NonZeroUsize::new(4))
        .await
        .map_err(|e| PortalError::Unavailable(format!("subscribing to the response: {e}")))
}

async fn next(s: &mut Pin<Box<MessageStream>>) -> Option<zbus::Result<Message>> {
    std::future::poll_fn(|cx| s.as_mut().poll_next(cx)).await
}

type Response = (u32, HashMap<String, OwnedVariant>);

/// Calls a portal request method and waits for its `Response`.
async fn request<B>(
    conn: &Connection,
    iface: &str,
    method: &str,
    token: &str,
    body: &B,
) -> Result<Response, PortalError>
where
    B: serde::Serialize + zbus::DynamicType,
{
    let unique = conn
        .unique_name()
        .map(|n| n.to_string())
        .ok_or_else(|| PortalError::Unavailable("not connected to a bus".to_owned()))?;
    let expected = request_path(&unique, token);
    let mut stream = Box::pin(response_stream(conn, &expected).await?);
    let call = conn.call_method(Some(DESKTOP_NAME), DESKTOP_PATH, Some(iface), method, body);
    let reply = match tokio::time::timeout(CALL_TIMEOUT, call).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return Err(map_call_error(e)),
        Err(_) => {
            return Err(PortalError::Unavailable(format!("{method} timed out")));
        }
    };
    let handle: OwnedObjectPath = reply
        .body()
        .deserialize()
        .map_err(|e| PortalError::Failed(format!("{method} reply: {e}")))?;
    if handle.as_str() != expected {
        // Portals older than 0.9 ignore `handle_token`: follow the path they returned.
        tracing::debug!(
            handle = handle.as_str(),
            "portal request path differs from the token's"
        );
        stream = Box::pin(response_stream(conn, handle.as_str()).await?);
    }
    while let Some(msg) = next(&mut stream).await {
        let Ok(msg) = msg else { continue };
        match msg.body().deserialize::<Response>() {
            Ok(r) => return Ok(r),
            Err(e) => return Err(PortalError::Failed(format!("{method} response: {e}"))),
        }
    }
    Err(PortalError::Failed(
        "connection closed before the response".to_owned(),
    ))
}

/// A missing portal (service, object or interface) is "unavailable"; anything else failed.
fn map_call_error(e: zbus::Error) -> PortalError {
    let name = match &e {
        zbus::Error::MethodError(name, _, _) => Some(name.as_str().to_owned()),
        zbus::Error::FDO(fdo) => Some(fdo.name().as_str().to_owned()),
        _ => None,
    };
    match name.as_deref() {
        Some(
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.UnknownMethod"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.DBus.Error.Spawn.ServiceNotFound"
            | "org.freedesktop.DBus.Error.Spawn.ExecFailed"
            | "org.freedesktop.DBus.Error.Spawn.ChildExited",
        ) => PortalError::Unavailable(e.to_string()),
        _ => PortalError::Failed(e.to_string()),
    }
}

/// `ay` path with a trailing NUL, as the portal expects for `current_folder`.
fn nul_terminated(p: &Path) -> Vec<u8> {
    let mut v = p.as_os_str().as_bytes().to_vec();
    v.push(0);
    v
}

/// First string of an `as` value (looking through `v` wrappers).
fn first_string(v: &Variant<'_>) -> Option<String> {
    let mut v = v;
    while let Variant::Variant(b) = v {
        v = b;
    }
    match v {
        Variant::Array(a) => a.inner().iter().find_map(|x| match x {
            Variant::Str(s) => Some(s.as_str().to_owned()),
            _ => None,
        }),
        _ => None,
    }
}

/// `file:///home/me/a%20b.csv` → `/home/me/a b.csv`. Other schemes / hosts → `None`.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // Only local files: empty host or "localhost".
    let path = if rest.starts_with('/') {
        rest
    } else {
        rest.strip_prefix("localhost")?
    };
    if !path.starts_with('/') {
        return None;
    }
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let s = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(s, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&out)))
}

#[cfg(test)]
mod tests;
