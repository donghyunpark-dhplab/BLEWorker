//! Service → characteristic → descriptor tree of one connection. Rows are
//! painted directly (a GATT database has tens of rows, so no virtualization is needed).

use std::collections::HashSet;

use ble_core::types::{GattCharacteristic, GattService, SubscribeMode};
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, TextStyle, Ui, pos2, vec2,
};

use crate::i18n::{t, t_with};
use crate::model::conn::ConnModel;
use crate::model::conn::view::{hex_to_ascii, prop_key, prop_short_key, sorted_properties};
use crate::model::fmt::{format_handle, format_hex};
use crate::names::{GattNameKind, short_uuid, uuid_secondary_vendor};
use crate::theme::Palette;
use crate::widgets::icons::{self, Icon};
use worker_ui::icons::ICON_SMALL;
use worker_ui::table::paint_selected_row;

use super::{Action, unnamed, uuid_name};

const SERVICE_H: f32 = 26.0;
const CHAR_H: f32 = 38.0;
const DESC_H: f32 = 20.0;

#[allow(clippy::too_many_arguments)]
pub(super) fn show(
    ui: &mut Ui,
    p: &Palette,
    conn: &ConnModel,
    address: &str,
    services: &[GattService],
    selected: Option<u16>,
    collapsed: &mut HashSet<(String, u16)>,
    actions: &mut Vec<Action>,
) {
    egui::ScrollArea::vertical()
        .id_salt(("gatt_tree", address))
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for s in services {
                let key = (address.to_owned(), s.handle);
                let open = !collapsed.contains(&key);
                if service_row(ui, p, s, open).clicked() {
                    if open {
                        collapsed.insert(key);
                    } else {
                        collapsed.remove(&key);
                    }
                }
                if open {
                    for c in &s.characteristics {
                        char_rows(ui, p, conn, address, c, selected == Some(c.handle), actions);
                    }
                }
            }
        });
}

/// The crate text steps the rows are drawn with (TXT-1): chips and secondary text small, names in the
/// body step, ids and values in the monospace step.
struct Fonts {
    small: FontId,
    body: FontId,
    mono: FontId,
}

impl Fonts {
    fn of(ui: &Ui) -> Self {
        let style = ui.style();
        Fonts {
            small: TextStyle::Small.resolve(style),
            body: TextStyle::Body.resolve(style),
            mono: TextStyle::Monospace.resolve(style),
        }
    }
}

fn text(
    painter: &egui::Painter,
    pos: Pos2,
    anchor: egui::Align2,
    s: &str,
    font: FontId,
    color: Color32,
    max_w: f32,
) -> Rect {
    let mut job = egui::text::LayoutJob::simple_singleline(s.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w.max(8.0));
    let galley = painter.layout_job(job);
    let rect = anchor.anchor_size(pos, galley.size());
    painter.galley(rect.min, galley, color);
    rect
}

fn service_row(ui: &mut Ui, p: &Palette, s: &GattService, open: bool) -> egui::Response {
    let f = Fonts::of(ui);
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, SERVICE_H), Sense::click());
    let name = uuid_name(&s.uuid, GattNameKind::Service);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let fill = if resp.hovered() {
            p.surface_2
        } else {
            p.surface_2.gamma_multiply(0.6)
        };
        painter.rect_filled(rect, CornerRadius::ZERO, fill);
        painter.hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            Stroke::new(1.0, p.line.gamma_multiply(0.6)),
        );
        let cy = rect.center().y;
        // `ChevronDown` / `ChevronRight`, 14 px.
        let chevron = if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        icons::paint_at(
            painter,
            pos2(rect.left() + 13.0, cy),
            ICON_SMALL,
            chevron,
            p.fg_muted,
        );
        let handle = text(
            painter,
            pos2(rect.right() - 8.0, cy),
            egui::Align2::RIGHT_CENTER,
            &format_handle(s.handle),
            f.mono.clone(),
            p.fg_faint,
            80.0,
        );
        let label = name
            .clone()
            .unwrap_or_else(|| unnamed(&s.uuid, GattNameKind::Service));
        let avail = handle.left() - rect.left() - 30.0;
        let n = text(
            painter,
            pos2(rect.left() + 24.0, cy),
            egui::Align2::LEFT_CENTER,
            &label,
            f.body.clone(),
            p.fg,
            avail * 0.6,
        );
        // An unnamed standard UUID (N5): the number starts where the name would.
        let gap = if label.is_empty() { 0.0 } else { 8.0 };
        text(
            painter,
            pos2(n.right() + gap, cy),
            egui::Align2::LEFT_CENTER,
            &short_uuid(&s.uuid),
            f.mono.clone(),
            p.fg_faint,
            handle.left() - n.right() - 16.0,
        );
    }
    // Tooltip: the full UUID and the owning company / vendor (e.g. the SIG member owner of an
    // aliased 0xFExx service).
    let mut tip = s.uuid.clone();
    if let Some(v) = uuid_secondary_vendor(&s.uuid, name.as_deref()) {
        tip = format!("{v}\n{tip}");
    }
    resp.on_hover_text(tip)
}

fn char_rows(
    ui: &mut Ui,
    p: &Palette,
    conn: &ConnModel,
    address: &str,
    c: &GattCharacteristic,
    selected: bool,
    actions: &mut Vec<Action>,
) {
    let f = Fonts::of(ui);
    let rt = conn.runtime(address, c.handle);
    let name = uuid_name(&c.uuid, GattNameKind::Characteristic)
        .or_else(|| c.user_description.clone())
        .unwrap_or_else(|| unnamed(&c.uuid, GattNameKind::Characteristic));
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, CHAR_H), Sense::click());
    if resp.clicked() {
        actions.push(Action::SelectHandle(address.to_owned(), c.handle));
    }
    // Hover target of the subscription bell.
    let mut bell: Option<(Rect, &'static str)> = None;
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if selected {
            // COL-2: the faint accent tint and the accent bar at the left.
            paint_selected_row(ui, rect);
        } else if resp.hovered() {
            painter.rect_filled(rect, CornerRadius::ZERO, p.surface_2);
        }
        let top = rect.top() + 11.0;
        let bottom = rect.top() + 27.0;

        // Right side: property chips, latest value below.
        let mut x = rect.right() - 8.0;
        let chips: Vec<_> = sorted_properties(&c.properties).collect();
        for prop in chips.iter().rev() {
            let label = t(&prop_short_key(*prop));
            let galley = painter.layout_no_wrap(label.into_owned(), f.small.clone(), p.fg_muted);
            let chip = Rect::from_min_size(
                pos2(x - galley.size().x - 6.0, top - 7.0),
                vec2(galley.size().x + 6.0, 14.0),
            );
            painter.rect(
                chip,
                CornerRadius::same(2),
                p.surface_3,
                Stroke::new(1.0, p.line_strong),
                egui::StrokeKind::Inside,
            );
            painter.galley(chip.center() - galley.size() / 2.0, galley, p.fg_muted);
            x = chip.left() - 2.0;
        }
        let chips_left = x;
        let mut value_left = rect.right();
        if let Some(v) = rt.and_then(|r| r.value.as_deref()) {
            let r = text(
                painter,
                pos2(rect.right() - 8.0, bottom),
                egui::Align2::RIGHT_CENTER,
                &format_hex(v, Some(8)),
                f.mono.clone(),
                p.rx,
                150.0,
            );
            value_left = r.left();
        }

        // Left side: name (+ subscription chip), UUID and handle.
        let left = rect.left() + 24.0;
        let n = text(
            painter,
            pos2(left, top),
            egui::Align2::LEFT_CENTER,
            &name,
            f.body.clone(),
            p.fg,
            chips_left - left - 24.0,
        );
        // Subscribed: `BellRing` 12 px in the accent colour after the name.
        if let Some(mode) = rt
            .map(|r| r.subscription)
            .filter(|m| *m != SubscribeMode::None)
        {
            let at = pos2(n.right() + 6.0 + 6.0, top);
            icons::paint_at(painter, at, ICON_SMALL, Icon::BellRing, p.accent);
            let key = match mode {
                SubscribeMode::Indicate => "gatt.subMode.indicate",
                _ => "gatt.subMode.notify",
            };
            bell = Some((Rect::from_center_size(at, vec2(12.0, 12.0)), key));
        }
        let uuid = short_uuid(&c.uuid);
        let u = text(
            painter,
            pos2(left, bottom),
            egui::Align2::LEFT_CENTER,
            &uuid,
            f.mono.clone(),
            p.fg_faint,
            (value_left - left - 70.0).max(40.0),
        );
        text(
            painter,
            pos2(u.right() + 8.0, bottom),
            egui::Align2::LEFT_CENTER,
            &format_handle(c.handle),
            f.mono.clone(),
            p.fg_faint,
            60.0,
        );
    }
    // Over the bell only its own tooltip shows (not the row's UUID / properties one).
    let bell_hit =
        bell.map(|(area, key)| (ui.interact(area, resp.id.with("bell"), Sense::hover()), key));
    match bell_hit {
        Some((hit, key)) if hit.hovered() => {
            hit.on_hover_text(t(key));
        }
        _ => {
            resp.on_hover_ui(|ui| {
                ui.label(&c.uuid);
                let props: Vec<_> = sorted_properties(&c.properties)
                    .map(|p| t(&prop_key(p)).into_owned())
                    .collect();
                ui.label(props.join(", "));
                // The row's value is shown in hex; the tooltip adds the whole value and its
                // text (ASCII), which the detail pane shows too.
                if let Some(v) = rt
                    .and_then(|r| r.value.as_deref())
                    .filter(|v| !v.is_empty())
                {
                    ui.label(egui::RichText::new(format_hex(v, None)).monospace());
                    ui.label(t_with("gatt.treeValueAscii", &[("text", &hex_to_ascii(v))]));
                }
            });
        }
    }

    for d in &c.descriptors {
        let (rect, resp) = ui.allocate_exact_size(vec2(w, DESC_H), Sense::click());
        if resp.clicked() {
            actions.push(Action::SelectHandle(address.to_owned(), c.handle));
        }
        if !ui.is_rect_visible(rect) {
            continue;
        }
        let painter = ui.painter();
        if resp.hovered() {
            painter.rect_filled(rect, CornerRadius::ZERO, p.surface_2);
        }
        let cy = rect.center().y;
        let short = short_uuid(&d.uuid);
        let right = format!(
            "{} {}",
            if short.len() <= 8 { short.as_str() } else { "" },
            format_handle(d.handle)
        );
        let r = text(
            painter,
            pos2(rect.right() - 8.0, cy),
            egui::Align2::RIGHT_CENTER,
            right.trim_start(),
            f.mono.clone(),
            p.fg_faint,
            120.0,
        );
        let name = uuid_name(&d.uuid, GattNameKind::Descriptor)
            .unwrap_or_else(|| unnamed(&d.uuid, GattNameKind::Descriptor));
        text(
            painter,
            pos2(rect.left() + 40.0, cy),
            egui::Align2::LEFT_CENTER,
            &name,
            f.small.clone(),
            p.fg_muted,
            r.left() - rect.left() - 48.0,
        );
    }
}
