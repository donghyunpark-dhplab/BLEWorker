//! Toast rendering and the error → toast rule (ARCHITECTURE §9.1): the title is the
//! translated `code` (or a caller-supplied context title), the backend's English `message` is
//! the detail. Failures are never swallowed.

use ble_core::CoreError;
use eframe::egui::{self, Align2, CornerRadius, RichText, Sense, Stroke, Ui, vec2};

use crate::i18n::{describe_error, error_title, t};
use crate::model::toast::{ToastKind, ToastModel};
use crate::theme;
use crate::widgets::icons::{self, Icon};

/// Error toast. Without `title`: title = translated code, detail = message. With `title`
/// (e.g. "Could not start the scan"): detail = translated code + message.
pub fn push_error(toasts: &mut ToastModel, err: &CoreError, title: Option<String>, now: f64) {
    tracing::warn!(code = err.code.as_str(), message = %err.message, context = ?title, "error shown to user");
    let (title, detail) = match title {
        Some(title) => (title, Some(describe_error(err))),
        None => (error_title(err), Some(err.message.clone())),
    };
    toasts.push(ToastKind::Error, title, detail, now);
}

/// Draws the toasts bottom-right above the status bar and schedules the repaint that expires them.
pub fn show(ctx: &egui::Context, toasts: &mut ToastModel, bottom_offset: f32) {
    let now = ctx.input(|i| i.time);
    if let Some(next) = toasts.expire(now) {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(next.max(0.0)));
    }
    if toasts.toasts().is_empty() {
        return;
    }
    let p = theme::current(ctx);
    let mut dismiss = Vec::new();
    egui::Area::new(egui::Id::unique("toasts"))
        .order(egui::Order::Foreground)
        .anchor(Align2::RIGHT_BOTTOM, vec2(-12.0, -bottom_offset))
        .interactable(true)
        .show(ctx, |ui| {
            ui.set_width(360.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            for toast in toasts.toasts() {
                let (tone, icon) = match toast.kind {
                    ToastKind::Info => (p.info, Icon::Info),
                    ToastKind::Success => (p.ok, Icon::CircleCheck),
                    ToastKind::Warn => (p.warn, Icon::TriangleAlert),
                    ToastKind::Error => (p.err, Icon::CircleX),
                };
                let frame = egui::Frame::NONE
                    .fill(p.surface_2)
                    .stroke(Stroke::new(1.0, p.line_strong))
                    .corner_radius(CornerRadius::same(3))
                    .shadow(egui::Shadow {
                        offset: [0, 4],
                        blur: 16,
                        spread: 0,
                        color: p.overlay,
                    })
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 6,
                        top: 8,
                        bottom: 8,
                    });
                let resp = frame.show(ui, |ui| {
                    ui.set_width(360.0 - 18.0);
                    ui.horizontal_top(|ui| {
                        // Kind icon, 15 px (`mt-px`), `gap-2`.
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let (ir, _) = ui.allocate_exact_size(vec2(15.0, 17.0), Sense::hover());
                        icons::paint(ui.painter(), ir, icon, tone);
                        let text_w = ui.available_width() - 28.0;
                        ui.vertical(|ui| {
                            ui.set_width(text_w);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&toast.title).size(13.0).color(p.fg),
                                )
                                .wrap(),
                            );
                            if let Some(d) = &toast.detail {
                                ui.add(
                                    egui::Label::new(RichText::new(d).size(12.0).color(p.fg_muted))
                                        .wrap()
                                        .selectable(true),
                                );
                            }
                        });
                        let close = dismiss_button(ui, &p);
                        if close.clicked() {
                            dismiss.push(toast.id);
                        }
                    });
                });
                // Coloured bar on the left edge (kind).
                let r = resp.response.rect;
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(r.min, egui::pos2(r.left() + 3.0, r.bottom())),
                    CornerRadius {
                        nw: 3,
                        sw: 3,
                        ne: 0,
                        se: 0,
                    },
                    tone,
                );
            }
        });
    for id in dismiss {
        toasts.dismiss(id);
    }
}

/// Toast close button: 20×20, X 13 px, faint until hovered; tooltip "Dismiss".
fn dismiss_button(ui: &mut Ui, p: &crate::theme::Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        if hovered {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(2), p.surface_3);
        }
        let color = if hovered { p.fg } else { p.fg_faint };
        icons::paint_at(ui.painter(), rect.center(), 13.0, Icon::X, color);
    }
    resp.on_hover_text(t("common.dismiss"))
}
