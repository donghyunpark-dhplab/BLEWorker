//! Virtualized packet-log list: fixed 20 px rows, only the rows in the
//! viewport are laid out. Auto-scroll follows new rows and pauses when the user scrolls away
//! from the bottom; scrolling back to the bottom resumes it. While paused, rows trimmed from
//! the front of a full buffer are compensated so the visible rows stay in place.
//! Keyboard (after clicking a row): ↑/↓ move the selection, Home/End jump, Esc clears it.

use ble_core::types::{LogDir, LogEntry, LogOp, LogOrigin};
use eframe::egui::{
    self, Align, Color32, FontId, Key, Rect, Sense, Stroke, TextStyle, Ui, UiBuilder, pos2,
    text::LayoutJob, vec2,
};
use worker_ui::table::{COLUMN_GAP, Column, ColumnHeadings, Columns, paint_selected_row};
use worker_ui::widgets::text_width;

use crate::i18n::t;
use crate::model::conn::ConnModel;
use crate::model::defs::uuid_display_name;
use crate::model::fmt::{format_duration, format_handle, format_hex, format_time};
use crate::model::log::filter::{LOG_DIRS, LOG_ROLES};
use crate::model::log::format::short_char_label;
use crate::model::log::{LogModel, Nav};
use crate::names::GattNameKind;
use crate::theme::Palette;
use crate::widgets::{self, icons};

pub const ROW_H: f32 = 24.0;
const HEADER_H: f32 = 28.0;
/// Room at the left and right of a row before the first and after the last column.
const PAD_L: f32 = 8.0;
const PAD_R: f32 = 8.0;
/// Columns: time, role, direction, op, address, characteristic, HEX, message, duration.
const COL_COUNT: usize = 9;
const COL_ROLE: usize = 1;
const COL_ADDRESS: usize = 4;
const COL_CHAR: usize = 5;
const COL_HEX: usize = 6;
const COL_MESSAGE: usize = 7;
const COL_DURATION: usize = 8;
/// The message column is never narrower than this; the table then scrolls sideways.
const MESSAGE_MIN: f32 = 160.0;
/// The characteristic and HEX columns are as wide as the widest value seen, up to these widths
/// (a longer value is cut with "…" in its cell), so they do not move at every row (LOG-2).
const CHAR_MAX: f32 = 180.0;
const HEX_MAX: f32 = 260.0;
/// The shares of `CHAR_MAX` and `HEX_MAX` a narrow row tries, one after the other, before the
/// table scrolls sideways.
const SQUEEZE_STEPS: [f32; 3] = [0.6, 0.4, 0.25];
/// Bytes shown in the HEX column.
const HEX_MAX_BYTES: usize = 48;
/// Rows measured around the rows in view for the widths seen (the table is virtualized).
const MEASURE_MARGIN: usize = 4;

/// Text of the fixed-length columns in the widest form they take: time "HH:MM:SS.mmm", op up to
/// 12 characters, address 17, duration 9.
const TIME_CHARS: usize = 12;
const OP_CHARS: usize = 12;
const ADDRESS_CHARS: usize = 17;
const DURATION_CHARS: usize = 9;

/// The fonts of the rows: the crate's text steps (TXT-1).
struct Fonts {
    mono: FontId,
    sans: FontId,
    small: FontId,
}

impl Fonts {
    fn of(ui: &Ui) -> Self {
        let style = ui.style();
        Fonts {
            mono: TextStyle::Monospace.resolve(style),
            sans: TextStyle::Body.resolve(style),
            small: TextStyle::Small.resolve(style),
        }
    }
}

/// The widths of the values the table has seen, per column that has no upper end.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Seen {
    char_w: f32,
    hex_w: f32,
}

/// The columns for a row `width` px wide (LOG-2): each as wide as its widest value or its
/// heading, `COLUMN_GAP` apart; the message column takes what is left. `heads`: the widths of
/// the nine headings. Also returns the least width of a row (the table scrolls below it).
fn columns(ui: &Ui, fonts: &Fonts, heads: &[f32], seen: Seen, width: f32) -> (TableCols, f32) {
    let cw = ui.fonts_mut(|f| f.glyph_width(&fonts.mono, '0'));
    let widest = |keys: &[&str]| {
        keys.iter()
            .map(|k| text_width(ui, &t(k), TextStyle::Body))
            .fold(0.0, f32::max)
    };
    let roles = widest(&LOG_ROLES.map(super::role_key));
    let dirs = LOG_DIRS
        .iter()
        .map(|d| {
            ui.painter()
                .layout_no_wrap(
                    t(super::dir_key(*d)).into_owned(),
                    fonts.mono.clone(),
                    Color32::WHITE,
                )
                .size()
                .x
        })
        .fold(0.0, f32::max);
    // A row too narrow for the message column's least width (a 760-pixel window): the
    // characteristic and HEX columns give way first, as their cells are cut with "…" and carry
    // the whole value in a tooltip, so the message of an ERR row can be read without scrolling
    // sideways.
    let make = |message: f32, squeeze: f32, hidden: usize| {
        let col = |value_width: f32, i: usize, align: Align| Column {
            value_width,
            heading_width: heads.get(i).copied().unwrap_or(0.0),
            align,
        };
        let all = [
            col(TIME_CHARS as f32 * cw, 0, Align::Min),
            col(roles, COL_ROLE, Align::Min),
            col(dirs, 2, Align::Min),
            col(OP_CHARS as f32 * cw, 3, Align::Min),
            col(ADDRESS_CHARS as f32 * cw, 4, Align::Min),
            col(seen.char_w.min(CHAR_MAX * squeeze), COL_CHAR, Align::Min),
            col(seen.hex_w.min(HEX_MAX * squeeze), COL_HEX, Align::Min),
            col(message, COL_MESSAGE, Align::Min),
            col(DURATION_CHARS as f32 * cw, COL_DURATION, Align::Max),
        ];
        TableCols::new(&all, hidden)
    };
    let mut squeeze = 1.0;
    let mut hidden = 0;
    let mut least = make(MESSAGE_MIN, squeeze, hidden).least();
    for step in SQUEEZE_STEPS {
        if least <= width {
            break;
        }
        squeeze = step;
        least = make(MESSAGE_MIN, squeeze, hidden).least();
    }
    // Still too narrow: whole columns go, the least useful first (the role, the duration and
    // the address are in the detail pane too, and the address is one value in a log of one
    // connection), so the message and the chip in front of it stay in view
    // without scrolling sideways. A hidden column's gap goes with it.
    for n in 1..=HIDE_ORDER.len() {
        if least <= width {
            break;
        }
        hidden = n;
        least = make(MESSAGE_MIN, squeeze, hidden).least();
    }
    let total = width.max(least);
    let message = MESSAGE_MIN + (total - least);
    (make(message, squeeze, hidden), total)
}

/// The columns dropped from a row too narrow even after the squeeze, in this order (the hex
/// values, the characteristic and the message stay).
const HIDE_ORDER: [usize; 3] = [COL_ROLE, COL_DURATION, COL_ADDRESS];

/// The columns of the table: [`Columns`] of the shown ones, with the nine slots mapped on them
/// (a hidden slot has no width and no gap).
#[derive(Clone, Debug)]
pub struct TableCols {
    inner: Columns,
    /// The index in `inner` of each slot; `None` = hidden.
    slot: [Option<usize>; COL_COUNT],
}

impl TableCols {
    fn new(all: &[Column; COL_COUNT], hidden: usize) -> Self {
        let gone = &HIDE_ORDER[..hidden];
        let mut slot = [None; COL_COUNT];
        let mut shown = Vec::new();
        for (i, c) in all.iter().enumerate() {
            if !gone.contains(&i) {
                slot[i] = Some(shown.len());
                shown.push(*c);
            }
        }
        TableCols {
            inner: Columns::with_default_gap(PAD_L, &shown),
            slot,
        }
    }

    /// The least width of a row.
    fn least(&self) -> f32 {
        let last = self
            .slot
            .iter()
            .rev()
            .flatten()
            .next()
            .copied()
            .unwrap_or(0);
        self.inner.right(last) + PAD_R
    }

    pub fn is_shown(&self, i: usize) -> bool {
        self.slot[i].is_some()
    }

    /// The headings of the shown columns, in order.
    fn shown_keys(&self) -> Vec<&'static str> {
        (0..COL_COUNT)
            .filter(|&i| self.is_shown(i))
            .map(|i| HEADING_KEYS[i])
            .collect()
    }

    /// Where a hidden column would be: at the right of the shown one before it, no width.
    fn edge(&self, i: usize) -> f32 {
        (0..i)
            .rev()
            .find_map(|j| self.slot[j].map(|s| self.inner.right(s)))
            .unwrap_or(PAD_L)
    }

    pub fn left(&self, i: usize) -> f32 {
        self.slot[i].map_or_else(|| self.edge(i), |s| self.inner.left(s))
    }

    pub fn right(&self, i: usize) -> f32 {
        self.slot[i].map_or_else(|| self.edge(i), |s| self.inner.right(s))
    }

    #[cfg(test)]
    pub fn width(&self, i: usize) -> f32 {
        self.slot[i].map_or(0.0, |s| self.inner.width(s))
    }

    pub fn align(&self, i: usize) -> Align {
        self.slot[i].map_or(Align::Min, |s| self.inner.align(s))
    }
}

/// The column under `x` (relative to the row's left), counting half the gap on each side.
fn column_at(cols: &TableCols, x: f32) -> Option<usize> {
    let half = COLUMN_GAP / 2.0;
    (0..COL_COUNT)
        .filter(|&i| cols.is_shown(i))
        .find(|&i| x >= cols.left(i) - half && x < cols.right(i) + half)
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
    /// The widest characteristic and HEX values seen (they only grow while rows are there).
    seen: Seen,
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

fn paint_job(ui: &Ui, rect: Rect, job: LayoutJob, right: bool, font_size: f32) {
    let galley = ui.painter().layout_job(job);
    // Align baselines (not boxes): the CJK proportional font has a taller line box than the
    // monospace one, so box-centring would put proportional text lower in the same row.
    let baseline = galley
        .rows
        .first()
        .and_then(|r| r.row.glyphs.first().map(|g| r.pos.y + g.pos.y));
    let y = match baseline {
        Some(b) => rect.center().y + 0.35 * font_size - b,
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

fn header_row(ui: &Ui, p: &Palette, rect: Rect, heads: &ColumnHeadings, cols: &TableCols) {
    crate::widgets::face_painter(ui).rect_filled(rect, 0.0, p.surface_2);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.line),
    );
    let h = heads.height();
    let row = Rect::from_min_size(
        pos2(rect.left(), rect.center().y - h / 2.0),
        vec2(rect.width(), h),
    );
    heads.paint(ui, row, &cols.inner);
}

/// The keys of the nine headings.
const HEADING_KEYS: [&str; COL_COUNT] = [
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

/// What a row shows in the HEX column.
fn hex_text(e: &LogEntry) -> String {
    e.value
        .as_deref()
        .map(|v| format_hex(v, Some(HEX_MAX_BYTES)))
        .unwrap_or_default()
}

/// The widest characteristic and HEX values of rows `first..last` (and `seen` before).
fn measure(
    ui: &Ui,
    fonts: &Fonts,
    model: &LogModel,
    conn: &ConnModel,
    range: std::ops::Range<usize>,
    seen: Seen,
) -> Seen {
    let width = |text: &str, font: &FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
    };
    let mut out = seen;
    for i in range {
        let Some(e) = model.row(i) else { break };
        let mut c = width(&char_label(e, conn), &fonts.sans);
        if let Some(h) = e.handle {
            c += 4.0 + width(&format_handle(h), &fonts.small);
        }
        out.char_w = out.char_w.max(c);
        out.hex_w = out.hex_w.max(width(&hex_text(e), &fonts.mono));
    }
    out
}

/// Whether the row carries the "Macro" chip: a line a macro run caused. The macro's own status
/// lines (op `macro`) say so in the op column already, so they get no chip; the filter "Sent
/// by: Macro" still catches them (their origin is Macro).
fn shows_macro_chip(e: &LogEntry) -> bool {
    e.origin == Some(LogOrigin::Macro) && e.op != LogOp::Macro
}

/// The width of the "Macro" chip with the gap after it.
fn macro_chip_width(ui: &Ui, fonts: &Fonts) -> f32 {
    let galley = ui.painter().layout_no_wrap(
        t("log.originMacro").into_owned(),
        fonts.small.clone(),
        Color32::PLACEHOLDER,
    );
    galley.size().x + 2.0 * CHIP_PAD + CHIP_GAP
}

const CHIP_PAD: f32 = 5.0;
const CHIP_GAP: f32 = 6.0;

/// Paints the chip at the left of `cell` and returns the room it took (0 when the cell is too
/// narrow to leave room for text after it).
fn paint_macro_chip(ui: &Ui, p: &Palette, fonts: &Fonts, cell: Rect) -> f32 {
    let w = macro_chip_width(ui, fonts);
    if cell.width() < w + 48.0 {
        return 0.0;
    }
    let galley = ui.painter().layout_no_wrap(
        t("log.originMacro").into_owned(),
        fonts.small.clone(),
        p.accent,
    );
    let chip = Rect::from_min_size(
        pos2(cell.left(), cell.center().y - 8.0),
        vec2(w - CHIP_GAP, 16.0),
    );
    let painter = ui.painter().with_clip_rect(cell.intersect(ui.clip_rect()));
    painter.rect(
        chip,
        egui::CornerRadius::same(3),
        p.accent.gamma_multiply(0.12),
        Stroke::new(1.0, p.accent.gamma_multiply(0.5)),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        pos2(
            chip.left() + CHIP_PAD,
            chip.center().y - galley.size().y / 2.0,
        ),
        galley,
        Color32::PLACEHOLDER,
    );
    w
}

#[allow(clippy::too_many_arguments)]
fn paint_row(
    ui: &Ui,
    p: &Palette,
    fonts: &Fonts,
    rect: Rect,
    cols: &TableCols,
    selected: bool,
    e: &LogEntry,
    conn: &ConnModel,
) {
    let cell = |i: usize| {
        Rect::from_x_y_ranges(
            rect.left() + cols.left(i)..=rect.left() + cols.right(i),
            rect.y_range(),
        )
    };
    let simple = |i: usize, text: &str, font: &FontId, color: Color32| {
        let c = cell(i);
        paint_job(
            ui,
            c,
            cell_job(text, font.clone(), color, c.width()),
            cols.align(i) == Align::Max,
            font.size,
        );
    };
    let mono = &fonts.mono;
    let sans = &fonts.sans;

    // Left accent bar per direction; a selected row has the selection's bar there instead.
    let bar = match e.dir {
        LogDir::Tx => Some(p.tx),
        LogDir::Rx => Some(p.rx),
        LogDir::Error => Some(p.err),
        LogDir::Info => None,
    };
    if let (Some(c), false) = (bar, selected) {
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min, vec2(2.0, rect.height())),
            0.0,
            c,
        );
    }
    simple(0, &format_time(e.ts_ms), mono, p.fg_muted);
    simple(1, &t(super::role_key(e.role)), sans, p.fg_muted);
    simple(2, &t(super::dir_key(e.dir)), mono, dir_color(p, e.dir));
    simple(3, e.op.as_str(), mono, p.fg);
    simple(4, e.address.as_deref().unwrap_or(""), mono, p.fg_muted);

    // Characteristic: label + handle (faint, smaller).
    {
        let c = cell(COL_CHAR);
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
                egui::TextFormat::simple(fonts.small.clone(), p.fg_faint),
            );
        }
        job.wrap = egui::text::TextWrapping::truncate_at_width(c.width().max(1.0));
        paint_job(ui, c, job, false, sans.size);
    }
    let hex_color = match e.dir {
        LogDir::Rx => p.rx,
        LogDir::Tx => p.tx,
        _ => p.fg,
    };
    simple(COL_HEX, &hex_text(e), mono, hex_color);
    // Message / decoded.
    {
        let c = cell(COL_MESSAGE);
        let mut job = LayoutJob::default();
        // A line a macro run caused starts with a small "Macro" chip; the text follows it.
        let indent = if shows_macro_chip(e) {
            paint_macro_chip(ui, p, fonts, c)
        } else {
            0.0
        };
        if let Some(d) = decoded_inline(e) {
            job.append(&d, indent, egui::TextFormat::simple(sans.clone(), p.accent));
        }
        if let Some(m) = &e.message {
            let gap = if job.text.is_empty() { indent } else { 6.0 };
            let color = if e.ok { p.fg_muted } else { p.err };
            // One line: control characters would break the row.
            let m: String = m
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            job.append(&m, gap, egui::TextFormat::simple(sans.clone(), color));
        }
        job.wrap = egui::text::TextWrapping::truncate_at_width(c.width().max(1.0));
        paint_job(ui, c, job, false, sans.size);
    }
    let dur = e.duration_ms.map(format_duration).unwrap_or_default();
    simple(COL_DURATION, &dur, mono, p.fg_faint);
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
        state.seen = Seen::default();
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

    // The widest values of the rows in view and around them, kept while they grow (LOG-2).
    let fonts = Fonts::of(ui);
    let first_seen = ((state.last_offset / ROW_H).floor().max(0.0) as usize)
        .saturating_sub(MEASURE_MARGIN)
        .min(n);
    let rows_seen =
        ((state.viewport_h.max(ROW_H * 30.0) / ROW_H).ceil() as usize) + 2 * MEASURE_MARGIN;
    state.seen = measure(
        ui,
        &fonts,
        model,
        conn,
        first_seen..first_seen.saturating_add(rows_seen).min(n),
        state.seen,
    );
    let heads = ColumnHeadings::new(
        ui,
        &HEADING_KEYS
            .map(|k| t(k).into_owned())
            .each_ref()
            .map(String::as_str),
    );
    let (cols, width) = columns(ui, &fonts, &heads.widths(), state.seen, outer.width());
    // The headings of the columns that are shown (a hidden one has none).
    let heads = ColumnHeadings::new(
        ui,
        &cols
            .shown_keys()
            .iter()
            .map(|k| t(k).into_owned())
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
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
            let is_selected = selected == Some(e.seq);
            let bg = if is_selected {
                None
            } else if e.dir == LogDir::Error {
                Some(p.err.gamma_multiply(if is_hovered { 0.12 } else { 0.07 }))
            } else if is_hovered {
                Some(p.surface_2)
            } else {
                None
            };
            if is_selected {
                // COL-2: the faint accent tint and the accent bar at the left.
                paint_selected_row(ui, rect);
            } else if let Some(bg) = bg {
                ui.painter().rect_filled(rect, 0.0, bg);
            }
            ui.painter().hline(
                rect.x_range(),
                rect.bottom() - 0.5,
                Stroke::new(1.0, p.line.gamma_multiply(0.4)),
            );
            paint_row(ui, p, &fonts, rect, &cols, is_selected, e, conn);
            if is_hovered {
                let col = area
                    .hover_pos()
                    .map(|p| p.x - rect.left())
                    .and_then(|x| column_at(&cols, x));
                tip = match col {
                    Some(COL_CHAR) => e.char_uuid.as_ref().map(|u| match e.handle {
                        Some(h) => format!("{u} {}", format_handle(h)),
                        None => u.clone(),
                    }),
                    Some(COL_MESSAGE) => {
                        // Over the chip: what it says; elsewhere: the whole message.
                        let on_chip = shows_macro_chip(e)
                            && area.hover_pos().is_some_and(|pos| {
                                pos.x - rect.left()
                                    < cols.left(COL_MESSAGE) + macro_chip_width(ui, &fonts)
                            });
                        if on_chip {
                            Some(t("log.originMacroTip").into_owned())
                        } else {
                            e.message.clone()
                        }
                    }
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
        header_row(ui, p, head, &heads, &cols);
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
        let galley_w = text_width(ui, &label, TextStyle::Button);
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
    use crate::model::ui::ThemePreference;
    use worker_ui::table::RowSelection;
    use worker_ui::test_support::{contrast_ratio, run_frame};

    /// The chip marks what a macro sent, not the macro's own status lines.
    #[test]
    fn the_macro_chip_is_for_lines_a_macro_sent() {
        let mut e = crate::model::log::filter::tests::entry();
        assert!(!shows_macro_chip(&e), "a user's line");
        e.origin = Some(LogOrigin::Macro);
        assert!(shows_macro_chip(&e), "a write the macro sent");
        e.op = LogOp::Macro;
        assert!(!shows_macro_chip(&e), "the macro's own line");
        // ... which the filter still catches.
        let f = ble_core::types::LogFilter {
            origins: Some(vec![LogOrigin::Macro]),
            ..Default::default()
        };
        assert!(ble_core::logbook::CompiledFilter::new(&f).matches(&e));
    }

    /// #23: the chip takes room in front of the message of a macro's line, and leaves a cell
    /// too narrow for text after it alone.
    #[test]
    fn the_macro_chip_makes_room_in_the_message_cell() {
        let ctx = ctx();
        let mut got = None;
        run_frame(&ctx, |ui| {
            let fonts = Fonts::of(ui);
            let p = crate::theme::current(ui.ctx());
            let wide = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, ROW_H));
            let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(40.0, ROW_H));
            got = Some((
                paint_macro_chip(ui, &p, &fonts, wide),
                paint_macro_chip(ui, &p, &fonts, narrow),
                macro_chip_width(ui, &fonts),
            ));
        });
        let (took, none, width) = got.unwrap();
        assert!(took > 20.0 && (took - width).abs() < 0.01, "{took}");
        assert_eq!(none, 0.0);
    }

    fn ctx() -> egui::Context {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        crate::theme::apply(&ctx, ThemePreference::Light);
        ctx
    }

    /// Columns are COLUMN_GAP apart (LOG-2), as wide as their widest text rather than a share
    /// of the width, and the message column takes what is left of a wide window.
    #[test]
    fn columns_keep_the_gap_and_the_message_takes_the_rest() {
        let ctx = ctx();
        let mut got = None;
        run_frame(&ctx, |ui| {
            let fonts = Fonts::of(ui);
            let heads = ColumnHeadings::new(
                ui,
                &HEADING_KEYS
                    .map(|k| t(k).into_owned())
                    .each_ref()
                    .map(String::as_str),
            );
            let hw = heads.widths();
            let seen = Seen {
                char_w: 90.0,
                hex_w: 120.0,
            };
            got = Some((
                columns(ui, &fonts, &hw, seen, 400.0),
                columns(ui, &fonts, &hw, seen, 1600.0),
                columns(ui, &fonts, &hw, seen, 1400.0),
            ));
        });
        let ((narrow, narrow_w), (wide, wide_w), (mid, _)) = got.unwrap();
        for cols in [&narrow, &wide] {
            let shown: Vec<usize> = (0..COL_COUNT).filter(|&i| cols.is_shown(i)).collect();
            for pair in shown.windows(2) {
                let gap = cols.left(pair[1]) - cols.right(pair[0]);
                assert!((gap - COLUMN_GAP).abs() < 0.01, "columns {pair:?}: {gap}");
            }
        }
        // Too narrow: the message column keeps its least width and the row is wider than the pane.
        assert_eq!(narrow.width(COL_MESSAGE), MESSAGE_MIN);
        assert!(narrow_w > 400.0);
        // Wide: the rows fill the width, the others stay as wide as their values.
        assert!((wide.right(COL_DURATION) + PAD_R - wide_w).abs() < 0.01);
        assert_eq!(wide_w, 1600.0);
        // A narrow row gives way in the characteristic column first (N1 of the 0.2.0 review).
        assert!(narrow.width(COL_CHAR) < wide.width(COL_CHAR));
        assert!(wide.width(COL_MESSAGE) > mid.width(COL_MESSAGE));
        // The duration is right-aligned with its heading.
        assert_eq!(wide.align(COL_DURATION), Align::Max);
        // A value wider than the cap does not widen the column further.
        let capped = Seen {
            char_w: 5000.0,
            hex_w: 5000.0,
        };
        let mut c = None;
        run_frame(&ctx, |ui| {
            let fonts = Fonts::of(ui);
            c = Some(columns(ui, &fonts, &[0.0; COL_COUNT], capped, 1600.0).0);
        });
        let c = c.unwrap();
        assert_eq!(c.width(COL_CHAR), CHAR_MAX);
        assert_eq!(c.width(COL_HEX), HEX_MAX);
    }

    /// 760 px: a row that is too narrow even with the value columns squeezed drops the role, the
    /// duration and then the address, so the message column (and the macro chip at its head) is in view
    /// without scrolling sideways; a roomy row shows all nine.
    #[test]
    fn a_narrow_row_drops_role_and_duration_before_it_scrolls() {
        let ctx = ctx();
        let mut got = None;
        run_frame(&ctx, |ui| {
            let fonts = Fonts::of(ui);
            let heads = ColumnHeadings::new(
                ui,
                &HEADING_KEYS
                    .map(|k| t(k).into_owned())
                    .each_ref()
                    .map(String::as_str),
            );
            let hw = heads.widths();
            let seen = Seen {
                char_w: CHAR_MAX,
                hex_w: HEX_MAX,
            };
            got = Some((
                columns(ui, &fonts, &hw, seen, 640.0),
                columns(ui, &fonts, &hw, seen, 1600.0).0,
            ));
        });
        let ((cols, total), wide) = got.unwrap();
        assert!(cols.is_shown(COL_MESSAGE));
        assert!(!cols.is_shown(COL_ROLE) && !cols.is_shown(COL_DURATION));
        assert!(
            cols.is_shown(COL_HEX) && cols.is_shown(COL_CHAR),
            "the values stay"
        );
        assert!(
            total <= 640.0 + 0.01,
            "{total}: the row fits, no side scroll"
        );
        assert!(cols.width(COL_MESSAGE) >= MESSAGE_MIN);
        assert!((0..COL_COUNT).all(|i| wide.is_shown(i)));
    }

    /// A row a little too narrow for the widest values still shows the whole message column: the
    /// characteristic and HEX columns shrink instead of the table scrolling sideways.
    #[test]
    fn a_slightly_narrow_row_squeezes_the_value_columns_not_the_message() {
        let ctx = ctx();
        let mut got = None;
        run_frame(&ctx, |ui| {
            let fonts = Fonts::of(ui);
            let heads = ColumnHeadings::new(
                ui,
                &HEADING_KEYS
                    .map(|k| t(k).into_owned())
                    .each_ref()
                    .map(String::as_str),
            );
            let hw = heads.widths();
            let seen = Seen {
                char_w: CHAR_MAX,
                hex_w: HEX_MAX,
            };
            // The least width of a row whose columns are not squeezed.
            let (wide, wide_w) = columns(ui, &fonts, &hw, seen, 5000.0);
            let full = wide_w - (wide.width(COL_MESSAGE) - MESSAGE_MIN);
            got = Some((full, columns(ui, &fonts, &hw, seen, full - 150.0)));
        });
        let (full, (cols, total)) = got.unwrap();
        assert!((total - (full - 150.0)).abs() < 0.01, "{total} vs {full}");
        assert!(cols.width(COL_MESSAGE) >= MESSAGE_MIN);
        assert!(cols.width(COL_CHAR) < CHAR_MAX && cols.width(COL_HEX) < HEX_MAX);
    }

    /// COL-2: the selected row has an accent bar that is 3:1 against the row's tint.
    #[test]
    fn the_selected_row_bar_has_contrast() {
        let ctx = ctx();
        let mut bar = None;
        run_frame(&ctx, |ui| {
            let sel = RowSelection::of(ui);
            bar = Some((sel.bar, sel.background));
            let row = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, ROW_H));
            let drawn = paint_selected_row(ui, row);
            assert_eq!(drawn.left(), row.left());
        });
        let (bar, background) = bar.unwrap();
        assert!(contrast_ratio(bar, background) >= 3.0);
    }
}
