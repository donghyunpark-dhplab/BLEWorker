//! Desktop integration: showing a folder in the system file manager ("open data folder",
//! ARCHITECTURE §9.4). Windows: Explorer. Linux: the XDG desktop portal's `OpenDirectory`
//! ([`crate::portal`]), falling back to `xdg-open` when there is no portal.

use std::path::Path;

/// Opens `dir` in the file manager. The error text is shown as the toast detail.
pub async fn open_folder(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("{}: not a folder", dir.display()));
    }
    #[cfg(windows)]
    {
        spawn_detached("explorer.exe", dir)
    }
    #[cfg(target_os = "linux")]
    {
        let portal = match crate::portal::session().await {
            Ok(conn) => crate::portal::open_directory(&conn, dir).await,
            Err(e) => Err(e),
        };
        match portal {
            Ok(()) => Ok(()),
            Err(e) => {
                tracing::info!("open folder: {e}; trying xdg-open");
                spawn_detached("xdg-open", dir).map_err(|x| format!("{e}; {x}"))
            }
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Err("opening folders is not supported on this platform".to_owned())
    }
}

/// Starts `program <dir>` without waiting for it (reaped on a helper thread).
#[cfg(any(windows, target_os = "linux"))]
fn spawn_detached(program: &str, dir: &Path) -> Result<(), String> {
    let mut child = std::process::Command::new(program)
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
