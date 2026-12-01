# BLEWorker

A desktop tool for developing and debugging Bluetooth Low Energy (BLE) devices, apps and firmware,
for Windows and Linux. The PC can act as a **Central** (scan, connect, GATT operations) and as a
**Peripheral** (virtual GATT server and beacon). Written in Rust with an egui UI; it talks to the
operating system's own Bluetooth stack (WinRT on Windows, BlueZ on Linux).

The UI is available in English and Korean, with system, dark and light themes. BLEWorker sends
nothing over the network: no update checks, no telemetry.

## Features

| Screen | What it does |
|---|---|
| **Scanner** | Active / Passive scanning, extended advertising · device table with name, address, RSSI, advertising interval and manufacturer · filters and sorting · detail panel: decoded AD structures and raw bytes, Manufacturer Data with company name, iBeacon and Eddystone decoding, RSSI chart · manufacturer inferred from member service UUIDs when there is no Manufacturer Data |
| **Radar / Find** | Nearby devices on a radar by estimated distance from RSSI (BLE carries no direction, so only the distance is meaningful; the angle is a fixed per-device placement) · **Find** mode for one device: smoothed RSSI, best value, closer / farther trend, 60-second chart and an optional beep that speeds up as the signal gets stronger |
| **Connections / GATT** | Several connections at once · service / characteristic / descriptor tree with names · Read, Write (HEX, ASCII or decimal input), Write without response · Notify / Indicate subscriptions · latest and decoded values · descriptors · MTU · pairing (with PIN) and unpairing |
| **Peripheral** | Edit GATT server profiles (services, characteristics, properties, initial values) and run them as an advertised GATT server · live values, Notify sending, subscribers and recent client requests · responder rules (on a matching Write, notify an echo or a fixed value after a delay) · manufacturer-data beacon |
| **Macros** | Step sequences (connect, discover, write, read and check, subscribe, wait for a matching notification, delay) · repeat count, stop on error · pass / fail counts · JSON import / export |
| **Definitions** | Your own names for UUIDs · value parsers per characteristic (integer, float, bool, UTF-8 and HEX fields, endianness, bit fields) with a live preview, applied wherever values are shown · JSON import / export |
| **Packet log** | Every operation and value with a timestamp, below every screen · filters by role, direction, operation, address and text · HEX / ASCII / decoded detail · notes · export to CSV, JSONL or TXT · real-time recording to a JSONL file |

A simulated adapter with virtual devices (`--sim`, see [docs/BUILDING.md](docs/BUILDING.md#simulator))
lets you try every screen without Bluetooth hardware.

## Platforms

| | |
|---|---|
| Tested | Windows 11 x86_64 · Ubuntu 26.04 with BlueZ 5.85, x86_64 |
| Targets | Windows 10 version 2004 or later, Windows 11 · Linux with BlueZ 5.x (minimum Ubuntu 22.04 / BlueZ 5.64, provisional) |

There is no macOS build. Some features depend on the platform's Bluetooth stack (for example,
BlueZ always scans actively, and Windows fixes the advertised name of a GATT server to the PC name);
the app shows these limitations where they apply.

**Known issues:** on Windows, reconnecting to the same device can stall during service
discovery; both platforms have documented limitations. See
[KNOWN_ISSUES.md](KNOWN_ISSUES.md).

## Install

Download a package from the
[Releases page](https://github.com/donghyunpark-dhplab/BLEWorker/releases):

- **Windows:** `BLEWorker-<version>-windows-x64-setup.exe` (installs for the current user, no
  administrator rights needed), or the portable `BLEWorker-<version>-windows-x64.zip`. The files
  are not code-signed, so Windows SmartScreen may show a warning; choose
  **More info → Run anyway**.
- **Linux (x64):** the Debian package, for Ubuntu 22.04+ / Debian 12+ with BlueZ
  (`bluetoothd`) running:

  ```sh
  sudo apt install ./BLEWorker-<version>-linux-x64.deb
  ```

  or the AppImage, which needs no installation:

  ```sh
  chmod +x BLEWorker-<version>-linux-x64.AppImage
  ./BLEWorker-<version>-linux-x64.AppImage
  ```

Release builds include the simulator: `bleworker --sim` starts with virtual devices and no
Bluetooth hardware. Like the source, they show Bluetooth SIG numbers instead of names (for
example company `0x0059`); to build the app with names, see
[docs/BUILDING.md](docs/BUILDING.md#bluetooth-sig-name-tables).

## Getting started

To build from source, you need Rust 1.95 or newer; on Windows also the MSVC build tools
with a Windows SDK. Linux needs no C library development packages.

```sh
cargo run -p app-egui --release                       # real Bluetooth
cargo run -p app-egui --features sim -- --sim         # simulated devices, no hardware needed
```

On Linux, `bluetoothd` must be running. With several adapters, choose one with
`BLEWORKER_ADAPTER=hci1`.

Prerequisites per OS, tests, the simulator options and the generator scripts are described in
[docs/BUILDING.md](docs/BUILDING.md). The design is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

**Bluetooth SIG names.** This source release does not include the Bluetooth SIG Assigned Numbers
data, so out of the box the app shows numbers where it would show names (for example company
`0x0059` instead of the company name). You can generate the name tables yourself from the SIG's
published files; see [docs/BUILDING.md](docs/BUILDING.md#bluetooth-sig-name-tables).

## Data folder

Definitions, macros, Peripheral profiles, UI settings and the diagnostic log (`logs/`) are stored in:

- Windows: `%APPDATA%\com.dhplab.bleworker`
- Linux: `$XDG_DATA_HOME/com.dhplab.bleworker` (usually `~/.local/share/com.dhplab.bleworker`)

The Settings screen shows the folder and can open it.

## License

BLEWorker is licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
BLEWorker by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.

The BLEWorker name and the app icon (`crates/app-egui/assets/app-icon/`) are not covered by these
licences and may not be used for other products without permission.

Third-party components and their licences are listed in
[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).

## Trademarks

Bluetooth® is a registered trademark owned by Bluetooth SIG, Inc. BLEWorker is an independent
project and is not affiliated with, endorsed or certified by Bluetooth SIG.

Other names that appear in the app's UUID name table (for example Eddystone, Fast Pair, micro:bit,
Apple service names, FIDO and Matter) belong to their respective owners and are used only to
identify the corresponding services.
