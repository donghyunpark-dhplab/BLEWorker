# Building BLEWorker

BLEWorker is a Cargo workspace with two crates:

- `crates/ble-core`: the backend library (WinRT on Windows, BlueZ over D-Bus on Linux, and a
  simulated backend behind the `sim` feature). It also has the `blectl` example, a command-line
  tool for testing against real hardware.
- `crates/app-egui`: the desktop app (cargo package `app-egui`, executable `bleworker`).

The design is described in [ARCHITECTURE.md](ARCHITECTURE.md).

## Prerequisites

### All platforms

- Rust stable via rustup. The app needs **Rust 1.95 or newer** (`rust-version` of `app-egui`; egui /
  eframe 0.37). `ble-core` alone builds with Rust 1.89 (the workspace `rust-version`).
- Node.js 22 or newer, **only** if you run the generator scripts below. They use Node's built-in
  modules only; there is no `npm install`.

### Windows

- Windows 10 version 2004 or later, or Windows 11.
- The MSVC toolchain (`x86_64-pc-windows-msvc`): Visual Studio 2022 or the Build Tools for Visual
  Studio 2022 with the "Desktop development with C++" workload, including a Windows SDK. The SDK's
  resource compiler (`rc.exe`) embeds the app icon and version information into the executable
  (`crates/app-egui/build.rs`).

### Linux

- The usual Rust toolchain setup with a C linker (for example `build-essential` on Ubuntu). No
  development packages of C libraries are needed: there is no libdbus, GTK or ALSA dependency, and
  the Wayland / X11 / OpenGL libraries are loaded at run time.
- To run the app:
  - BlueZ (`bluetoothd`) running on the system D-Bus, with an adapter. Without it the app still
    starts and shows that no adapter is available.
  - A desktop session (Wayland or X11) with working OpenGL drivers.
  - Fonts: Noto Sans CJK or NanumGothic for Korean, DejaVu Sans / DejaVu Sans Mono (any installed
    `.ttf` / `.otf` is used as a fallback).
  - Optional: an XDG desktop portal for the save / open dialogs and "open data folder" (without one
    the app asks for a path itself), and one of `pw-play`, `paplay` or `aplay` for the finder beep.
- To run the D-Bus based tests: `dbus-daemon` (those tests are skipped without it).

## Build and run

```sh
cargo build -p app-egui --release        # target/release/bleworker (bleworker.exe on Windows)
cargo run -p app-egui --release          # run with the platform Bluetooth backend
```

The release build on Windows has no console window. Debug builds also log to stderr.

On Windows, `.cargo/config.toml` links the C runtime (VC++ runtime and UCRT) statically
(`+crt-static`), so `bleworker.exe` runs without the Visual C++ Redistributable. `RUSTFLAGS` or
`CARGO_ENCODED_RUSTFLAGS` in the environment replace that setting: build from the repository root
without them.

### Simulator

The `sim` feature adds a simulated adapter with virtual devices, so the whole UI can be used
without Bluetooth hardware:

```sh
cargo run -p app-egui --features sim -- --sim                       # 18 virtual devices
cargo run -p app-egui --features sim -- --sim-stress 200            # plus 200 load-test devices (implies --sim)
cargo run -p app-egui --features sim -- --sim-no-peripheral         # adapter without the Peripheral role (implies --sim)
```

`--sim-stress=200` works as well. In a build without the `sim` feature these flags are ignored
with a warning and the platform backend is used.

### Choosing the adapter on Linux

With several adapters, BLEWorker uses the first powered one. To pick one:

```sh
BLEWORKER_ADAPTER=hci1 cargo run -p app-egui --release
```

## Tests and checks

```sh
cargo fmt --all -- --check

cargo test -p ble-core --features sim
cargo test -p app-egui --features sim

# Clippy, every combination must pass with -D warnings:
cargo clippy -p ble-core --all-targets -- -D warnings
cargo clippy -p ble-core --all-targets --features sim -- -D warnings
cargo clippy -p app-egui --all-targets -- -D warnings
cargo clippy -p app-egui --all-targets --features sim -- -D warnings
```

On Linux, also check the Windows code with the same four clippy commands plus
`--target x86_64-pc-windows-msvc` (after `rustup target add x86_64-pc-windows-msvc`). This only
type-checks, so it needs no Windows SDK. On Windows, the Linux backend is not compiled.

### Hardware tests (Linux)

The BlueZ hardware tests are `#[ignore]`d and only run when asked for. `tests/bluez.rs` only
receives advertisements; `bluez_central.rs` and `bluez_peripheral.rs` connect and advertise between
two local adapters (see each file's header for its setup). Do not point them at other people's
devices.

```sh
BLEWORKER_BLUEZ_TEST=1 BLEWORKER_ADAPTER=hci1 cargo test -p ble-core --test bluez -- --ignored --nocapture
```

### blectl

`blectl` drives `ble-core` from the command line (scan, connect, read, write, subscribe, pair,
peripheral, beacon, and multi-step sessions):

```sh
cargo run -p ble-core --example blectl -- adapter
cargo run -p ble-core --example blectl -- scan 5
cargo run -p ble-core --features sim --example blectl -- --sim session 00:00:5E:00:53:01 "read 2a00"
```

The full command list is in the header of `crates/ble-core/examples/blectl.rs`.

## Generators

The scripts under `scripts/` need Node.js 22+ and nothing else.

### Bluetooth SIG name tables

The app shows names for company identifiers, GATT services / characteristics / descriptors, AD types
and appearance values from tables in `crates/app-egui/src/names/*.gen.rs`, generated from the
Bluetooth SIG Assigned Numbers.

**This source release ships stub tables without the SIG data.** The SIG's YAML files state that they
are proprietary to the Bluetooth SIG and that furnishing them does not grant any licence, so they
are not redistributed here. With the stub tables the app builds and works, but shows numbers
instead of names (for example company `0x0059` instead of the company name, or a UUID without its
service name). The tests that check the real table contents skip themselves.

To build with the names, download the YAML files yourself and generate the tables:

```sh
git clone --depth 1 https://bitbucket.org/bluetooth-SIG/public.git <sig-folder>
node scripts/gen-sig-tables.mjs <sig-folder>/assigned_numbers
```

The argument is the `assigned_numbers/` folder of the SIG repository, or a flat folder with the
eight files the script lists in its header. The script overwrites `company_ids.gen.rs`,
`gatt_names.gen.rs` and `ad_types.gen.rs`; rebuild the app afterwards. Only numbers and names are
taken from the files.

To go back to the stub tables:

```sh
node scripts/gen-sig-tables.mjs --stub
```

The curated UUID aliases (`names/uuid_aliases.rs`, for example 0xFEAA → Eddystone or the Nordic
UART Service) are part of the source and do not depend on the SIG tables.

### Icon font

`crates/app-egui/assets/icons/lucide-subset.ttf` is a subset of the lucide icon font, and
`crates/app-egui/src/widgets/lucide.gen.rs` maps icon names to its characters. Both are committed;
you only need the generator to add an icon or to verify the files.

The source is the npm package `lucide-static` at the version pinned in the script (currently
1.82.0). Download the package tarball into a folder outside the repository and unpack it, for
example:

```sh
curl -LO https://registry.npmjs.org/lucide-static/-/lucide-static-1.82.0.tgz
tar xzf lucide-static-1.82.0.tgz        # → package/
node scripts/egui/gen-icon-font.mjs --source <path>/package             # regenerate
node scripts/egui/gen-icon-font.mjs --check                             # verify the committed files
node scripts/egui/gen-icon-font.mjs --check --source <path>/package     # also rebuild and compare
```

The script checks the SHA-256 of the package's `font/lucide.ttf`, so every run starts from the same
bytes. To add an icon, add it to the `ICONS` list in the script.

### Third-party notices

`THIRD-PARTY-NOTICES.txt` in the repository root lists the licences of every dependency compiled
into the app, for Windows x86_64 and Linux x86_64. It is generated, and the dependency licences are
audited against the project's licence policy ([ARCHITECTURE.md §9.3](ARCHITECTURE.md#93-dependency-licences)):

```sh
node scripts/gen-third-party-notices.mjs            # audit and rewrite THIRD-PARTY-NOTICES.txt
node scripts/gen-third-party-notices.mjs --check    # audit only; fails on findings or a stale file
```

It needs `cargo` and `rustc` in `PATH`. Run it after changing dependencies or their features.
Licence texts that a dependency's package does not include are kept in `third-party/`; see
[third-party/README.md](../third-party/README.md).

## Packaging

Release packages are built with the `sim` feature and the stub SIG tables of the public source.
Output goes to `dist/`.

- **Linux** (on Ubuntu/Debian x86_64; prerequisites in the script header):

  ```sh
  bash installer/build-linux.sh              # .deb and AppImage
  bash installer/build-linux.sh --deb        # or only one of them
  bash installer/build-linux.sh --appimage
  ```

  It links against glibc 2.35 with `cargo-zigbuild` (Ubuntu 22.04+, Debian 12+) and checks it,
  runs the third-party notices check, and packages `dist/BLEWorker-<version>-linux-x64.deb` (with
  `cargo-deb`, metadata in `crates/app-egui/Cargo.toml`) and
  `dist/BLEWorker-<version>-linux-x64.AppImage`. zig, appimagetool, the AppImage runtime and the
  libraries bundled in the AppImage (`libxkbcommon`, `libxkbcommon-x11`, `libxcb-xkb` from
  Ubuntu 22.04, used only when the system lacks `libxkbcommon-x11`) are downloaded at pinned
  versions and checked by SHA-256. Desktop entry, AppStream metadata and `AppRun` are in
  `packaging/linux/`.
- **Windows:** `installer/build.ps1` builds the Inno Setup installer and the portable zip. It stops
  when `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS` is set, and after the release build
  `installer/check-imports.ps1` checks that `bleworker.exe` imports no C runtime DLL.

Release files are named `BLEWorker-<version>-<os>-x64` with the format's extension (`-setup.exe`,
`.zip`, `.deb`, `.AppImage`).

## Where data is stored

The app data folder is:

| OS | Folder |
|---|---|
| Windows | `%APPDATA%\com.dhplab.bleworker` |
| Linux | `$XDG_DATA_HOME/com.dhplab.bleworker` (usually `~/.local/share/com.dhplab.bleworker`) |

It contains:

- `definitions.json`, `macros.json`, `peripheral_profiles.json`: your definitions, macros and
  Peripheral profiles. A file that cannot be read is kept as `.bak` and the defaults are used.
- `ui-settings.json`: language, theme, layout and other UI settings.
- `logs/`: the app's diagnostic log (rotated daily, 14 files kept). The packet log is not written
  here; it is kept in memory unless you record or export it.

The Settings tab shows the folder and can open it. Delete the folder to reset the app.
