//! Form widgets shared by the Macros, Definitions and (later) Peripheral editors. The
//! draft/dirty logic is the pure [`Draft`] in `model::editor`, re-exported here.
//!
//! The widgets keep the user's raw text while typing and only canonicalize on blur / commit
//! numbers that parse, so half-typed values are never rewritten under the cursor. Validation
//! lives in the models; these widgets only show the resulting [`Issue`]s.
//!
//! Text state that must outlive a frame (the number fields' raw text) is kept in egui's
//! temporary memory under an id built from the widget's `id_salt`, so give every field of a
//! list a salt that includes its position.

use std::fmt::Debug;
use std::hash::Hash;

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Id, Layout, Response, RichText, Sense, Stroke, Ui,
    vec2,
};

use crate::i18n::t;
use crate::model::defs::uuid_display_name;
use crate::model::editor::byte_pattern::validate_byte_pattern;
pub use crate::model::editor::draft::Draft;
use crate::model::editor::hex_input::try_normalize_hex;
use crate::model::editor::issues::Issue;
use crate::model::editor::uuid_input::parse_uuid_input;
use crate::names::GattNameKind;
use crate::theme::{self, Palette};
use crate::widgets::icons::{self, ButtonKind};

/// What egui accepts as an id source.
pub trait Salt: Hash + Debug {}
impl<T: Hash + Debug> Salt for T {}

// ───────────────────────────── layout ─────────────────────────────

/// A field with a small label above and an optional hint below (`Labeled`).
pub fn labeled<R>(
    ui: &mut Ui,
    label: &str,
    hint: Option<&str>,
    content: impl FnOnce(&mut Ui) -> R,
) -> R {
    let p = theme::current(ui.ctx());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(RichText::new(label).size(11.0).strong().color(p.fg_muted));
        let r = content(ui);
        if let Some(hint) = hint {
            ui.label(RichText::new(hint).size(11.0).color(p.fg_faint));
        }
        r
    })
    .inner
}

/// Inline validation messages: errors red, warnings amber. Draws nothing for an empty list.
pub fn issue_text<'a>(
    ui: &mut Ui,
    issues: impl IntoIterator<Item = &'a Issue>,
    describe: impl Fn(&Issue) -> String,
) {
    let p = theme::current(ui.ctx());
    let mut first = true;
    for i in issues {
        if first {
            ui.spacing_mut().item_spacing.y = 2.0;
            first = false;
        }
        let color = if i.is_error() { p.err } else { p.warn };
        ui.add(egui::Label::new(RichText::new(describe(i)).size(11.0).color(color)).wrap());
    }
}

/// Small muted text (counts, hints).
pub fn faint(ui: &mut Ui, text: &str) {
    let p = theme::current(ui.ctx());
    ui.label(RichText::new(text).size(11.0).color(p.fg_faint));
}

// ───────────────────────────── inputs ─────────────────────────────

/// Shared look of the text-like inputs.
#[derive(Debug, Clone, Copy)]
pub struct FieldStyle<'a> {
    /// `None` fills the available width.
    pub width: Option<f32>,
    /// Red border (a validation error on this field).
    pub invalid: bool,
    /// Amber border (a warning on this field).
    pub warn: bool,
    pub hint: &'a str,
    pub mono: bool,
    pub enabled: bool,
    pub tooltip: Option<&'a str>,
}

impl Default for FieldStyle<'_> {
    fn default() -> Self {
        FieldStyle {
            width: None,
            invalid: false,
            warn: false,
            hint: "",
            mono: false,
            enabled: true,
            tooltip: None,
        }
    }
}

impl<'a> FieldStyle<'a> {
    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(w);
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    pub fn warn(mut self, warn: bool) -> Self {
        self.warn = warn;
        self
    }

    pub fn hint(mut self, hint: &'a str) -> Self {
        self.hint = hint;
        self
    }

    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn tooltip(mut self, tooltip: Option<&'a str>) -> Self {
        self.tooltip = tooltip;
        self
    }
}

/// Single-line text input (`Input`).
pub fn text_field(ui: &mut Ui, text: &mut String, style: FieldStyle<'_>) -> Response {
    let p = theme::current(ui.ctx());
    let resp = ui
        .scope(|ui| {
            if style.invalid {
                mark_border(ui, p.err);
            } else if style.warn {
                mark_border(ui, p.warn);
            }
            let mut edit = egui::TextEdit::singleline(text)
                .hint_text(style.hint)
                .desired_width(style.width.unwrap_or_else(|| ui.available_width()))
                .margin(egui::Margin::symmetric(6, 3));
            if style.mono {
                edit = edit.font(FontId::monospace(12.0));
            }
            ui.add_enabled(style.enabled, edit)
        })
        .inner;
    match style.tooltip {
        Some(tip) => resp.on_hover_text(tip),
        None => resp,
    }
}

/// Multi-line text input (`TextArea`).
pub fn text_area(ui: &mut Ui, text: &mut String, rows: usize) -> Response {
    ui.add(
        egui::TextEdit::multiline(text)
            .desired_rows(rows)
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(6, 3)),
    )
}

/// Coloured border for the input drawn next in `ui` (call inside a `ui.scope`).
fn mark_border(ui: &mut Ui, color: Color32) {
    let v = ui.visuals_mut();
    let stroke = Stroke::new(1.0, color);
    v.widgets.inactive.bg_stroke = stroke;
    v.widgets.hovered.bg_stroke = stroke;
    v.widgets.active.bg_stroke = stroke;
    v.selection.stroke = stroke;
}

/// UUID input (16-bit short form or full UUID) with the resolved name shown below it
/// (user name > alias > SIG; `hide_name` omits that). Returns `true` when the text changed.
pub fn uuid_field(
    ui: &mut Ui,
    value: &mut String,
    name_kind: Option<GattNameKind>,
    hide_name: bool,
    style: FieldStyle<'_>,
) -> bool {
    let p = theme::current(ui.ctx());
    let parsed = parse_uuid_input(value);
    let style = FieldStyle {
        invalid: style.invalid || (!value.is_empty() && parsed.is_err()),
        mono: true,
        ..style
    };
    let mut changed = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        changed = text_field(ui, value, style).changed();
        if !hide_name
            && let Ok(uuid) = &parsed
            && let Some(name) = uuid_display_name(uuid, name_kind)
        {
            ui.add(
                egui::Label::new(RichText::new(name.as_ref()).size(11.0).color(p.fg_muted))
                    .truncate(),
            );
        }
    });
    changed
}

/// HEX input; canonicalizes (uppercase, no separators) when it loses focus while valid.
/// `show_length` prints the byte count below. Returns `true` when the text changed.
pub fn hex_field(
    ui: &mut Ui,
    value: &mut String,
    show_length: bool,
    style: FieldStyle<'_>,
) -> bool {
    let p = theme::current(ui.ctx());
    let norm = try_normalize_hex(value);
    let style = FieldStyle {
        invalid: style.invalid || (!value.is_empty() && norm.is_none()),
        mono: true,
        ..style
    };
    let mut changed = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let resp = text_field(ui, value, style);
        changed = resp.changed();
        if resp.lost_focus()
            && let Some(n) = &norm
            && n != value
        {
            value.clone_from(n);
            changed = true;
        }
        if show_length && let Some(n) = &norm {
            ui.label(
                RichText::new(format!("{} B", n.len() / 2))
                    .size(11.0)
                    .color(p.fg_faint),
            );
        }
    });
    changed
}

/// Byte-pattern input (`01??FF*`) with an inline syntax message. Empty = no pattern (valid).
/// `issue_prefix` is the i18n prefix of the `pattern.<code>` texts (e.g. `macros.issue`).
pub fn pattern_field(
    ui: &mut Ui,
    value: &mut String,
    issue_prefix: &str,
    style: FieldStyle<'_>,
) -> bool {
    let p = theme::current(ui.ctx());
    let code = if value.trim().is_empty() {
        None
    } else {
        validate_byte_pattern(value)
    };
    let style = FieldStyle {
        invalid: style.invalid || code.is_some(),
        mono: true,
        ..style
    };
    let mut changed = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        changed = text_field(ui, value, style).changed();
        if let Some(code) = code {
            ui.add(
                egui::Label::new(
                    RichText::new(t(&format!("{issue_prefix}.{}", code.issue_code())))
                        .size(11.0)
                        .color(p.err),
                )
                .wrap(),
            );
        }
    });
    changed
}

// ───────────────────────────── numbers ─────────────────────────────

/// What the user typed into a number field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParsedNumber {
    /// Empty input.
    Empty,
    Value(f64),
    Bad,
}

/// `Number(text)` semantics: the text must parse as a finite number (and an integer when
/// `integer`). Integers also take `0x..`.
pub fn parse_number(text: &str, integer: bool) -> ParsedNumber {
    let s = text.trim();
    if s.is_empty() {
        return ParsedNumber::Empty;
    }
    let value = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok().map(|v| v as f64),
        None => s.parse::<f64>().ok(),
    };
    match value {
        Some(v) if v.is_finite() && (!integer || v.fract() == 0.0) => ParsedNumber::Value(v),
        _ => ParsedNumber::Bad,
    }
}

/// Text for a number: integers without a fraction.
pub fn format_number_text(v: Option<f64>) -> String {
    match v {
        None => String::new(),
        Some(v) if v.fract() == 0.0 && v.abs() < 1e15 => format!("{v:.0}"),
        Some(v) => v.to_string(),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct NumOptions<'a> {
    pub integer: bool,
    /// Empty input means "unset" (`None`). Default true.
    pub nullable: bool,
    pub mono: bool,
    pub style: FieldStyle<'a>,
}

impl Default for NumOptions<'_> {
    fn default() -> Self {
        NumOptions {
            integer: false,
            nullable: true,
            mono: true,
            style: FieldStyle::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct NumState {
    text: String,
    /// Value the text was last synchronised with.
    last: Option<f64>,
    init: bool,
    bad: bool,
}

/// Numeric input. Keeps its own text so partial input (`"0."`, `"-"`) is not rewritten; only
/// numbers that parse are committed to `value`. Re-syncs when `value` changes from outside
/// (revert, import). Returns `true` when `value` changed.
pub fn num_field(
    ui: &mut Ui,
    id_salt: impl Salt,
    value: &mut Option<f64>,
    o: NumOptions<'_>,
) -> bool {
    let id = ui.make_persistent_id(id_salt);
    let mut st: NumState = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    let external = st.init && *value != st.last;
    if !st.init || (external && parse_number(&st.text, o.integer) != parse_or_empty(*value)) {
        st.text = format_number_text(*value);
        st.bad = false;
    }
    st.init = true;
    st.last = *value;

    let mut style = o.style;
    style.invalid |= st.bad;
    style.mono = o.mono;
    let resp = text_field(ui, &mut st.text, style);
    let mut changed = false;
    if resp.changed() {
        // Empty input is only a value when the field is nullable.
        let parsed = match parse_number(&st.text, o.integer) {
            ParsedNumber::Value(v) => Some(Some(v)),
            ParsedNumber::Empty if o.nullable => Some(None),
            ParsedNumber::Empty | ParsedNumber::Bad => None,
        };
        st.bad = parsed.is_none();
        if let Some(next) = parsed {
            changed = next != *value;
            *value = next;
            st.last = next;
        }
    }
    ui.data_mut(|d| d.insert_temp(id, st));
    changed
}

fn parse_or_empty(v: Option<f64>) -> ParsedNumber {
    v.map_or(ParsedNumber::Empty, ParsedNumber::Value)
}

/// Non-nullable integer field over a plain `f64` (repeat count, delays).
pub fn int_field(ui: &mut Ui, id_salt: impl Salt, value: &mut f64, style: FieldStyle<'_>) -> bool {
    let mut v = Some(*value);
    let changed = num_field(
        ui,
        id_salt,
        &mut v,
        NumOptions {
            integer: true,
            nullable: false,
            style,
            ..NumOptions::default()
        },
    );
    if let Some(v) = v {
        *value = v;
    }
    changed
}

// ───────────────────────────── chips, toggles, selects ─────────────────────────────

/// Compact on/off chip (property flags, ops filter).
pub fn toggle_chip(ui: &mut Ui, active: bool, text: &str, tooltip: Option<&str>) -> Response {
    let p = theme::current(ui.ctx());
    let font = FontId::proportional(11.0);
    let color = if active { p.accent } else { p.fg_muted };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 12.0, 20.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let (fill, stroke, text_color) = if active {
            (p.accent_soft, p.accent.gamma_multiply(0.6), p.accent)
        } else if resp.hovered() {
            (p.surface, p.line_strong, p.fg)
        } else {
            (p.surface, p.line_strong, p.fg_muted)
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(2),
            fill,
            Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        ui.painter()
            .galley(rect.center() - galley.size() / 2.0, galley, text_color);
    }
    match tooltip {
        Some(tip) => resp.on_hover_text(tip),
        None => resp,
    }
}

/// On/off switch with a text next to it (`Toggle`). Returns `true` when flipped.
pub fn toggle(ui: &mut Ui, value: &mut bool, label: &str) -> bool {
    let p = theme::current(ui.ctx());
    let mut flipped = false;
    ui.horizontal(|ui| {
        let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 16.0), Sense::click());
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() {
            *value = !*value;
            flipped = true;
        }
        let on = *value;
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(8),
            if on { p.accent } else { p.surface_3 },
            Stroke::new(1.0, if on { p.accent } else { p.line_strong }),
            egui::StrokeKind::Inside,
        );
        let knob_x = if on {
            rect.right() - 8.0
        } else {
            rect.left() + 8.0
        };
        painter.circle_filled(
            egui::pos2(knob_x, rect.center().y),
            5.5,
            if on { p.accent_fg } else { p.fg_muted },
        );
        ui.label(RichText::new(label).size(12.0).color(p.fg));
    });
    flipped
}

/// Drop-down list. Returns `true` when another item was picked.
pub fn select<T: Copy + PartialEq>(
    ui: &mut Ui,
    id_salt: impl Salt,
    value: &mut T,
    items: &[(T, String)],
    width: f32,
    enabled: bool,
) -> bool {
    let current = items
        .iter()
        .find(|(v, _)| v == value)
        .map(|(_, l)| l.as_str())
        .unwrap_or("");
    let mut changed = false;
    ui.add_enabled_ui(enabled, |ui| {
        egui::ComboBox::from_id_salt(id_salt)
            .width(width)
            .selected_text(current)
            .show_ui(ui, |ui| {
                for (v, label) in items {
                    if ui.selectable_label(v == value, label).clicked() && v != value {
                        *value = *v;
                        changed = true;
                    }
                }
            });
    });
    changed
}

// ───────────────────────────── dialogs ─────────────────────────────

/// Modal dialog with a title. `content` draws the body and ends with [`modal_footer`]. Returns
/// the content's value and whether the user dismissed the dialog (Esc or a click on the
/// backdrop).
pub fn modal<R>(
    ctx: &egui::Context,
    id_salt: impl Salt,
    width: f32,
    title: &str,
    content: impl FnOnce(&mut Ui) -> R,
) -> (R, bool) {
    let p = theme::current(ctx);
    let mut x = false;
    let resp = egui::Modal::new(Id::unique(id_salt))
        .backdrop_color(p.overlay)
        .show(ctx, |ui| {
            ui.set_width(width);
            x = modal_title(ui, title);
            ui.add_space(6.0);
            content(ui)
        });
    let close = resp.should_close() || x;
    (resp.inner, close)
}

/// Title row of a dialog with the close button (title, X icon button "Close").
/// Returns whether the close button was clicked.
pub fn modal_title(ui: &mut Ui, title: &str) -> bool {
    let p = theme::current(ui.ctx());
    let w = ui.available_width();
    ui.allocate_ui_with_layout(vec2(w, 22.0), Layout::right_to_left(Align::Center), |ui| {
        let close = icons::icon_button(ui, icons::Icon::X, &t("common.close"), false).clicked();
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add(
                egui::Label::new(RichText::new(title).size(14.0).strong().color(p.fg)).truncate(),
            );
        });
        close
    })
    .inner
}

/// Right-aligned button row at the bottom of a [`modal`] (add the primary button first).
pub fn modal_footer(ui: &mut Ui, buttons: impl FnOnce(&mut Ui)) {
    ui.add_space(8.0);
    ui.with_layout(Layout::right_to_left(Align::Center), buttons);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirmed {
    Yes,
    No,
}

/// Confirm / cancel dialog. Call while it is open; `Some` once decided.
pub fn confirm_dialog(
    ctx: &egui::Context,
    id_salt: impl Salt,
    title: &str,
    message: &str,
    confirm_label: &str,
    danger: bool,
) -> Option<Confirmed> {
    let p = theme::current(ctx);
    let (out, closed) = modal(ctx, id_salt, 380.0, title, |ui| {
        let mut out = None;
        ui.add(egui::Label::new(RichText::new(message).size(13.0).color(p.fg_muted)).wrap());
        modal_footer(ui, |ui| {
            let kind = if danger {
                ButtonKind::Danger
            } else {
                ButtonKind::Primary
            };
            if icons::button(ui, kind, None, confirm_label, true).clicked() {
                out = Some(Confirmed::Yes);
            }
            if icons::button(ui, ButtonKind::Default, None, &t("common.cancel"), true).clicked() {
                out = Some(Confirmed::No);
            }
        });
        out
    });
    out.or(closed.then_some(Confirmed::No))
}

/// Small bordered label (`Badge`).
pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    egui::Frame::NONE
        .fill(color.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.5)))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).color(color))
        })
        .response
}

/// Filled dot (`StatusDot`).
pub fn status_dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
}

/// `text` on one line, cut with an ellipsis at `max_width` (`truncate`).
pub fn elided(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(1.0));
    painter.layout_job(job)
}

/// Page header (`SectionHeader`) whose title area can carry badges: `title` draws left,
/// `actions` right (added right to left).
pub fn page_header(ui: &mut Ui, title: impl FnOnce(&mut Ui), actions: impl FnOnce(&mut Ui)) {
    let p = theme::current(ui.ctx());
    egui::Frame::NONE
        .fill(p.surface_2)
        .inner_margin(egui::Margin::symmetric(10, 0))
        .show(ui, |ui| {
            ui.set_height(32.0);
            ui.set_width(ui.available_width());
            ui.horizontal_centered(|ui| {
                title(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), actions);
            });
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
}

/// Underlined tab bar (`Tabs`); an item may carry a count badge. Returns the picked tab.
pub fn tab_bar<T: Copy + PartialEq>(
    ui: &mut Ui,
    value: T,
    items: &[(T, String, Option<String>)],
) -> Option<T> {
    let p = theme::current(ui.ctx());
    let mut picked = None;
    egui::Frame::NONE
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(4, 0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.horizontal(|ui| {
                for (id, label, badge_text) in items {
                    let active = *id == value;
                    let color = if active { p.fg } else { p.fg_muted };
                    let font = FontId::proportional(13.0);
                    let galley = ui.painter().layout_no_wrap(label.clone(), font, color);
                    let badge_galley = badge_text.as_ref().map(|b| {
                        ui.painter().layout_no_wrap(
                            b.clone(),
                            FontId::proportional(11.0),
                            p.fg_muted,
                        )
                    });
                    let badge_w = badge_galley.as_ref().map_or(0.0, |g| g.size().x + 14.0);
                    let w = galley.size().x + 20.0 + badge_w;
                    let (rect, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
                    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.hovered() && !active {
                        ui.painter()
                            .rect_filled(rect, 0.0, p.surface_2.gamma_multiply(0.6));
                    }
                    ui.painter().galley(
                        egui::pos2(rect.left() + 10.0, rect.center().y - galley.size().y / 2.0),
                        galley.clone(),
                        color,
                    );
                    if let Some(bg) = badge_galley {
                        let bx = rect.left() + 10.0 + galley.size().x + 6.0;
                        let br = egui::Rect::from_min_size(
                            egui::pos2(bx, rect.center().y - 8.0),
                            vec2(bg.size().x + 8.0, 16.0),
                        );
                        ui.painter()
                            .rect_filled(br, CornerRadius::same(8), p.surface_3);
                        ui.painter().galley(
                            egui::pos2(br.left() + 4.0, br.center().y - bg.size().y / 2.0),
                            bg,
                            p.fg_muted,
                        );
                    }
                    if active {
                        ui.painter().hline(
                            rect.x_range(),
                            rect.bottom() - 1.0,
                            Stroke::new(2.0, p.accent),
                        );
                    }
                    if resp.clicked() && !active {
                        picked = Some(*id);
                    }
                }
            });
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
    picked
}

/// Row background for an item with validation problems / the active item (lists).
pub fn row_tint(p: &Palette, error: bool, active: bool) -> Option<Color32> {
    if active {
        Some(p.accent_soft)
    } else if error {
        Some(p.err.gamma_multiply(0.07))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_numbers_like_the_ts_field() {
        assert_eq!(parse_number("", true), ParsedNumber::Empty);
        assert_eq!(parse_number("  ", false), ParsedNumber::Empty);
        assert_eq!(parse_number("42", true), ParsedNumber::Value(42.0));
        assert_eq!(parse_number(" -3 ", true), ParsedNumber::Value(-3.0));
        assert_eq!(parse_number("0xFF", true), ParsedNumber::Value(255.0));
        assert_eq!(
            parse_number("1.5", true),
            ParsedNumber::Bad,
            "not an integer"
        );
        assert_eq!(parse_number("1.5", false), ParsedNumber::Value(1.5));
        assert_eq!(parse_number("0.", false), ParsedNumber::Value(0.0));
        assert_eq!(parse_number("-", false), ParsedNumber::Bad, "partial input");
        assert_eq!(parse_number("abc", false), ParsedNumber::Bad);
        assert_eq!(parse_number("inf", false), ParsedNumber::Bad);
        assert_eq!(parse_number("NaN", false), ParsedNumber::Bad);
        assert_eq!(parse_number("1e3", false), ParsedNumber::Value(1000.0));
    }

    #[test]
    fn formats_numbers() {
        assert_eq!(format_number_text(None), "");
        assert_eq!(format_number_text(Some(5.0)), "5");
        assert_eq!(format_number_text(Some(-0.0)), "-0");
        assert_eq!(format_number_text(Some(2.5)), "2.5");
        assert_eq!(
            format_number_text(Some(9_007_199_254_740_991.0)),
            "9007199254740991"
        );
    }

    #[test]
    fn number_field_resyncs_with_the_model() {
        let ctx = egui::Context::default();
        let step = |value: &mut Option<f64>| {
            let mut changed = false;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                changed = num_field(
                    ui,
                    "f",
                    value,
                    NumOptions {
                        integer: true,
                        ..NumOptions::default()
                    },
                );
            });
            out.textures_delta.clear();
            changed
        };
        let text = |ctx: &egui::Context| -> Option<String> {
            let mut id = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                id = Some(ui.make_persistent_id("f"));
            });
            out.textures_delta.clear();
            ctx.data(|d| d.get_temp::<NumState>(id?)).map(|s| s.text)
        };
        let mut value = Some(3.0);
        // First frame: the text is initialised from the value, nothing changes.
        assert!(!step(&mut value));
        assert_eq!(value, Some(3.0));
        assert_eq!(text(&ctx).as_deref(), Some("3"));
        // The model changes from outside (revert): the text follows.
        value = Some(9.0);
        step(&mut value);
        assert_eq!(text(&ctx).as_deref(), Some("9"));
        value = None;
        step(&mut value);
        assert_eq!(text(&ctx).as_deref(), Some(""));
    }
}
