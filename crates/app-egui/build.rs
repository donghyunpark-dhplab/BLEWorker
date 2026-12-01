//! Windows exe resources: the app icon and the version info shown in Explorer's
//! "Properties > Details".
//!
//! Runs only when the target is Windows AND the build host is Windows:
//! - `winresource` is a host-gated build dependency (`[target.'cfg(windows)'.build-dependencies]`;
//!   build dependencies are built for the host), so on a Linux host it is not compiled and the
//!   `#[cfg(windows)]` code below does not exist. `cargo clippy --target x86_64-pc-windows-msvc`
//!   on Linux therefore needs no resource compiler.
//! - on a Windows host the target is checked at run time (`CARGO_CFG_TARGET_OS`), so a build for
//!   another OS skips it.
//!
//! The icon is the company's `icon.ico`, used exactly as delivered (assets/app-icon/README.md).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/app-icon/icon.ico");
    #[cfg(windows)]
    embed_windows_resources();
}

#[cfg(windows)]
fn embed_windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/app-icon/icon.ico")
        .set("ProductName", "BLEWorker")
        .set("FileDescription", "BLEWorker")
        .set("CompanyName", "DHPLab Consulting")
        .set("LegalCopyright", "Copyright (c) 2026 DHPLab Consulting")
        .set("OriginalFilename", "bleworker.exe");
    res.compile()
        .expect("failed to compile the Windows resources (icon.ico, version info)");
}
