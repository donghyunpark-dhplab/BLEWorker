//! `blectl` — CLI for smoke-testing ble-core against real hardware.
//!
//! ```text
//! cargo run -p ble-core --example blectl -- adapter [--watch <seconds>]
//! cargo run -p ble-core --example blectl -- scan 5 [--passive] [--extended] [--raw]
//! cargo run -p ble-core --example blectl -- connect AA:BB:CC:DD:EE:FF [--no-discover] [--timeout 8000]
//! cargo run -p ble-core --example blectl -- services AA:BB:CC:DD:EE:FF
//! cargo run -p ble-core --example blectl -- read AA:BB:CC:DD:EE:FF 0x0012
//! cargo run -p ble-core --example blectl -- write AA:BB:CC:DD:EE:FF 0x0012 01FF [--no-rsp]
//! cargo run -p ble-core --example blectl -- subscribe AA:BB:CC:DD:EE:FF 0x0012 notify 10
//! cargo run -p ble-core --example blectl -- desc-read AA:BB:CC:DD:EE:FF 0x0012 0x0013
//! cargo run -p ble-core --example blectl -- pair AA:BB:CC:DD:EE:FF [pin] | unpair AA:BB:CC:DD:EE:FF
//! cargo run -p ble-core --example blectl -- peripheral 30 [--no-notify]
//! cargo run -p ble-core --example blectl -- beacon 10 [companyIdHex dataHex]
//! cargo run -p ble-core --example blectl -- session AA:BB:CC:DD:EE:FF [--timeout 20000] [--no-discover] [--keep-going] [--file steps.txt] "<step>" ...
//! cargo run -p ble-core --features sim --example blectl -- --sim session 00:00:5E:00:53:01 "read 2a00"
//! ```
//! Packet-log entries are printed as readable `[log]` lines, other events as
//! `<event-name> <json>` (`--events` prints every event, including `log:batch`, as JSON).
//! Errors: `error: <code>: <message>` with exit code 1.
//!
//! Commands that take an address connect first (with discovery, so handles resolve) and
//! disconnect at the end — each run is a fresh process. On Windows a reconnect takes
//! 12–15 s and repeated connects can wedge the Bluetooth stack, so for anything with more
//! than one step use `session`: ONE connection, many steps.
//!
//! # `session <addr> [options] ["<step>" ...]`
//!
//! Connects once (`--timeout <ms>`, default 20000; `--no-discover` skips discovery), prints
//! the GATT tree once (same format as `services`), runs the steps in order, then unsubscribes
//! whatever is still subscribed and disconnects once. Steps come from `--file <steps.txt>`
//! (one per line; blank lines and `#` lines ignored) first, then from the arguments; each
//! step is ONE argument so it works in bash and in PowerShell (where `;` separates
//! statements). The first failing step stops the session unless `--keep-going`; the exit
//! code is 1 if any step failed. Ctrl+C aborts the running step (or the connect attempt, with
//! a `central_disconnect`), then runs the same cleanup.
//!
//! Steps (`<char>` = `0xHHHH` characteristic declaration handle, a full UUID, or a 4-hex
//! short form; `<desc>` = same, resolved inside that characteristic's descriptors):
//!
//! ```text
//! services [refresh]            print the tree (cached discovery; `refresh` re-discovers)
//! read <char>
//! write <char> <hex> [no-rsp]
//! subscribe <char> notify|indicate      unsubscribe <char>
//! desc-read <char> <desc>               desc-write <char> <desc> <hex>
//! wait <seconds>                events (notifications ...) print as they arrive
//! pair [pin]                    unpair                    mtu
//! ```
//!
//! A short form is matched first against the SIG base UUID (`0000aaa1-0000-1000-8000-00805f9b34fb`);
//! if nothing matches, against any UUID whose first 32 bits are `0000aaa1` (so `aaa1` finds
//! `0000aaa1-0000-1000-8000-aabbccddeeff`). Several matches fail with a list of handles.
//!
//! ```text
//! # bash
//! blectl session AA:BB:CC:DD:EE:FF --file steps.txt "read 2a00" "write aaa1 01ff" \
//!     "subscribe aaa2 notify" "wait 5"
//! # PowerShell (quote each step; `;` would otherwise end the statement)
//! blectl session AA:BB:CC:DD:EE:FF "read 2a00" "write aaa1 01ff" "subscribe aaa2 notify" "wait 5"
//! ```
//!
//! # `peripheral <s> [--no-notify]` demo GATT server
//!
//! Service `b1e0c0de-0001-4000-8000-00000000b1e0` with these characteristics (UUID prefix
//! `b1e0c0de-`, suffix `-4000-8000-00000000b1e0`):
//!
//! - `0002`: read/write value (initially "Hello")
//! - `0003`: read/notify, a little-endian u32 counter notified every second
//! - `0004`: write/write-without-response, echoed as a notify on `0003`
//! - `0005`: read/indicate, the same counter indicated every second (initially 4 zero bytes)
//!
//! `--no-notify` stops the periodic updates on both `0003` and `0005`.
//!
//! # Without hardware
//!
//! Built with `--features sim`, the global `--sim` flag runs any command against the
//! simulated backend (`ble_core::sim::SimBackend`: 18 virtual advertisers, a GATT server
//! behind each connectable one, e.g. `00:00:5E:00:53:01` "NUS Dev Board"). It never touches
//! the real adapter or D-Bus.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ble_core::events::{CoreEvent, EventSink};
use ble_core::types::{
    AddressType, AdvReport, BeaconConfig, ConnectOptions, ErrorCode, GattService, LogEntry,
    PeripheralCharProperty, PeripheralCharacteristic, PeripheralProfile, PeripheralResponder,
    PeripheralService, ResponderResponse, ScanOptions, SubscribeMode,
};
use ble_core::{BleCore, CoreError, CoreResult, uuid};
use parking_lot::Mutex;

const USAGE: &str = "usage: blectl <command> [args] [--events]
commands:
  adapter [--watch <s>]                         adapter info (then print adapter:state for s seconds)
  scan <s> [--passive] [--extended] [--raw]     scan; print a device summary (--raw: every scan:batch)
  connect <addr> [--no-discover] [--timeout <ms>]  connect, print the connection, disconnect
  services <addr>                               connect + discover, print the GATT tree
  read <addr> <handle>                          read a characteristic value
  write <addr> <handle> <hex> [--no-rsp]        write a characteristic value
  subscribe <addr> <handle> <notify|indicate> <s>  print notifications for s seconds
  desc-read <addr> <charHandle> <descHandle>    read a descriptor
  pair <addr> [pin] | unpair <addr>             pair / unpair
  peripheral <s> [--no-notify]                  run the built-in demo GATT server for s seconds
  beacon <s> [<companyIdHex> <dataHex>]         advertise a manufacturer-data beacon (default FFFF BEEF0001)
  peripheral-state                              print the peripheral state
  session <addr> [--timeout <ms>] [--no-discover] [--keep-going] [--file <steps.txt>] [\"<step>\" ...]
                                                one connection (timeout default 20000 ms), many steps,
                                                then unsubscribe + disconnect once. Steps (one per
                                                argument / file line; `#` comments):
      services [refresh] | read <char> | write <char> <hex> [no-rsp]
      subscribe <char> notify|indicate | unsubscribe <char>
      desc-read <char> <desc> | desc-write <char> <desc> <hex>
      wait <seconds> | pair [pin] | unpair | mtu
      <char>/<desc>: 0xHANDLE, full UUID, or 4-hex short form (aaa1, 2902)
      stops at the first failing step unless --keep-going; exit code 1 if any step failed
      bash:       blectl session AA:BB:CC:DD:EE:FF 'read 2a00' 'write aaa1 01ff' 'wait 3'
      PowerShell: .\\blectl.exe session AA:BB:CC:DD:EE:FF \"read 2a00\" \"write aaa1 01ff\" \"wait 3\"
options:
  --events                                      print every event (incl. log:batch) as JSON
  --sim                                         use the simulated backend (build with --features sim)
  --debug                                       ble_core debug log (e.g. WinRT step timing) on stderr,
                                                UTC timestamps with microseconds";

// ───────────────────────────── output ─────────────────────────────

#[derive(Default)]
struct DevSummary {
    name: Option<String>,
    address_type: Option<AddressType>,
    rssi: i16,
    count: u32,
    connectable: bool,
    companies: BTreeSet<u16>,
    services: BTreeSet<String>,
}

/// Prints events; collects a per-device scan summary.
struct Printer {
    all_events: bool,
    raw_scan: bool,
    devices: Mutex<BTreeMap<String, DevSummary>>,
}

fn short_uuid(u: &str) -> String {
    match uuid::parse(u).ok().and_then(uuid::to_u16) {
        Some(s) => format!("0x{s:04X}"),
        None => u.to_owned(),
    }
}

fn log_line(e: &LogEntry) -> String {
    let as_str = |v: serde_json::Value| v.as_str().unwrap_or("?").to_owned();
    let role = as_str(serde_json::to_value(e.role).unwrap_or_default());
    let dir = as_str(serde_json::to_value(e.dir).unwrap_or_default());
    let op = as_str(serde_json::to_value(e.op).unwrap_or_default());
    let mut s = format!("[log] #{:<5} {role:<10} {dir:<5} {op:<12}", e.seq);
    if let Some(a) = &e.address {
        s.push_str(&format!(" {a}"));
    }
    if let Some(h) = e.handle {
        s.push_str(&format!(" h=0x{h:04X}"));
    }
    if let Some(c) = &e.char_uuid {
        s.push_str(&format!(" char={}", short_uuid(c)));
    }
    if let Some(v) = &e.value {
        s.push_str(&format!(" value={v}"));
    }
    if let Some(m) = &e.message {
        s.push_str(&format!(" \"{m}\""));
    }
    if let Some(d) = e.duration_ms {
        s.push_str(&format!(" ({d:.1} ms)"));
    }
    if !e.ok {
        s.push_str(" FAILED");
    }
    s
}

impl Printer {
    fn record(&self, reports: &[AdvReport]) {
        let mut devs = self.devices.lock();
        for r in reports {
            let d = devs.entry(r.address.clone()).or_default();
            d.count += 1;
            d.rssi = r.rssi;
            d.address_type = Some(r.address_type);
            d.connectable |= r.connectable;
            if r.local_name.is_some() {
                d.name.clone_from(&r.local_name);
            }
            d.companies
                .extend(r.manufacturer_data.iter().map(|m| m.company_id));
            d.services
                .extend(r.service_uuids.iter().map(|u| short_uuid(u)));
        }
    }

    fn print_summary(&self) {
        let devs = self.devices.lock();
        let mut rows: Vec<_> = devs.iter().collect();
        rows.sort_by_key(|(_, d)| std::cmp::Reverse(d.rssi));
        println!(
            "{} devices\n{:<17}  {:<7} {:>5} {:>6}  {:<4}  name / manufacturer / services",
            rows.len(),
            "address",
            "type",
            "rssi",
            "count",
            "conn"
        );
        for (addr, d) in rows {
            let kind = match d.address_type {
                Some(AddressType::Public) => "public",
                Some(AddressType::Random) => "random",
                _ => "?",
            };
            let mut extra = d.name.clone().unwrap_or_default();
            if !d.companies.is_empty() {
                let ids: Vec<String> = d.companies.iter().map(|c| format!("0x{c:04X}")).collect();
                extra.push_str(&format!(" mfr[{}]", ids.join(",")));
            }
            if !d.services.is_empty() {
                let s: Vec<&str> = d.services.iter().map(String::as_str).collect();
                extra.push_str(&format!(" svc[{}]", s.join(",")));
            }
            println!(
                "{addr:<17}  {kind:<7} {:>5} {:>6}  {:<4}  {}",
                d.rssi,
                d.count,
                if d.connectable { "yes" } else { "" },
                extra.trim()
            );
        }
    }
}

impl EventSink for Printer {
    fn emit(&self, ev: CoreEvent) {
        if let CoreEvent::ScanBatch(r) = &ev {
            self.record(r);
        }
        let raw = match &ev {
            CoreEvent::ScanBatch(_) => self.raw_scan || self.all_events,
            _ => self.all_events,
        };
        if raw {
            match serde_json::to_string(&ev) {
                Ok(json) => println!("{} {}", ev.name(), json),
                Err(e) => eprintln!("{}: <unserializable: {e}>", ev.name()),
            }
            return;
        }
        match &ev {
            CoreEvent::ScanBatch(_) => {}
            CoreEvent::LogBatch(entries) => {
                for e in entries {
                    println!("{}", log_line(e));
                }
            }
            other => match serde_json::to_string(other) {
                Ok(json) => println!("{} {}", other.name(), json),
                Err(e) => eprintln!("{}: <unserializable: {e}>", other.name()),
            },
        }
    }
}

// ───────────────────────────── args ─────────────────────────────

fn parse_handle(s: &str) -> CoreResult<u16> {
    let r = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u16::from_str_radix(h, 16),
        None => s.parse(),
    };
    r.map_err(|_| CoreError::invalid_argument(format!("invalid handle {s:?}")))
}

fn parse_secs(s: &str) -> CoreResult<Duration> {
    let v: f64 = s
        .parse()
        .map_err(|_| CoreError::invalid_argument("seconds must be a number"))?;
    Ok(Duration::from_secs_f64(v.clamp(0.0, 86_400.0)))
}

/// Positional arguments (flags and flag values removed).
struct Args {
    pos: Vec<String>,
    flags: Vec<String>,
}

impl Args {
    const VALUED: [&'static str; 3] = ["--timeout", "--watch", "--file"];

    fn parse(raw: Vec<String>) -> Self {
        let mut pos = Vec::new();
        let mut flags = Vec::new();
        let mut it = raw.into_iter();
        while let Some(a) = it.next() {
            if Self::VALUED.contains(&a.as_str()) {
                let v = it.next().unwrap_or_default();
                flags.push(format!("{a}={v}"));
            } else if a.starts_with("--") {
                flags.push(a);
            } else {
                pos.push(a);
            }
        }
        Self { pos, flags }
    }

    fn get(&self, i: usize, name: &str) -> CoreResult<&str> {
        self.pos
            .get(i)
            .map(String::as_str)
            .ok_or_else(|| CoreError::invalid_argument(format!("missing <{name}>\n{USAGE}")))
    }

    fn opt(&self, i: usize) -> Option<&str> {
        self.pos.get(i).map(String::as_str)
    }

    fn flag(&self, f: &str) -> bool {
        self.flags.iter().any(|a| a == f)
    }

    fn value(&self, f: &str) -> Option<&str> {
        self.flags
            .iter()
            .find_map(|a| a.strip_prefix(f).and_then(|r| r.strip_prefix('=')))
    }
}

// ───────────────────────────── demo profile ─────────────────────────────

const DEMO_SERVICE: &str = "b1e0c0de-0001-4000-8000-00000000b1e0";
const DEMO_RW: &str = "b1e0c0de-0002-4000-8000-00000000b1e0";
const DEMO_NOTIFY: &str = "b1e0c0de-0003-4000-8000-00000000b1e0";
const DEMO_ECHO_IN: &str = "b1e0c0de-0004-4000-8000-00000000b1e0";
const DEMO_INDICATE: &str = "b1e0c0de-0005-4000-8000-00000000b1e0";

/// A small built-in GATT server: a read/write value, a notify counter, an echo input
/// (writes to it are echoed on the notify characteristic by a responder) and an indicate
/// counter (the same value as the notify counter, sent as an indication).
fn demo_profile() -> PeripheralProfile {
    let ch = |uuid: &str, props: Vec<PeripheralCharProperty>, init: &str, desc: &str| {
        PeripheralCharacteristic {
            uuid: uuid.to_owned(),
            properties: props,
            initial_value: init.to_owned(),
            user_description: Some(desc.to_owned()),
        }
    };
    PeripheralProfile {
        id: "blectl-demo".into(),
        name: "blectl demo".into(),
        services: vec![PeripheralService {
            uuid: DEMO_SERVICE.into(),
            characteristics: vec![
                ch(
                    DEMO_RW,
                    vec![PeripheralCharProperty::Read, PeripheralCharProperty::Write],
                    "48656C6C6F",
                    "read/write value",
                ),
                ch(
                    DEMO_NOTIFY,
                    vec![PeripheralCharProperty::Read, PeripheralCharProperty::Notify],
                    "00000000",
                    "counter (notify)",
                ),
                ch(
                    DEMO_ECHO_IN,
                    vec![
                        PeripheralCharProperty::Write,
                        PeripheralCharProperty::WriteWithoutResponse,
                    ],
                    "",
                    "echo input",
                ),
                ch(
                    DEMO_INDICATE,
                    vec![
                        PeripheralCharProperty::Read,
                        PeripheralCharProperty::Indicate,
                    ],
                    "00000000",
                    "counter (indicate)",
                ),
            ],
        }],
        responders: vec![PeripheralResponder {
            on_write_char: DEMO_ECHO_IN.into(),
            r#match: None,
            notify_char: DEMO_NOTIFY.into(),
            response: ResponderResponse::Echo,
            delay_ms: 0,
        }],
        connectable: true,
        discoverable: true,
    }
}

// ───────────────────────────── commands ─────────────────────────────

fn print_json<T: serde::Serialize>(v: &T) {
    match serde_json::to_string_pretty(v) {
        Ok(s) => println!("{s}"),
        Err(e) => eprintln!("<unserializable: {e}>"),
    }
}

fn print_tree(services: &[GattService]) {
    for s in services {
        println!("service {} (0x{:04X})", s.uuid, s.handle);
        for c in &s.characteristics {
            let props: Vec<String> = c
                .properties
                .iter()
                .filter_map(|p| serde_json::to_value(p).ok())
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            println!(
                "  char 0x{:04X} {} [{}]{}",
                c.handle,
                c.uuid,
                props.join(","),
                c.user_description
                    .as_deref()
                    .map(|d| format!(" \"{d}\""))
                    .unwrap_or_default()
            );
            for d in &c.descriptors {
                println!("    desc 0x{:04X} {}", d.handle, short_uuid(&d.uuid));
            }
        }
    }
}

async fn connect(core: &BleCore, addr: &str, args: &Args) -> CoreResult<()> {
    let timeout_ms = args
        .value("--timeout")
        .map(|t| {
            t.parse::<u64>()
                .map_err(|_| CoreError::invalid_argument("--timeout must be milliseconds"))
        })
        .transpose()?;
    let options = ConnectOptions {
        timeout_ms,
        discover: Some(!args.flag("--no-discover")),
    };
    core.central_connect(addr.to_owned(), Some(options)).await?;
    Ok(())
}

/// Run `f` with a connection to `addr`, always disconnecting afterwards.
async fn with_connection<F, Fut>(core: &BleCore, addr: &str, args: &Args, f: F) -> CoreResult<()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = CoreResult<()>>,
{
    connect(core, addr, args).await?;
    let r = f().await;
    let d = core.central_disconnect(addr.to_owned()).await;
    r.and(d)
}

// ───────────────────────────── session ─────────────────────────────

/// Default connect timeout of `session` (a measured Windows reconnect takes 12–15 s; longer
/// attempts can wedge the Bluetooth stack, so anything above needs an explicit `--timeout`).
const SESSION_TIMEOUT_MS: u64 = 20_000;

/// One parsed session step. `<char>` / `<desc>` stay as typed; they are resolved against the
/// services discovered on this connection when the step runs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Services {
        refresh: bool,
    },
    Read(String),
    Write {
        ch: String,
        hex: String,
        no_rsp: bool,
    },
    Subscribe {
        ch: String,
        mode: SubscribeMode,
    },
    Unsubscribe(String),
    DescRead {
        ch: String,
        desc: String,
    },
    DescWrite {
        ch: String,
        desc: String,
        hex: String,
    },
    Wait(Duration),
    Pair(Option<String>),
    Unpair,
    Mtu,
}

fn step_hex(s: &str) -> CoreResult<String> {
    ble_core::hex::decode(s)
        .map(|_| s.to_owned())
        .map_err(|e| CoreError::invalid_argument(format!("invalid hex {s:?}: {e}")))
}

/// Parse one step line (`read aaa1`, `write 0x0012 01FF no-rsp`, ...).
fn parse_step(text: &str) -> CoreResult<Step> {
    let t: Vec<&str> = text.split_whitespace().collect();
    let bad =
        |usage: &str| CoreError::invalid_argument(format!("bad step {text:?}: expected {usage}"));
    let step = match t.as_slice() {
        ["services"] => Step::Services { refresh: false },
        ["services", "refresh"] => Step::Services { refresh: true },
        ["read", ch] => Step::Read((*ch).to_owned()),
        ["write", ch, hex] => Step::Write {
            ch: (*ch).to_owned(),
            hex: step_hex(hex)?,
            no_rsp: false,
        },
        ["write", ch, hex, "no-rsp"] => Step::Write {
            ch: (*ch).to_owned(),
            hex: step_hex(hex)?,
            no_rsp: true,
        },
        ["subscribe", ch, mode @ ("notify" | "indicate")] => Step::Subscribe {
            ch: (*ch).to_owned(),
            mode: if *mode == "notify" {
                SubscribeMode::Notify
            } else {
                SubscribeMode::Indicate
            },
        },
        ["unsubscribe", ch] => Step::Unsubscribe((*ch).to_owned()),
        ["desc-read", ch, desc] => Step::DescRead {
            ch: (*ch).to_owned(),
            desc: (*desc).to_owned(),
        },
        ["desc-write", ch, desc, hex] => Step::DescWrite {
            ch: (*ch).to_owned(),
            desc: (*desc).to_owned(),
            hex: step_hex(hex)?,
        },
        ["wait", secs] => Step::Wait(parse_secs(secs)?),
        ["pair"] => Step::Pair(None),
        ["pair", pin] => Step::Pair(Some((*pin).to_owned())),
        ["unpair"] => Step::Unpair,
        ["mtu"] => Step::Mtu,
        [] => return Err(bad("a step")),
        ["services", ..] => return Err(bad("services [refresh]")),
        ["read", ..] => return Err(bad("read <char>")),
        ["write", ..] => return Err(bad("write <char> <hex> [no-rsp]")),
        ["subscribe", ..] => return Err(bad("subscribe <char> notify|indicate")),
        ["unsubscribe", ..] => return Err(bad("unsubscribe <char>")),
        ["desc-read", ..] => return Err(bad("desc-read <char> <desc>")),
        ["desc-write", ..] => return Err(bad("desc-write <char> <desc> <hex>")),
        ["wait", ..] => return Err(bad("wait <seconds>")),
        ["pair", ..] => return Err(bad("pair [pin]")),
        ["unpair", ..] | ["mtu", ..] => return Err(bad("no arguments")),
        [other, ..] => {
            return Err(CoreError::invalid_argument(format!(
                "unknown step {other:?} in {text:?} (services, read, write, subscribe, unsubscribe, desc-read, desc-write, wait, pair, unpair, mtu)"
            )));
        }
    };
    Ok(step)
}

/// A step as echoed to the user (a PIN is not repeated).
fn step_label(step: &Step, text: &str) -> String {
    match step {
        Step::Pair(Some(_)) => "pair <pin hidden>".to_owned(),
        _ => t_join(text),
    }
}

fn t_join(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Candidate indices whose UUID matches `spec`: a full UUID matches exactly; a 4-hex-digit
/// short form matches the SIG base UUID first and, only if that finds nothing, any UUID
/// whose first 32 bits are `0000xxxx` (`0000xxxx-…`, vendor-style base).
fn match_uuid(cands: &[Option<u128>], spec: &str) -> CoreResult<Vec<usize>> {
    let pick = |f: &dyn Fn(u128) -> bool| -> Vec<usize> {
        cands
            .iter()
            .enumerate()
            .filter(|(_, c)| c.is_some_and(f))
            .map(|(i, _)| i)
            .collect()
    };
    if spec.len() == 4 && spec.bytes().all(|b| b.is_ascii_hexdigit()) {
        let short = u16::from_str_radix(spec, 16)
            .map_err(|_| CoreError::invalid_argument(format!("invalid UUID {spec:?}")))?;
        let sig = uuid::from_u16(short);
        let exact = pick(&|c| c == sig);
        if !exact.is_empty() {
            return Ok(exact);
        }
        return Ok(pick(&|c| (c >> 96) == u128::from(short)));
    }
    let full = uuid::parse(spec)?;
    Ok(pick(&|c| c == full))
}

/// Resolve a characteristic by UUID (short or full) among all services.
fn resolve_char(tree: &[GattService], spec: &str) -> CoreResult<u16> {
    let all: Vec<(&GattService, &ble_core::types::GattCharacteristic)> = tree
        .iter()
        .flat_map(|s| s.characteristics.iter().map(move |c| (s, c)))
        .collect();
    let uuids: Vec<Option<u128>> = all.iter().map(|(_, c)| uuid::parse(&c.uuid).ok()).collect();
    let hits = match_uuid(&uuids, spec)?;
    match hits.as_slice() {
        [] => Err(CoreError::not_found(format!(
            "no characteristic matches {spec:?} (use `services` to list them)"
        ))),
        [one] => Ok(all[*one].1.handle),
        many => {
            let list: Vec<String> = many
                .iter()
                .map(|&i| {
                    let (s, c) = all[i];
                    format!("0x{:04X} {} (service {})", c.handle, c.uuid, s.uuid)
                })
                .collect();
            Err(CoreError::invalid_argument(format!(
                "{spec:?} is ambiguous, {} characteristics match: {}; pass the 0xHANDLE instead",
                many.len(),
                list.join("; ")
            )))
        }
    }
}

/// Resolve a descriptor within one characteristic's descriptors.
fn resolve_desc(tree: &[GattService], char_handle: u16, spec: &str) -> CoreResult<u16> {
    let c = tree
        .iter()
        .flat_map(|s| s.characteristics.iter())
        .find(|c| c.handle == char_handle)
        .ok_or_else(|| {
            CoreError::not_found(format!(
                "no discovered characteristic with handle 0x{char_handle:04X} (cannot resolve descriptor {spec:?}; pass a 0xHANDLE)"
            ))
        })?;
    let uuids: Vec<Option<u128>> = c
        .descriptors
        .iter()
        .map(|d| uuid::parse(&d.uuid).ok())
        .collect();
    let hits = match_uuid(&uuids, spec)?;
    match hits.as_slice() {
        [] => Err(CoreError::not_found(format!(
            "characteristic 0x{char_handle:04X} has no descriptor matching {spec:?}"
        ))),
        [one] => Ok(c.descriptors[*one].handle),
        many => {
            let list: Vec<String> = many
                .iter()
                .map(|&i| {
                    format!(
                        "0x{:04X} {}",
                        c.descriptors[i].handle, c.descriptors[i].uuid
                    )
                })
                .collect();
            Err(CoreError::invalid_argument(format!(
                "descriptor {spec:?} is ambiguous: {}; pass the 0xHANDLE instead",
                list.join("; ")
            )))
        }
    }
}

/// `value=<hex> (n bytes) "ascii"` (ASCII only when every byte is printable).
fn describe_value(hex: &str) -> String {
    let bytes = ble_core::hex::decode(hex).unwrap_or_default();
    if bytes.is_empty() {
        return "value=<empty> (0 bytes)".to_owned();
    }
    let mut s = format!("value={hex} ({} bytes)", bytes.len());
    if bytes.iter().all(|b| (0x20..=0x7E).contains(b)) {
        s.push_str(&format!(" \"{}\"", ble_core::hex::to_ascii_preview(&bytes)));
    }
    s
}

/// Listener for Ctrl+C, registered when created (so it must exist before connecting).
#[cfg(unix)]
struct CtrlC(tokio::signal::unix::Signal);
#[cfg(windows)]
struct CtrlC(tokio::signal::windows::CtrlC);

#[cfg(any(unix, windows))]
impl CtrlC {
    fn install() -> CoreResult<Self> {
        #[cfg(unix)]
        let r = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt());
        #[cfg(windows)]
        let r = tokio::signal::windows::ctrl_c();
        r.map(Self)
            .map_err(|e| CoreError::io(format!("cannot install the Ctrl+C handler: {e}")))
    }

    async fn pressed(&mut self) {
        self.0.recv().await;
    }
}

/// Run `f` until it finishes (`Some`) or Ctrl+C arrives (`None`, `f` is dropped).
async fn until_ctrl_c<T>(ctrl: &mut CtrlC, f: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        r = f => Some(r),
        () = ctrl.pressed() => None,
    }
}

/// State of one session connection.
struct Session<'a> {
    core: &'a BleCore,
    addr: String,
    /// Discovered services of this connection (None until discovery ran).
    tree: Option<Vec<GattService>>,
    /// Characteristics that are (or may be, if a subscribe was cut short) subscribed.
    subs: BTreeMap<u16, SubscribeMode>,
}

impl Session<'_> {
    async fn tree(&mut self) -> CoreResult<&[GattService]> {
        if self.tree.is_none() {
            self.tree = Some(self.core.central_discover(self.addr.clone(), true).await?);
        }
        Ok(self.tree.as_deref().unwrap_or_default())
    }

    /// `0xHHHH` is taken as the handle as is; anything else is a UUID resolved against the
    /// services of this connection.
    async fn char_handle(&mut self, spec: &str) -> CoreResult<u16> {
        if spec.starts_with("0x") || spec.starts_with("0X") {
            return parse_handle(spec);
        }
        let h = resolve_char(self.tree().await?, spec)?;
        println!("  {spec} -> characteristic 0x{h:04X}");
        Ok(h)
    }

    async fn desc_handle(&mut self, ch: u16, spec: &str) -> CoreResult<u16> {
        if spec.starts_with("0x") || spec.starts_with("0X") {
            return parse_handle(spec);
        }
        let h = resolve_desc(self.tree().await?, ch, spec)?;
        println!("  {spec} -> descriptor 0x{h:04X}");
        Ok(h)
    }

    /// Run one step; the `Ok` text is the result line.
    async fn exec(&mut self, step: &Step) -> CoreResult<String> {
        let core = self.core;
        let addr = self.addr.clone();
        match step {
            Step::Services { refresh } => {
                let tree = core.central_discover(addr, !refresh).await?;
                print_tree(&tree);
                let n = tree.iter().map(|s| s.characteristics.len()).sum::<usize>();
                let msg = format!("{} services, {n} characteristics", tree.len());
                self.tree = Some(tree);
                Ok(msg)
            }
            Step::Read(ch) => {
                let h = self.char_handle(ch).await?;
                Ok(describe_value(&core.central_read(addr, h).await?))
            }
            Step::Write { ch, hex, no_rsp } => {
                let h = self.char_handle(ch).await?;
                core.central_write(addr, h, hex.clone(), !no_rsp).await?;
                Ok(format!(
                    "written {} bytes {}",
                    ble_core::hex::decode(hex).map_or(0, |b| b.len()),
                    if *no_rsp {
                        "(without response)"
                    } else {
                        "(with response)"
                    }
                ))
            }
            Step::Subscribe { ch, mode } => {
                let h = self.char_handle(ch).await?;
                // Recorded before the call: if Ctrl+C cuts it short, cleanup still unsubscribes.
                let prev = self.subs.insert(h, *mode);
                if let Err(e) = core.central_subscribe(addr, h, *mode).await {
                    match prev {
                        Some(p) => self.subs.insert(h, p),
                        None => self.subs.remove(&h),
                    };
                    return Err(e);
                }
                Ok(format!("subscribed 0x{h:04X} ({mode:?})"))
            }
            Step::Unsubscribe(ch) => {
                let h = self.char_handle(ch).await?;
                core.central_subscribe(addr, h, SubscribeMode::None).await?;
                self.subs.remove(&h);
                Ok(format!("unsubscribed 0x{h:04X}"))
            }
            Step::DescRead { ch, desc } => {
                let c = self.char_handle(ch).await?;
                let d = self.desc_handle(c, desc).await?;
                Ok(describe_value(
                    &core.central_read_descriptor(addr, c, d).await?,
                ))
            }
            Step::DescWrite { ch, desc, hex } => {
                let c = self.char_handle(ch).await?;
                let d = self.desc_handle(c, desc).await?;
                core.central_write_descriptor(addr, c, d, hex.clone())
                    .await?;
                Ok("descriptor written".to_owned())
            }
            Step::Wait(d) => {
                println!(
                    "  waiting {} s (events print as they arrive)",
                    d.as_secs_f64()
                );
                tokio::time::sleep(*d).await;
                Ok("done".to_owned())
            }
            Step::Pair(pin) => {
                core.central_pair(addr, pin.clone()).await?;
                Ok("paired".to_owned())
            }
            Step::Unpair => {
                core.central_unpair(addr).await?;
                Ok("unpaired".to_owned())
            }
            Step::Mtu => {
                let want = ble_core::BtAddr::parse(&addr)?;
                let conns = core.central_connections().await?;
                let c = conns
                    .iter()
                    .find(|c| ble_core::BtAddr::parse(&c.address).is_ok_and(|a| a == want))
                    .ok_or_else(|| CoreError::not_connected("no connection to this address"))?;
                Ok(match c.mtu {
                    Some(m) => format!("mtu={m}"),
                    None => "mtu=unknown".to_owned(),
                })
            }
        }
    }

    /// Unsubscribe everything still subscribed (errors are printed, not fatal), then
    /// disconnect once. Returns whether all of it worked.
    async fn cleanup(&mut self) -> bool {
        let mut ok = true;
        let subs: Vec<(u16, SubscribeMode)> = std::mem::take(&mut self.subs).into_iter().collect();
        for (h, mode) in subs {
            match self
                .core
                .central_subscribe(self.addr.clone(), h, SubscribeMode::None)
                .await
            {
                Ok(()) => println!("cleanup: unsubscribed 0x{h:04X} ({mode:?})"),
                Err(e) => {
                    ok = false;
                    println!("cleanup: unsubscribe 0x{h:04X} FAILED: {e}");
                }
            }
        }
        match self.core.central_disconnect(self.addr.clone()).await {
            Ok(()) => println!("cleanup: disconnected"),
            Err(e) => {
                ok = false;
                println!("cleanup: disconnect FAILED: {e}");
            }
        }
        ok
    }
}

/// Steps from `--file` (one per line; blank and `#` lines skipped), then from the arguments.
fn collect_steps(args: &Args) -> CoreResult<Vec<(String, Step)>> {
    let mut texts: Vec<String> = Vec::new();
    if let Some(path) = args.value("--file") {
        let content = std::fs::read_to_string(path)
            .map_err(|e| CoreError::io(format!("cannot read --file {path:?}: {e}")))?;
        texts.extend(
            content
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_owned),
        );
    }
    texts.extend(args.pos.iter().skip(2).cloned());
    texts
        .into_iter()
        .map(|t| parse_step(&t).map(|s| (t, s)))
        .collect()
}

/// `blectl session`: one connection, many steps. Returns an error if connecting failed, a
/// step failed, cleanup failed or Ctrl+C interrupted the session.
async fn run_session(core: &BleCore, args: &Args) -> CoreResult<()> {
    let addr = args.get(1, "address")?.to_owned();
    let timeout_ms = match args.value("--timeout") {
        Some(t) => t
            .parse::<u64>()
            .map_err(|_| CoreError::invalid_argument("--timeout must be milliseconds"))?,
        None => SESSION_TIMEOUT_MS,
    };
    let discover = !args.flag("--no-discover");
    let keep_going = args.flag("--keep-going");
    // Syntax errors surface before anything connects.
    let steps = collect_steps(args)?;
    let total = steps.len();
    #[cfg(not(any(unix, windows)))]
    return Err(CoreError::unsupported("session needs Ctrl+C handling"));
    #[cfg(any(unix, windows))]
    {
        // Installed before connecting so Ctrl+C during the connect is caught.
        let mut ctrl = CtrlC::install()?;
        println!("session: connecting to {addr} (timeout {timeout_ms} ms, {total} steps)");
        let t0 = Instant::now();
        let options = ConnectOptions {
            timeout_ms: Some(timeout_ms),
            discover: Some(discover),
        };
        let connected =
            until_ctrl_c(&mut ctrl, core.central_connect(addr.clone(), Some(options))).await;
        let info = match connected {
            None => {
                println!("session: Ctrl+C while connecting; cancelling the attempt");
                match core.central_disconnect(addr.clone()).await {
                    Ok(()) => println!("cleanup: disconnected"),
                    Err(e) if e.is(ErrorCode::NotConnected) => {
                        println!(
                            "cleanup: nothing to disconnect (the attempt was dropped before it connected)"
                        );
                    }
                    Err(e) => println!("cleanup: disconnect FAILED: {e}"),
                }
                match core.central_connections().await {
                    Ok(c) => println!("cleanup: {} connection(s) left", c.len()),
                    Err(e) => println!("cleanup: cannot list connections: {e}"),
                }
                return Err(CoreError::cancelled("session interrupted while connecting"));
            }
            Some(r) => r?,
        };
        println!(
            "session: connected in {:.0} ms ({}, mtu {}, paired {})",
            t0.elapsed().as_secs_f64() * 1000.0,
            info.name.as_deref().unwrap_or("?"),
            info.mtu.map_or("?".to_owned(), |m| m.to_string()),
            info.paired
        );
        let mut sess = Session {
            core,
            addr: addr.clone(),
            tree: info.services,
            subs: BTreeMap::new(),
        };
        // From here on the connection exists: whatever happens, clean up below.
        let outcome = session_steps(&mut sess, &steps, keep_going, &mut ctrl).await;
        println!("session: cleanup");
        let cleaned = match until_ctrl_c(&mut ctrl, sess.cleanup()).await {
            Some(ok) => ok,
            None => {
                println!("session: second Ctrl+C, abandoning cleanup");
                false
            }
        };
        let SessionOutcome {
            ran,
            failed,
            interrupted,
        } = outcome;
        println!(
            "session: {} ok, {failed} failed, {} not run, {:.0} ms total{}",
            ran - failed,
            total - ran,
            t0.elapsed().as_secs_f64() * 1000.0,
            if interrupted { " (interrupted)" } else { "" }
        );
        if interrupted {
            return Err(CoreError::cancelled("session interrupted"));
        }
        if failed > 0 {
            return Err(CoreError::internal(format!(
                "session: {failed} of {total} steps failed"
            )));
        }
        if !cleaned {
            return Err(CoreError::internal("session: cleanup failed"));
        }
        Ok(())
    }
}

struct SessionOutcome {
    /// Steps that ran (finished or failed or were interrupted).
    ran: usize,
    failed: usize,
    interrupted: bool,
}

async fn session_steps(
    sess: &mut Session<'_>,
    steps: &[(String, Step)],
    keep_going: bool,
    ctrl: &mut CtrlC,
) -> SessionOutcome {
    let total = steps.len();
    let mut out = SessionOutcome {
        ran: 0,
        failed: 0,
        interrupted: false,
    };
    if let Some(tree) = sess.tree.as_deref() {
        println!("session: GATT tree");
        print_tree(tree);
    }
    for (i, (text, step)) in steps.iter().enumerate() {
        println!("step {}/{total}: {}", i + 1, step_label(step, text));
        let t = Instant::now();
        let r = until_ctrl_c(ctrl, sess.exec(step)).await;
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        out.ran += 1;
        match r {
            None => {
                println!("  interrupted by Ctrl+C ({ms:.0} ms)");
                out.interrupted = true;
                break;
            }
            Some(Ok(msg)) => println!("  ok: {msg} ({ms:.0} ms)"),
            Some(Err(e)) => {
                out.failed += 1;
                println!("  FAILED: {e} ({ms:.0} ms)");
                if !keep_going {
                    println!("  stopping (use --keep-going to continue after a failed step)");
                    break;
                }
            }
        }
    }
    out
}

async fn run(core: &BleCore, printer: &Printer, args: &Args) -> CoreResult<()> {
    let cmd = args.opt(0).unwrap_or("");
    match cmd {
        "adapter" => {
            print_json(&core.adapter_info().await?);
            if let Some(w) = args.value("--watch") {
                println!("watching adapter:state for {w} s (toggle Bluetooth to see events)");
                tokio::time::sleep(parse_secs(w)?).await;
            }
        }
        "scan" => {
            let dur = parse_secs(args.get(1, "seconds")?)?;
            let options = ScanOptions {
                active: !args.flag("--passive"),
                extended: args.flag("--extended"),
            };
            core.scan_start(options).await?;
            tokio::time::sleep(dur).await;
            core.scan_stop().await?;
            printer.print_summary();
        }
        "connect" => {
            let addr = args.get(1, "address")?;
            with_connection(core, addr, args, || async {
                let conns = core.central_connections().await?;
                print_json(&conns);
                Ok(())
            })
            .await?;
        }
        "services" => {
            let addr = args.get(1, "address")?;
            with_connection(core, addr, args, || async {
                let services = core.central_discover(addr.to_owned(), true).await?;
                print_tree(&services);
                Ok(())
            })
            .await?;
        }
        "read" => {
            let addr = args.get(1, "address")?;
            let handle = parse_handle(args.get(2, "handle")?)?;
            with_connection(core, addr, args, || async {
                let v = core.central_read(addr.to_owned(), handle).await?;
                println!("{v}");
                Ok(())
            })
            .await?;
        }
        "write" => {
            let addr = args.get(1, "address")?;
            let handle = parse_handle(args.get(2, "handle")?)?;
            let value = args.get(3, "hex")?.to_owned();
            with_connection(core, addr, args, || {
                core.central_write(addr.to_owned(), handle, value, !args.flag("--no-rsp"))
            })
            .await?;
        }
        "subscribe" => {
            let addr = args.get(1, "address")?;
            let handle = parse_handle(args.get(2, "handle")?)?;
            let mode: SubscribeMode =
                serde_json::from_value(serde_json::Value::String(args.get(3, "mode")?.to_owned()))
                    .map_err(|_| CoreError::invalid_argument("mode must be notify|indicate"))?;
            let dur = parse_secs(args.get(4, "seconds")?)?;
            with_connection(core, addr, args, || async {
                core.central_subscribe(addr.to_owned(), handle, mode)
                    .await?;
                tokio::time::sleep(dur).await;
                core.central_subscribe(addr.to_owned(), handle, SubscribeMode::None)
                    .await
            })
            .await?;
        }
        "desc-read" => {
            let addr = args.get(1, "address")?;
            let ch = parse_handle(args.get(2, "charHandle")?)?;
            let d = parse_handle(args.get(3, "descHandle")?)?;
            with_connection(core, addr, args, || async {
                let v = core.central_read_descriptor(addr.to_owned(), ch, d).await?;
                println!("{v}");
                Ok(())
            })
            .await?;
        }
        "pair" => {
            let addr = args.get(1, "address")?;
            core.central_pair(addr.to_owned(), args.opt(2).map(str::to_owned))
                .await?;
        }
        "unpair" => {
            core.central_unpair(args.get(1, "address")?.to_owned())
                .await?
        }
        "peripheral" => {
            let dur = parse_secs(args.get(1, "seconds")?)?;
            core.peripheral_start(demo_profile()).await?;
            print_json(&core.peripheral_state().await?);
            println!(
                "demo GATT server running for {} s: service {DEMO_SERVICE}",
                dur.as_secs_f64()
            );
            let notify = !args.flag("--no-notify");
            let start = tokio::time::Instant::now();
            let mut counter: u32 = 0;
            while start.elapsed() < dur {
                tokio::time::sleep(Duration::from_secs(1).min(dur)).await;
                if notify {
                    counter = counter.wrapping_add(1);
                    let hex = ble_core::hex::encode(&counter.to_le_bytes());
                    core.peripheral_notify(DEMO_NOTIFY.to_owned(), hex.clone())
                        .await?;
                    // 0005 has the indicate property, so the backend sends an indication.
                    // A failed (e.g. unconfirmed) indication must not stop the demo server.
                    if let Err(e) = core.peripheral_notify(DEMO_INDICATE.to_owned(), hex).await {
                        eprintln!("warning: indicate on 0005 failed: {e}");
                    }
                }
            }
            core.peripheral_stop().await?;
        }
        "beacon" => {
            let dur = parse_secs(args.get(1, "seconds")?)?;
            let company_id = match args.opt(2) {
                Some(c) => u16::from_str_radix(c.trim_start_matches("0x"), 16).map_err(|_| {
                    CoreError::invalid_argument("companyId must be hex (e.g. FFFF)")
                })?,
                None => 0xFFFF,
            };
            let data = args.opt(3).unwrap_or("BEEF0001").to_owned();
            core.beacon_start(BeaconConfig { company_id, data }).await?;
            tokio::time::sleep(dur).await;
            core.beacon_stop().await?;
        }
        "peripheral-state" => print_json(&core.peripheral_state().await?),
        "session" => run_session(core, args).await?,
        "" | "help" | "-h" | "--help" => println!("{USAGE}"),
        other => {
            return Err(CoreError::invalid_argument(format!(
                "unknown command {other:?}\n{USAGE}"
            )));
        }
    }
    Ok(())
}

/// The core for this run: the platform backend, or with `--sim` the simulated one.
fn make_core(args: &Args, sink: Arc<Printer>) -> CoreResult<Arc<BleCore>> {
    if args.flag("--sim") {
        #[cfg(feature = "sim")]
        {
            let data_dir = std::env::temp_dir().join("blectl-sim");
            return Ok(BleCore::with_backend(data_dir, sink, |ctx| {
                Arc::new(ble_core::sim::SimBackend::new(ctx))
            }));
        }
        #[cfg(not(feature = "sim"))]
        return Err(CoreError::unsupported(
            "--sim needs a build with `--features sim`",
        ));
    }
    Ok(BleCore::new(std::env::temp_dir().join("blectl"), sink))
}

/// `--debug`: `ble_core` at DEBUG on stderr (UTC timestamps with microseconds, to line up
/// with a btsnoop capture); everything else stays silent. ANSI colours only on a terminal.
fn init_debug_log() {
    use std::io::IsTerminal;
    use tracing_subscriber::filter::{LevelFilter, Targets};
    use tracing_subscriber::prelude::*;
    let _ = tracing_subscriber::registry()
        .with(Targets::new().with_target("ble_core", LevelFilter::DEBUG))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(std::io::stderr().is_terminal()),
        )
        .try_init();
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse(std::env::args().skip(1).collect());
    if args.flag("--debug") {
        init_debug_log();
    }
    let printer = Arc::new(Printer {
        all_events: args.flag("--events"),
        raw_scan: args.flag("--raw"),
        devices: Mutex::new(BTreeMap::new()),
    });
    let core = match make_core(&args, printer.clone()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = run(&core, &printer, &args).await;
    core.shutdown().await;
    // Let the last log:batch go out.
    tokio::time::sleep(Duration::from_millis(120)).await;
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::{CharProperty, GattCharacteristic, GattDescriptor};

    fn ch(uuid: &str, handle: u16, descs: &[(&str, u16)]) -> GattCharacteristic {
        GattCharacteristic {
            uuid: uuid.into(),
            handle,
            properties: vec![CharProperty::Read],
            descriptors: descs
                .iter()
                .map(|(u, h)| GattDescriptor {
                    uuid: (*u).into(),
                    handle: *h,
                })
                .collect(),
            user_description: None,
        }
    }

    fn tree() -> Vec<GattService> {
        vec![
            GattService {
                uuid: "0000180f-0000-1000-8000-00805f9b34fb".into(),
                handle: 0x01,
                characteristics: vec![ch(
                    "00002a19-0000-1000-8000-00805f9b34fb",
                    0x02,
                    &[("00002902-0000-1000-8000-00805f9b34fb", 0x04)],
                )],
            },
            GattService {
                uuid: "0000fff0-0000-1000-8000-aabbccddeeff".into(),
                handle: 0x10,
                characteristics: vec![
                    ch("0000aaa1-0000-1000-8000-aabbccddeeff", 0x12, &[]),
                    ch("0000aaa2-0000-1000-8000-aabbccddeeff", 0x15, &[]),
                    ch("0000bbb1-0000-1000-8000-aabbccddeeff", 0x18, &[]),
                    ch("0000bbb1-0000-1000-8000-112233445566", 0x1b, &[]),
                ],
            },
        ]
    }

    #[test]
    fn short_form_sig_base_first_then_first_32_bits() {
        let t = tree();
        assert_eq!(resolve_char(&t, "2a19").unwrap(), 0x02); // SIG base
        assert_eq!(resolve_char(&t, "AAA1").unwrap(), 0x12); // 0000aaa1-... vendor base
        assert_eq!(
            resolve_char(&t, "0000aaa2-0000-1000-8000-aabbccddeeff").unwrap(),
            0x15
        );
        assert!(resolve_char(&t, "ccc1").is_err());
    }

    #[test]
    fn ambiguous_lists_handles_and_services() {
        let e = resolve_char(&tree(), "bbb1").unwrap_err().to_string();
        assert!(e.contains("0x0018") && e.contains("0x001B"), "{e}");
        assert!(e.contains("0000fff0"), "{e}");
    }

    #[test]
    fn descriptors_resolve_within_their_characteristic() {
        let t = tree();
        assert_eq!(resolve_desc(&t, 0x02, "2902").unwrap(), 0x04);
        assert!(resolve_desc(&t, 0x12, "2902").is_err());
        assert!(resolve_desc(&t, 0x99, "2902").is_err());
    }

    #[test]
    fn steps_parse() {
        assert_eq!(
            parse_step("services").unwrap(),
            Step::Services { refresh: false }
        );
        assert_eq!(
            parse_step("  write  aaa1 01FF   no-rsp ").unwrap(),
            Step::Write {
                ch: "aaa1".into(),
                hex: "01FF".into(),
                no_rsp: true
            }
        );
        assert_eq!(
            parse_step("subscribe 0x0012 indicate").unwrap(),
            Step::Subscribe {
                ch: "0x0012".into(),
                mode: SubscribeMode::Indicate
            }
        );
        assert_eq!(
            parse_step("wait 1.5").unwrap(),
            Step::Wait(Duration::from_millis(1500))
        );
        assert_eq!(
            parse_step("pair 123456").unwrap(),
            Step::Pair(Some("123456".into()))
        );
        for bad in [
            "",
            "frob",
            "read",
            "write aaa1",
            "write aaa1 zz",
            "subscribe aaa1 maybe",
            "mtu 1",
            "wait x",
        ] {
            assert!(parse_step(bad).is_err(), "{bad:?}");
        }
    }
}
