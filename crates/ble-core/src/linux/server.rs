//! D-Bus objects we export to bluetoothd (GATT application, advertisements), served by hand:
//! zbus runs without its object-server feature, so method calls to our paths are read from a
//! `MessageStream` and answered here (as the pairing agent in `agent.rs` does).
//!
//! Each exporter (one peripheral session, one beacon, the agent) owns a disjoint path
//! namespace under [`ROOT`] and one stream filtered on it, so every call reaches exactly one
//! exporter. The standard interfaces BlueZ uses on our objects — `ObjectManager`
//! (`GetManagedObjects`, also at an advertisement's own path: BlueZ' `GDBusClient` asks there),
//! `Properties` (`Get`/`GetAll`/`Set`) and `Introspectable` — are answered from a list of
//! [`Exported`] interfaces; everything else goes to the exporter.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::pin::Pin;

use futures_core::Stream;
use zbus::message::{Flags, Type as MsgType};
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant};

use crate::error::{CoreError, CoreResult};

use super::bus::{OBJECT_MANAGER_IFACE, PROPERTIES_IFACE};
use super::error_map;
use super::props::{IfaceMap, PropMap};

/// Prefix of every object path we export.
pub(crate) const ROOT: &str = "/org/bleworker";
const INTROSPECTABLE_IFACE: &str = "org.freedesktop.DBus.Introspectable";
pub(crate) const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const UNKNOWN_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";
const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
/// Queue of one exporter's call stream (calls are answered right away).
const CALL_QUEUE: usize = 64;

/// One interface of one exported object, with its current properties.
#[derive(Debug, Clone)]
pub(crate) struct Exported {
    pub path: String,
    pub iface: &'static str,
    pub props: PropMap,
}

/// `path` is `root` or below it.
pub(crate) fn is_under(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// `GetManagedObjects` at `root`: every object at or below it.
pub(crate) fn managed_objects(objs: &[Exported], root: &str) -> HashMap<OwnedObjectPath, IfaceMap> {
    let mut out: HashMap<OwnedObjectPath, IfaceMap> = HashMap::new();
    for o in objs.iter().filter(|o| is_under(&o.path, root)) {
        let Ok(p) = OwnedObjectPath::try_from(o.path.clone()) else {
            continue;
        };
        out.entry(p)
            .or_default()
            .insert(o.iface.to_owned(), o.props.clone());
    }
    out
}

fn find<'a>(objs: &'a [Exported], path: &str, iface: &str) -> Option<&'a Exported> {
    objs.iter().find(|o| o.path == path && o.iface == iface)
}

/// Minimal introspection data: the interfaces of `path` and its direct children.
pub(crate) fn introspect_xml(objs: &[Exported], path: &str) -> String {
    let mut xml = String::from("<node>");
    let mut ifaces: Vec<&str> = objs
        .iter()
        .filter(|o| o.path == path)
        .map(|o| o.iface)
        .collect();
    ifaces.dedup();
    for i in ifaces {
        xml.push_str(&format!("<interface name=\"{i}\"/>"));
    }
    let mut children: Vec<&str> = objs
        .iter()
        .filter_map(|o| o.path.strip_prefix(path)?.strip_prefix('/'))
        .filter_map(|rest| rest.split('/').next())
        .collect();
    children.sort_unstable();
    children.dedup();
    for c in children {
        xml.push_str(&format!("<node name=\"{c}\"/>"));
    }
    xml.push_str("</node>");
    xml
}

/// A decoded method call to one of our objects.
pub(crate) struct Call {
    pub msg: Message,
    pub path: String,
    pub iface: String,
    pub member: String,
}

impl Call {
    pub(crate) fn decode(msg: Message) -> Option<Self> {
        if msg.message_type() != MsgType::MethodCall {
            return None;
        }
        let (path, iface, member) = {
            let hdr = msg.header();
            (
                hdr.path()?.as_str().to_owned(),
                hdr.interface()
                    .map(|i| i.as_str().to_owned())
                    .unwrap_or_default(),
                hdr.member()?.as_str().to_owned(),
            )
        };
        Some(Self {
            msg,
            path,
            iface,
            member,
        })
    }

    /// The caller does not wait for a reply (BlueZ calls `[noreply]` methods, and writes to
    /// characteristics that allow write-without-response, this way).
    pub(crate) fn no_reply(&self) -> bool {
        self.msg
            .primary_header()
            .flags()
            .contains(Flags::NO_REPLY_EXPECTED)
    }

    /// Answer with `body` (skipped if no reply is expected). Failures are traced: the caller
    /// (bluetoothd) times out by itself.
    pub(crate) async fn reply<B>(&self, conn: &Connection, body: &B)
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        if self.no_reply() {
            return;
        }
        if let Err(e) = conn.reply(&self.msg.header(), body).await {
            tracing::debug!(error = %e, member = %self.member, "reply failed");
        }
    }

    pub(crate) async fn reply_error(&self, conn: &Connection, name: &str, text: &str) {
        if self.no_reply() {
            return;
        }
        if let Err(e) = conn.reply_error(&self.msg.header(), name, &(text,)).await {
            tracing::debug!(error = %e, member = %self.member, "error reply failed");
        }
    }

    /// The `a{sv}` options of `ReadValue(options)` / `AcquireNotify(options)`.
    pub(crate) fn options(&self) -> PropMap {
        self.msg
            .body()
            .deserialize::<(PropMap,)>()
            .map(|x| x.0)
            .unwrap_or_default()
    }
}

/// Answer the standard interfaces from `objs`. Returns `false` if the call is not one of
/// them (the exporter handles it).
pub(crate) async fn standard(conn: &Connection, call: &Call, objs: &[Exported]) -> bool {
    match (call.iface.as_str(), call.member.as_str()) {
        (OBJECT_MANAGER_IFACE, "GetManagedObjects") => {
            call.reply(conn, &(managed_objects(objs, &call.path),))
                .await;
        }
        (PROPERTIES_IFACE, "GetAll") => {
            let want = call
                .msg
                .body()
                .deserialize::<(String,)>()
                .map(|x| x.0)
                .unwrap_or_default();
            match find(objs, &call.path, &want) {
                Some(o) => call.reply(conn, &(o.props.clone(),)).await,
                None => {
                    call.reply_error(conn, INVALID_ARGS, "no such interface")
                        .await;
                }
            }
        }
        (PROPERTIES_IFACE, "Get") => {
            let (want, name) = call
                .msg
                .body()
                .deserialize::<(String, String)>()
                .unwrap_or_default();
            match find(objs, &call.path, &want).and_then(|o| o.props.get(&name)) {
                Some(v) => {
                    let v: OwnedVariant = v.clone();
                    call.reply(conn, &(v,)).await;
                }
                None => {
                    call.reply_error(conn, INVALID_ARGS, "no such property")
                        .await;
                }
            }
        }
        // Our properties are read-only (BlueZ only sets `Handle`, which we do not export).
        (PROPERTIES_IFACE, "Set") => {
            call.reply_error(
                conn,
                "org.freedesktop.DBus.Error.PropertyReadOnly",
                "read-only",
            )
            .await;
        }
        (INTROSPECTABLE_IFACE, "Introspect") => {
            call.reply(conn, &(introspect_xml(objs, &call.path),)).await;
        }
        _ => return false,
    }
    true
}

/// Reply to a call no object of ours answers.
pub(crate) async fn unknown(conn: &Connection, call: &Call, objs: &[Exported]) {
    let known = objs.iter().any(|o| o.path == call.path);
    if known {
        call.reply_error(conn, UNKNOWN_METHOD, "unknown method")
            .await;
    } else {
        call.reply_error(conn, UNKNOWN_OBJECT, "unknown object")
            .await;
    }
}

/// The method calls to `namespace` (and below) on `conn`. Create it before registering the
/// objects with BlueZ, so that no call is missed.
pub(crate) async fn call_stream(
    conn: &Connection,
    namespace: &str,
) -> CoreResult<Pin<Box<MessageStream>>> {
    let rule = MatchRule::builder()
        .msg_type(MsgType::MethodCall)
        .path_namespace(namespace.to_owned())
        .build()
        .map_err(|e| CoreError::internal(format!("match rule: {e}")))?;
    let stream = MessageStream::for_match_rule(rule, conn, NonZeroUsize::new(CALL_QUEUE))
        .await
        .map_err(|e| error_map::from_zbus(&e, "listening for method calls"))?;
    Ok(Box::pin(stream))
}

pub(crate) async fn next(s: &mut Pin<Box<MessageStream>>) -> Option<zbus::Result<Message>> {
    std::future::poll_fn(|cx| s.as_mut().poll_next(cx)).await
}

/// An object path value (for method arguments).
pub(crate) fn object_path(p: &str) -> CoreResult<zbus::ObjectPath<'_>> {
    zbus::ObjectPath::try_from(p).map_err(|e| CoreError::internal(format!("object path {p}: {e}")))
}

/// Value helpers for property maps (infallible for the plain types we use).
pub(crate) mod val {
    use std::collections::HashMap;

    use zbus::{OwnedVariant, Variant};

    fn ov(v: Variant<'_>) -> OwnedVariant {
        // Only fails for values carrying file descriptors, which we never put in properties.
        OwnedVariant::try_from(v).unwrap_or_else(|_| OwnedVariant::from(false))
    }
    pub(crate) fn s(x: &str) -> OwnedVariant {
        ov(Variant::from(x.to_owned()))
    }
    pub(crate) fn b(x: bool) -> OwnedVariant {
        OwnedVariant::from(x)
    }
    pub(crate) fn u32(x: u32) -> OwnedVariant {
        OwnedVariant::from(x)
    }
    pub(crate) fn bytes(x: &[u8]) -> OwnedVariant {
        ov(Variant::from(x.to_vec()))
    }
    pub(crate) fn strs<S: AsRef<str>>(x: &[S]) -> OwnedVariant {
        ov(Variant::from(
            x.iter()
                .map(|s| s.as_ref().to_owned())
                .collect::<Vec<String>>(),
        ))
    }
    pub(crate) fn path(p: &str) -> OwnedVariant {
        match zbus::ObjectPath::try_from(p.to_owned()) {
            Ok(p) => ov(Variant::from(p)),
            Err(_) => s(p),
        }
    }
    /// `a{qv}` with `ay` values (manufacturer data): each `v` holds the `ay` itself, as
    /// bluetoothd's `parse_manufacturer_data` requires.
    pub(crate) fn msd(company: u16, data: &[u8]) -> OwnedVariant {
        let m: HashMap<u16, Variant<'static>> = [(company, Variant::from(data.to_vec()))].into();
        ov(Variant::from(m))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(path: &str, iface: &'static str) -> Exported {
        Exported {
            path: path.into(),
            iface,
            props: [("UUID".to_owned(), val::s("x"))].into(),
        }
    }

    #[test]
    fn object_tree() {
        let objs = vec![
            obj("/org/bleworker/p1/app/service0", "org.bluez.GattService1"),
            obj(
                "/org/bleworker/p1/app/service0/char0",
                "org.bluez.GattCharacteristic1",
            ),
            obj(
                "/org/bleworker/p1/app/service0/char0/desc0",
                "org.bluez.GattDescriptor1",
            ),
            obj("/org/bleworker/p1/adv", "org.bluez.LEAdvertisement1"),
            obj("/org/bleworker/p10/adv", "org.bluez.LEAdvertisement1"),
        ];
        let m = managed_objects(&objs, "/org/bleworker/p1/app");
        assert_eq!(m.len(), 3);
        // An advertisement's own path lists itself only.
        let m = managed_objects(&objs, "/org/bleworker/p1/adv");
        assert_eq!(m.len(), 1);
        assert!(is_under("/org/bleworker/p1", "/org/bleworker/p1"));
        assert!(!is_under("/org/bleworker/p10/adv", "/org/bleworker/p1"));
        assert_eq!(
            introspect_xml(&objs, "/org/bleworker/p1/app"),
            "<node><node name=\"service0\"/></node>"
        );
        assert_eq!(
            introspect_xml(&objs, "/org/bleworker/p1/app/service0"),
            "<node><interface name=\"org.bluez.GattService1\"/><node name=\"char0\"/></node>"
        );
    }
}
