# Known issues

> **Draft.** This list reflects testing so far and will change. Items marked
> *under investigation* have no confirmed cause yet.

Tested on Windows 11 x86_64 and on Ubuntu 26.04 with BlueZ 5.85 (x86_64). The design background is
in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) (§3.5 for Windows, §12.1 for Linux).

## Packet log

- **Macro marker not verified on real hardware**: log lines caused by a macro run carry a "Macro"
  chip (and an `origin` column in CSV exports, `[macro]` in text exports). The marker is passed
  from the macro engine to the Windows and Linux backends through the task that runs the
  operation; this was checked on the simulated backend and by reading the code, not on a real
  device. Lines the device or the OS causes (notifications, link loss, the MTU exchange after a
  connect) never carry the marker.

## Macros

- **The "passed" and "failed" counts of a macro run count repetitions** (iterations), not steps.
  A run of three steps where the second one fails shows "passed 0 / failed 1", next to a step
  counter that reads "3/3" done.
- **Macro run errors are shown in the backend's own words**, in English, also when the app is in
  Korean (for example "notFound: characteristic ...").

## Windows

### Platform limitations

These come from Windows and cannot be worked around in BLEWorker.

- **Peripheral (GATT server) advertising** (also listed in the app's Peripheral tab)
  - The advertised device name (Local Name) is the PC name and cannot be changed.
  - The advertising interval and payload cannot be set freely.
  - The GATT server is advertised from a random (resolvable private) address, not the PC's
    public Bluetooth address. Find it by its service UUID or by the computer name.
  - Windows may refuse to register some 16-bit SIG-reserved services (for example 0x1800, 0x1801,
    0x1812). Custom 128-bit UUIDs are recommended.
- **Service Changed (0x2A05)**: subscribing to its indications fails with "access denied":
  Windows does not let applications write that characteristic's CCCD.

### Open issues

- **Reconnecting can time out during service discovery** (*under investigation*). A connection
  attempt sometimes stops partway through GATT service discovery and fails with a connection
  timeout. It happens mostly when reconnecting to a device address that was connected before,
  and has occasionally been seen on a first connection. The link comes up, and Windows stops
  answering in the middle of discovery until the attempt is cancelled. Seen with Intel and
  MediaTek adapters. When the other device changes its address (for example a phone restarting
  its advertising), the next connection works. The same devices reconnect without problems on
  Linux.
- **Not yet verified on Windows hardware**: running macros against a real device. (Verified:
  pairing with numeric comparison and unpairing, with a phone; receiving notifications and
  indications from a Linux GATT server; the GATT server with a Linux Central: reads, writes with
  and without response, notifications and reconnects.)

## Linux (BlueZ)

### Platform limitations

These come from BlueZ and cannot be worked around in BLEWorker. The app shows them in the Scanner,
Connections and Peripheral tabs.

- **Scanning**
  - Scanning is always active; Passive scanning is not available.
  - Extended advertising cannot be switched on or off; it is received when the controller supports
    it.
  - Raw advertising bytes, the Scan Response distinction, the advertising type and the connectable
    flag are not available. The advertising data is shown as a list rebuilt from the values BlueZ
    parsed, and the other fields as "—". The "connectable only" filter is disabled.
  - RSSI updates arrive about 1–2 times per second per device, so advertising intervals and
    packet counts read lower than they really are.
- **Connections**
  - Only devices seen by a scan can be connected.
  - The CCCD (0x2902) cannot be written directly; use Subscribe, which sets it.
  - For a characteristic that supports both Notify and Indicate, Indicate cannot be forced: BlueZ
    always picks Notify.
  - GATT services cannot be re-read from the device (uncached); re-discovery uses BlueZ's cache.
  - The MTU can only be read, not requested.
  - Unpairing removes the device from BlueZ together with its bonding; it appears again after the
    next scan. If the other device keeps its own bond, remove it there too, or the next connection
    may fail.
- **Disconnecting**
  - A link that another application (or an earlier BLEWorker run) opened is not dropped by
    BLEWorker. BLEWorker uses the existing link, and "Disconnect" only closes its own use of it;
    the log suggests `bluetoothctl disconnect <address>` to drop the link.
  - A link that BLEWorker opened itself is dropped for the whole PC when you disconnect (or when
    the connection attempt fails, times out or is cancelled). BlueZ disconnects per device, not per
    application, so other applications using that device lose the link too.
  - Unpairing drops the link for the whole PC, whoever opened it.
- **Peripheral and beacon**
  - The advertised name is the profile name. The advertising interval (100–150 ms) is set only
    with BlueZ 5.77 or later; older versions advertise at the system default. Tx Power is not
    advertised.
  - A non-connectable beacon is sent from a random address (NRPA), not the adapter address.
  - Incoming pairing requests are handled by the system (desktop) Bluetooth agent, which asks the
    user. BLEWorker only answers pairings it starts itself.
- **Versions**: BLEWorker detects what the installed BlueZ supports and hides what is missing. All
  features need BlueZ 5.78 or later. The minimum supported version (provisionally Ubuntu 22.04 /
  BlueZ 5.64) has not been tested yet.

### Open issues

- **Not yet verified on Linux hardware**: running macros against a real device.
