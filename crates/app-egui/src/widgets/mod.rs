//! Shared widgets. Kept small; screens add what they need.

pub mod editor;
pub mod files;
pub mod icons;
pub mod number_field;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Painter, Pos2, Rect, Response, RichText, Sense,
    Stroke, TextStyle, Ui, pos2, vec2,
};
use worker_ui::widgets::Choice;

use crate::theme;

/// "Pick one" in one row of equal-width cells (SEG-1 to SEG-3): `worker_ui::widgets::segmented`.
/// Returns the newly picked value, if any. In a disabled `ui` every cell is disabled.
pub fn segmented<T: Copy + PartialEq>(ui: &mut Ui, value: T, items: &[(T, String)]) -> Option<T> {
    let enabled = ui.is_enabled();
    let choices: Vec<Choice<T>> = items
        .iter()
        .map(|(id, label)| Choice::new(*id, label.as_str()).enabled(enabled))
        .collect();
    // The labels tell this control from another in the same `ui`.
    let salt = items
        .iter()
        .map(|(_, label)| label.as_str())
        .collect::<Vec<_>>()
        .join("|");
    let mut current = value;
    let out = worker_ui::widgets::segmented(ui, ("ble_segmented", salt), &mut current, &choices);
    out.response.changed().then_some(current)
}

/// Height of a badge.
pub const BADGE_HEIGHT: f32 = 16.0;
/// Room left and right of a badge's text.
const BADGE_PAD: f32 = 5.0;

/// Badge: a tinted pill with coloured text in the small text size (the one badge of the app, GEN-1).
/// Paints it with its left edge centre at `left_center`; returns its rect.
pub fn paint_badge(painter: &Painter, left_center: Pos2, text: &str, color: Color32) -> Rect {
    let font = TextStyle::Small.resolve(&painter.ctx().global_style());
    let galley = painter.layout_no_wrap(text.to_owned(), font, color);
    let size = vec2(galley.size().x + 2.0 * BADGE_PAD, BADGE_HEIGHT);
    let rect = Rect::from_min_size(pos2(left_center.x, left_center.y - size.y / 2.0), size);
    painter.rect(
        rect,
        CornerRadius::same(2),
        color.gamma_multiply(0.14),
        Stroke::new(1.0, color.gamma_multiply(0.45)),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        pos2(
            rect.left() + BADGE_PAD,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color,
    );
    rect
}

/// The width of a badge with `text` as `painter` lays it out.
pub fn badge_width_in(painter: &Painter, text: &str) -> f32 {
    let font = TextStyle::Small.resolve(&painter.ctx().global_style());
    painter
        .layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER)
        .size()
        .x
        + 2.0 * BADGE_PAD
}

/// The width of a badge with `text`.
pub fn badge_width(ui: &Ui, text: &str) -> f32 {
    badge_width_in(ui.painter(), text)
}

/// [`paint_badge`] as a laid-out widget.
pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let (rect, resp) =
        ui.allocate_exact_size(vec2(badge_width(ui, text), BADGE_HEIGHT), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_badge(ui.painter(), rect.left_center(), text, color);
    }
    resp
}

/// A painter on the layer of `ui` that does not fade what it paints. The painter of a disabled
/// `ui` (the page behind a card, SRF-2) fades its fills toward the page colour, so a flat face
/// (a band, a table header) drawn with it comes out lighter than the crate's own bands under the
/// scrim. Use this painter for the fills of such faces; their text and lines are drawn as usual.
pub fn face_painter(ui: &Ui) -> egui::Painter {
    ui.ctx()
        .layer_painter(ui.layer_id())
        .with_clip_rect(ui.clip_rect())
}

/// A `Frame` filled with `fill` (`margin` inside it) that is as wide as the room, with `add` drawn
/// in it.
///
/// The fill is painted by a painter of its own into a slot reserved before the content. While a
/// card is open the page is disabled (SRF-2), and the painter of a disabled `ui` fades what it
/// paints toward the page colour: a `Frame` filled inside it came out half transparent, so a band
/// was lighter than the crate's toolbar under the scrim (+3 per channel at both ends of the
/// scale). The painter of the layer has no fade. Use it for the bands of a page (headers,
/// toolbars); the content of the band is faded as it should be.
pub fn opaque_frame<R>(
    ui: &mut Ui,
    fill: eframe::egui::Color32,
    margin: egui::Margin,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let slot = ui.painter().add(egui::Shape::Noop);
    let band = egui::Frame::NONE.inner_margin(margin).show(ui, add);
    ui.ctx()
        .layer_painter(ui.layer_id())
        .with_clip_rect(ui.clip_rect())
        .set(
            slot,
            egui::Shape::rect_filled(band.response.rect, 0.0, fill),
        );
    band.inner
}

/// A band of `fill` as high as a header (32), as wide as the room (see [`opaque_frame`]).
pub fn opaque_band(ui: &mut Ui, fill: eframe::egui::Color32, add: impl FnOnce(&mut Ui)) {
    opaque_frame(ui, fill, egui::Margin::symmetric(10, 0), |ui| {
        ui.set_height(32.0);
        ui.set_width(ui.available_width());
        add(ui);
    });
}

/// Header row at the top of pages and panels (`SectionHeader`).
pub fn section_header(ui: &mut Ui, title: &str, actions: impl FnOnce(&mut Ui)) {
    let p = theme::current(ui.ctx());
    opaque_band(ui, p.surface_2, |ui| {
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new(title).strong().color(p.fg_muted));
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

/// `EmptyState icon={…} action={<Button …>}`: extra large icon in the faint text colour (a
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
        ui.label(RichText::new(title).color(p.fg_muted));
        if let Some(hint) = hint {
            // `max-w-sm`: the hint wraps at 384 px.
            let w = ui.available_width().min(384.0);
            ui.allocate_ui(vec2(w, 0.0), |ui| {
                ui.with_layout(Layout::top_down(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(hint).small().color(p.fg_faint)).wrap());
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

/// Accent ("primary") button: `worker_ui::widgets::primary_button`; disabled when not `enabled`.
pub fn primary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    if enabled {
        worker_ui::widgets::primary_button(ui, None, text)
    } else {
        ui.add_enabled(
            false,
            egui::Button::new(worker_ui::widgets::button_text(ui, text)),
        )
    }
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

/// Helpers for the screen tests of this crate: a context like the app's, and a walk over what a
/// pass drew.
/// What a check box takes besides its text: the box, the gap to the text and a little margin.
const CHECK_EXTRA: f32 = 34.0;

/// Check boxes in lines that break between boxes: `worker_ui::widgets::checkbox` is a nested
/// `Ui`, which a wrapping layout does not move to the next line (it gives the box what is left
/// of the line, and its text breaks letter by letter), so the lines are made here from the
/// widths of the labels. `room`: the width of a line; `gap`: between two boxes.
pub fn check_flow<T: Copy>(
    ui: &mut eframe::egui::Ui,
    room: f32,
    gap: f32,
    items: &[(T, eframe::egui::RichText)],
    is_on: impl Fn(T) -> bool,
    mut set: impl FnMut(T, bool),
) {
    let widths: Vec<f32> = items
        .iter()
        .map(|(_, text)| {
            eframe::egui::WidgetText::from(text.clone())
                .into_galley(
                    ui,
                    Some(eframe::egui::TextWrapMode::Extend),
                    f32::INFINITY,
                    eframe::egui::TextStyle::Body,
                )
                .size()
                .x
                + CHECK_EXTRA
        })
        .collect();
    let mut start = 0;
    while start < items.len() {
        let mut end = start + 1;
        let mut used = widths[start];
        while end < items.len() && used + gap + widths[end] <= room {
            used += gap + widths[end];
            end += 1;
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (item, text) in &items[start..end] {
                let mut on = is_on(*item);
                if worker_ui::widgets::checkbox(ui, &mut on, text.clone()).changed() {
                    set(*item, on);
                }
            }
        });
        start = end;
    }
}

/// Notes that `rect` is the viewport of a scroll area that scrolls sideways on purpose (a table
/// wider than the pane): the fit tests leave what such a viewport clips out of their check.
/// Does nothing outside the tests.
pub fn note_sideways_viewport(_ctx: &egui::Context, rect: eframe::egui::Rect) {
    #[cfg(test)]
    test_util::SIDEWAYS.with(|v| v.borrow_mut().push(rect));
    #[cfg(not(test))]
    let _ = rect;
}

/// `add` in a column exactly `width` wide. A text field sizes itself from the room it is given,
/// and a toolbar group (`worker_ui::toolbar::toolbar`) first gets no room at all and then keeps
/// the size it measured: without this the field stays one character wide.
pub fn fixed_width<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(width);
        add(ui)
    })
    .inner
}

#[cfg(test)]
pub(crate) mod test_util {
    use eframe::egui::{self, Shape};
    use worker_ui::theme::TEXT_SIZES;

    use crate::model::ui::ThemePreference;

    thread_local! {
        /// The viewports of the scroll areas that scroll sideways on purpose, noted in this pass.
        pub static SIDEWAYS: std::cell::RefCell<Vec<egui::Rect>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// A context with the app's fonts and the light theme.
    pub fn test_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        crate::theme::apply(&ctx, ThemePreference::Light);
        ctx
    }

    fn walk(shape: &Shape, f: &mut dyn FnMut(&Shape)) {
        f(shape);
        if let Shape::Vec(v) = shape {
            for s in v {
                walk(s, f);
            }
        }
    }

    /// Calls `f` with every shape of `out`, nested ones too.
    pub fn for_each_shape(out: &egui::FullOutput, f: &mut dyn FnMut(&Shape)) {
        for c in &out.shapes {
            walk(&c.shape, f);
        }
    }

    /// Draws what `make` returns (a page, called once per frame) on a screen of `width` x
    /// `height` points and fails when a shape reaches past the right edge: text 1.0, 1.15 and
    /// 1.3 times as large (Linux's Noto Sans CJK is wider than Windows' Malgun Gothic) and both
    /// languages. `make` is called once for each of the six runs with the context to draw in
    /// and returns the page's frame function (the page keeps its state in it).
    ///
    /// A shape counts as cut when it reaches past the edge it is clipped at (the screen's or that
    /// of a scroll area's viewport, so a card running past a vertical scroll area's right edge is
    /// found too). Left out, because it is cut on purpose: what a scroll area that scrolls
    /// sideways on purpose clips (it says so with [`note_sideways_viewport`](super::note_sideways_viewport)),
    /// and the shapes inside the rectangle `scrolls` (a table without that note, such as the
    /// scanner's and the log's rows).
    pub fn assert_fits<F>(
        what: &str,
        width: f32,
        height: f32,
        scrolls: Option<egui::Rect>,
        mut make: impl FnMut(&egui::Context) -> F,
    ) where
        F: FnMut(&mut egui::Ui),
    {
        use crate::i18n::Locale;
        for locale in [Locale::Ko, Locale::En] {
            for grow in [1.0_f32, 1.15, 1.3] {
                crate::i18n::with_test_locale(locale, || {
                    let ctx = test_ctx();
                    ctx.all_styles_mut(|s| {
                        for f in s.text_styles.values_mut() {
                            f.size *= grow;
                        }
                    });
                    let mut frame = make(&ctx);
                    let mut cut: Vec<(String, f32)> = Vec::new();
                    for _ in 0..8 {
                        SIDEWAYS.with(|v| v.borrow_mut().clear());
                        let input = egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(width, height),
                            )),
                            ..Default::default()
                        };
                        let mut out = ctx.run_ui(input, |ui| frame(ui));
                        out.textures_delta.clear();
                        cut.clear();
                        let viewports: Vec<egui::Rect> = SIDEWAYS.with(|v| v.borrow().clone());
                        for c in &out.shapes {
                            walk(&c.shape, &mut |s| {
                                if matches!(s, Shape::Vec(_)) {
                                    return;
                                }
                                let r = s.visual_bounding_rect();
                                // Cut = the shape reaches past the edge it is clipped at: the
                                // screen's, or that of a viewport (a scroll area, a panel).
                                if !r.is_finite()
                                    // Clipped away entirely (below the visible part of a page
                                    // that scrolls vertically): nothing to see.
                                    || !(c.clip_rect.width() > 0.0 && c.clip_rect.height() > 0.0)
                                    || r.min.y >= height
                                    || r.max.y <= 0.0
                                    || r.width() >= width - 1.0
                                    || r.right() <= c.clip_rect.right().min(width) + 1.0
                                    || scrolls.is_some_and(|z| z.contains(r.min))
                                    // (By the horizontal extent: a page that scrolls vertically
                                    // clips the table to the visible part of it.)
                                    || viewports.iter().any(|v| {
                                        c.clip_rect.min.x >= v.min.x - 20.0
                                            && c.clip_rect.max.x <= v.max.x + 20.0
                                            && r.min.y >= v.min.y - 2.0
                                    })
                                {
                                    return;
                                }
                                let name: String = match s {
                                    Shape::Text(t) => format!("Text {:?}", t.galley.text()),
                                    _ => format!("{s:?}").chars().take(70).collect(),
                                };
                                cut.push((name, r.right()));
                            });
                        }
                    }
                    assert!(
                        cut.is_empty(),
                        "{what}, {locale:?}, text x{grow}: cut at the right edge ({width}): {cut:#?}"
                    );
                });
            }
        }
    }

    /// Calls `f` with every text shape of `out`.
    pub fn for_each_text(out: &egui::FullOutput, f: &mut dyn FnMut(&egui::epaint::TextShape)) {
        for_each_shape(out, &mut |s| {
            if let Shape::Text(t) = s {
                f(t);
            }
        });
    }

    /// TXT-1: every text drawn (icons are glyphs of the icon font, not text) is in one of the
    /// four sizes of the crate's theme, or in one of `extra` (the finder's display sizes).
    pub fn assert_text_sizes(out: &egui::FullOutput, what: &str, extra: &[f32]) {
        let mut found = 0;
        for_each_text(out, &mut |t| {
            for section in &t.galley.job.sections {
                let font = &section.format.font_id;
                if font.family == egui::FontFamily::Name(crate::fonts::ICON_FAMILY.into()) {
                    continue;
                }
                found += 1;
                assert!(
                    TEXT_SIZES.contains(&font.size) || extra.contains(&font.size),
                    "{what}: {:?} is {} points",
                    t.galley.text(),
                    font.size
                );
            }
        });
        assert!(found > 0, "{what}: no text drawn");
    }

    /// [`assert_text_sizes`] without extra sizes.
    pub fn assert_crate_text_sizes(out: &egui::FullOutput, what: &str) {
        assert_text_sizes(out, what, &[]);
    }

    /// The sizes of the icons drawn (glyphs of the icon font): ICN-1 allows four.
    pub fn icon_sizes(out: &egui::FullOutput) -> Vec<f32> {
        let mut sizes = Vec::new();
        for_each_text(out, &mut |t| {
            for section in &t.galley.job.sections {
                let font = &section.format.font_id;
                if font.family == egui::FontFamily::Name(crate::fonts::ICON_FAMILY.into()) {
                    sizes.push(font.size);
                }
            }
        });
        sizes
    }
}

#[cfg(test)]
mod tests {
    /// A text field in a toolbar group keeps its width (it first gets no room in a group).
    #[test]
    fn a_field_in_a_toolbar_group_keeps_its_width() {
        use worker_ui::toolbar::{Block, toolbar};
        let ctx = egui::Context::default();
        let mut text = String::new();
        let mut width = 0.0;
        for _ in 0..4 {
            worker_ui::test_support::run_frame(&ctx, |ui| {
                toolbar(ui, "t", &[false], &[], |ui, block, _| {
                    if block == Block::Left {
                        width = super::fixed_width(ui, 200.0, |ui| {
                            ui.add(egui::TextEdit::singleline(&mut text).desired_width(200.0))
                        })
                        .rect
                        .width();
                    }
                });
            });
        }
        assert!(width >= 199.0, "{width}");
    }

    /// BTN-4: the reason a Save or Revert is disabled; none while it can be used.
    #[test]
    fn disabled_save_and_revert_have_a_reason() {
        assert!(super::save_blocked(true, 0, false).is_none());
        assert!(super::save_blocked(false, 0, false).is_some());
        assert!(super::save_blocked(true, 2, false).is_some());
        assert!(super::save_blocked(true, 0, true).is_some());
        assert!(super::revert_blocked(true).is_none());
        assert!(super::revert_blocked(false).is_some());
    }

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

    use super::test_util::{assert_crate_text_sizes, for_each_shape, icon_sizes, test_ctx};
    use worker_ui::test_support::run_frame;
    use worker_ui::theme::palette_of;

    /// SEG-1 to SEG-3: the control is the crate's: every cell as wide as the widest label with
    /// room at both ends, and only the chosen cell is filled, with the accent.
    #[test]
    fn segmented_is_the_crate_control() {
        let ctx = test_ctx();
        let items = [(1, "A".to_owned()), (2, "A much longer label".to_owned())];
        let mut cells = Vec::new();
        let mut accent = None;
        let out = run_frame(&ctx, |ui| {
            accent = Some(palette_of(ui).accent_fill);
            assert_eq!(segmented(ui, 1, &items), None, "no click, no change");
        });
        let accent = accent.unwrap();
        for_each_shape(&out, &mut |s| {
            if let egui::Shape::Rect(r) = s
                && r.fill == accent
            {
                cells.push(r.rect);
            }
        });
        assert_eq!(cells.len(), 1, "one chosen cell is filled with the accent");
        let widest = worker_ui::widgets::SEGMENT_SIDE_PADDING * 2.0;
        assert!(cells[0].width() > widest + 60.0, "{:?}", cells[0]);
        assert_crate_text_sizes(&out, "segmented");
    }

    /// The one badge: small text, one height, a tint of its colour.
    #[test]
    fn the_badge_is_small_and_has_one_height() {
        let ctx = test_ctx();
        let mut rects = Vec::new();
        let out = run_frame(&ctx, |ui| {
            for text in ["iBeacon", "Connectable"] {
                rects.push(badge(ui, text, Color32::RED).rect);
            }
        });
        assert!(rects.iter().all(|r| r.height() == BADGE_HEIGHT));
        assert!(rects[1].width() > rects[0].width());
        let mut sizes = Vec::new();
        crate::widgets::test_util::for_each_text(&out, &mut |t| {
            sizes.push(t.galley.job.sections[0].format.font_id.size);
        });
        assert_eq!(sizes, [worker_ui::theme::TEXT_SMALL; 2]);
    }

    /// ICN-1: the icon sizes of this module are the crate's four.
    #[test]
    fn icon_sizes_are_the_crate_sizes() {
        let ctx = test_ctx();
        let out = run_frame(&ctx, |ui| {
            empty_state_icon(ui, icons::Icon::Inbox, "Nothing", Some("Hint"));
            icons::button(
                ui,
                icons::ButtonKind::Default,
                Some(icons::Icon::Play),
                "Go",
                true,
            );
            icons::icon_button(ui, icons::Icon::Copy, "Copy", false);
            icons::icon_button_md(ui, icons::Icon::Copy, "Copy", false);
        });
        let sizes = icon_sizes(&out);
        assert_eq!(sizes.len(), 4, "{sizes:?}");
        for size in sizes {
            assert!(worker_ui::icons::ICON_SIZES.contains(&size), "{size}");
        }
        assert_crate_text_sizes(&out, "empty state and buttons");
    }
}

/// BTN-4: a disabled button says why, on hover. `reason` is `None` while the button is enabled
/// (or when its own label already says it, e.g. "Connecting").
pub fn why_disabled(resp: Response, reason: Option<&str>) -> Response {
    match reason {
        Some(r) if !resp.enabled() => resp.on_disabled_hover_text(r),
        _ => resp,
    }
}

/// Why an editor's Save is disabled: errors first, then nothing to save, then a save running.
pub fn save_blocked(dirty: bool, errors: usize, saving: bool) -> Option<String> {
    if errors > 0 {
        Some(crate::i18n::t("common.blocked_fixErrors").into_owned())
    } else if !dirty {
        Some(crate::i18n::t("common.blocked_noChanges").into_owned())
    } else if saving {
        Some(crate::i18n::t("common.blocked_busy").into_owned())
    } else {
        None
    }
}

/// Why Revert is disabled.
pub fn revert_blocked(dirty: bool) -> Option<String> {
    (!dirty).then(|| crate::i18n::t("common.blocked_noChanges").into_owned())
}
