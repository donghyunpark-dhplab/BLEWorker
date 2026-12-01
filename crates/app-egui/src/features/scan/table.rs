//! Virtualized device table: only the visible rows are laid out
//! (`ScrollArea::show_rows`) and each row is painted directly — no per-cell widgets.

use ble_core::types::ConnectionState;
use eframe::egui::{
    self, Align2, CursorIcon, Key, Pos2, Rect, RichText, Sense, Stroke, Ui, pos2, vec2,
};

use super::ScanPage;
use super::bits::{
    DisplayClass, address_type_key, address_type_short_key, format_interval,
    manufacturer_source_text, mono, paint_badge, paint_rssi_bar, paint_text, prop,
};
use crate::bridge::Bridge;
use crate::i18n::{t, t_with};
use crate::model::Model;
use crate::model::fmt::{format_age, now_ms};
use crate::model::scan::device::{ScanDevice, SortDir, SortKey};
use crate::theme::Palette;
use crate::widgets::{self, icons, icons::Icon};

const ROW_H: f32 = 24.0;
const HEADER_H: f32 = 28.0;
/// Rows older than this are dimmed.
const STALE_MS: f64 = 10_000.0;
const PAD: f32 = 8.0;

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

/// `(column, label key, sort, fixed width or (min, fr), right aligned)`
const COLUMNS: [(Col, &str, Option<SortKey>, Width, bool); 9] = [
    (Col::Kind, "scan.col.kind", None, Width::Fixed(22.0), false),
    (
        Col::Name,
        "scan.col.name",
        Some(SortKey::Name),
        Width::Flex(130.0, 1.4),
        false,
    ),
    (
        Col::Address,
        "scan.col.address",
        Some(SortKey::Address),
        Width::Fixed(158.0),
        false,
    ),
    (
        Col::Rssi,
        "scan.col.rssi",
        Some(SortKey::Rssi),
        Width::Fixed(92.0),
        true,
    ),
    (
        Col::Interval,
        "scan.col.interval",
        Some(SortKey::Interval),
        Width::Fixed(72.0),
        true,
    ),
    (
        Col::Manufacturer,
        "scan.col.manufacturer",
        Some(SortKey::Manufacturer),
        Width::Flex(110.0, 1.0),
        false,
    ),
    (
        Col::Type,
        "scan.col.type",
        None,
        Width::Flex(96.0, 0.8),
        false,
    ),
    (
        Col::Count,
        "scan.col.count",
        Some(SortKey::Count),
        Width::Fixed(64.0),
        true,
    ),
    (
        Col::LastSeen,
        "scan.col.lastSeen",
        Some(SortKey::LastSeen),
        Width::Fixed(56.0),
        true,
    ),
];

#[derive(Clone, Copy)]
enum Width {
    Fixed(f32),
    /// minmax(min, fr)
    Flex(f32, f32),
}

/// `(min, fr)` track list of [`COLUMNS`] (fixed columns have `fr == 0`).
fn tracks() -> [(f32, f32); 9] {
    COLUMNS.map(|c| match c.3 {
        Width::Fixed(w) => (w, 0.0),
        Width::Flex(min, fr) => (min, fr),
    })
}

/// Column widths for a table `total` px wide (CSS grid `minmax(min, fr)`).
fn column_widths(total: f32) -> [f32; 9] {
    widgets::grid_widths(&tracks(), total)
}

/// Sum of the minimum column widths; narrower panes scroll horizontally.
fn min_table_width() -> f32 {
    widgets::grid_min_width(&tracks())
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
    let table_w = avail.x.max(min_table_width());
    let widths = column_widths(table_w);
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
                let hover_col = resp.hover_pos().map(|pt| column_at(rect, &widths, pt));
                paint_row(
                    ui,
                    p,
                    rect,
                    &widths,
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
                    Some(Col::Address) => resp.on_hover_text(t(address_type_key(d.address_type))),
                    Some(Col::Type) if !raw && !connected && d.beacons.is_empty() => {
                        resp.on_hover_text(t("scan.limits.unknownHint"))
                    }
                    Some(Col::Manufacturer) => match d.manufacturer_source {
                        Some(src) if d.manufacturer.is_some() => {
                            resp.on_hover_text(manufacturer_source_text(src))
                        }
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
        header(ui, p, &widths, rect, &mut model.scan);
    });
}

fn column_at(rect: Rect, widths: &[f32; 9], pt: Pos2) -> Col {
    let mut x = rect.left();
    for (i, c) in COLUMNS.iter().enumerate() {
        x += widths[i];
        if pt.x < x {
            return c.0;
        }
    }
    Col::LastSeen
}

fn header(
    ui: &mut Ui,
    p: &Palette,
    widths: &[f32; 9],
    rect: Rect,
    scan: &mut crate::model::scan::ScanModel,
) {
    ui.painter().rect_filled(rect, 0.0, p.surface_2);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.line),
    );
    let mut x = rect.left();
    for (i, (col, key, sort, _, right)) in COLUMNS.iter().enumerate() {
        let cell = Rect::from_min_size(pos2(x, rect.top()), vec2(widths[i], HEADER_H));
        x += widths[i];
        let label = if *col == Col::Kind {
            String::new()
        } else {
            t(key).into_owned()
        };
        let active = sort.is_some() && *sort == Some(scan.sort_key);
        let id = ui.scope_id().with(("scan_col", i));
        let resp = ui.interact(
            cell,
            id,
            if sort.is_some() {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let color = if active || (sort.is_some() && resp.hovered()) {
            p.fg
        } else {
            p.fg_muted
        };
        // Sort direction: lucide ArrowUp / ArrowDown, 11 px, `gap-1` after the label.
        let arrow = match (active, scan.sort_dir) {
            (true, SortDir::Asc) => Some(Icon::ArrowUp),
            (true, SortDir::Desc) => Some(Icon::ArrowDown),
            _ => None,
        };
        const ARROW: f32 = 11.0;
        let arrow_w = if arrow.is_some() { ARROW + 4.0 } else { 0.0 };
        let inner = cell.shrink2(vec2(PAD, 0.0));
        let text_w = (inner.width() - arrow_w).max(1.0);
        let (text_pos, anchor) = if *right {
            (
                inner.right_center() - vec2(arrow_w, 0.0),
                Align2::RIGHT_CENTER,
            )
        } else {
            (inner.left_center(), Align2::LEFT_CENTER)
        };
        let w = paint_text(
            ui.painter(),
            text_pos,
            anchor,
            &label,
            prop(11.5),
            color,
            text_w,
        );
        if let Some(icon) = arrow {
            let x = if *right {
                inner.right() - ARROW / 2.0
            } else {
                inner.left() + w + 4.0 + ARROW / 2.0
            };
            icons::paint_at(ui.painter(), pos2(x, inner.center().y), ARROW, icon, color);
        }
        if *col == Col::Kind {
            resp.on_hover_text(t(key));
        } else if let Some(s) = sort
            && resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
        {
            scan.toggle_sort(*s);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_row(
    ui: &Ui,
    p: &Palette,
    rect: Rect,
    widths: &[f32; 9],
    d: &ScanDevice,
    connected: bool,
    raw: bool,
    selected: bool,
    hovered: bool,
    now: f64,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter_at(rect);
    if selected {
        painter.rect_filled(rect, 0.0, p.accent_soft);
    } else if hovered {
        painter.rect_filled(rect, 0.0, p.surface_2);
    }
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.line.gamma_multiply(0.6)),
    );
    let fade = if now - d.last_seen > STALE_MS {
        0.5
    } else {
        1.0
    };
    let fg = p.fg.gamma_multiply(fade);
    let muted = p.fg_muted.gamma_multiply(fade);
    let faint = p.fg_faint.gamma_multiply(fade);
    let cy = rect.center().y;
    let mut x = rect.left();
    for (i, (col, ..)) in COLUMNS.iter().enumerate() {
        let w = widths[i];
        let cell = Rect::from_min_max(pos2(x, rect.top()), pos2(x + w, rect.bottom()));
        x += w;
        let inner = cell.shrink2(vec2(PAD, 0.0));
        let cp = painter.with_clip_rect(cell);
        match col {
            Col::Kind => {
                let cls = DisplayClass::of(d, connected);
                cp.circle_filled(
                    pos2(cell.center().x, cy),
                    3.5,
                    cls.color(p).gamma_multiply(fade),
                );
            }
            Col::Name => {
                let (text, color) = match &d.name {
                    Some(n) => (n.as_str().to_owned(), fg),
                    None => (t("scan.unnamed").into_owned(), faint),
                };
                paint_text(
                    &cp,
                    inner.left_center(),
                    Align2::LEFT_CENTER,
                    &text,
                    prop(12.5),
                    color,
                    inner.width(),
                );
            }
            Col::Address => {
                let w = paint_text(
                    &cp,
                    inner.left_center(),
                    Align2::LEFT_CENTER,
                    &d.address,
                    mono(11.5),
                    fg,
                    inner.width(),
                );
                paint_text(
                    &cp,
                    pos2(inner.left() + w + 4.0, cy),
                    Align2::LEFT_CENTER,
                    &t(address_type_short_key(d.address_type)),
                    prop(10.0),
                    faint,
                    inner.width(),
                );
            }
            Col::Rssi => paint_rssi_bar(&cp, p, inner.right_center(), d.rssi_smooth, fade),
            Col::Interval => {
                paint_text(
                    &cp,
                    inner.right_center(),
                    Align2::RIGHT_CENTER,
                    &format_interval(d.interval_ms),
                    mono(11.5),
                    muted,
                    inner.width(),
                );
            }
            Col::Manufacturer => {
                if let (Some(m), Some(src)) = (&d.manufacturer, d.manufacturer_source) {
                    let inferred = src.is_inferred();
                    let unknown_id = matches!(
                        src,
                        crate::model::scan::device::ManufacturerSource::CompanyId {
                            known: false,
                            ..
                        }
                    );
                    let marker = if inferred {
                        t("scan.mfg.inferredShort").into_owned()
                    } else {
                        String::new()
                    };
                    let marker_w = if inferred {
                        cp.layout_no_wrap(marker.clone(), prop(10.0), faint)
                            .size()
                            .x
                            + 4.0
                    } else {
                        0.0
                    };
                    let font = if unknown_id { mono(11.5) } else { prop(12.5) };
                    let mut job = egui::text::LayoutJob::default();
                    job.append(
                        m,
                        0.0,
                        egui::TextFormat {
                            font_id: font,
                            color: muted,
                            italics: inferred,
                            ..Default::default()
                        },
                    );
                    job.wrap = egui::text::TextWrapping::truncate_at_width(
                        (inner.width() - marker_w).max(1.0),
                    );
                    let g = cp.layout_job(job);
                    let gw = g.size().x;
                    cp.galley(pos2(inner.left(), cy - g.size().y / 2.0), g, muted);
                    if inferred {
                        cp.text(
                            pos2(inner.left() + gw + 4.0, cy),
                            Align2::LEFT_CENTER,
                            marker,
                            prop(10.0),
                            faint,
                        );
                    }
                }
            }
            Col::Type => {
                let mut bx = inner.left();
                let mut put = |text: &str, color: egui::Color32| {
                    let r = paint_badge(&cp, pos2(bx, cy), text, color.gamma_multiply(fade));
                    bx = r.right() + 4.0;
                };
                if connected {
                    put(&t("scan.badge.connected"), p.ok);
                }
                let beacons = d.beacon_labels();
                for b in &beacons {
                    put(b, p.warn);
                }
                if !connected && beacons.is_empty() {
                    if !raw {
                        // The connectable flag is unknown on this backend.
                        put("—", p.fg_faint);
                    } else if d.connectable {
                        put(&t("scan.badge.connectable"), p.info);
                    } else {
                        put(&t("scan.badge.nonConnectable"), p.fg_faint);
                    }
                }
                if d.extended {
                    put(&t("scan.badge.ext"), p.accent);
                }
            }
            Col::Count => {
                paint_text(
                    &cp,
                    inner.right_center(),
                    Align2::RIGHT_CENTER,
                    &d.adv_count.to_string(),
                    mono(11.5),
                    muted,
                    inner.width(),
                );
            }
            Col::LastSeen => {
                paint_text(
                    &cp,
                    inner.right_center(),
                    Align2::RIGHT_CENTER,
                    &format_age(d.last_seen, now),
                    mono(11.5),
                    muted,
                    inner.width(),
                );
            }
        }
    }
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
                if ui
                    .button(RichText::new(t("scan.filter.reset")).size(12.0))
                    .clicked()
                {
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

    #[test]
    fn widths_respect_minimums_and_fill() {
        assert_eq!(min_table_width(), 800.0);
        let w = column_widths(min_table_width());
        assert_eq!(w.iter().sum::<f32>(), 800.0);
        let w = column_widths(812.0);
        assert!(
            (w.iter().sum::<f32>() - 812.0).abs() < 0.01,
            "fits exactly: {w:?}"
        );
        assert_eq!(w[0], 22.0);
        assert!(w[1] >= 130.0 && w[5] >= 110.0 && w[6] >= 96.0);
        let wide = column_widths(1400.0);
        assert!((wide.iter().sum::<f32>() - 1400.0).abs() < 0.5);
        assert!(wide[1] > wide[5] && wide[5] > wide[6], "fr 1.4 > 1.0 > 0.8");
    }
}
