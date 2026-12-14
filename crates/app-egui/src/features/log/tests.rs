//! Log dock through the real bridge: export / recording / clear / note with fixed paths (file
//! dialogs cannot run headless), and (feature `sim`) the 1000 notifications/s UART stream with
//! the per-batch model cost and the cost of a dock frame over a full 50,000-entry buffer.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ble_core::types::{LogDir, LogExportFormat, LogFilter, LogOp};
use eframe::egui;

use super::{LogDock, SaveTarget};
use crate::bridge::{Backend, Bridge};
use crate::model::Model;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("app-egui-log-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("temp dir");
    d
}

/// Drains events into the model and polls the dock until `done` or the timeout.
fn pump(
    bridge: &Bridge,
    dock: &mut LogDock,
    model: &mut Model,
    mut done: impl FnMut(&LogDock, &Model) -> bool,
) {
    let t0 = Instant::now();
    loop {
        for ev in bridge.drain_events() {
            model.apply(ev);
        }
        dock.poll(bridge, model, t0.elapsed().as_secs_f64());
        if done(dock, model) {
            return;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn notes_export_recording_and_clear_through_the_bridge() {
    let dir = temp_dir("files");
    let ctx = egui::Context::default();
    let mut bridge = Bridge::start(dir.join("data"), ctx, Backend::Null).expect("bridge");
    let mut model = Model::default();
    let mut dock = LogDock::new(&bridge, &mut model);
    pump(&bridge, &mut dock, &mut model, |d, _| d.initial.is_none());

    // Recording: only entries after the start are written.
    let rec = dir.join("rec.jsonl");
    dock.start_file_command(&bridge, SaveTarget::Recording, rec.clone());
    pump(&bridge, &mut dock, &mut model, |d, m| {
        d.record.is_none() && m.log.recording_path.is_some()
    });
    for text in ["first", "second, with comma", "=1+2"] {
        let t = text.to_owned();
        let mut p = bridge.call(move |c| async move { c.log_note(t).await });
        pump(&bridge, &mut dock, &mut model, |_, _| p.poll().is_some());
    }
    pump(&bridge, &mut dock, &mut model, |_, m| m.log.total() == 3);
    let e = model.log.row(0).expect("row");
    assert_eq!((e.dir, e.op), (LogDir::Info, LogOp::Note));
    dock.start_recording(&bridge, None);
    pump(&bridge, &mut dock, &mut model, |d, m| {
        d.record.is_none() && m.log.recording_path.is_none()
    });
    let lines = std::fs::read_to_string(&rec).expect("recording");
    assert_eq!(lines.lines().count(), 3, "{lines}");
    assert!(lines.contains("\"message\":\"second, with comma\""));

    // Export with and without the current filter.
    for (format, name) in [
        (LogExportFormat::Csv, "all.csv"),
        (LogExportFormat::Jsonl, "all.jsonl"),
        (LogExportFormat::Txt, "all.txt"),
    ] {
        dock.export_filter = LogFilter::default();
        dock.start_file_command(&bridge, SaveTarget::Export(format), dir.join(name));
        pump(&bridge, &mut dock, &mut model, |d, _| d.export.is_none());
    }
    let csv = std::fs::read_to_string(dir.join("all.csv")).expect("csv");
    assert!(csv.starts_with('\u{feff}'), "BOM");
    assert_eq!(csv.lines().count(), 4, "header + 3 rows: {csv}");
    assert!(csv.contains("\"second, with comma\"") && csv.contains("'=1+2"));
    assert_eq!(
        std::fs::read_to_string(dir.join("all.jsonl"))
            .expect("jsonl")
            .lines()
            .count(),
        3
    );
    assert!(
        std::fs::read_to_string(dir.join("all.txt"))
            .expect("txt")
            .contains("system info note")
    );
    model.log.update_filter(|f| f.text = Some("second".into()));
    assert_eq!(model.log.view_len(), 1);
    dock.export_filter = model.log.filter().clone();
    dock.start_file_command(
        &bridge,
        SaveTarget::Export(LogExportFormat::Jsonl),
        dir.join("filtered.jsonl"),
    );
    pump(&bridge, &mut dock, &mut model, |d, _| d.export.is_none());
    let filtered = std::fs::read_to_string(dir.join("filtered.jsonl")).expect("filtered");
    assert_eq!(filtered.lines().count(), 1, "{filtered}");
    let successes = model
        .toasts
        .toasts()
        .iter()
        .filter(|t| t.kind == crate::model::toast::ToastKind::Success)
        .count();
    assert_eq!(successes, 4, "one toast per export");

    // A failing export becomes an error toast (directory as target).
    dock.start_file_command(
        &bridge,
        SaveTarget::Export(LogExportFormat::Csv),
        dir.clone(),
    );
    pump(&bridge, &mut dock, &mut model, |d, _| d.export.is_none());
    assert!(
        model
            .toasts
            .toasts()
            .iter()
            .any(|t| t.kind == crate::model::toast::ToastKind::Error)
    );

    // Clear empties the UI buffer; received keeps counting.
    dock.clear = Some(bridge.call(|c| async move { c.log_clear().await }));
    pump(&bridge, &mut dock, &mut model, |d, _| d.clear.is_none());
    assert_eq!(model.log.total(), 0);
    assert_eq!(model.log.received, 3);

    bridge.shutdown(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn initial_load_reapplies_the_stored_capacity() {
    let dir = temp_dir("capacity");
    let ctx = egui::Context::default();
    let mut bridge = Bridge::start(dir.clone(), ctx, Backend::Null).expect("bridge");
    // Entries logged before the dock starts are loaded by the initial query.
    for i in 0..5 {
        let mut p = bridge.call(move |c| async move { c.log_note(format!("n{i}")).await });
        let t0 = Instant::now();
        while p.poll().is_none() {
            assert!(t0.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let mut model = Model::default();
    model.log.set_capacity(3);
    let mut dock = LogDock::new(&bridge, &mut model);
    pump(&bridge, &mut dock, &mut model, |d, m| {
        d.initial.is_none() && m.log.total() == 3
    });
    assert_eq!(
        model.log.row(0).and_then(|e| e.message.clone()).as_deref(),
        Some("n2")
    );
    // The core accepted the capacity: a query for everything returns 3 entries.
    let mut q = bridge.call(|c| async move { c.log_query(None, 100, None).await });
    let mut got = None;
    pump(&bridge, &mut dock, &mut model, |_, _| {
        got = q.poll();
        got.is_some()
    });
    assert_eq!(got.and_then(|r| r.ok()).map(|v| v.len()), Some(3));
    assert!(model.toasts.toasts().is_empty(), "no errors");
    bridge.shutdown(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stress test: the sim UART stream (`AA02` → 1000 notifications/s) for a few seconds
/// through the bridge, then dock frames over a full buffer. Prints the measured costs
/// (`cargo test -p app-egui --features sim uart_stream -- --nocapture`).
#[cfg(feature = "sim")]
#[test]
fn uart_stream_stress() {
    use super::sim_demo::{UART_DEVICE, UART_RX, UART_TX, handle_of};
    use crate::model::log::UI_LOG_MAX;
    use crate::model::ui::DockModel;
    use ble_core::types::{LogEntry, SubscribeMode};

    let dir = temp_dir("stress");
    let ctx = egui::Context::default();
    let mut bridge =
        Bridge::start(dir.clone(), ctx, Backend::Sim { stress: None }).expect("bridge");
    let mut model = Model::default();
    let mut dock = LogDock::new(&bridge, &mut model);
    let mut setup = bridge.call(|c| async move {
        let info = c.central_connect(UART_DEVICE.into(), None).await?;
        let services = info.services.unwrap_or_default();
        let missing = || ble_core::CoreError::internal("no UART");
        let tx = handle_of(&services, UART_TX).ok_or_else(missing)?;
        let rx = handle_of(&services, UART_RX).ok_or_else(missing)?;
        c.central_subscribe(UART_DEVICE.into(), tx, SubscribeMode::Notify)
            .await?;
        c.central_write(UART_DEVICE.into(), rx, "AA02".into(), false)
            .await
    });
    pump(&bridge, &mut dock, &mut model, |_, _| {
        setup.poll().map(|r| r.expect("setup")).is_some()
    });

    let start_received = model.log.received;
    let t0 = Instant::now();
    let (mut batches, mut apply_total, mut apply_max) = (0u32, Duration::ZERO, Duration::ZERO);
    while t0.elapsed() < Duration::from_secs(3) {
        for ev in bridge.drain_events() {
            let is_log = matches!(ev, ble_core::CoreEvent::LogBatch(_));
            let a = Instant::now();
            model.apply(ev);
            if is_log {
                let d = a.elapsed();
                batches += 1;
                apply_total += d;
                apply_max = apply_max.max(d);
            }
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    let secs = t0.elapsed().as_secs_f64();
    let rate = (model.log.received - start_received) as f64 / secs;
    println!(
        "stream: {rate:.0} entries/s, {batches} batches, apply avg {:?} max {:?}",
        apply_total / batches.max(1),
        apply_max
    );
    assert!(
        rate > 700.0,
        "expected ~1000 notifications/s, got {rate:.0}"
    );

    // Stop the stream; from here on synthetic batches of the same shape (50 entries per
    // 50 ms = 1000/s) keep coming, so the frames below run against a full buffer.
    let mut stop = bridge.call(|c| async move { c.central_disconnect(UART_DEVICE.into()).await });
    pump(&bridge, &mut dock, &mut model, |_, _| stop.poll().is_some());
    for ev in bridge.drain_events() {
        model.apply(ev);
    }
    let template = model
        .log
        .row(model.log.view_len() - 1)
        .cloned()
        .expect("streamed rows");
    let mut seq = model.log.last_seq();
    let mut batch = |n: usize| -> Vec<LogEntry> {
        (0..n)
            .map(|i| {
                seq += 1;
                LogEntry {
                    seq,
                    dir: if i % 5 == 0 { LogDir::Tx } else { LogDir::Rx },
                    ..template.clone()
                }
            })
            .collect()
    };
    while model.log.total() < UI_LOG_MAX {
        model.log.ingest(batch(1000));
    }
    let a = Instant::now();
    model.log.ingest(batch(50));
    println!(
        "ingest of one 50-entry batch into a full buffer: {:?}",
        a.elapsed()
    );
    assert_eq!(
        model.log.total(),
        UI_LOG_MAX,
        "front eviction keeps the cap"
    );

    // Headless dock frames (layout + tessellation), like the app's paint path.
    let ui_ctx = egui::Context::default();
    crate::fonts::install(&ui_ctx);
    crate::theme::apply(&ui_ctx, crate::model::ui::ThemePreference::Dark);
    let p = crate::theme::palette(crate::model::ui::ResolvedTheme::Dark);
    let mut dock_model = DockModel::new(320.0, Some(false));
    let last_vertices = std::cell::Cell::new(0usize);
    let mut frame = |model: &mut Model, dock: &mut LogDock, entries: Vec<LogEntry>| -> Duration {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 360.0),
            )),
            ..Default::default()
        };
        let a = Instant::now();
        model.log.ingest(entries);
        let mut out = ui_ctx.run_ui(input, |ui| {
            dock.show(ui, &p, &bridge, model, &mut dock_model);
        });
        let meshes = ui_ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
        let vertices: usize = meshes
            .iter()
            .map(|m| match &m.primitive {
                egui::epaint::Primitive::Mesh(m) => m.vertices.len(),
                egui::epaint::Primitive::Callback(_) => 0,
            })
            .sum();
        last_vertices.set(vertices);
        out.textures_delta.clear(); // no GPU here
        a.elapsed()
    };
    let mut run = |model: &mut Model, dock: &mut LogDock, n: usize| -> (Duration, Duration) {
        let mut v: Vec<Duration> = (0..n).map(|_| frame(model, dock, batch(50))).collect();
        v.sort();
        (v[v.len() / 2], v[v.len() - 1])
    };
    run(&mut model, &mut dock, 5); // warm-up (font atlas, galley cache)
    let (med, max) = run(&mut model, &mut dock, 60);
    // Rows really were laid out (~15 rows × ~75 glyphs × 4 vertices), not an empty table.
    let drawn = last_vertices.get();
    assert!(drawn > 3_000, "only {drawn} vertices drawn");
    println!(
        "dock frame (ingest 50 + layout + tessellate), 50k buffer, following: median {med:?} max {max:?}"
    );
    model.log.select_row(model.log.row(10).map_or(0, |e| e.seq));
    let (pmed, pmax) = run(&mut model, &mut dock, 60);
    println!("same, paused with detail open: median {pmed:?} max {pmax:?}");
    // "Jump to latest" (an unbounded scroll request) must not break the next frame.
    model.log.set_autoscroll(true);
    dock.table.jump_to_latest();
    model.log.update_filter(|f| f.dirs = Some(vec![LogDir::Rx]));
    let (fmed, fmax) = run(&mut model, &mut dock, 60);
    println!("same, direction filter: median {fmed:?} max {fmax:?}");
    let a = Instant::now();
    model.log.update_filter(|f| f.text = Some("0a".into()));
    println!("filter change (text) over 50k entries: {:?}", a.elapsed());
    // Generous bound for unoptimized test builds on a loaded machine; the printout is the
    // measurement.
    assert!(med < Duration::from_millis(40), "median dock frame {med:?}");

    bridge.shutdown(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Headless frames: a row click while following new entries selects the row and pauses
/// following (regression: the stick-to-bottom move of that frame was taken for a user scroll
/// and re-enabled following); the paused rows stay in place while the full buffer evicts; the
/// "jump to latest" request resumes following.
#[test]
fn row_click_pauses_following_and_rows_stay_in_place() {
    use crate::model::ui::{DockModel, ResolvedTheme, ThemePreference};
    use ble_core::types::{LogEntry, LogRole};

    let dir = temp_dir("click");
    let ctx = egui::Context::default();
    let mut bridge = Bridge::start(dir.clone(), ctx, Backend::Null).expect("bridge");
    let mut model = Model::default();
    model.log.set_capacity(3_000);
    let mut dock = LogDock::new(&bridge, &mut model);
    pump(&bridge, &mut dock, &mut model, |d, _| d.initial.is_none());

    let mut seq = 1_000u64;
    let mut batch = |n: usize| -> Vec<LogEntry> {
        (0..n)
            .map(|_| {
                seq += 1;
                LogEntry {
                    seq,
                    ts_ms: 1.7e12 + seq as f64,
                    role: LogRole::Central,
                    dir: LogDir::Rx,
                    op: LogOp::Notify,
                    address: Some("00:00:5E:00:53:01".into()),
                    service_uuid: None,
                    char_uuid: None,
                    handle: Some(39),
                    value: Some(format!("{:04X}", seq % 0xFFFF)),
                    ok: true,
                    message: None,
                    duration_ms: None,
                    decoded: None,
                    origin: None,
                }
            })
            .collect()
    };
    let ui_ctx = egui::Context::default();
    crate::fonts::install(&ui_ctx);
    crate::theme::apply(&ui_ctx, ThemePreference::Dark);
    let p = crate::theme::palette(ResolvedTheme::Dark);
    let mut dock_model = DockModel::new(320.0, Some(false));
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 360.0));
    let mut frame = |model: &mut Model, dock: &mut LogDock, events: Vec<egui::Event>| {
        let input = egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        let mut out = ui_ctx.run_ui(input, |ui| {
            dock.show(ui, &p, &bridge, model, &mut dock_model);
        });
        out.textures_delta.clear();
    };
    for _ in 0..40 {
        model.log.ingest(batch(50));
        frame(&mut model, &mut dock, vec![]);
    }
    assert!(model.log.autoscroll());
    assert_eq!(
        model.log.total(),
        2_000,
        "still growing (not full) when clicking"
    );

    // The press arrives in a frame that also applies a new batch (the racy case in the app).
    let at = egui::pos2(300.0, 200.0);
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame(&mut model, &mut dock, vec![egui::Event::PointerMoved(at)]);
    model.log.ingest(batch(50));
    frame(&mut model, &mut dock, vec![button(true)]);
    model.log.ingest(batch(50));
    frame(&mut model, &mut dock, vec![button(false)]);
    let picked = model.log.selected().expect("row selected by the click");
    assert!(!model.log.autoscroll(), "click pauses following");

    // More batches fill the buffer and then evict from the front: the clicked row stays
    // under the pointer.
    for _ in 0..30 {
        model.log.ingest(batch(50));
        frame(&mut model, &mut dock, vec![]);
    }
    assert!(!model.log.autoscroll(), "still paused");
    assert_eq!(model.log.total(), 3_000);
    assert_eq!(model.log.selected(), Some(picked));
    model.log.select(None);
    frame(&mut model, &mut dock, vec![button(true)]);
    frame(&mut model, &mut dock, vec![button(false)]);
    assert_eq!(
        model.log.selected(),
        Some(picked),
        "same row at the same place"
    );

    // Jump to latest resumes following.
    model.log.set_autoscroll(true);
    dock.table.jump_to_latest();
    for _ in 0..3 {
        model.log.ingest(batch(50));
        frame(&mut model, &mut dock, vec![]);
    }
    assert!(model.log.autoscroll(), "following again");

    bridge.shutdown(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The controls of the dock header are one height: the search field is as high as the buttons and
/// the drop-down beside it (30), so none of them is cut by the band (34) or its lower line; with
/// the wider text of Linux's Noto Sans CJK too.
#[test]
fn the_dock_header_controls_are_one_height() {
    use crate::widgets::test_util::for_each_shape;
    let dir = temp_dir("controls");
    let ctx = egui::Context::default();
    let bridge = Bridge::start(dir.join("data"), ctx, Backend::Null).expect("bridge");
    let mut model = Model::default();
    let mut dock = LogDock::new(&bridge, &mut model);
    for grow in [1.0_f32, 1.2] {
        let ui_ctx = egui::Context::default();
        crate::fonts::install(&ui_ctx);
        crate::theme::apply(&ui_ctx, crate::model::ui::ThemePreference::Light);
        ui_ctx.all_styles_mut(|s| {
            for f in s.text_styles.values_mut() {
                f.size *= grow;
            }
        });
        let p = crate::theme::palette(crate::model::ui::ResolvedTheme::Light);
        let mut dock_model = crate::model::ui::DockModel::new(320.0, Some(false));
        let mut heights = Vec::new();
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100.0, 360.0),
                )),
                ..Default::default()
            };
            let mut out = ui_ctx.run_ui(input, |ui| {
                dock.show(ui, &p, &bridge, &mut model, &mut dock_model);
            });
            out.textures_delta.clear();
            heights.clear();
            for_each_shape(&out, &mut |s| {
                if let egui::Shape::Rect(r) = s {
                    let rect = r.rect;
                    // The controls: framed boxes inside the header band, not the band itself.
                    if rect.min.y < crate::model::ui::LOG_DOCK_HEADER_HEIGHT
                        && rect.height() > 20.0
                        && rect.width() < 600.0
                        && r.stroke.width > 0.0
                    {
                        heights.push(rect.height());
                    }
                }
            });
        }
        assert!(
            heights.len() >= 3,
            "x{grow}: the controls were drawn: {heights:?}"
        );
        for h in &heights {
            assert!(
                (h - worker_ui::theme::CONTROL_HEIGHT).abs() < 1.0,
                "x{grow}: a control is {h} high: {heights:?}"
            );
        }
    }
}

/// SPC-1 (B1 W 12c): in the narrowest window the dock header keeps its filter button on screen
/// (Export and Record become icon buttons, the search field shrinks).
#[test]
fn the_dock_header_keeps_the_filter_button_at_760() {
    use crate::i18n::{Locale, t_in};
    use crate::widgets::test_util::for_each_text;
    let dir = temp_dir("narrow");
    let ctx = egui::Context::default();
    let bridge = Bridge::start(dir.join("data"), ctx, Backend::Null).expect("bridge");
    let mut model = Model::default();
    let mut dock = LogDock::new(&bridge, &mut model);
    let ui_ctx = egui::Context::default();
    crate::fonts::install(&ui_ctx);
    crate::theme::apply(&ui_ctx, crate::model::ui::ThemePreference::Light);
    let p = crate::theme::palette(crate::model::ui::ResolvedTheme::Light);
    let mut dock_model = crate::model::ui::DockModel::new(320.0, Some(false));
    // The window is 760 wide; the rail takes about 70 of it.
    let width = 690.0;
    let names = [Locale::En, Locale::Ko].map(|l| t_in(l, "log.filter").into_owned());
    let mut right = None;
    for _ in 0..3 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 360.0),
            )),
            ..Default::default()
        };
        let mut out = ui_ctx.run_ui(input, |ui| {
            dock.show(ui, &p, &bridge, &mut model, &mut dock_model);
        });
        for_each_text(&out, &mut |t| {
            if names.iter().any(|n| t.galley.text().ends_with(n.as_str())) {
                right = Some(t.galley.rect.translate(t.pos.to_vec2()).right());
            }
        });
        out.textures_delta.clear();
    }
    let right = right.expect("the filter button is drawn");
    assert!(
        right <= width,
        "the filter button ends at {right} in {width}"
    );
}

/// The open log dock in a 760-pixel window: its header (search, address, filter, record, export
/// and the icon buttons) stays inside the window. The table below the header scrolls sideways on
/// purpose, so everything from the header's lower edge down is left out of the check.
#[test]
fn the_open_log_dock_fits_760() {
    use crate::fit_tests::{PAGE_W, bridge};
    let below_header = egui::Rect::from_min_max(
        egui::pos2(0.0, crate::model::ui::LOG_DOCK_HEADER_HEIGHT),
        egui::pos2(4000.0, 4000.0),
    );
    crate::widgets::test_util::assert_fits("log dock", PAGE_W, 360.0, Some(below_header), |ctx| {
        let bridge = bridge(ctx);
        let mut model = Model::default();
        let mut dock = LogDock::new(&bridge, &mut model);
        let mut dock_model = crate::model::ui::DockModel::new(320.0, Some(false));
        let p = crate::theme::palette(crate::model::ui::ResolvedTheme::Light);
        move |ui: &mut egui::Ui| dock.show(ui, &p, &bridge, &mut model, &mut dock_model)
    });
}
