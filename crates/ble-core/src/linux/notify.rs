//! Incoming notifications/indications of a central connection.
//!
//! **`AcquireNotify` first.** BlueZ then hands us a socket (`SOCK_SEQPACKET`) on which every
//! notification/indication of that characteristic arrives as one packet, for our client only;
//! indications are confirmed by BlueZ. With `StartNotify` the values arrive as the cached
//! `Value` property's `PropertiesChanged`, which BlueZ also emits after every successful
//! `ReadValue` — by any client — so reads would show up as notifications (and satisfy a macro's
//! `waitNotify`). Closing the socket ends the subscription (BlueZ writes the CCCD).
//!
//! **`StartNotify` fallback** when `AcquireNotify` cannot be used: another client already has a
//! `StartNotify` session on the characteristic (`InProgress`), or BlueZ is older than 5.46
//! (`UnknownMethod`). Then the echo of *our own* reads is filtered ([`EchoFilter`]); reads by
//! other processes can still appear as notifications (documented limitation).
//!
//! Either way BlueZ decides notify vs indicate: notifications when the characteristic supports
//! them, else indications (`bt_gatt_client_register_notify`); `central.rs` only accepts modes
//! that match that choice, so the mode the caller asked for is what arrives.

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::Interest;
use tokio::task::JoinHandle;
use zbus::Connection;

use crate::addr::BtAddr;
use crate::backend::{Notification, NotificationHub};
use crate::error::CoreError;
use crate::packet_log::{LogDraft, PacketLog, now_ms};
use crate::types::{LogDir, LogOp};

use super::bus::{BLUEZ, GATT_CHAR_IFACE};
use super::gatt::{self, CharSlot};

/// Everything needed to report one value (no reference to the connection itself).
#[derive(Clone)]
pub(crate) struct NotifyCtx {
    log: Arc<dyn PacketLog>,
    hub: NotificationHub,
    addr: BtAddr,
    handle: u16,
    service: String,
    char_uuid: String,
    indication: bool,
}

impl NotifyCtx {
    pub(crate) fn new(
        log: &Arc<dyn PacketLog>,
        hub: &NotificationHub,
        addr: BtAddr,
        handle: u16,
        slot: &CharSlot,
        indication: bool,
    ) -> Self {
        Self {
            log: log.clone(),
            hub: hub.clone(),
            addr,
            handle,
            service: slot.service_uuid.clone(),
            char_uuid: slot.char_uuid.clone(),
            indication,
        }
    }

    /// Log `central/rx/notify|indicate` and publish on the hub (as `win/central.rs`).
    pub(crate) fn deliver(&self, ts: f64, value: Vec<u8>) {
        let op = if self.indication {
            LogOp::Indicate
        } else {
            LogOp::Notify
        };
        self.log.log(
            LogDraft::central(LogDir::Rx, op)
                .ts(ts)
                .address(self.addr)
                .service(self.service.clone())
                .char_uuid(self.char_uuid.clone())
                .handle(self.handle)
                .value_bytes(&value),
        );
        self.hub.publish(Notification {
            address: self.addr,
            handle: self.handle,
            char_uuid: self.char_uuid.clone(),
            value,
            is_indication: self.indication,
            ts_ms: ts,
        });
    }
}

/// Why `AcquireNotify` did not give a socket.
#[derive(Debug)]
pub(crate) enum AcquireError {
    /// Use `StartNotify` instead (reason for the trace).
    Fallback(String),
    /// A real failure (reported to the caller).
    Failed(CoreError),
}

/// `AcquireNotify` on the characteristic at `path`: the socket and BlueZ' MTU.
pub(crate) async fn acquire(
    bus: &Connection,
    path: &str,
    timeout: Duration,
) -> Result<(OwnedFd, u16), AcquireError> {
    let body = (std::collections::HashMap::<&str, zbus::Variant<'_>>::new(),);
    let fut = bus.call_method(
        Some(BLUEZ),
        path,
        Some(GATT_CHAR_IFACE),
        "AcquireNotify",
        &body,
    );
    let reply =
        match tokio::time::timeout(timeout, fut).await {
            Ok(Ok(m)) => m,
            Ok(Err(zbus::Error::MethodError(name, desc, _))) => {
                return Err(match name.as_str() {
                    "org.bluez.Error.InProgress"
                    | "org.freedesktop.DBus.Error.UnknownMethod"
                    | "org.freedesktop.DBus.Error.UnknownInterface" => AcquireError::Fallback(
                        format!("{}: {}", name.as_str(), desc.unwrap_or_default()),
                    ),
                    _ => AcquireError::Failed(gatt::gatt_error(
                        name.as_str(),
                        desc.as_deref(),
                        "subscribe",
                    )),
                });
            }
            Ok(Err(e)) => return Err(AcquireError::Failed(gatt::gatt_error_zbus(&e, "subscribe"))),
            Err(_) => {
                return Err(AcquireError::Failed(CoreError::timeout(format!(
                    "subscribe timed out after {} ms",
                    timeout.as_millis()
                ))));
            }
        };
    let (fd, mtu): (zbus::OwnedFd, u16) = reply.body().deserialize().map_err(|e| {
        AcquireError::Failed(CoreError::internal(format!("AcquireNotify reply: {e}")))
    })?;
    Ok((OwnedFd::from(fd), mtu))
}

/// Read the notification socket until it closes (link lost, BlueZ ended the session) or the
/// task is aborted (unsubscribe, disconnect). `on_close` runs when the socket closed by itself.
pub(crate) fn spawn_reader<F>(fd: OwnedFd, ctx: NotifyCtx, on_close: F) -> JoinHandle<()>
where
    F: FnOnce() + Send + 'static,
{
    tokio::spawn(async move {
        match read_loop(fd, &ctx).await {
            Ok(()) => tracing::debug!(handle = ctx.handle, "notification socket closed"),
            Err(e) => tracing::warn!(handle = ctx.handle, error = %e, "notification socket failed"),
        }
        on_close();
    })
}

async fn read_loop(fd: OwnedFd, ctx: &NotifyCtx) -> std::io::Result<()> {
    // A SOCK_SEQPACKET socket: `recv` returns one packet, which `UnixDatagram` does too.
    let std_sock = std::os::unix::net::UnixDatagram::from(fd);
    std_sock.set_nonblocking(true)?;
    let sock = tokio::net::UnixDatagram::from_std(std_sock)?;
    // One packet is one value (at most MTU-3 = 514 bytes).
    let mut buf = vec![0u8; 1024];
    loop {
        let ready = sock.ready(Interest::READABLE).await?;
        match sock.try_recv(&mut buf) {
            // EOF: zero bytes with the peer gone (an empty notification is zero bytes too,
            // but without the hang-up).
            Ok(0) if ready.is_read_closed() => return Ok(()),
            Ok(n) => ctx.deliver(now_ms(), buf[..n].to_vec()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Filters the `Value` signal BlueZ emits for our own `ReadValue` out of the `StartNotify`
/// notification stream. BlueZ sends that signal just before the read reply, so: while one of
/// our reads is in flight, values are held; when it returns `v` at reply position `r`, the last
/// held value equal to `v` received before `r` is dropped (or, if the router had not seen it
/// yet, the next one equal to `v` received before `r`), and the rest is delivered in order.
/// Generic over the position type for tests.
#[derive(Debug)]
pub(crate) struct EchoFilter<P> {
    reads: u32,
    held: Vec<(P, f64, Vec<u8>)>,
    expect: Option<(P, Vec<u8>)>,
}

impl<P> Default for EchoFilter<P> {
    fn default() -> Self {
        Self {
            reads: 0,
            held: Vec::new(),
            expect: None,
        }
    }
}

impl<P: Ord + Copy> EchoFilter<P> {
    /// A `Value` signal at `at`: the values to deliver now.
    pub(crate) fn on_value(&mut self, at: P, ts: f64, v: Vec<u8>) -> Vec<(f64, Vec<u8>)> {
        if let Some((r, ev)) = &self.expect {
            if at < *r {
                if *ev == v {
                    self.expect = None;
                    return Vec::new();
                }
            } else {
                self.expect = None;
            }
        }
        if self.reads > 0 {
            self.held.push((at, ts, v));
            return Vec::new();
        }
        vec![(ts, v)]
    }

    pub(crate) fn read_started(&mut self) {
        self.reads += 1;
    }

    /// One of our reads ended (`Some((reply position, value))` if it succeeded).
    pub(crate) fn read_done(&mut self, ok: Option<(P, &[u8])>) -> Vec<(f64, Vec<u8>)> {
        self.reads = self.reads.saturating_sub(1);
        if let Some((r, v)) = ok {
            match self.held.iter().rposition(|(at, _, x)| *at < r && x == v) {
                Some(i) => {
                    self.held.remove(i);
                }
                None => self.expect = Some((r, v.to_vec())),
            }
        }
        if self.reads == 0 {
            self.held.drain(..).map(|(_, ts, v)| (ts, v)).collect()
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vals(x: Vec<(f64, Vec<u8>)>) -> Vec<Vec<u8>> {
        x.into_iter().map(|(_, v)| v).collect()
    }

    #[test]
    fn passes_values_without_reads() {
        let mut f = EchoFilter::<u64>::default();
        assert_eq!(vals(f.on_value(1, 0.0, vec![1])), vec![vec![1]]);
        assert_eq!(vals(f.on_value(2, 0.0, vec![1])), vec![vec![1]]);
    }

    #[test]
    fn echo_seen_before_the_reply_is_dropped() {
        let mut f = EchoFilter::<u64>::default();
        f.read_started();
        assert!(f.on_value(5, 0.0, vec![9]).is_empty()); // real notification, held
        assert!(f.on_value(6, 0.0, vec![7]).is_empty()); // the read's echo
        // Reply at 7 with value 7.
        assert_eq!(vals(f.read_done(Some((7, &[7])))), vec![vec![9]]);
        assert_eq!(
            vals(f.on_value(8, 0.0, vec![7])),
            vec![vec![7]],
            "later ones are real"
        );
    }

    #[test]
    fn echo_processed_after_the_reply_is_dropped() {
        let mut f = EchoFilter::<u64>::default();
        f.read_started();
        // The router has not processed the echo (position 6) yet.
        assert!(vals(f.read_done(Some((7, &[7])))).is_empty());
        assert!(f.on_value(6, 0.0, vec![7]).is_empty());
        assert_eq!(vals(f.on_value(9, 0.0, vec![7])), vec![vec![7]]);
        // An expectation is cleared by anything after the reply.
        f.read_started();
        assert!(f.read_done(Some((10, &[1]))).is_empty());
        assert_eq!(vals(f.on_value(11, 0.0, vec![2])), vec![vec![2]]);
        assert_eq!(vals(f.on_value(5, 0.0, vec![1])), vec![vec![1]]);
    }

    #[test]
    fn failed_read_releases_everything() {
        let mut f = EchoFilter::<u64>::default();
        f.read_started();
        f.read_started();
        assert!(f.on_value(1, 0.0, vec![1]).is_empty());
        assert!(f.read_done(None).is_empty(), "another read still in flight");
        assert_eq!(vals(f.read_done(None)), vec![vec![1]]);
    }
}
