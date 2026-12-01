//! Save dialogs: the native IFileDialog via `rfd`
//! on Windows; on Linux the XDG desktop portal's FileChooser through our own zbus client
//! ([`crate::portal`] — no libdbus, GTK or zenity). Without a portal the dock asks for the path
//! in an in-app dialog instead ([`SavePick::AskInApp`]). The dialog runs on the runtime; the UI
//! polls the returned [`Pending`] like any core command.

use std::path::PathBuf;

use ble_core::types::LogExportFormat;

use crate::bridge::{Bridge, Pending};
use crate::model::log::format::file_stamp;

/// Outcome of a save dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavePick {
    Picked(PathBuf),
    Cancelled,
    /// No system dialog available: ask for the path in the app, starting from this one.
    /// (Windows always has its native dialog.)
    #[cfg_attr(windows, allow(dead_code))]
    AskInApp(PathBuf),
}

pub fn extension(format: LogExportFormat) -> &'static str {
    match format {
        LogExportFormat::Csv => "csv",
        LogExportFormat::Jsonl => "jsonl",
        LogExportFormat::Txt => "txt",
    }
}

/// Filter name in the dialog (`FILTER_NAMES`; format names, not translated).
fn filter_name(format: LogExportFormat) -> &'static str {
    match format {
        LogExportFormat::Csv => "CSV",
        LogExportFormat::Jsonl => "JSON Lines",
        LogExportFormat::Txt => "Text",
    }
}

/// Default file name: `<base>-YYYYMMDD-HHMMSS.<ext>` (local time).
pub fn default_file_name(base: &str, format: LogExportFormat) -> String {
    format!(
        "{base}-{}.{}",
        file_stamp(chrono::Local::now()),
        extension(format)
    )
}

/// Suggested full path for the in-app fallback: the documents folder (else home, else the
/// current folder) + the default file name.
pub fn default_save_path(file_name: &str) -> PathBuf {
    dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_default()
        .join(file_name)
}

/// Asks for a destination file. `parent` makes the dialog modal to the app window where the
/// platform supports it (Windows).
pub fn pick_save_path(
    bridge: &Bridge,
    parent: Option<&eframe::Frame>,
    base: &str,
    format: LogExportFormat,
) -> Pending<SavePick> {
    let name = default_file_name(base, format);
    let fallback = default_save_path(&name);

    #[cfg(windows)]
    {
        let _ = fallback;
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_file_name(name)
            .add_filter(filter_name(format), &[extension(format)]);
        if let Some(frame) = parent {
            dialog = dialog.set_parent(frame);
        }
        bridge.call(move |_core| async move {
            Ok(match dialog.save_file().await {
                Some(h) => SavePick::Picked(h.path().to_path_buf()),
                None => SavePick::Cancelled,
            })
        })
    }

    #[cfg(target_os = "linux")]
    {
        // A portal dialog cannot be parented to an X11/Wayland window without exporting a
        // handle; it is still modal to the app's session.
        let _ = parent;
        let opts = crate::portal::SaveFileOptions {
            title: crate::i18n::t("log.savePathTitle").into_owned(),
            current_name: name,
            // Let the portal start where the user saved last.
            current_folder: None,
            filters: vec![(
                filter_name(format).to_owned(),
                vec![format!("*.{}", extension(format))],
            )],
        };
        bridge.call(move |_core| async move {
            let picked = match crate::portal::session().await {
                Ok(conn) => crate::portal::save_file(&conn, &opts).await,
                Err(e) => Err(e),
            };
            Ok(match picked {
                Ok(Some(p)) => SavePick::Picked(p),
                Ok(None) => SavePick::Cancelled,
                Err(e) => {
                    tracing::warn!("save dialog: {e}; asking for the path in the app");
                    SavePick::AskInApp(fallback)
                }
            })
        })
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (parent, name);
        bridge.call(move |_core| async move { Ok(SavePick::AskInApp(fallback)) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_names() {
        let n = default_file_name("bleworker-log", LogExportFormat::Csv);
        assert!(
            n.starts_with("bleworker-log-") && n.ends_with(".csv"),
            "{n}"
        );
        assert_eq!(n.len(), "bleworker-log-20260102-030405.csv".len());
        assert_eq!(extension(LogExportFormat::Jsonl), "jsonl");
        let p = default_save_path("x.csv");
        assert_eq!(p.file_name().and_then(|f| f.to_str()), Some("x.csv"));
    }
}
