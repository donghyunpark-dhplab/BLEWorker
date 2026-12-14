//! File dialogs of the JSON import / export: the native
//! IFileDialog via `rfd` on Windows; on Linux the XDG desktop portal's FileChooser through our
//! own zbus client ([`crate::portal`]: no libdbus, GTK or zenity). Without a portal the screen
//! asks for the path in an in-app dialog ([`FilePick::AskInApp`], [`path_prompt`]). Dialogs run
//! on the runtime; the UI polls the returned [`Pending`] like any core command.
//!
//! The file contents are read / written by the core (`fs_read_text` / `fs_write_text`), which
//! only touches paths the user picked here.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Key};

use ble_core::CoreError;

use crate::bridge::{Bridge, Pending};
use crate::i18n::t;
use crate::widgets::editor::{self, FieldStyle};
use worker_ui::dialog::Answer;

/// Outcome of an open / save dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilePick {
    Picked(PathBuf),
    Cancelled,
    /// No system dialog available: ask for the path in the app, starting from this one.
    /// (Windows always has its native dialog.)
    #[cfg_attr(windows, allow(dead_code))]
    AskInApp(PathBuf),
}

/// Where the in-app prompt starts: the documents folder (else home, else the current folder).
pub fn default_dir() -> PathBuf {
    dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_default()
}

/// `name` with characters Windows / Linux file names cannot hold replaced by `_`
/// (`macro.name.replace(/[\\/:*?"<>|]+/g, "_") || "macro"`).
pub fn safe_file_name(name: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut in_bad_run = false;
    for c in name.chars() {
        if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            if !in_bad_run {
                out.push('_');
            }
            in_bad_run = true;
        } else {
            out.push(c);
            in_bad_run = false;
        }
    }
    if out.is_empty() {
        fallback.to_owned()
    } else {
        out
    }
}

/// Asks for a JSON file to read. `parent` makes the dialog modal to the app window where the
/// platform supports it (Windows).
pub fn pick_open_json(bridge: &Bridge, parent: Option<&eframe::Frame>) -> Pending<FilePick> {
    #[cfg(windows)]
    {
        let mut dialog = rfd::AsyncFileDialog::new().add_filter("JSON", &["json"]);
        if let Some(frame) = parent {
            dialog = dialog.set_parent(frame);
        }
        bridge.call(move |_core| async move {
            Ok(match dialog.pick_file().await {
                Some(h) => FilePick::Picked(h.path().to_path_buf()),
                None => FilePick::Cancelled,
            })
        })
    }

    #[cfg(target_os = "linux")]
    {
        // A portal dialog cannot be parented to an X11/Wayland window without exporting a
        // handle; it is still modal to the app's session.
        let _ = parent;
        let opts = crate::portal::OpenFileOptions {
            title: t("common.import").into_owned(),
            current_folder: None,
            filters: vec![("JSON".to_owned(), vec!["*.json".to_owned()])],
        };
        bridge.call(move |_core| async move {
            let picked = match crate::portal::session().await {
                Ok(conn) => crate::portal::open_file(&conn, &opts).await,
                Err(e) => Err(e),
            };
            Ok(from_portal(picked, "open dialog", default_dir()))
        })
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = parent;
        bridge.call(move |_core| async move { Ok(FilePick::AskInApp(default_dir())) })
    }
}

/// Asks for a destination JSON file, suggesting `file_name`.
pub fn pick_save_json(
    bridge: &Bridge,
    parent: Option<&eframe::Frame>,
    file_name: &str,
) -> Pending<FilePick> {
    let name = file_name.to_owned();
    let fallback = default_dir().join(&name);

    #[cfg(windows)]
    {
        let _ = fallback;
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_file_name(name)
            .add_filter("JSON", &["json"]);
        if let Some(frame) = parent {
            dialog = dialog.set_parent(frame);
        }
        bridge.call(move |_core| async move {
            Ok(match dialog.save_file().await {
                Some(h) => FilePick::Picked(h.path().to_path_buf()),
                None => FilePick::Cancelled,
            })
        })
    }

    #[cfg(target_os = "linux")]
    {
        let _ = parent;
        let opts = crate::portal::SaveFileOptions {
            title: t("common.export").into_owned(),
            current_name: name,
            current_folder: None,
            filters: vec![("JSON".to_owned(), vec!["*.json".to_owned()])],
        };
        bridge.call(move |_core| async move {
            let picked = match crate::portal::session().await {
                Ok(conn) => crate::portal::save_file(&conn, &opts).await,
                Err(e) => Err(e),
            };
            Ok(from_portal(picked, "save dialog", fallback))
        })
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (parent, name);
        bridge.call(move |_core| async move { Ok(FilePick::AskInApp(fallback)) })
    }
}

/// Portal answer → pick; a missing / failing portal falls back to the in-app prompt (the
/// failure is logged, never silently dropped).
#[cfg(target_os = "linux")]
fn from_portal(
    picked: Result<Option<PathBuf>, crate::portal::PortalError>,
    what: &str,
    fallback: PathBuf,
) -> FilePick {
    match picked {
        Ok(Some(p)) => FilePick::Picked(p),
        Ok(None) => FilePick::Cancelled,
        Err(e) => {
            tracing::warn!("{what}: {e}; asking for the path in the app");
            FilePick::AskInApp(fallback)
        }
    }
}

// ───────────────────────────── in-app path prompt ─────────────────────────────

/// State of the in-app path dialog.
#[derive(Debug, Clone)]
pub struct PathPrompt {
    pub text: String,
    /// Focus the text field on the frame after opening.
    focus: bool,
}

impl PathPrompt {
    pub fn new(start: &Path) -> PathPrompt {
        PathPrompt {
            text: start.display().to_string(),
            focus: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptResult {
    Submit(PathBuf),
    Cancel,
}

/// "Enter the path" dialog for systems without a file dialog. `Some` once decided.
pub fn path_prompt(
    ctx: &egui::Context,
    id_salt: &str,
    title: &str,
    hint: &str,
    ok_label: &str,
    prompt: &mut PathPrompt,
) -> Option<PromptResult> {
    let p = crate::theme::current(ctx);
    let can = !prompt.text.trim().is_empty();
    let blocked = (!can).then(|| t("common.blocked_enterPath"));
    let (enter, answer) = editor::card(
        ctx,
        id_salt,
        520.0,
        title,
        ok_label,
        blocked.as_deref(),
        |ui| {
            let mut enter = false;
            ui.add(egui::Label::new(egui::RichText::new(hint).color(p.fg_muted)).wrap());
            ui.add_space(6.0);
            let edit = editor::text_field(ui, &mut prompt.text, FieldStyle::default().mono());
            if prompt.focus {
                edit.request_focus();
                prompt.focus = false;
            }
            if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                enter = true;
            }
            enter
        },
    );
    let submit = PromptResult::Submit(PathBuf::from(prompt.text.trim()));
    let out = match answer {
        Some(Answer::Primary) => Some(submit),
        Some(Answer::Cancel) => Some(PromptResult::Cancel),
        None if enter == Some(true) => Some(submit),
        None => None,
    };
    match out {
        Some(PromptResult::Submit(p)) if p.as_os_str().is_empty() => None,
        other => other,
    }
}

// ───────────────────────────── import / export flow ─────────────────────────────

#[derive(Debug, Clone)]
enum Wanted {
    Import,
    Export { file_name: String, content: String },
}

/// What a finished step of the flow tells the screen.
#[derive(Debug)]
pub enum FileEvent {
    /// The chosen file was read (`path` as shown to the user).
    Imported {
        path: String,
        text: String,
    },
    /// The export file was written.
    Exported {
        path: String,
    },
    /// `fs_read_text` / `fs_write_text` failed.
    ReadFailed(CoreError),
    WriteFailed(CoreError),
}

/// Import / export state machine shared by the Macros and Definitions screens:
/// request → system dialog (or in-app path prompt) → `fs_read_text` / `fs_write_text`.
/// Every step is a [`Pending`] polled once per frame; nothing blocks the UI thread.
#[derive(Default)]
pub struct FileFlow {
    wanted: Option<Wanted>,
    dialog: Option<(Wanted, Pending<FilePick>)>,
    prompt: Option<(Wanted, PathPrompt)>,
    read: Option<(String, Pending<String>)>,
    write: Option<(String, Pending<()>)>,
}

impl FileFlow {
    /// Ask for a file to import (the dialog opens at the end of the frame).
    pub fn request_import(&mut self) {
        if !self.busy() {
            self.wanted = Some(Wanted::Import);
        }
    }

    /// Ask for a destination and write `content` there.
    pub fn request_export(&mut self, file_name: String, content: String) {
        if !self.busy() {
            self.wanted = Some(Wanted::Export { file_name, content });
        }
    }

    /// The in-app path prompt (a card) is open.
    pub fn prompt_open(&self) -> bool {
        self.prompt.is_some()
    }

    /// A request, dialog, prompt, read or write is under way.
    pub fn busy(&self) -> bool {
        self.wanted.is_some()
            || self.dialog.is_some()
            || self.prompt.is_some()
            || self.read.is_some()
            || self.write.is_some()
    }

    /// Opens a requested dialog. Called by the shell after drawing, with the window (dialog
    /// parent); no-op when nothing was requested.
    pub fn open_dialogs(&mut self, bridge: &Bridge, frame: Option<&eframe::Frame>) {
        let Some(wanted) = self.wanted.take() else {
            return;
        };
        let pending = match &wanted {
            Wanted::Import => pick_open_json(bridge, frame),
            Wanted::Export { file_name, .. } => pick_save_json(bridge, frame, file_name),
        };
        self.dialog = Some((wanted, pending));
    }

    /// Advances the flow; returns what finished this frame.
    pub fn poll(&mut self, bridge: &Bridge) -> Vec<FileEvent> {
        let mut events = Vec::new();
        if let Some((wanted, pending)) = &mut self.dialog
            && let Some(result) = pending.poll()
        {
            let wanted = wanted.clone();
            self.dialog = None;
            match result {
                Ok(FilePick::Picked(path)) => self.start(bridge, wanted, &path),
                Ok(FilePick::Cancelled) => {}
                Ok(FilePick::AskInApp(start)) => {
                    self.prompt = Some((wanted, PathPrompt::new(&start)));
                }
                // The dialog task cannot fail (it maps its errors to `AskInApp`); report it
                // anyway rather than swallow it.
                Err(e) => events.push(match wanted {
                    Wanted::Import => FileEvent::ReadFailed(e),
                    Wanted::Export { .. } => FileEvent::WriteFailed(e),
                }),
            }
        }
        if let Some((path, pending)) = &mut self.read
            && let Some(result) = pending.poll()
        {
            let path = std::mem::take(path);
            self.read = None;
            events.push(match result {
                Ok(text) => FileEvent::Imported { path, text },
                Err(e) => FileEvent::ReadFailed(e),
            });
        }
        if let Some((path, pending)) = &mut self.write
            && let Some(result) = pending.poll()
        {
            let path = std::mem::take(path);
            self.write = None;
            events.push(match result {
                Ok(()) => FileEvent::Exported { path },
                Err(e) => FileEvent::WriteFailed(e),
            });
        }
        events
    }

    /// The in-app path dialog, when the system has no file dialog. `import_title` / `import_hint`
    /// are i18n keys of the import variant's texts.
    pub fn show_prompt(
        &mut self,
        ctx: &egui::Context,
        bridge: &Bridge,
        import_title: &str,
        import_hint: &str,
    ) {
        let Some((wanted, prompt)) = &mut self.prompt else {
            return;
        };
        let (title, hint, ok) = match wanted {
            Wanted::Import => (t(import_title), t(import_hint), t("common.import")),
            Wanted::Export { .. } => (
                t("log.savePathTitle"),
                t("log.savePathHint"),
                t("common.save"),
            ),
        };
        match path_prompt(ctx, "file_flow_path", &title, &hint, &ok, prompt) {
            Some(PromptResult::Submit(path)) => {
                if let Some((wanted, _)) = self.prompt.take() {
                    self.start(bridge, wanted, &path);
                }
            }
            Some(PromptResult::Cancel) => self.prompt = None,
            None => {}
        }
    }

    fn start(&mut self, bridge: &Bridge, wanted: Wanted, path: &Path) {
        let path_text = path.display().to_string();
        match wanted {
            Wanted::Import => {
                let p = path_text.clone();
                self.read = Some((
                    path_text,
                    bridge.call(move |c| async move { c.fs_read_text(p).await }),
                ));
            }
            Wanted::Export { content, .. } => {
                let p = path_text.clone();
                self.write = Some((
                    path_text,
                    bridge.call(move |c| async move { c.fs_write_text(p, content).await }),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The in-app path prompt is a card over a scrim like the others (SRF-2); nothing is
    /// decided while the user has not answered.
    #[test]
    fn the_path_prompt_is_a_card() {
        let ctx = crate::widgets::test_util::test_ctx();
        let mut prompt = PathPrompt::new(Path::new("/tmp/x.json"));
        for _ in 0..3 {
            worker_ui::test_support::run_frame(&ctx, |ui| {
                assert!(path_prompt(ui.ctx(), "t", "Title", "Hint", "Save", &mut prompt).is_none());
            });
        }
        assert!(worker_ui::card::is_open(&ctx));
    }

    #[test]
    fn file_names_are_made_safe() {
        assert_eq!(safe_file_name("Echo test", "macro"), "Echo test");
        assert_eq!(safe_file_name("a/b\\c:d", "macro"), "a_b_c_d");
        assert_eq!(
            safe_file_name("a?*<>b", "macro"),
            "a_b",
            "a run becomes one underscore"
        );
        assert_eq!(safe_file_name("", "macro"), "macro");
    }

    #[test]
    fn prompt_starts_at_the_suggested_path() {
        let p = PathPrompt::new(Path::new("/tmp/x.json"));
        assert_eq!(p.text, "/tmp/x.json");
        assert!(p.focus);
    }

    // ── import / export through the real bridge (Null backend), fixed paths ──

    use std::time::{Duration, Instant};

    use crate::bridge::Backend;
    use crate::model::defs::edit::{DefsDraft, parse_defs_import, serialize_defs};
    use crate::model::macros::edit::{
        MacroDraft, StepDraft, new_macro, parse_macros_import, serialize_macros, to_macro_def,
    };

    fn test_bridge(name: &str) -> (Bridge, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("app-egui-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let bridge = Bridge::start(dir.clone(), egui::Context::default(), Backend::Null)
            .expect("bridge starts");
        (bridge, dir)
    }

    fn drain(flow: &mut FileFlow, bridge: &Bridge) -> Vec<FileEvent> {
        let t0 = Instant::now();
        loop {
            let events = flow.poll(bridge);
            if !events.is_empty() {
                return events;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "file flow did not finish"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn exports_and_imports_macros_through_the_core() {
        let (bridge, dir) = test_bridge("macros");
        let path = dir.join("macros.json");
        let mut m = new_macro("Echo");
        m.steps = vec![StepDraft::Delay { ms: 10.0 }];
        let def = to_macro_def(&MacroDraft { repeat: 2.0, ..m }).expect("valid");
        let content = serialize_macros(std::slice::from_ref(&def)).expect("serializes");

        let mut flow = FileFlow::default();
        flow.start(
            &bridge,
            Wanted::Export {
                file_name: "macros.json".into(),
                content: content.clone(),
            },
            &path,
        );
        assert!(flow.busy());
        match drain(&mut flow, &bridge).as_slice() {
            [FileEvent::Exported { path: p }] => assert_eq!(p, &path.display().to_string()),
            other => panic!("{other:?}"),
        }
        assert!(!flow.busy());
        assert_eq!(std::fs::read_to_string(&path).expect("written"), content);

        flow.start(&bridge, Wanted::Import, &path);
        let events = drain(&mut flow, &bridge);
        let [FileEvent::Imported { text, .. }] = events.as_slice() else {
            panic!("{events:?}");
        };
        let r = parse_macros_import(text).expect("parses");
        assert_eq!(r.accepted, vec![def]);
        assert!(r.rejected.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exports_and_imports_definitions_through_the_core() {
        let (bridge, dir) = test_bridge("defs");
        let path = dir.join("defs.json");
        let defs = DefsDraft {
            uuid_names: vec![crate::model::defs::edit::UuidNameDraft {
                uuid: "fff0".into(),
                name: "Vendor".into(),
                kind: ble_core::types::UuidKind::Service,
            }],
            parsers: vec![],
        };
        let mut flow = FileFlow::default();
        flow.start(
            &bridge,
            Wanted::Export {
                file_name: "defs.json".into(),
                content: serialize_defs(&defs),
            },
            &path,
        );
        assert!(matches!(
            drain(&mut flow, &bridge).as_slice(),
            [FileEvent::Exported { .. }]
        ));
        flow.start(&bridge, Wanted::Import, &path);
        let events = drain(&mut flow, &bridge);
        let [FileEvent::Imported { text, .. }] = events.as_slice() else {
            panic!("{events:?}");
        };
        let r = parse_defs_import(text).expect("parses");
        assert_eq!(r.defs.uuid_names.len(), 1);
        assert_eq!(
            r.defs.uuid_names[0].uuid,
            "0000fff0-0000-1000-8000-00805f9b34fb"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_import_file_and_an_unwritable_export_are_reported() {
        let (bridge, dir) = test_bridge("errors");
        let mut flow = FileFlow::default();
        flow.start(&bridge, Wanted::Import, &dir.join("nope.json"));
        assert!(matches!(
            drain(&mut flow, &bridge).as_slice(),
            [FileEvent::ReadFailed(_)]
        ));
        // The target folder does not exist.
        flow.start(
            &bridge,
            Wanted::Export {
                file_name: "x.json".into(),
                content: "{}".into(),
            },
            &dir.join("no-such-dir").join("x.json"),
        );
        assert!(matches!(
            drain(&mut flow, &bridge).as_slice(),
            [FileEvent::WriteFailed(_)]
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn requests_are_ignored_while_busy() {
        let mut flow = FileFlow::default();
        flow.request_import();
        assert!(flow.busy());
        flow.request_export("a.json".into(), "{}".into());
        assert!(
            matches!(flow.wanted, Some(Wanted::Import)),
            "the first request stays"
        );
    }
}
