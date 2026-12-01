# BLEWorker architecture

BLEWorker is a desktop tool for debugging Bluetooth Low Energy apps and firmware on Windows and
Linux. The PC acts as a **Central** (scan, connect, GATT operations) and as a **Peripheral**
(virtual GATT server, beacon).

- Stack: Rust. The UI is egui/eframe (`crates/app-egui`, OpenGL via glow). The backend library is
  `crates/ble-core`: WinRT through the `windows` crate on Windows, BlueZ over D-Bus through `zbus`
  on Linux, and a simulated backend for development and tests.
- Target platforms: Windows 10 2004+ / 11, and Linux with BlueZ 5.x (§12).
- **The contract between UI and backend is normative in code**: the module docs and doc comments of
  [`crates/ble-core/src/types.rs`](../crates/ble-core/src/types.rs) (common rules, commands, events,
  serialization) and [`crates/ble-core/src/events.rs`](../crates/ble-core/src/events.rs) (event
  names, batching, ordering). Where this document and those files disagree, the code wins.

Section numbers are stable because code comments refer to them ("ARCHITECTURE §3.4"). §2, §4.2
and §8 are not used.

## 1. Features

| Area | Features |
|---|---|
| Scanning | Active / Passive, extended advertising reception, device list (name, address, RSSI, advertising interval, manufacturer), filter / sort |
| Advertising analysis | Raw AD structure decoding, Manufacturer Data (company name), iBeacon / Eddystone decoding, RSSI time-series chart |
| Radar | Nearby devices on a radar view by RSSI-estimated distance (§6) |
| Central | Multiple connections, GATT discovery, Read / Write / Write without response / Notify / Indicate, descriptors, MTU, pairing |
| Peripheral | Profile (service / characteristic) editor → advertised GATT server, Read / Write request log, sending Notify, automatic responder rules, beacon |
| Log | Every operation and value with a timestamp, filter / search, CSV / JSONL / TXT export, real-time recording to a file |
| Definitions | Custom UUID names, per-characteristic value parsers (field definitions → decoded values), JSON import / export |
| Macros | Saved Write → wait → check-response sequences, repeated runs, pass / fail counts |

Some of these depend on the platform; see §3.5, §12.1 and [KNOWN_ISSUES.md](../KNOWN_ISSUES.md).

## 3. Backend

### 3.1 Layers

```
app-egui ── bridge (§10) ──▶ BleCore (crates/ble-core)
                             ├─ BleBackend   win/ (WinRT) · linux/ (BlueZ) · sim/ (feature "sim")
                             ├─ Logbook      packet log: ring buffer, batches, recording, export
                             ├─ Store        definitions / macros / profiles as JSON files
                             ├─ parser       value decoding
                             └─ MacroEngine  sequence runner
```

- `BleCore::new(data_dir: PathBuf, sink: Arc<dyn EventSink>) -> Arc<BleCore>` uses the platform
  backend; `BleCore::with_backend(data_dir, sink, make_backend)` takes another one (simulator,
  test fakes).
- `trait EventSink: Send + Sync { fn emit(&self, ev: CoreEvent); }`. `CoreEvent` is 1:1 with the
  events of the contract.
- **The public async methods of `BleCore` are 1:1 with the commands of the contract** (same
  snake_case names, arguments in contract order).
- Every method returns `Result<T, CoreError>`. `CoreError` serializes to
  `IpcError { code, message, protocolError }`.
- The facade validates and normalizes arguments (addresses, HEX, UUIDs) before calling the
  backend; backends do not re-validate wire strings (`backend.rs`).

### 3.2 Threading

- tokio multi-thread runtime, created by the app (§10). WinRT objects are agile and are used from
  the MTA.
- WinRT async calls: `IAsyncOperation` / `IAsyncAction` of `windows` 0.62 can be awaited and are
  `Send`, so they are **awaited directly**. A blocking `.join()` is never used on an async thread.
  **The UI thread and command tasks are never blocked.**
- OS event handlers (advertisement received, ValueChanged, connection status, …) run on arbitrary
  threads: they only send into a channel (or batcher, packet log, event sink) and return.
- Shared state uses `parking_lot::Mutex` / `tokio::sync::Mutex`. A std / parking_lot lock is never
  held across an `.await`.

### 3.3 Scanning (`win/scan.rs`)

- `BluetoothLEAdvertisementWatcher`. `ScanningMode` = Active / Passive,
  `AllowExtendedAdvertisements` = `options.extended`.
- `Received` → `AdvReport` → batch queue. `scan:batch` goes out every 100 ms (empty batches are not
  sent).
- A `Stopped` event with an error emits `scan:state { running: false, error }`.
- Advertisements are not written to the packet log (too many). Only scan start / stop are logged,
  as `op: "scan"`.

### 3.4 Central (`win/central.rs`)

- Connection table: `HashMap<Address, Connection>`. A connection is a `BluetoothLEDevice` +
  `GattSession (MaintainConnection = true)` + handle → characteristic map + subscription tokens.
- `connect`: `FromBluetoothAddressAsync` → create the GattSession → (optionally) uncached discovery
  to bring up the actual link. The timeout applies (default 10 s, `ConnectOptions.timeoutMs`).
  `ConnectionStatusChanged` emits `central:connection`.
- Characteristics are identified by **attribute handle**: the characteristic **declaration**
  handle (WinRT `GattCharacteristic.AttributeHandle` as is; verified on Windows hardware). The
  value handle in ATT packets is this value + 1. A service is identified by its declaration
  (start) handle, a descriptor by its own handle. Discovery results are cached and looked up by
  handle.
- `subscribe`: write the CCCD + register `ValueChanged`. Received values are delivered only as log
  entries with `op: "notify" | "indicate"`, `dir: "rx"`.
- GATT errors: `GattCommunicationStatus::ProtocolError` → `gattError` + `protocolError`.
  `Unreachable` → `notConnected`. `AccessDenied` → `gattError` (cause in the message).
- MTU: `GattSession.MaxPduSize`; a change logs `op: "mtu"` and emits `central:connection`.
- **Link clean-up rule (all backends)**: clean-up and disconnect only undo what BLEWorker created.
  Links that already existed in the OS or BlueZ (another app, an earlier run) are not dropped;
  only BLEWorker's own state is cleared. WinRT closes only BLEWorker's session objects, so it
  never touches the OS link. On Linux `Device1.Disconnect` drops the link for the whole PC, so it
  is called only for links that BLEWorker's own connect attempt created (§12.1).
- Pairing: `DeviceInformation.Pairing.Custom` (ConfirmOnly, ProvidePin, ConfirmPinMatch). A `pin`
  argument is used for ProvidePin.
- On a link loss (remote side, out of range) subscriptions are cleaned up, `state: "disconnected"`
  is emitted and the connection is removed from the table.
- Every operation logs its request and result (with `durationMs`; failures with `ok: false` and a
  message).
- **Event order**: for one address, `central:connection` always follows
  `(connecting (connected updates*)? disconnected)*`. A new connect to an address waits until the
  previous connection's `disconnected` has been emitted (within the connect timeout, else `busy`).
  The UI treats events as the source of truth and command results as secondary.

### 3.5 Peripheral (`win/peripheral.rs`, `win/beacon.rs`)

- One `GattServiceProvider` per service of the profile; Read / Write / Subscribed handlers on each
  `GattLocalCharacteristic`.
- Value store: characteristic UUID → bytes. ReadRequested answers with the stored value (offsets
  handled); WriteRequested stores, logs and evaluates the responder rules.
- `peripheral_notify`: update the value, then `NotifyValueAsync`.
- Responder: on a Write, check the `match` pattern → after `delayMs`, send an echo or fixed value
  on `notifyChar`. The platform-independent part (responders, value store, wording) is shared in
  `peripheral_logic.rs`.
- Before starting, `BluetoothAdapter.IsPeripheralRoleSupported` is checked; without it the result
  is `unsupported`.
- **Windows limitations (cannot be worked around; shown in the UI)**: the advertised Local Name is
  fixed to the PC name; the advertising interval and payload cannot be set freely; the OS may
  refuse to register some 16-bit SIG-reserved services.
- Beacon: `BluetoothLEAdvertisementPublisher` + Manufacturer Data. Independent of the GATT server.

### 3.6 Logbook (`logbook.rs`, `export.rs`)

- Ring buffer (default 500,000 entries) + `seq` assignment + `log:batch` every 50 ms.
- `decoded` is filled in with the current `Definitions` at emit / query / export time (only raw
  values are stored), so parser edits apply immediately to later reads.
- `log_set_recording(path)`: later entries are appended as JSONL (buffered writer, flushed every
  second and on stop).
- Export:
  - CSV: UTF-8 with BOM; columns `seq, time (ISO-8601 local, ms), role, dir, op, address, service,
    char, handle, hex, ascii, ok, durationMs, message, decoded`.
  - JSONL: `LogEntry` as is.
  - TXT: one human-readable line per entry.

### 3.7 Parser (`parser.rs`) · Pattern (`pattern.rs`)

- `decode(def: &ParserDef, bytes: &[u8]) -> Vec<DecodedField>`; field semantics as documented on
  `ParserField` in `types.rs`. When the data is too short, that field gets an `error`; decoding
  does not stop, and the remaining fields that fit are still decoded.
- Parser selection: `charUuid` matches && (`ops` empty or contains the op). With several matches,
  the first wins.
- The shared vectors `testdata/parser_vectors.json` pin the decoding rules (display of signed
  bit fields, NUL handling, number notation, …). When a rule changes, change the vectors first.
  Every vector must pass `validate()`; deliberately invalid inputs are marked `"invalid": true`.
- `BytePattern`: `"??"` wildcard, trailing `"*"` for a prefix match. Spaces allowed, case
  insensitive. An invalid pattern is `invalidArgument`.

### 3.8 Macros (`macros.rs`)

- Implemented against `trait CentralOps` (connect / disconnect / discover / read / write / subscribe
  + notification stream), so unit tests use a mock.
- A step's `charUuid` is resolved to a handle at run time from a per-run service table. The table
  starts empty; on first use it is filled with what the backend already knows about the
  connection (`CentralOps::known_services`, including a discovery made in the Connections tab),
  and only when nothing is known is a discovery over the air made (`discover`, uncached). An
  explicit `discover` step always discovers and refreshes the table. `connect` / `disconnect`
  steps clear it. A UUID not in the table fails that step with `notFound` without rediscovering
  (the message suggests a `discover` step).
- `waitNotify`: so that notifications arriving **before** the step are not lost, notifications for
  the address are queued from the start of the macro, and `waitNotify` consumes from that queue
  (including those that arrived after the previous write).
- Repeat: `repeat` times. On a failed step, `stopOnError` fails the whole run; otherwise only that
  iteration fails and the next one starts.
- Cancel: `macro_stop` wakes any pending wait at once and ends the run as `stopped`.
- Progress is `macro:progress`; the summary is an `op: "macro"` log entry.

### 3.9 Store (`store.rs`)

- `definitions.json`, `macros.json` and `peripheral_profiles.json` in `data_dir` (the app data
  folder, §13).
- Writes go to a temp file, then rename (atomic). A missing or corrupt file gives the defaults; a
  corrupt file is kept as `.bak`.

## 4. UI

### 4.1 Screens

```
┌───────────┬──────────────────────────────────────────────────────┐
│ Nav       │  Work area (selected tab)                            │
│ Scanner   │                                                      │
│ Radar     │                                                      │
│ Connect-  │                                                      │
│  ions     ├──────────────────────────────────────────────────────┤
│ Peripheral│  Packet log dock (resizable, collapsible, all tabs)  │
│ Macros    │                                                      │
│ Defini-   │                                                      │
│  tions    │                                                      │
│ Settings  │                                                      │
├───────────┴──────────────────────────────────────────────────────┤
│ Status bar: adapter · backend · scan state · connections ·       │
│             recording · log count                                │
└──────────────────────────────────────────────────────────────────┘
```

| Tab | Contents |
|---|---|
| Scanner | Device table (virtualized) + filter bar + detail panel on the right (advertising decode, raw AD, RSSI chart, connect button) |
| Radar | §6, including the finder mode (§6.1) |
| Connections | One sub-tab per connected device → service / characteristic tree; per characteristic Read / Write (HEX, ASCII, decimal input), subscribe toggle, latest value + decoded value; descriptors, MTU, pairing |
| Peripheral | Profile list / editor, start / stop, editing current values and sending Notify, subscribers, responder rules, beacon, platform limitations |
| Macros | List / step editor, target device, run / stop, progress and counts |
| Definitions | UUID name table, parser editor (field table + sample HEX preview), import / export |
| Settings | Language, theme, log buffer size, data folder (copy / open), radar defaults, version |
| Log dock | Virtualized list, colour by direction, filters (role / direction / op / address / text), auto-scroll, HEX / ASCII / decoded detail of the selected row, export, recording, clear, add note |

## 5. Name tables

- Built in: names of standard GATT services / characteristics / descriptors, AD types, appearance
  values and company identifiers (`crates/app-egui/src/names/`).
- Display priority: user definitions (`Definitions.uuidNames`) > curated aliases
  (`names/uuid_aliases.rs`) > SIG tables > the raw UUID.
- The SIG tables (`*.gen.rs`: GATT and AD names, company IDs) are generated from the Bluetooth SIG
  Assigned Numbers by `scripts/gen-sig-tables.mjs`; they are never edited by hand. **The public
  source ships stub tables** without SIG data; see [BUILDING.md](BUILDING.md#bluetooth-sig-name-tables)
  for generating the real ones. With stub tables, numbers are shown instead of names.
- The alias table gives a function name to member UUIDs for which the SIG publishes only the
  company name (0xFEAA → Eddystone) and to widely used vendor 128-bit services (Nordic UART, …).
  **Every entry was checked against a primary source** (the vendor's or standards body's own
  documentation or official SDK) that shows the exact UUID; the source URL, retrieval date and
  quote are recorded in `third-party/uuid-aliases.sources.json`, and a test checks that the table
  and the records match. Entries are never added from memory or from another tool's table.
  Third-party names in this table are used only to identify the services.
- Manufacturer inference (a device without Manufacturer Data that advertises a member 16-bit
  UUID) uses the SIG member table, not the aliases, and is shown as "inferred".

## 6. Radar

BLE advertising carries **no direction**. Only the distance (radius) is a physical estimate; the
angle is only for layout. The screen says so.

- **Distance estimate**: `d = 10 ^ ((P_ref − RSSI_smooth) / (10·n))` [m]
  - `P_ref` (RSSI at 1 m): the beacon's calibrated power if present, else the advertised Tx Power
    − 41, else −59 dBm.
  - `n` (path-loss exponent): default 2.5, adjustable 2.0 … 4.0.
  - `RSSI_smooth`: median of the last 5 samples → EMA (α = 0.25).
- **Angle**: stable hash of the address → [0, 2π). A device always appears in the same direction.
- **View**: centre = this PC. Log-scale rings (0.5 / 1 / 2 / 5 / 10 / 20 / 50 m, selectable maximum
  range: 2 / 5 / 10 / 20 / 50 m). A rotating sweep (4 s period) with afterglow while scanning
  (about 30 fps). A blip brightens when an
  advertisement arrives and fades with the time since `lastSeen` (faded after 10 s, removed after
  30 s by default; configurable).
- **Blips**: colour = class (connected / connectable / beacon / other / pinned), size = RSSI
  strength, label = name or the last two address bytes (overlap kept low, can be turned off).
  Where the backend cannot tell whether a device is connectable (§12.1), non-beacon devices share
  one class.
- **Interaction**: hover tooltip (name, address, RSSI, estimated distance, manufacturer), click =
  select (shared with the Scanner, detail panel on the right), double-click = connect. Pause
  button.
- **Filters**: the same as the Scanner (minimum RSSI, name search, named devices only, connectable
  only).
- Animation runs only while the tab is visible (§10.4).

### 6.1 Finder mode

Direction is unknown, but RSSI can honestly show whether the signal is getting stronger or weaker.
The finder is for picking one device and narrowing down its position while moving the PC. Nothing
on screen suggests a direction (the arrow is the shape of the trend, not a bearing).

- Entry: "Find" in the radar toolbar and in the device detail panel. It replaces the radar canvas
  inside the Radar tab. The target is one address and is not kept across restarts.
- Display: smoothed RSSI (large number), a −100 … −30 dBm bar with the best value since the finder
  opened (resettable), the trend, the estimated distance (same formula and settings as the radar,
  marked as approximate), a 60-second chart, time since the last advertisement.
- Trend (`model/radar/finder.rs`, pure): slope (dB/s) of a least-squares line through the smoothed
  RSSI in the recent window (default 4 s; 2 / 4 / 8 s selectable). ≥ +1.0 = getting closer,
  ≤ −1.0 = moving away, within ±0.5 = steady; in between the previous label is kept while the sign
  agrees. A verdict needs at least 4 samples spanning 1.5 s or more. Advertising intervals vary, so
  the window is measured in time, not samples.
- No advertisement for more than 3 s → "no signal" (trend unknown, value kept dimmed). When
  scanning is off, a start button is shown.
- Sound (optional, off by default): a beep whose interval shortens as the signal gets stronger
  (−95 dBm 2 s … −40 dBm 0.125 s), slightly higher in pitch while getting closer. It stops when the
  finder closes or the tab is hidden. No audio library is used: Windows plays an in-memory WAV with
  `PlaySoundW`; Linux pipes the WAV to the first of `pw-play`, `paplay`, `aplay` found in `PATH`
  (none found → silent, reported once).

## 7. Quality

- `cargo fmt`; `cargo clippy --workspace -- -D warnings` (with and without the `sim` feature, for
  Linux and Windows targets; see [BUILDING.md](BUILDING.md)).
- Pure modules (parser, pattern, logbook, export, store, macros, and the app's `model/`) must have
  unit tests. `unwrap()` / `expect()` only in tests and where the invariant is obvious.
- Failures are never swallowed: the backend writes a log entry (`ok: false`) and returns the error;
  the UI shows it as a toast.
- No data crosses the UI / backend boundary in a shape other than the contract's (`types.rs`).

## 9. Policies

### 9.1 Languages

- Every string on screen goes through a dictionary (no hard-coded UI text). Keys are
  `area.item`, e.g. `t("scan.start")`. Dictionaries: `crates/app-egui/assets/i18n/{ko,en}.json`
  (§13.1).
- The default language follows the OS (Korean → Korean, anything else → English); it can be changed
  in Settings.
- Backend error `message`s are English. The text the user sees is translated by the UI from the
  error `code`; `message` is appended as the detail.

### 9.2 Platform abstraction

- `crates/ble-core` defines `trait BleBackend` (adapter, scan, Central, Peripheral, beacon).
  `BleCore`, macros and the log see only the trait.
- Implementations are isolated per OS: `#[cfg(windows)]` (`win/`), `#[cfg(target_os = "linux")]`
  (`linux/`). The simulator (`sim/`, feature `sim`) runs without hardware for development and
  integration tests (§11). Other targets get a `NullBackend`. The abstraction leaves room for a
  later macOS (CoreBluetooth) backend.

### 9.3 Dependency licences

- Allowed: MIT, Apache-2.0, BSD-2-Clause / BSD-3-Clause, 0BSD, ISC, Zlib, Unicode, BlueOak-1.0.0,
  BSL-1.0, MPL-2.0 (unmodified, linked only). **GPL / LGPL / AGPL and packages with an unclear
  licence are not allowed.** For multi-licensed packages an allowed option is chosen.
- A new dependency's licence is checked before it is added. This also covers system libraries the
  app would link or load: that is why the Linux backend talks to D-Bus with `zbus` instead of
  libdbus (§12.1), why Linux file dialogs use the XDG portal directly, and why the finder beep uses
  no audio library (§6.1).
- Built-in data (company IDs, UUID names) uses only the factual content of the Bluetooth SIG
  Assigned Numbers, and the public source does not include it (§5). No other product's tables,
  wording, icons or screen layout are copied.
- Third-party notices: `THIRD-PARTY-NOTICES.txt`, generated and audited by
  `scripts/gen-third-party-notices.mjs` (see `third-party/README.md`).

### 9.4 Robustness

- A panic does not take the app down: backend tasks return errors as `CoreError`; a panic hook
  writes panics to the diagnostic log.
- Diagnostic log: rotating files in `logs/` of the app data folder (separate from the packet log;
  the app's own errors and warnings), useful for bug reports.
- No telemetry and no network use; the app works offline.
- User data files carry a `schemaVersion` for future migrations.
- Settings screen: language, theme, log buffer size, radar defaults, data folder, version.

## 10. egui app and bridge

`crates/app-egui` (executable `bleworker`) uses `ble-core` unchanged: the `BleCore` facade (one async
method per command) and `EventSink` (the events) are the boundary to the screens.

### 10.1 Runtime

- The main thread belongs to eframe. `main` creates a tokio multi-thread runtime and calls
  `BleCore::with_backend` inside it (`BleCore` starts background tasks).

### 10.2 Events

- The `EventSink` implementation (`bridge.rs`) forwards each `CoreEvent` into an unbounded channel
  and requests a repaint. It never blocks (`emit` is called from arbitrary threads).
- At the start of every frame the app drains the channel into the `model/` state, then draws.
  The 100 ms `scan:batch` and 50 ms `log:batch` batching is already done by ble-core.

### 10.3 Commands and errors

- Screens send commands to the runtime through the bridge and get the result through a one-shot
  channel (`Pending<T>`, checked once per frame; completion requests a repaint). The UI thread
  never calls `block_on`.
- A `CoreError` is shown as a toast with the text translated from its `code`, and `message` as the
  detail (§9.1). Failures are not swallowed.

### 10.4 Repainting

- The window repaints only when an event arrives. Animations (radar sweep, finder) use
  `request_repaint_after` only while their screen is visible.
- `repaint.rs` coalesces event repaints: while the log dock is collapsed and the tab shows nothing
  derived from the log, `log:batch` waits 250 ms; while an animation runs, every event waits for
  the animation tick (33 ms).
- Targets: near-zero CPU when idle; no stutter with 200 devices and 500 advertisements per second.

## 11. Simulator backend

### 11.1 Interface

- `ble_core::sim::SimBackend` (feature `sim`) implements `BleBackend`.
  `SimBackend::new(ctx)` seeds from the clock; `SimBackend::with_seed(ctx, seed)` is reproducible.
- `SimOptions { seed, stress_devices, no_peripheral }` with `SimBackend::with_options`.
  `stress_devices` adds that many load-test advertisers after the catalogue (about 500
  advertisements per second in total with 200). `no_peripheral` simulates an adapter without the
  Peripheral role.
- App flags (only in builds with `--features sim`): `--sim`, `--sim-stress <N>` (implies `--sim`),
  `--sim-no-peripheral` (implies `--sim`). Without the feature the flags are ignored with a
  warning.

### 11.2 Content

- A healthy adapter and 18 virtual advertisers with moving RSSI and varied advertising types, a
  virtual GATT server behind every connectable one, reads, writes, subscriptions, notifications,
  connect and disconnect (including a UART-style echo service).
- Peripheral role: virtual Centrals connect to the local GATT server, read, write and subscribe;
  responders and Notify work; the beacon works (also with `--sim-no-peripheral`).
- Events, their order, packet-log entries and error codes follow the WinRT backend.
- Not simulated: adapter state changes (`adapter:state`).
- Uses: the app's `--sim` mode (development, demos, measurements) and ble-core integration tests
  without radio hardware (`crates/ble-core/tests/sim.rs`).
- No extra dependency (randomness from a small xorshift generator). Simulated addresses use the
  documentation range `00:00:5E:00:53:xx` (RFC 7042) or locally administered random addresses.

## 12. Linux backend (`crates/ble-core/src/linux/`)

- Isolated with `#[cfg(target_os = "linux")]`; on Linux the default backend is this one. If BlueZ
  is not running or there is no adapter, the app still starts and `adapter_info` reports "no
  adapter" (as on Windows without an adapter).
- Uses BlueZ's D-Bus API (`org.bluez`: Adapter1, Device1, GattService1 / Characteristic1 /
  Descriptor1, AgentManager1, GattManager1, LEAdvertisingManager1). No root privileges, no raw HCI
  sockets.
- Event semantics and order, log entries and error codes are the same as `win/` and `sim/`.
- Where BlueZ differs from Windows, the UI shows it as a platform limitation (like the Windows
  limitations in §3.5), driven by capability values in `AdapterInfo` rather than by platform name:
  `backend` (`"winrt" | "bluez" | "sim" | "none"`), `backendVersion` (e.g. `"BlueZ 5.85"`),
  `passiveScanSupported`, `rawAdvertisingSupported`.
- Adapter selection: with several adapters the first powered one is used; the environment variable
  `BLEWORKER_ADAPTER=hciN` selects one.
- Tests: `tests/bluez_mock.rs` runs the backend end to end against a scripted `org.bluez` on a
  private `dbus-daemon` (no radio, no system bus). Hardware tests (`tests/bluez.rs`,
  `bluez_central.rs`, `bluez_peripheral.rs`) are `#[ignore]` and enabled with
  `BLEWORKER_BLUEZ_TEST=1` (see [BUILDING.md](BUILDING.md)).

### 12.1 BlueZ decisions and limitations

- **Library: `zbus` 6, implementing the BlueZ D-Bus API directly.** `bluer` and `btleplug` both
  link the system libdbus-1 (AFL-2.1 OR GPL-2.0+, outside §9.3), and `btleplug` is Central only.
  zbus runs on tokio without C libraries. Its Rust 1.89 requirement sets the workspace MSRV.
- bluetoothd is a separate process; BLEWorker talks to it only over D-Bus IPC (no linking).
- **Scanning**: always `SetDiscoveryFilter { Transport: "le", DuplicateData: true }` +
  `StartDiscovery` (with the filter, RSSI is reported for every report and non-discoverable
  devices are visible). BlueZ always scans actively, so `ScanOptions.active = false` is
  `unsupported`. `extended` cannot be chosen (the kernel receives extended advertising
  automatically when the controller supports it); it is ignored with an info log. RSSI updates
  arrive about 1–2 times per second per device or less.
- **Advertising reports**: built from `Device1` InterfacesAdded / PropertiesChanged.
  `adv_type = Unknown`; `sections` are rebuilt from parsed values (Flags, name, UUIDs,
  manufacturer and service data, Tx Power, Appearance, AdvertisingData); no Scan Response
  distinction; whether a device is connectable is unknown (`rawAdvertisingSupported = false`).
- **Central**:
  - Only devices seen by a scan can be connected (else `notFound`).
  - BlueZ discovers GATT on every connection, so connect waits for `ServicesResolved`.
    `discover(cached = false)` uses BlueZ's cache (info log).
  - Handles follow the contract: a characteristic is its **declaration handle** (BlueZ `Handle` /
    `char%04x` unchanged), a service its declaration (start) handle, a descriptor its own handle.
  - Writing the CCCD directly is `unsupported` (subscribe instead). Asking for Indicate on a
    characteristic that supports both Notify and Indicate is `unsupported` (BlueZ always picks
    Notify).
  - Subscriptions prefer `AcquireNotify`; otherwise `StartNotify` with the read echo filtered out.
  - The MTU can only be read (no request).
  - Unpair = `RemoveDevice`: the device object disappears and must be scanned again.
- **Links that already exist**: BlueZ's `Device1.Connect` does not answer on a device that is
  already connected, so connect looks at `Connected` first.
  - Already connected (another app, an earlier run): `Connect` is not called; the existing link is
    used ("adopted").
  - Not connected: `Connect` is called, and connect proceeds on whichever comes first, the reply
    or the `Connected = true` signal.
  - Disconnect rules (§3.4 link clean-up rule):
    - A link that came up during BLEWorker's own `Connect`, or an attempt still in progress:
      `Device1.Disconnect` on failure, timeout, cancel, user disconnect and exit. For an attempt in
      progress this also cancels BlueZ's connection attempt. Because `Device1.Disconnect` is per
      device, not per application, this drops the link for every application on the PC.
    - An adopted link: never disconnected; an info log says "link kept" and suggests
      `bluetoothctl disconnect <addr>`.
    - `Connect` failing before a link exists: nothing to undo.
  - Unpairing (`RemoveDevice`) drops the link whoever opened it (an explicit user action).
- **Peripheral and beacon**: `GattManager1.RegisterApplication` + `LEAdvertisingManager1`.
  Subscriber addresses and counts come from `AcquireNotify`. The advertised name, interval and Tx
  Power apply only with BlueZ 5.77 or later. A non-connectable beacon is sent from a random address
  (NRPA). `peripheralSupported` is true only when the adapter has the Peripheral role and
  GattManager1 and LEAdvertisingManager1 exist.
- **Pairing agent**: BLEWorker does not request to be the default agent. Incoming pairing requests
  are handled by the system (desktop) Bluetooth agent, which asks the user. BLEWorker's agent
  answers only pairings that BLEWorker itself starts (`central_pair`) and rejects everything else;
  passkeys are not logged.
- **Versions**: features are detected (introspection, property presence) and reduced step by step
  on older BlueZ. "All features" means BlueZ 5.78 or later. The provisional minimum is Ubuntu
  22.04 / BlueZ 5.64. Enabling BlueZ `Experimental=true` is not recommended to users.

## 13. Languages, themes, fonts, settings

### 13.1 Languages

- Source of truth: `crates/app-egui/assets/i18n/{ko,en}.json` (hand-edited, embedded at compile
  time). Nested objects; a key is the dotted path.
- `t("scan.start")` lookup and `{name}` placeholders. Lookup order: current locale → English → the
  key itself (with one warning per missing key).
- Tests hold both files to the same shape: identical key sets, identical placeholder sets per key,
  every value a non-empty string.
- Default language: OS language (Korean → Korean, otherwise English); changeable in Settings.

### 13.2 Themes

- System (default), Dark, Light. System follows the OS theme live. What is stored is the user's
  choice; drawing code uses the resolved theme.

### 13.3 Fonts

- OS fonts are read at run time; no text font is bundled, and egui's `default_fonts` are off
  (their fonts are OFL-1.1 / Ubuntu Font Licence, outside §9.3).
  - Windows: Segoe UI → Malgun Gothic (Hangul) → Segoe UI Symbol; monospace Consolas.
  - Linux: Noto Sans CJK KR (or NanumGothic) → DejaVu Sans; monospace DejaVu Sans Mono.
  - If none exist, any `.ttf` / `.otf` in the font folders is used and a warning is logged.
- The one embedded font is a subset of the lucide icon font (ISC, partly MIT), generated by
  `scripts/egui/gen-icon-font.mjs`.

### 13.4 Settings and data folder

- UI settings (language, theme, log dock height, log buffer size, scanner options and filters,
  radar settings, beacon inputs, …) are kept in `ui-settings.json` in the data folder, with a
  `schemaVersion` (§9.4). A broken file or field falls back to its default with a warning.
- Data folder: `dirs::data_dir()` + `com.dhplab.bleworker` — `%APPDATA%\com.dhplab.bleworker` on
  Windows, `$XDG_DATA_HOME/com.dhplab.bleworker` (usually `~/.local/share/com.dhplab.bleworker`)
  on Linux. It holds the definitions, macros, peripheral profiles, UI settings and the diagnostic
  logs (`logs/`). If the OS reports no data folder, a folder in the temp directory is used.

## 14. Screen state (`model/`)

- Screen state and pure logic live in `crates/app-egui/src/model/`: plain structs without egui
  types, unit tested. `Model::apply` folds one backend event into the state.
- What ble-core already provides is not reimplemented (value decoding `parser.rs`, byte patterns
  `pattern.rs`, log filtering `logbook::CompiledFilter`). The shared vectors
  `testdata/parser_vectors.json` stay the reference for decoding.
- The name tables are generated (§5), never ported or typed in by hand.
- Drawing code (`features/`) reads the model and returns actions that are applied after the frame,
  so no command or model change happens while the model is borrowed for display.
