//! Shared widgets. Kept small; screens add what they need.

pub mod editor;
pub mod files;
pub mod icons;
pub mod number_field;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Response, RichText, Sense, Stroke, Ui, vec2,
};

use crate::theme::{self, Palette, Tone};

/// Status-bar cell: optional dot, faint label, muted value; clickable when
/// `clickable`. Returns the cell's response.
pub fn status_item(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    value: &str,
    tone: Option<Tone>,
    hover: Option<&str>,
    clickable: bool,
) -> Response {
    let font = egui::FontId::proportional(11.5);
    let label_g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), p.fg_faint);
    let value_g = ui
        .painter()
        .layout_no_wrap(value.to_owned(), font, p.fg_muted);
    let pad = 10.0;
    let dot_w = if tone.is_some() { 6.0 + 6.0 } else { 0.0 };
    let w = pad + dot_w + label_g.size().x + 6.0 + value_g.size().x + pad;
    let h = ui.available_height();
    let sense = if clickable {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), sense);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if clickable && resp.hovered() {
            painter.rect_filled(rect, 0.0, p.surface_3);
        }
        painter.vline(rect.right(), rect.y_range(), Stroke::new(1.0, p.line));
        let mut x = rect.left() + pad;
        let cy = rect.center().y;
        if let Some(t) = tone {
            painter.circle_filled(egui::pos2(x + 3.0, cy), 3.0, p.tone(t));
            x += dot_w;
        }
        painter.galley(
            egui::pos2(x, cy - label_g.size().y / 2.0),
            label_g.clone(),
            p.fg_faint,
        );
        x += label_g.size().x + 6.0;
        painter.galley(
            egui::pos2(x, cy - value_g.size().y / 2.0),
            value_g,
            p.fg_muted,
        );
    }
    let resp = if clickable {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    match hover {
        Some(h) => resp.on_hover_text(h),
        None => resp,
    }
}

/// Compact button group (`Tabs variant="segmented"`). Returns the newly picked value, if any.
pub fn segmented<T: Copy + PartialEq>(ui: &mut Ui, value: T, items: &[(T, String)]) -> Option<T> {
    let p = theme::current(ui.ctx());
    let mut picked = None;
    egui::Frame::NONE
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.line_strong))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::same(1))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.horizontal(|ui| {
                for (id, label) in items {
                    let active = *id == value;
                    let text = RichText::new(label.as_str()).size(12.0).color(if active {
                        p.fg
                    } else {
                        p.fg_muted
                    });
                    let btn = egui::Button::new(text)
                        .fill(if active {
                            p.surface_3
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(2))
                        .min_size(vec2(0.0, 22.0));
                    if ui.add(btn).clicked() && !active {
                        picked = Some(*id);
                    }
                }
            });
        });
    picked
}

/// Header row at the top of pages and panels (`SectionHeader`).
pub fn section_header(ui: &mut Ui, title: &str, actions: impl FnOnce(&mut Ui)) {
    let p = theme::current(ui.ctx());
    egui::Frame::NONE
        .fill(p.surface_2)
        .inner_margin(egui::Margin::symmetric(10, 0))
        .show(ui, |ui| {
            ui.set_height(32.0);
            ui.set_width(ui.available_width());
            ui.horizontal_centered(|ui| {
                ui.label(RichText::new(title).size(12.0).strong().color(p.fg_muted));
                ui.with_layout(Layout::right_to_left(Align::Center), actions);
            });
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
}

/// Centered icon, title + hint (`EmptyState` without `icon`: lucide `Inbox`).
pub fn empty_state(ui: &mut Ui, title: &str, hint: Option<&str>) {
    empty_state_icon(ui, icons::Icon::Inbox, title, hint);
}

/// `EmptyState icon={…}`.
pub fn empty_state_icon(ui: &mut Ui, icon: icons::Icon, title: &str, hint: Option<&str>) {
    empty_state_action(ui, icon, title, hint, None);
}

/// `EmptyState icon={…} action={<Button …>}`: 28 px icon in the faint text colour (a
/// `LoaderCircle` spins), title, hint, then the action button
/// `(kind, icon, label)`. Returns whether the button was clicked.
pub fn empty_state_action(
    ui: &mut Ui,
    icon: icons::Icon,
    title: &str,
    hint: Option<&str>,
    action: Option<(icons::ButtonKind, Option<icons::Icon>, &str)>,
) -> bool {
    let p = theme::current(ui.ctx());
    let mut clicked = false;
    ui.with_layout(Layout::top_down(Align::Center), |ui| {
        let h = ui.available_height();
        ui.add_space((h / 2.0 - 50.0).max(12.0));
        let (rect, _) = ui.allocate_exact_size(
            vec2(icons::size::EMPTY_STATE, icons::size::EMPTY_STATE),
            Sense::hover(),
        );
        if icon == icons::Icon::LoaderCircle {
            icons::paint_rotated(
                ui.painter(),
                rect.center(),
                icons::size::EMPTY_STATE,
                icon,
                p.fg_faint,
                icons::spin(ui.ctx()),
            );
        } else {
            icons::paint(ui.painter(), rect, icon, p.fg_faint);
        }
        // `gap-2` between the parts.
        ui.add_space(4.0);
        ui.label(RichText::new(title).size(13.0).color(p.fg_muted));
        if let Some(hint) = hint {
            // `max-w-sm`: the hint wraps at 384 px.
            let w = ui.available_width().min(384.0);
            ui.allocate_ui(vec2(w, 0.0), |ui| {
                ui.with_layout(Layout::top_down(Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(hint).size(12.0).color(p.fg_faint)).wrap(),
                    );
                });
            });
        }
        if let Some((kind, icon, label)) = action {
            ui.add_space(8.0);
            clicked = icons::button(ui, kind, icon, label, true).clicked();
        }
    });
    clicked
}

/// Accent ("primary") button.
pub fn primary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let p = theme::current(ui.ctx());
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(p.accent_fg))
            .fill(p.accent)
            .stroke(Stroke::NONE)
            .min_size(vec2(0.0, 24.0)),
    )
}

/// Column widths of a CSS grid track list for a row `total` px wide: `(px, 0.0)` is a fixed
/// column, `(min, fr)` is `minmax(min, fr)`. Like CSS, a flexible column whose share would fall
/// below its minimum is frozen at the minimum and the rest of the space is shared among the
/// others, so the columns never add up to more than `total` unless every one is at its minimum.
pub fn grid_widths<const N: usize>(cols: &[(f32, f32); N], total: f32) -> [f32; N] {
    let mut out = [0.0; N];
    let mut free = total;
    let mut flexible = [false; N];
    for (i, &(w, fr)) in cols.iter().enumerate() {
        if fr > 0.0 {
            flexible[i] = true;
        } else {
            out[i] = w;
            free -= w;
        }
    }
    loop {
        let fr_sum: f32 = (0..N).filter(|&i| flexible[i]).map(|i| cols[i].1).sum();
        if fr_sum <= 0.0 {
            break;
        }
        let mut frozen = false;
        // Shares of this pass all come from the space free at its start.
        let pass_free = free.max(0.0);
        for i in 0..N {
            if flexible[i] && pass_free * cols[i].1 / fr_sum < cols[i].0 {
                out[i] = cols[i].0;
                free -= cols[i].0;
                flexible[i] = false;
                frozen = true;
            }
        }
        if !frozen {
            for i in 0..N {
                if flexible[i] {
                    out[i] = free * cols[i].1 / fr_sum;
                }
            }
            break;
        }
    }
    out
}

/// Sum of the minimum widths of a grid track list (narrower areas scroll horizontally).
pub fn grid_min_width(cols: &[(f32, f32)]) -> f32 {
    cols.iter().map(|c| c.0).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_widths_fill_exactly_and_respect_minimums() {
        let cols = [
            (22.0, 0.0),
            (130.0, 1.4),
            (158.0, 0.0),
            (110.0, 1.0),
            (96.0, 0.8),
        ];
        let min = grid_min_width(&cols);
        assert_eq!(min, 516.0);
        // Just above the minimum: the plain fr split would give the 0.8 column less than 96 and
        // overflow the row; it is frozen and the others share the rest.
        let w = grid_widths(&cols, 530.0);
        assert!((w.iter().sum::<f32>() - 530.0).abs() < 0.01, "{w:?}");
        assert_eq!(w[4], 96.0);
        assert!(w[1] >= 130.0 && w[3] >= 110.0);
        // Narrower than the minimum: everything at its minimum (the caller scrolls).
        assert_eq!(grid_widths(&cols, 300.0), [22.0, 130.0, 158.0, 110.0, 96.0]);
        let wide = grid_widths(&cols, 1180.0);
        assert!((wide.iter().sum::<f32>() - 1180.0).abs() < 0.01);
        assert!((wide[1] / wide[3] - 1.4).abs() < 0.001);
    }
}
