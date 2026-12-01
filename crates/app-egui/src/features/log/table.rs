//! Virtualized packet-log list: fixed 20 px rows, only the rows in the
//! viewport are laid out. Auto-scroll follows new rows and pauses when the user scrolls away
//! from the bottom; scrolling back to the bottom resumes it. While paused, rows trimmed from
//! the front of a full buffer are compensated so the visible rows stay in place.
//! Keyboard (after clicking a row): ↑/↓ move the selection, Home/End jump, Esc clears it.

use ble_core::types::{LogDir, LogEntry};
use eframe::egui::{
    self, Color32, FontId, Key, Rect, Sense, Stroke, Ui, UiBuilder, pos2, text::LayoutJob, vec2,
};

use crate::i18n::t;
use crate::model::conn::ConnModel;
use crate::model::defs::uuid_display_name;
use crate::model::fmt::{format_duration, format_handle, format_hex, format_time};
use crate::model::log::format::short_char_label;
use crate::model::log::{LogModel, Nav};
use crate::names::GattNameKind;
use crate::theme::Palette;
use crate::widgets::{self, icons};

pub const ROW_H: f32 = 20.0;
const HEADER_H: f32 = 22.0;
/// time · role · dir · op · address · char · HEX · message · duration: fixed px or
/// `(min px, fr)`. The flexible minimums are kept small (wider ones, e.g. 120/150/160 px, would
/// not fit) so that the table still fits next to the detail pane at the default window size
/// instead of hiding the message column; their cells elide.
const COLS: [(f32, f32); 9] = [
    (88.0, 0.0),
    (76.0, 0.0),
    (40.0, 0.0),
    (86.0, 0.0),
    (128.0, 0.0),
    (80.0, 0.9),
    (96.0, 1.2),
    (112.0, 1.6),
    (68.0, 0.0),
];
/// Bytes shown in the HEX column.
const HEX_MAX_BYTES: usize = 48;

/// Column widths for the monospace glyph width `cw`: the fixed columns that hold fixed-length
/// text (time "HH:MM:SS.mmm", op up to 12 chars, address 17 chars) grow when the platform's
/// monospace font is wider than the reference one (DejaVu Sans Mono vs Consolas).
fn column_spec(cw: f32) -> [(f32, f32); 9] {
    let mut cols = COLS;
    let pad = 6.0 + 6.0 + 1.0;
    cols[0].0 = cols[0].0.max((12.0 * cw + pad + 2.0).ceil());
    cols[3].0 = cols[3].0.max((12.0 * cw + pad).ceil());
    cols[4].0 = cols[4].0.max((17.0 * cw + pad).ceil());
    cols
}

/// Column x-ranges (relative to the row's left edge) for a row `width` px wide.
fn column_edges(cols: &[(f32, f32); 9], width: f32) -> [(f32, f32); 9] {
    let widths = widgets::grid_widths(cols, width);
    let mut out = [(0.0, 0.0); 9];
    let mut x = 0.0;
    for (i, w) in widths.iter().enumerate() {
        out[i] = (x, x + w);
        x += w;
    }
    out
}

/// Scroll bookkeeping between frames.
#[derive(Debug, Default)]
pub struct TableState {
    /// Offset after the last frame.
    last_offset: f32,
    viewport_h: f32,
    /// Offset to apply next frame (keyboard navigation, jump to latest).
    request: Option<f32>,
    /// Keyboard navigation is on after a click in the table, off after a click elsewhere.
    active: bool,
}

impl TableState {
    /// Scroll so view row `i` is visible (`scrollToIndex(i, { align: "auto" })`).
    fn reveal(&mut self, i: usize) {
        let top = i as f32 * ROW_H;
        let bottom = top + ROW_H;
        if top < self.last_offset {
            self.request = Some(top);
        } else if bottom > self.last_offset + self.viewport_h {
            self.request = Some(bottom - self.viewport_h);
        }
    }

    /// Scroll to the end on the next frame (resolved to the real content height there).
    pub fn jump_to_latest(&mut self) {
        self.request = Some(f32::INFINITY);
    }
}

fn cell_job(text: &str, font: FontId, color: Color32, width: f32) -> LayoutJob {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(1.0));
    job
}

fn paint_job(ui: &Ui, rect: Rect, job: LayoutJob, right: bool) {
    let galley = ui.painter().layout_job(job);
    // Align baselines (not boxes): the CJK proportional font has a taller line box than the
    // monospace one, so box-centring would put proportional text lower in the same row.
    let baseline = galley
        .rows
        .first()
        .and_then(|r| r.row.glyphs.first().map(|g| r.pos.y + g.pos.y));
    let y = match baseline {
        Some(b) => rect.center().y + 4.0 - b,
        None => rect.center().y - galley.size().y / 2.0,
    };
    let x = if right {
        rect.right() - galley.size().x
    } else {
        rect.left()
    };
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .galley(pos2(x, y), galley, Color32::PLACEHOLDER);
}

fn dir_color(p: &Palette, dir: LogDir) -> Color32 {
    match dir {
        LogDir::Tx => p.tx,
        LogDir::Rx => p.rx,
        LogDir::Info => p.fg_muted,
        LogDir::Error => p.err,
    }
}

/// Characteristic label: user-defined / built-in name, else the device's User Description
/// (0x2901 of a connected device), else the short UUID.
pub fn char_label(e: &LogEntry, conn: &ConnModel) -> String {
    let Some(uuid) = e.char_uuid.as_deref() else {
        return String::new();
    };
    if let Some(n) = uuid_display_name(uuid, Some(GattNameKind::Characteristic)) {
        return n.into_owned();
    }
    let desc = e
        .address
        .as_deref()
        .and_then(|a| conn.connections.get(a))
        .and_then(|c| c.services.as_ref())
        .and_then(|svcs| {
            svcs.iter()
                .flat_map(|s| &s.characteristics)
                .find(|c| c.uuid.eq_ignore_ascii_case(uuid))
        })
        .and_then(|c| c.user_description.clone());
    desc.unwrap_or_else(|| short_char_label(uuid))
}

/// `name=value unit name2=!` summary shown in front of the message.
fn decoded_inline(e: &LogEntry) -> Option<String> {
    let d = e.decoded.as_deref().filter(|d| !d.is_empty())?;
    Some(
        d.iter()
            .map(|f| {
                let v = if f.error.is_some() {
                    "!"
                } else {
                    f.value.as_str()
                };
                format!("{}={v}{}", f.name, f.unit.as_deref().unwrap_or(""))
            })
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn header_row(ui: &Ui, p: &Palette, rect: Rect, edges: &[(f32, f32); 9]) {
    ui.painter().rect_filled(rect, 0.0, p.surface_2);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.line),
    );
    let keys = [
        "log.col.time",
        "log.col.role",
        "log.col.dir",
        "log.col.op",
        "log.col.address",
        "log.col.char",
        "log.col.hex",
        "log.col.message",
        "log.col.duration",
    ];
    let font = FontId::proportional(11.0);
    for (i, key) in keys.iter().enumerate() {
        let (l, r) = edges[i];
        let pad_l = if i == 0 { 8.0 } else { 6.0 };
        let pad_r = if i == 8 { 8.0 } else { 6.0 };
        let cell = Rect::from_x_y_ranges(
            rect.left() + l + pad_l..=rect.left() + r - pad_r,
            rect.y_range(),
        );
        paint_job(
            ui,
            cell,
            cell_job(&t(key), font.clone(), p.fg_muted, cell.width()),
            i == 8,
        );
    }
}

fn paint_row(
    ui: &Ui,
    p: &Palette,
    rect: Rect,
    edges: &[(f32, f32); 9],
    e: &LogEntry,
    conn: &ConnModel,
) {
    let mono = FontId::monospace(11.5);
    let sans = FontId::proportional(11.5);
    let cell = |i: usize| {
        let (l, r) = edges[i];
        let pad_l = if i == 0 { 8.0 } else { 6.0 };
        let pad_r = if i == 8 { 8.0 } else { 6.0 };
        Rect::from_x_y_ranges(
            rect.left() + l + pad_l..=rect.left() + r - pad_r,
            rect.y_range(),
        )
    };
    let simple = |i: usize, text: &str, font: &FontId, color: Color32| {
        let c = cell(i);
        paint_job(
            ui,
            c,
            cell_job(text, font.clone(), color, c.width()),
            i == 8,
        );
    };

    // Left accent bar per direction.
    let bar = match e.dir {
        LogDir::Tx => Some(p.tx),
        LogDir::Rx => Some(p.rx),
        LogDir::Error => Some(p.err),
        LogDir::Info => None,
    };
    if let Some(c) = bar {
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min, vec2(2.0, rect.height())),
            0.0,
            c,
        );
    }
    simple(0, &format_time(e.ts_ms), &mono, p.fg_muted);
    simple(1, &t(super::role_key(e.role)), &sans, p.fg_muted);
    simple(2, &t(super::dir_key(e.dir)), &mono, dir_color(p, e.dir));
    simple(3, e.op.as_str(), &mono, p.fg);
    simple(4, e.address.as_deref().unwrap_or(""), &mono, p.fg_muted);

    // Characteristic: label + handle (faint, smaller).
    {
        let c = cell(5);
        let mut job = LayoutJob::default();
        job.append(
            &char_label(e, conn),
            0.0,
            egui::TextFormat::simple(sans.clone(), p.fg),
        );
        if let Some(h) = e.handle {
            job.append(
                &format_handle(h),
                4.0,
                egui::TextFormat::simple(FontId::monospace(10.5), p.fg_faint),
            );
        }
        job.wrap = egui::text::TextWrapping::truncate_at_width(c.width().max(1.0));
        paint_job(ui, c, job, false);
    }
    let hex_color = match e.dir {
        LogDir::Rx => p.rx,
        LogDir::Tx => p.tx,
        _ => p.fg,
    };
    let hex = e
        .value
        .as_deref()
        .map(|v| format_hex(v, Some(HEX_MAX_BYTES)))
        .unwrap_or_default();
    simple(6, &hex, &mono, hex_color);
    // Message / decoded.
    {
        let c = cell(7);
        let mut job = LayoutJob::default();
        if let Some(d) = decoded_inline(e) {
            job.append(&d, 0.0, egui::TextFormat::simple(sans.clone(), p.accent));
        }
        if let Some(m) = &e.message {
            let gap = if job.text.is_empty() { 0.0 } else { 6.0 };
            let color = if e.ok { p.fg_muted } else { p.err };
            // One line: control characters would break the row.
            let m: String = m
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            job.append(&m, gap, egui::TextFormat::simple(sans.clone(), color));
        }
        job.wrap = egui::text::TextWrapping::truncate_at_width(c.width().max(1.0));
        paint_job(ui, c, job, false);
    }
    let dur = e.duration_ms.map(format_duration).unwrap_or_default();
    simple(8, &dur, &mono, p.fg_faint);
}

/// What the table asks the dock to do.
#[derive(Debug, Default)]
pub struct TableOutput {
    /// A row was clicked or keyboard navigation moved (the detail should show it).
    pub selection_changed: bool,
}

/// Draws the table into `ui` (its whole available rect).
pub fn show(
    ui: &mut Ui,
    p: &Palette,
    model: &mut LogModel,
    conn: &ConnModel,
    state: &mut TableState,
) -> TableOutput {
    let mut out = TableOutput::default();
    let outer = ui.available_rect_before_wrap();
    ui.painter().rect_filled(outer, 0.0, p.surface);

    // Keyboard: only after a click in the table, and not while a text field has focus.
    let pressed_outside = ui.input(|i| {
        i.pointer.any_pressed()
            && i.pointer
                .interact_pos()
                .is_some_and(|pos| !outer.contains(pos))
    });
    if pressed_outside {
        state.active = false;
    }
    if state.active && ui.memory(|m| m.focused().is_none()) {
        let nav = ui.input_mut(|i| {
            [
                (Key::ArrowDown, Some(Nav::Down)),
                (Key::ArrowUp, Some(Nav::Up)),
                (Key::Home, Some(Nav::Home)),
                (Key::End, Some(Nav::End)),
                (Key::Escape, None),
            ]
            .into_iter()
            .find(|(k, _)| i.consume_key(egui::Modifiers::NONE, *k))
        });
        match nav {
            Some((_, Some(n))) => {
                if let Some(i) = model.navigate(n) {
                    if n == Nav::End {
                        state.jump_to_latest();
                    } else {
                        state.reveal(i);
                    }
                    out.selection_changed = true;
                }
            }
            Some((_, None)) => {
                model.select(None);
                out.selection_changed = true;
            }
            None => {}
        }
    }

    let n = model.view_len();
    if n == 0 {
        let filtered = model.total() > 0 && model.filter_active();
        ui.scope_builder(UiBuilder::new().max_rect(outer), |ui| {
            let icon = icons::Icon::ScrollText;
            if filtered {
                widgets::empty_state_icon(ui, icon, &t("log.emptyFiltered"), None);
            } else {
                widgets::empty_state_icon(ui, icon, &t("log.empty"), Some(&t("log.emptyHint")));
            }
        });
        model.take_view_trimmed();
        state.last_offset = 0.0;
        state.request = None;
        return out;
    }

    let trimmed = model.take_view_trimmed();
    let autoscroll = model.autoscroll();
    // Never hand egui a non-finite offset: the viewport of that frame would be unbounded.
    let mut requested = state
        .request
        .take()
        .map(|off| off.min(n as f32 * ROW_H).max(0.0));
    if requested.is_none() && !autoscroll && trimmed > 0 {
        requested = Some((state.last_offset - trimmed as f32 * ROW_H).max(0.0));
    }
    let expected = requested.unwrap_or(state.last_offset);

    let cw = ui.fonts_mut(|f| f.glyph_width(&FontId::monospace(11.5), '0'));
    let cols = column_spec(cw);
    let width = outer.width().max(widgets::grid_min_width(&cols));
    let edges = column_edges(&cols, width);
    let selected = model.selected();

    // Header on top, rows below in one two-way scroll area: the scroll bars stay inside the
    // table's own area and the header follows the horizontal offset (painted after the rows).
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let (head_slot, _) = ui.allocate_exact_size(vec2(outer.width(), HEADER_H), Sense::hover());
    let mut sa = egui::ScrollArea::both()
        .id_salt("log_table_rows")
        .auto_shrink(false)
        .stick_to_bottom(autoscroll);
    if let Some(off) = requested {
        sa = sa.vertical_scroll_offset(off);
    }
    let v_out = sa.show_viewport(ui, |ui, viewport| {
        ui.set_height(ROW_H * n as f32);
        ui.set_width(width);
        let top = ui.max_rect().top();
        let left = ui.max_rect().left();
        // `as usize` saturates (NaN → 0), so these stay in range for any viewport.
        let first = ((viewport.min.y / ROW_H).floor().max(0.0) as usize).min(n);
        let last = ((viewport.max.y / ROW_H).ceil().max(0.0) as usize)
            .saturating_add(1)
            .min(n);
        // One interaction area for all rows, so a press lands on whatever row is
        // under the pointer *this* frame (per-row ids would change while following).
        let rows_rect = Rect::from_min_size(pos2(left, top), vec2(width, ROW_H * n as f32))
            .intersect(ui.clip_rect());
        let area = ui.interact(rows_rect, ui.scope_id().with("log_rows"), Sense::click());
        let index_at = |pos: egui::Pos2| -> Option<usize> {
            let i = ((pos.y - top) / ROW_H).floor();
            (i >= 0.0 && (i as usize) < n).then_some(i as usize)
        };
        let hovered = area.hover_pos().and_then(index_at);
        let pressed = (area.is_pointer_button_down_on()
            && ui.input(|i| i.pointer.primary_pressed()))
            || area.clicked();
        // Select on press (mouse down), not on release; `clicked` also covers a press
        // and release within one frame.
        let clicked = if pressed {
            ui.input(|i| i.pointer.interact_pos())
                .and_then(index_at)
                .and_then(|i| model.row(i))
                .map(|e| e.seq)
        } else {
            None
        };
        let mut tip = None;
        for i in first..last {
            let Some(e) = model.row(i) else { break };
            let rect = Rect::from_min_size(pos2(left, top + i as f32 * ROW_H), vec2(width, ROW_H));
            let is_hovered = hovered == Some(i);
            let bg = if selected == Some(e.seq) {
                Some(p.accent_soft)
            } else if e.dir == LogDir::Error {
                Some(p.err.gamma_multiply(if is_hovered { 0.12 } else { 0.07 }))
            } else if is_hovered {
                Some(p.surface_2)
            } else {
                None
            };
            if let Some(bg) = bg {
                ui.painter().rect_filled(rect, 0.0, bg);
            }
            ui.painter().hline(
                rect.x_range(),
                rect.bottom() - 0.5,
                Stroke::new(1.0, p.line.gamma_multiply(0.4)),
            );
            paint_row(ui, p, rect, &edges, e, conn);
            if is_hovered {
                let col = area
                    .hover_pos()
                    .map(|p| p.x - rect.left())
                    .and_then(|x| edges.iter().position(|(l, r)| x >= *l && x < *r));
                tip = match col {
                    Some(5) => e.char_uuid.as_ref().map(|u| match e.handle {
                        Some(h) => format!("{u} {}", format_handle(h)),
                        None => u.clone(),
                    }),
                    Some(7) => e.message.clone(),
                    _ => None,
                };
            }
        }
        if let Some(tip) = tip {
            area.on_hover_text(tip);
        }
        clicked
    });
    let h_offset = v_out.state.clamped_offset().x;
    ui.scope_builder(UiBuilder::new().max_rect(head_slot), |ui| {
        ui.set_clip_rect(head_slot.intersect(ui.clip_rect()));
        let head = Rect::from_min_size(head_slot.min - vec2(h_offset, 0.0), vec2(width, HEADER_H));
        header_row(ui, p, head, &edges);
    });
    if let Some(seq) = v_out.inner {
        model.select_row(seq);
        state.active = true;
        out.selection_changed = true;
    }

    let offset = v_out.state.clamped_offset().y;
    let max = (v_out.content_size.y - v_out.inner_rect.height()).max(0.0);
    let at_bottom = max - offset < ROW_H * 1.5;
    let moved_by_user = (offset - expected.min(max)).abs() > 0.5;
    if model.autoscroll() && !at_bottom && requested.is_none() && !out.selection_changed {
        model.set_autoscroll(false);
    } else if !autoscroll
        && !model.autoscroll()
        && at_bottom
        && moved_by_user
        && requested.is_none()
    {
        // Only when following was already off at the start of the frame: while following,
        // the offset moves because egui sticks to the end, not because the user scrolled.
        model.set_autoscroll(true);
    }
    state.last_offset = offset;
    state.viewport_h = v_out.inner_rect.height();

    // "Jump to latest" while paused.
    if !model.autoscroll() {
        let label = t("log.jumpToLatest");
        let galley_w = ui
            .painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(12.0), p.fg)
            .size()
            .x;
        let w = galley_w + 8.0 + 19.0 + 8.0;
        let r = Rect::from_min_size(
            pos2(outer.right() - 16.0 - w, outer.bottom() - 8.0 - 22.0),
            vec2(w, 22.0),
        );
        let resp = ui
            .scope_builder(UiBuilder::new().max_rect(r), |ui| {
                icons::button(
                    ui,
                    icons::ButtonKind::Primary,
                    Some(icons::Icon::ArrowDownToLine),
                    &label,
                    true,
                )
            })
            .inner;
        if resp.clicked() {
            model.set_autoscroll(true);
            state.jump_to_latest();
            ui.ctx().request_repaint();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_fill_the_width_with_minimums() {
        let e = column_edges(&COLS, 1000.0);
        assert_eq!(e[0], (0.0, 88.0));
        assert!((e[8].1 - 1000.0).abs() < 0.01, "{e:?}");
        let wide = column_edges(&COLS, 1600.0);
        assert!((wide[8].1 - 1600.0).abs() < 0.01);
        assert!(
            wide[7].1 - wide[7].0 > wide[5].1 - wide[5].0,
            "1.6fr > 0.9fr"
        );
        // Just above the minimum the columns still add up to the width (no overflow).
        let tight = column_edges(&COLS, 800.0);
        assert!((tight[8].1 - 800.0).abs() < 0.01, "{tight:?}");
        let narrow = column_edges(&COLS, 500.0);
        assert_eq!(narrow[5].1 - narrow[5].0, 80.0, "min width kept");
        // Consolas-like 6.3 px glyphs keep the base widths; DejaVu's 6.9 px widen them.
        assert_eq!(column_spec(6.0)[0].0, 88.0);
        let wide_font = column_spec(6.93);
        assert!(wide_font[0].0 >= 12.0 * 6.93 + 13.0 && wide_font[4].0 >= 17.0 * 6.93 + 13.0);
    }
}
