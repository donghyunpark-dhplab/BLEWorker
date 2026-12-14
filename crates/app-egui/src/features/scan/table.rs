//! Virtualized device table: only the visible rows are laid out
//! (`ScrollArea::show_rows`) and each row is painted directly — no per-cell widgets. The columns
//! are `worker_ui::table::Columns` (LOG-2): as wide as their widest text, `COLUMN_GAP` apart.

use ble_core::types::ConnectionState;
use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, Key, Rect, RichText, Sense, Stroke, TextStyle, Ui,
    pos2, vec2,
};
use worker_ui::table::{
    COLUMN_GAP, Column, ColumnHeadings, Columns, SortOrder, paint_selected_row, shown_value_width,
    value_width,
};
use worker_ui::value::fit_value;
use worker_ui::widgets::text_width;

use super::ScanPage;
use super::bits::{
    DisplayClass, RSSI_BAR_GAP, RSSI_BAR_W, address_type_hint_key, address_type_short_key, font,
    format_interval, manufacturer_source_text, paint_badge, paint_rssi_bar, paint_text,
};
use crate::bridge::Bridge;
use crate::i18n::{t, t_with};
use crate::model::Model;
use crate::model::fmt::{format_age, now_ms};
use crate::model::scan::device::{ManufacturerSource, ScanDevice, SortDir, SortKey};
use crate::theme::Palette;
use crate::widgets::{self, badge_width, icons::Icon};

const ROW_H: f32 = 24.0;
const HEADER_H: f32 = 28.0;
/// Rows older than this are dimmed.
const STALE_MS: f64 = 10_000.0;
/// Room left of the first column and right of the last.
const PAD: f32 = 8.0;
/// Upper end of the name column: a longer name is cut with "…" (the tooltip shows it whole).
const NAME_MAX: f32 = 220.0;
/// Upper end of the manufacturer column.
const MANUFACTURER_MAX: f32 = 200.0;
/// Upper end of the type column (the badges of a device with many beacon kinds).
const TYPE_MAX: f32 = 300.0;
/// The class dot of the first column: its diameter.
const DOT: f32 = 7.0;
/// Space between two badges, and between an address and its type mark.
const SMALL_GAP: f32 = 4.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Col {
    Kind,
    Name,
    Address,
    Rssi,
    Interval,
    Manufacturer,
    Type,
    Count,
    LastSeen,
}

const COLS: usize = 9;

/// `(column, label key, sort, right aligned)`
const COLUMNS: [(Col, &str, Option<SortKey>, bool); COLS] = [
    (Col::Kind, "scan.col.kind", None, false),
    (Col::Name, "scan.col.name", Some(SortKey::Name), false),
    (
        Col::Address,
        "scan.col.address",
        Some(SortKey::Address),
        false,
    ),
    (Col::Rssi, "scan.col.rssi", Some(SortKey::Rssi), true),
    (
        Col::Interval,
        "scan.col.interval",
        Some(SortKey::Interval),
        true,
    ),
    (
        Col::Manufacturer,
        "scan.col.manufacturer",
        Some(SortKey::Manufacturer),
        false,
    ),
    (Col::Type, "scan.col.type", None, false),
    (Col::Count, "scan.col.count", Some(SortKey::Count), true),
    (
        Col::LastSeen,
        "scan.col.lastSeen",
        Some(SortKey::LastSeen),
        true,
    ),
];

fn align_of(right: bool) -> Align {
    if right { Align::Max } else { Align::Min }
}

#[derive(Default)]
pub struct TableState {
    /// Row index to bring into view on the next frame.
    scroll_to: Option<usize>,
    /// Selection we last scrolled to (a selection from elsewhere scrolls once).
    last_scrolled_to: Option<String>,
    offset: f32,
    viewport_h: f32,
    /// Arrow keys / Enter act on the table (see `show`).
    focused: bool,
    /// The widest value of each column seen so far: a column never narrows while the list stays,
    /// so scrolling does not move the columns back and forth.
    seen: [f32; COLS],
}

/// The type column's badges of a device, left to right: text and colour.
/// Not seen for [`STALE_MS`].
fn is_stale(d: &ScanDevice, now: f64) -> bool {
    now - d.last_seen > STALE_MS
}

/// The last-seen cell: the age, with "Stale" before it once the row is stale.
fn age_text(d: &ScanDevice, now: f64) -> String {
    let age = format_age(d.last_seen, now);
    if is_stale(d, now) {
        t_with("scan.staleAge", &[("age", &age)])
    } else {
        age
    }
}

fn type_badges(p: &Palette, d: &ScanDevice, connected: bool, raw: bool) -> Vec<(String, Color32)> {
    let mut out = Vec::new();
    if connected {
        out.push((t("scan.badge.connected").into_owned(), p.ok));
    }
    let beacons = d.beacon_labels();
    for b in &beacons {
        out.push(((*b).to_owned(), p.warn));
    }
    if !connected && beacons.is_empty() {
        if !raw {
            // The connectable flag is unknown on this backend.
            out.push(("–".to_owned(), p.fg_faint));
        } else if d.connectable {
            out.push((t("scan.badge.connectable").into_owned(), p.info));
        } else {
            out.push((t("scan.badge.nonConnectable").into_owned(), p.fg_faint));
        }
    }
    if d.extended {
        out.push((t("scan.badge.ext").into_owned(), p.accent));
    }
    out
}

/// The text of the manufacturer column of a device: the label and its text style.
fn manufacturer_text(m: &str, src: ManufacturerSource) -> RichText {
    let text = RichText::new(m);
    if src.is_inferred() {
        text.italics()
    } else if matches!(src, ManufacturerSource::CompanyId { known: false, .. }) {
        text.monospace()
    } else {
        text
    }
}

/// The columns for the rows `range` of the list (the rows in view, from the last frame's
/// scroll position): each as wide as its widest text up to its upper end, and never narrower than
/// it has been (LOG-2).
fn columns(
    ui: &Ui,
    p: &Palette,
    page: &mut ScanPage,
    model: &Model,
    range: std::ops::Range<usize>,
    heads: &ColumnHeadings,
) -> Columns {
    let raw = model.scan.raw_advertising;
    let now = now_ms();
    let rows: Vec<&ScanDevice> = range
        .filter_map(|pos| page.rows.rows().get(pos).copied())
        .filter_map(|i| model.scan.device_at(i))
        .collect();
    let widest = |style: TextStyle, texts: Vec<String>, max: Option<f32>| {
        shown_value_width(ui, texts, style, max)
    };
    let names = rows
        .iter()
        .map(|d| {
            d.name
                .clone()
                .unwrap_or_else(|| t("scan.unnamed").into_owned())
        })
        .collect();
    let intervals = rows
        .iter()
        .map(|d| format_interval(d.interval_ms))
        .collect();
    let counts = rows.iter().map(|d| d.adv_count.to_string()).collect();
    let ages = rows.iter().map(|d| age_text(d, now)).collect();
    let manufacturer = rows
        .iter()
        .filter_map(|d| {
            let (m, src) = d.manufacturer.as_deref().zip(d.manufacturer_source)?;
            let marker = if src.is_inferred() {
                SMALL_GAP + text_width(ui, &t("scan.mfg.inferredShort"), TextStyle::Small)
            } else {
                0.0
            };
            let style = if matches!(src, ManufacturerSource::CompanyId { known: false, .. }) {
                TextStyle::Monospace
            } else {
                TextStyle::Body
            };
            Some(text_width(ui, m, style) + marker)
        })
        .fold(0.0, f32::max)
        .min(MANUFACTURER_MAX);
    let types = rows
        .iter()
        .map(|d| {
            let connected = model
                .conn
                .connections
                .get(&d.address)
                .is_some_and(|c| c.state == ConnectionState::Connected);
            let badges = type_badges(p, d, connected, raw);
            let gaps = SMALL_GAP * badges.len().saturating_sub(1) as f32;
            badges
                .iter()
                .map(|(text, _)| badge_width(ui, text))
                .sum::<f32>()
                + gaps
        })
        .fold(0.0, f32::max)
        .min(TYPE_MAX);
    let address_w = value_width(ui, "AA:BB:CC:DD:EE:FF", TextStyle::Monospace)
        + SMALL_GAP
        + [
            address_type_short_key(ble_core::types::AddressType::Public),
            address_type_short_key(ble_core::types::AddressType::Random),
            address_type_short_key(ble_core::types::AddressType::Unknown),
        ]
        .iter()
        .map(|k| text_width(ui, &t(k), TextStyle::Small))
        .fold(0.0, f32::max);
    let rssi_w = value_width(ui, "-100", TextStyle::Monospace) + RSSI_BAR_GAP + RSSI_BAR_W;
    let measured = [
        DOT,
        widest(TextStyle::Body, names, Some(NAME_MAX)),
        address_w,
        rssi_w,
        widest(TextStyle::Monospace, intervals, None),
        manufacturer,
        types,
        widest(TextStyle::Monospace, counts, None),
        widest(TextStyle::Monospace, ages, None),
    ];
    for (seen, now) in page.table.seen.iter_mut().zip(measured) {
        *seen = seen.max(now);
    }
    let heading_widths = heads.widths();
    let cols: Vec<Column> = COLUMNS
        .iter()
        .enumerate()
        .map(|(i, c)| Column {
            value_width: page.table.seen[i],
            heading_width: heading_widths[i],
            align: align_of(c.3),
        })
        .collect();
    Columns::with_default_gap(PAD, &cols)
}

/// The left and right of the column row `pt_x` is in (a cell reaches halfway into the gaps).
fn column_at(rect: Rect, cols: &Columns, pt_x: f32) -> Col {
    let x = pt_x - rect.left();
    for (i, c) in COLUMNS.iter().enumerate() {
        if x < cols.right(i) + COLUMN_GAP / 2.0 {
            return c.0;
        }
    }
    Col::LastSeen
}

/// Total width of the rows: the columns and the room at their right.
fn rows_width(cols: &Columns) -> f32 {
    cols.right(COLS - 1) + PAD
}

pub fn show(page: &mut ScanPage, ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model) {
    let selected = model.ui.selected_address.clone();
    let selected_index = selected
        .as_deref()
        .and_then(|a| page.rows.position(&model.scan, a));

    // Keep the selected row in view when the selection comes from elsewhere (radar).
    if let (Some(a), Some(i)) = (&selected, selected_index)
        && page.table.last_scrolled_to.as_ref() != Some(a)
    {
        page.table.last_scrolled_to = Some(a.clone());
        page.table.scroll_to = Some(i);
    }

    // Keyboard: ↑ ↓ Home End move the selection, Enter connects — while the table is "focused":
    // after a click on a row, until a press elsewhere or another widget (text field) takes the
    // keyboard focus.
    let area = ui.max_rect();
    let pressed_outside = ui.input(|i| {
        i.pointer.any_pressed() && i.pointer.press_origin().is_some_and(|p| !area.contains(p))
    });
    if pressed_outside || ui.memory(|m| m.focused().is_some()) {
        page.table.focused = false;
    }
    if page.table.focused {
        let n = page.rows.len();
        if n > 0 {
            let (down, up, home, end, enter) = ui.input_mut(|i| {
                (
                    i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, Key::Home),
                    i.consume_key(egui::Modifiers::NONE, Key::End),
                    i.consume_key(egui::Modifiers::NONE, Key::Enter),
                )
            });
            let mut idx = selected_index;
            if down {
                idx = Some(idx.map_or(0, |i| (i + 1).min(n - 1)));
            } else if up {
                idx = Some(idx.map_or(0, |i| i.saturating_sub(1)));
            } else if home {
                idx = Some(0);
            } else if end {
                idx = Some(n - 1);
            } else if enter && let Some(a) = selected.as_deref() {
                let a = a.to_owned();
                page.connect(bridge, model, &a);
                return;
            }
            if idx != selected_index
                && let Some(i) = idx
                && let Some(d) = page
                    .rows
                    .rows()
                    .get(i)
                    .and_then(|&j| model.scan.device_at(j))
            {
                page.table.last_scrolled_to = Some(d.address.clone());
                model.ui.selected_address = Some(d.address.clone());
                page.table.scroll_to = Some(i);
            }
        }
    }

    // Header on top, rows below in one two-way scroll area: the scroll bars stay inside the
    // table's own area (right edge / bottom) and the header follows the horizontal offset.
    let avail = ui.available_size();
    let labels: Vec<String> = COLUMNS
        .iter()
        .map(|c| {
            if c.0 == Col::Kind {
                String::new()
            } else {
                t(c.1).into_owned()
            }
        })
        .collect();
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let sortable: Vec<bool> = COLUMNS.iter().map(|c| c.2.is_some()).collect();
    let heads = ColumnHeadings::new_sortable(ui, &label_refs, &sortable);
    // The rows in view the last time: what the widths are measured on.
    let first = (page.table.offset / ROW_H).floor().max(0.0) as usize;
    let shown = (page.table.viewport_h.max(ROW_H * 20.0) / ROW_H).ceil() as usize + 2;
    let cols = columns(ui, p, page, model, first..first + shown, &heads);
    let table_w = avail.x.max(rows_width(&cols));
    let selected = model.ui.selected_address.clone();
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let (head_slot, _) = ui.allocate_exact_size(vec2(avail.x, HEADER_H), Sense::hover());
    let mut h_offset = 0.0;

    if page.rows.is_empty() {
        empty(page, ui, bridge, model);
    } else {
        let mut area = egui::ScrollArea::both()
            .id_salt("scan_table_rows")
            .auto_shrink([false, false]);
        if let Some(i) = page.table.scroll_to.take() {
            let top = i as f32 * ROW_H;
            let vh = page.table.viewport_h.max(ROW_H);
            let mut off = page.table.offset;
            if top < off {
                off = top;
            } else if top + ROW_H > off + vh {
                off = top + ROW_H - vh;
            }
            area = area.vertical_scroll_offset(off.max(0.0));
        }
        let now = now_ms();
        let raw = model.scan.raw_advertising;
        let mut clicked: Option<String> = None;
        let mut double: Option<String> = None;
        let out = area.show_rows(ui, ROW_H, page.rows.len(), |ui, range| {
            ui.set_min_width(table_w);
            for pos in range {
                let Some(d) = page
                    .rows
                    .rows()
                    .get(pos)
                    .and_then(|&i| model.scan.device_at(i))
                else {
                    continue;
                };
                let (rect, resp) = ui.allocate_exact_size(vec2(table_w, ROW_H), Sense::click());
                let connected = model
                    .conn
                    .connections
                    .get(&d.address)
                    .is_some_and(|c| c.state == ConnectionState::Connected);
                let is_sel = selected.as_deref() == Some(d.address.as_str());
                let hover_col = resp.hover_pos().map(|pt| column_at(rect, &cols, pt.x));
                let cut = paint_row(
                    ui,
                    p,
                    rect,
                    &cols,
                    d,
                    connected,
                    raw,
                    is_sel,
                    resp.hovered(),
                    now,
                );
                let resp = match hover_col {
                    Some(Col::Kind) => {
                        resp.on_hover_text(t(DisplayClass::of(d, connected).label_key()))
                    }
                    Some(Col::Name) if cut.name => {
                        resp.on_hover_text(d.name.clone().unwrap_or_default())
                    }
                    Some(Col::Address) => {
                        resp.on_hover_text(t(address_type_hint_key(d.address_type)))
                    }
                    Some(Col::Type) if !raw && !connected && d.beacons.is_empty() => {
                        resp.on_hover_text(t("scan.limits.unknownHint"))
                    }
                    Some(Col::Manufacturer) => match (&d.manufacturer, d.manufacturer_source) {
                        (Some(m), Some(src)) if cut.manufacturer => {
                            resp.on_hover_text(format!("{m}\n{}", manufacturer_source_text(src)))
                        }
                        (Some(_), Some(src)) => resp.on_hover_text(manufacturer_source_text(src)),
                        _ => resp,
                    },
                    _ => resp,
                };
                if resp.double_clicked() && super::bits::may_connect(d, raw) {
                    double = Some(d.address.clone());
                } else if resp.clicked() {
                    clicked = Some(d.address.clone());
                }
            }
        });
        let offset = out.state.clamped_offset();
        h_offset = offset.x;
        page.table.offset = offset.y;
        page.table.viewport_h = out.inner_rect.height();
        if let Some(a) = clicked {
            page.table.focused = true;
            page.table.last_scrolled_to = Some(a.clone());
            model.ui.selected_address = Some(a);
        }
        if let Some(a) = double {
            page.table.focused = true;
            page.table.last_scrolled_to = Some(a.clone());
            model.ui.selected_address = Some(a.clone());
            page.connect(bridge, model, &a);
        }
    }

    // Header last: it needs this frame's horizontal offset.
    ui.scope_builder(egui::UiBuilder::new().max_rect(head_slot), |ui| {
        ui.set_clip_rect(head_slot.intersect(ui.clip_rect()));
        let rect =
            Rect::from_min_size(head_slot.min - vec2(h_offset, 0.0), vec2(table_w, HEADER_H));
        header(ui, p, &heads, &cols, rect, &mut model.scan);
    });
}

fn header(
    ui: &mut Ui,
    p: &Palette,
    heads: &ColumnHeadings,
    cols: &Columns,
    rect: Rect,
    scan: &mut crate::model::scan::ScanModel,
) {
    crate::widgets::face_painter(ui).rect_filled(rect, 0.0, p.surface_2);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.line),
    );
    // The column sorted by, for the arrow (the model keeps its own order).
    let sorted_by = COLUMNS.iter().position(|c| c.2 == Some(scan.sort_key));
    let mut order = SortOrder::new(
        sorted_by.unwrap_or(usize::MAX),
        scan.sort_dir == SortDir::Asc,
    );
    let drawn = heads.paint_sortable(ui, "scan_table_headings", rect, cols, &mut order);
    for (i, (col, _, sort, _)) in COLUMNS.iter().enumerate() {
        if *col == Col::Interval {
            // G-126: the heading may be the short word; its tooltip is the full name.
            drawn.responses[i]
                .clone()
                .on_hover_text(t("scan.detail.interval"));
        }
        if *col == Col::Address {
            // P and R after an address: what they mean.
            drawn.responses[i]
                .clone()
                .on_hover_text(t("scan.col.addressHint"));
        }
        if *col == Col::Kind {
            // The dot column has no heading text: its name is a tooltip over the column.
            let cell = Rect::from_min_max(
                pos2(rect.left() + cols.left(i) - PAD, rect.top()),
                pos2(
                    rect.left() + cols.right(i) + COLUMN_GAP / 2.0,
                    rect.bottom(),
                ),
            );
            ui.interact(cell, ui.scope_id().with("scan_col_kind"), Sense::hover())
                .on_hover_text(t("scan.col.kindHint"));
        } else if let Some(s) = sort
            && drawn.responses[i]
                .clone()
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
        {
            scan.toggle_sort(*s);
        }
    }
}

/// Which texts of a row were cut with "…".
#[derive(Default)]
struct Cut {
    name: bool,
    manufacturer: bool,
}

#[allow(clippy::too_many_arguments)]
fn paint_row(
    ui: &Ui,
    p: &Palette,
    rect: Rect,
    cols: &Columns,
    d: &ScanDevice,
    connected: bool,
    raw: bool,
    selected: bool,
    hovered: bool,
    now: f64,
) -> Cut {
    let mut cut = Cut::default();
    if !ui.is_rect_visible(rect) {
        return cut;
    }
    let painter = ui.painter_at(rect);
    if selected {
        // COL-2: the faint tint and the bar at the left.
        paint_selected_row(ui, rect);
    } else if hovered {
        painter.rect_filled(rect, 0.0, p.surface_2);
    }
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.line.gamma_multiply(0.6)),
    );
    // A row not seen for a while keeps readable colours: its main text takes the secondary
    // colour and the last-seen column says "Stale" (decision 4-3, COL-3). No dimming.
    let stale = is_stale(d, now);
    let fg = if stale { p.fg_muted } else { p.fg };
    let muted = p.fg_muted;
    let faint = p.fg_faint;
    let cy = rect.center().y;
    for (i, (col, ..)) in COLUMNS.iter().enumerate() {
        let (left, right) = (rect.left() + cols.left(i), rect.left() + cols.right(i));
        let inner = Rect::from_min_max(pos2(left, rect.top()), pos2(right, rect.bottom()));
        // The painter reaches halfway into the gaps: a cut text ends inside its column.
        let cp = painter.with_clip_rect(inner.expand2(vec2(COLUMN_GAP / 2.0, 0.0)));
        let small = font(&cp, TextStyle::Small);
        let mono = font(&cp, TextStyle::Monospace);
        match col {
            Col::Kind => {
                let cls = DisplayClass::of(d, connected);
                cp.circle_filled(pos2(inner.center().x, cy), DOT / 2.0, cls.color(p));
            }
            Col::Name => {
                let (text, color) = match &d.name {
                    Some(n) => (n.as_str().to_owned(), fg),
                    None => (t("scan.unnamed").into_owned(), faint),
                };
                let g = fit_value(ui, RichText::new(text), inner.width());
                cut.name = g.elided;
                cp.galley(pos2(inner.left(), cy - g.size().y / 2.0), g, color);
            }
            Col::Address => {
                let w = paint_text(
                    &cp,
                    inner.left_center(),
                    Align2::LEFT_CENTER,
                    &d.address,
                    mono.clone(),
                    fg,
                    inner.width(),
                );
                paint_text(
                    &cp,
                    pos2(inner.left() + w + SMALL_GAP, cy),
                    Align2::LEFT_CENTER,
                    &t(address_type_short_key(d.address_type)),
                    small,
                    faint,
                    inner.width(),
                );
            }
            Col::Rssi => paint_rssi_bar(&cp, p, inner.right_center(), d.rssi_smooth),
            Col::Interval => {
                paint_text(
                    &cp,
                    inner.right_center(),
                    Align2::RIGHT_CENTER,
                    &format_interval(d.interval_ms),
                    mono,
                    muted,
                    inner.width(),
                );
            }
            Col::Manufacturer => {
                if let (Some(m), Some(src)) = (&d.manufacturer, d.manufacturer_source) {
                    let marker = if src.is_inferred() {
                        t("scan.mfg.inferredShort").into_owned()
                    } else {
                        String::new()
                    };
                    let marker_w = if src.is_inferred() {
                        text_width(ui, &marker, TextStyle::Small) + SMALL_GAP
                    } else {
                        0.0
                    };
                    let g = fit_value(
                        ui,
                        manufacturer_text(m, src),
                        (inner.width() - marker_w).max(1.0),
                    );
                    cut.manufacturer = g.elided;
                    let gw = g.size().x;
                    cp.galley(pos2(inner.left(), cy - g.size().y / 2.0), g, muted);
                    if src.is_inferred() {
                        cp.text(
                            pos2(inner.left() + gw + SMALL_GAP, cy),
                            Align2::LEFT_CENTER,
                            marker,
                            small,
                            faint,
                        );
                    }
                }
            }
            Col::Type => {
                // The badges are never cut inside: they are in the column's width, or the
                // column is at its upper end and the last ones are left out.
                let mut bx = inner.left();
                for (text, color) in type_badges(p, d, connected, raw) {
                    if bx + badge_width(ui, &text) > inner.right() + 0.5 && bx > inner.left() {
                        break;
                    }
                    let r = paint_badge(&cp, pos2(bx, cy), &text, color);
                    bx = r.right() + SMALL_GAP;
                }
            }
            Col::Count => {
                paint_text(
                    &cp,
                    inner.right_center(),
                    Align2::RIGHT_CENTER,
                    &d.adv_count.to_string(),
                    mono,
                    muted,
                    inner.width(),
                );
            }
            Col::LastSeen => {
                paint_text(
                    &cp,
                    inner.right_center(),
                    Align2::RIGHT_CENTER,
                    &age_text(d, now),
                    mono,
                    muted,
                    inner.width(),
                );
            }
        }
    }
    cut
}

fn empty(page: &mut ScanPage, ui: &mut Ui, bridge: &Bridge, model: &mut Model) {
    let total = model.scan.device_count();
    let w = ui.available_width().min(ui.clip_rect().width());
    ui.allocate_ui_with_layout(
        vec2(w, ui.available_height().max(120.0)),
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            if total > 0 && model.scan.filter.is_active() {
                widgets::empty_state_icon(
                    ui,
                    Icon::SearchX,
                    &t("scan.empty.filtered"),
                    Some(&t_with(
                        "scan.empty.filteredHint",
                        &[("count", &total.to_string())],
                    )),
                );
                if worker_ui::widgets::button(ui, t("scan.filter.reset")).clicked() {
                    model.scan.filter = Default::default();
                }
            } else if !model.scan.running {
                widgets::empty_state_icon(
                    ui,
                    Icon::ScanSearch,
                    &t("scan.empty.notScanning"),
                    Some(&t("scan.empty.notScanningHint")),
                );
                if widgets::primary_button(ui, &t("scan.start"), model.scan.pending.is_none())
                    .clicked()
                {
                    page.start(bridge, model);
                }
            } else {
                widgets::empty_state_icon(
                    ui,
                    Icon::Radio,
                    &t("scan.empty.searching"),
                    Some(&t("scan.empty.searchingHint")),
                );
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::scan::adv;
    use crate::widgets::test_util::{
        assert_crate_text_sizes, for_each_shape, for_each_text, test_ctx,
    };
    use worker_ui::table::{RowSelection, SELECTED_ROW_BAR};
    use worker_ui::test_support::{contrast_ratio, run_frame};

    fn model() -> Model {
        let mut model = Model::default();
        let long = "N".repeat(120);
        let mut a = adv("AA:00:00:00:00:01");
        a.local_name = Some(long);
        let mut b = adv("AA:00:00:00:00:02");
        b.local_name = Some("Tag".to_owned());
        model.scan.apply_batch(vec![a, b]);
        model
    }

    fn headings(ui: &Ui) -> ColumnHeadings {
        let labels: Vec<String> = COLUMNS
            .iter()
            .map(|c| {
                if c.0 == Col::Kind {
                    String::new()
                } else {
                    t(c.1).into_owned()
                }
            })
            .collect();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let sortable: Vec<bool> = COLUMNS.iter().map(|c| c.2.is_some()).collect();
        ColumnHeadings::new_sortable(ui, &refs, &sortable)
    }

    /// LOG-2: the columns are as wide as their widest text (the name column up to its upper end)
    /// and COLUMN_GAP apart, and a column does not narrow when its widest row scrolls out.
    #[test]
    fn columns_are_as_wide_as_their_text_and_a_gap_apart() {
        let ctx = test_ctx();
        let model = model();
        let mut page = ScanPage::default();
        page.rows.update(&model.scan, 0.0);
        let mut got = None;
        run_frame(&ctx, |ui| {
            let p = crate::theme::current(ui.ctx());
            let heads = headings(ui);
            let all = columns(ui, &p, &mut page, &model, 0..2, &heads);
            // Only the short name in view now.
            let after = columns(ui, &p, &mut page, &model, 1..2, &heads);
            got = Some((all, after, heads.widths()));
        });
        let (all, after, heading_widths) = got.unwrap();
        for i in 0..COLS - 1 {
            let gap = all.left(i + 1) - all.right(i);
            assert!((gap - COLUMN_GAP).abs() < 0.01, "column {i}: {gap}");
        }
        assert_eq!(
            all.width(1),
            NAME_MAX,
            "the long name is cut at the upper end"
        );
        assert_eq!(all, after, "no column narrows while it was seen wide");
        for (i, w) in heading_widths.iter().enumerate() {
            assert!(
                all.width(i) >= *w,
                "column {i} is narrower than its heading"
            );
        }
        assert_eq!(
            all.align(3),
            Align::Max,
            "the RSSI column ends at its right"
        );
    }

    /// COL-2: a selected row has the accent bar at its left (3:1 against the tint), its texts are
    /// in the crate's sizes, left-aligned columns start and right-aligned ones end at their
    /// column (LOG-1), and a name that does not fit is cut with "…".
    #[test]
    fn a_selected_row_has_a_bar_and_its_texts_sit_in_their_columns() {
        let ctx = test_ctx();
        let model = model();
        let mut page = ScanPage::default();
        page.rows.update(&model.scan, 0.0);
        let mut colours = None;
        let mut cols = None;
        let mut cut = None;
        let row = Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, ROW_H));
        let out = run_frame(&ctx, |ui| {
            let p = crate::theme::current(ui.ctx());
            let heads = headings(ui);
            let c = columns(ui, &p, &mut page, &model, 0..2, &heads);
            let d = model
                .scan
                .device_at(page.rows.rows()[0])
                .expect("first row");
            let sel = RowSelection::of(ui);
            colours = Some((sel.bar, sel.background));
            cut = Some(paint_row(
                ui,
                &p,
                row,
                &c,
                d,
                false,
                true,
                true,
                false,
                now_ms(),
            ));
            cols = Some(c);
        });
        let (bar, background) = colours.unwrap();
        assert!(contrast_ratio(bar, background) >= 3.0);
        let mut found = false;
        for_each_shape(&out, &mut |s| {
            if let egui::Shape::Rect(r) = s
                && r.fill == bar
            {
                found = true;
                assert_eq!(r.rect.left(), row.left());
                assert_eq!(r.rect.width(), SELECTED_ROW_BAR);
            }
        });
        assert!(found, "the bar is drawn");
        assert!(cut.unwrap().name, "the long name is cut");
        assert_crate_text_sizes(&out, "a scan row");
        let cols = cols.unwrap();
        let mut texts = Vec::new();
        for_each_text(&out, &mut |t| {
            let r = t.galley.rect.translate(t.pos.to_vec2());
            texts.push((t.galley.text().to_owned(), r));
        });
        let left_of = |text: &str| texts.iter().find(|t| t.0 == text).map(|t| t.1.left());
        assert!((left_of("AA:00:00:00:00:01").unwrap() - cols.left(2)).abs() < 1.0);
        let count = texts.iter().find(|t| t.0 == "1").expect("the count").1;
        assert!((count.right() - cols.right(7)).abs() < 1.0, "{count:?}");
    }

    /// SPC-1, N3: the type column holds all the badges of a device whole.
    #[test]
    fn the_type_column_holds_its_badges() {
        let ctx = test_ctx();
        let mut model = model();
        let mut a = adv("AA:00:00:00:00:03");
        a.local_name = Some("Both".to_owned());
        model.scan.apply_batch(vec![a]);
        let mut page = ScanPage::default();
        page.rows.update(&model.scan, 0.0);
        run_frame(&ctx, |ui| {
            let p = crate::theme::current(ui.ctx());
            let heads = headings(ui);
            let cols = columns(ui, &p, &mut page, &model, 0..3, &heads);
            let d = model.scan.devices().first().expect("a device");
            let badges = type_badges(&p, d, false, true);
            let needed: f32 = badges.iter().map(|b| badge_width(ui, &b.0)).sum::<f32>()
                + SMALL_GAP * badges.len().saturating_sub(1) as f32;
            assert!(
                cols.width(6) + 0.01 >= needed.min(TYPE_MAX),
                "{} < {needed}",
                cols.width(6)
            );
        });
    }
}
