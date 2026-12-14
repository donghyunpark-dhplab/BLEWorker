//! Macro form and step list.

use ble_core::types::SubscribeMode;
use eframe::egui::{self, Color32, RichText, Sense, Stroke, Ui, vec2};

use crate::i18n::{t, t_with};
use crate::model::editor::issues::{Issue, issues_at, issues_under};
use crate::model::macros::edit::MacroDraft;
use crate::model::macros::edit::{
    STEP_TYPES, SUBSCRIBE_MODES, StepDraft, StepType, change_step_type, move_item, new_step,
    subscribe_mode_name,
};
use crate::model::macros::run::{MacroRun, StepResult};
use crate::theme::Palette;
use crate::widgets::editor::{self, FieldStyle};
use crate::widgets::icons::{self, ButtonKind, Icon};
use worker_ui::icons::ICON_SMALL;
use worker_ui::widgets::FormGrid;

/// Width of the macro name field.
const NAME_W: f32 = 320.0;
/// The least width of a step's fields: a pane that leaves less (760 px window) still fits the row.
const FIELDS_MIN_W: f32 = 100.0;
/// A step row narrower than this puts its fields on a line of their own under the type.
const NARROW_STEP_W: f32 = 520.0;
/// Width of a step's UUID field.
const UUID_W: f32 = 288.0;
/// The least width of the second field of a step (HEX, pattern): below it, it goes under the UUID.
const SECOND_MIN: f32 = 160.0;

/// Per-step state shown in the step row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    Ok,
    Fail,
    Running,
}

fn status_of(run: Option<&MacroRun>, index: usize) -> Option<StepStatus> {
    let run = run?;
    let i = index as u32;
    if !run.finished && run.current_step == Some(i) {
        return Some(StepStatus::Running);
    }
    run.step_results.get(&i).map(|r| match r {
        StepResult::Ok => StepStatus::Ok,
        StepResult::Fail => StepStatus::Fail,
    })
}

pub fn step_type_label(t_: StepType) -> String {
    t(&format!("macros.step.{}", t_.name())).into_owned()
}

fn describe(i: &Issue) -> String {
    i.describe("macros.issue")
}

enum StepAction {
    Move(isize),
    Duplicate,
    Remove,
}

/// Editor state kept between frames.
pub struct EditorState {
    pub new_step_type: StepType,
}

impl Default for EditorState {
    fn default() -> Self {
        EditorState {
            new_step_type: StepType::Write,
        }
    }
}

pub fn show(
    ui: &mut Ui,
    p: &Palette,
    state: &mut EditorState,
    m: &mut MacroDraft,
    issues: &[Issue],
    run: Option<&MacroRun>,
) {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            form(ui, p, m, issues);
            steps_header(ui, p, state, m);
            // "No steps" is said once, by the empty state below and the [Run] tooltip.
            let steps_issues: Vec<_> = issues_at(issues, "steps")
                .into_iter()
                .filter(|i| i.code != "noSteps")
                .collect();
            if !steps_issues.is_empty() {
                egui::Frame::NONE
                    .fill(p.surface)
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        editor::issue_text(ui, steps_issues, describe);
                    });
            }
            if m.steps.is_empty() {
                ui.add_space(12.0);
                ui.vertical_centered(|ui| editor::faint(ui, &t("macros.noSteps")));
            }
            let mut action: Option<(usize, StepAction)> = None;
            let count = m.steps.len();
            let macro_id = m.id.clone();
            for (i, step) in m.steps.iter_mut().enumerate() {
                if let Some(a) = step_row(
                    ui,
                    p,
                    &macro_id,
                    i,
                    step,
                    issues,
                    status_of(run, i),
                    (i == 0, i + 1 == count),
                ) {
                    action = Some((i, a));
                }
            }
            if let Some((i, a)) = action {
                match a {
                    StepAction::Move(d) => m.steps = move_item(&m.steps, i, i as isize + d),
                    StepAction::Duplicate => {
                        let copy = m.steps[i].clone();
                        m.steps.insert(i + 1, copy);
                    }
                    StepAction::Remove => {
                        m.steps.remove(i);
                    }
                }
            }
            if let Some(run) = run
                && !run.failures.is_empty()
            {
                failures(ui, p, m, run);
            }
        });
}

/// The label and input columns of the macro page's form rows (FRM-1): the target row of the run
/// panel and the rows of the form share them, so every input starts on one line. The label
/// column is as wide as the widest of the labels in this language; the inputs take the rest of
/// the row, up to [`NAME_W`].
pub fn form_grid(ui: &Ui) -> FormGrid {
    let labels = [
        t("macros.run.target"),
        t("macros.field.name"),
        t("macros.field.repeat"),
        t("macros.field.stopOnError"),
        t("macros.field.description"),
    ];
    let labels: Vec<&str> = labels.iter().map(|l| l.as_ref()).collect();
    let label_w = FormGrid::label_width_for(ui, &labels);
    let input_w = (ui.available_width() - label_w - ui.spacing().item_spacing.x)
        .clamp(120.0, NAME_W + 160.0)
        .floor();
    FormGrid::new(label_w, input_w)
}

fn form(ui: &mut Ui, p: &Palette, m: &mut MacroDraft, issues: &[Issue]) {
    egui::Frame::NONE
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let grid = form_grid(ui);
            let name_issues = issues_at(issues, "name");
            let repeat_issues = issues_at(issues, "repeat");
            grid.row(ui, &t("macros.field.name"), None, None, |ui| {
                editor::text_field(
                    ui,
                    &mut m.name,
                    FieldStyle::default().invalid(!name_issues.is_empty()),
                );
            });
            if !name_issues.is_empty() {
                grid.below(ui, |ui| {
                    editor::issue_text(ui, name_issues.iter().copied(), describe)
                });
            }
            grid.row(ui, &t("macros.field.repeat"), None, None, |ui| {
                editor::int_field(
                    ui,
                    ("macro_repeat", &m.id),
                    &mut m.repeat,
                    FieldStyle::default().invalid(!repeat_issues.is_empty()),
                );
            });
            if !repeat_issues.is_empty() {
                grid.below(ui, |ui| {
                    editor::issue_text(ui, repeat_issues.iter().copied(), describe)
                });
            }
            // SEG-5 (U-37): a form takes a check box, not a switch; the row label names it.
            grid.row(ui, &t("macros.field.stopOnError"), None, None, |ui| {
                worker_ui::widgets::checkbox(ui, &mut m.stop_on_error, "");
            });
            grid.hint(
                ui,
                &if m.stop_on_error {
                    t("macros.field.stopOnErrorOn")
                } else {
                    t("macros.field.stopOnErrorOff")
                },
            );
            grid.row(ui, &t("macros.field.description"), None, None, |ui| {
                editor::text_area(ui, &mut m.description, 2);
            });
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
}

fn steps_header(ui: &mut Ui, p: &Palette, state: &mut EditorState, m: &mut MacroDraft) {
    crate::widgets::opaque_frame(ui, p.surface_2, egui::Margin::symmetric(12, 5), |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("macros.steps")).strong().color(p.fg_muted));
            editor::faint(ui, &m.steps.len().to_string());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icons::button(
                    ui,
                    ButtonKind::Default,
                    Some(Icon::Plus),
                    &t("macros.addStep"),
                    true,
                )
                .clicked()
                {
                    // Pre-fill the characteristic of a new step with the previous
                    // step's, which is what macros usually do.
                    let prev = m
                        .steps
                        .iter()
                        .rev()
                        .find_map(|s| s.char_uuid())
                        .unwrap_or("")
                        .to_owned();
                    m.steps.push(new_step(state.new_step_type, &prev));
                }
                let items = type_items();
                editor::select(
                    ui,
                    "macro_new_step_type",
                    &mut state.new_step_type,
                    &items,
                    128.0,
                    true,
                )
                .then_some(());
            });
        });
    });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
}

/// A step's first field (`first_w` wide) and the rest of its row. When the second part would be
/// narrower than [`SECOND_MIN`] next to the first, it goes on a line of its own and gets the
/// whole width: nothing is cut or overlaps the step's buttons (SPC-1). `add_second` is told
/// the width it may use.
fn two_part(
    ui: &mut Ui,
    width: f32,
    first_w: f32,
    add_first: impl FnOnce(&mut Ui),
    add_second: impl FnOnce(&mut Ui, f32),
) {
    let gap = ui.spacing().item_spacing.x;
    let beside = width - first_w - gap;
    if beside >= SECOND_MIN {
        ui.horizontal_top(|ui| {
            add_first(ui);
            add_second(ui, beside);
        });
    } else {
        add_first(ui);
        add_second(ui, width);
    }
}

fn text_width(ui: &Ui, text: &str) -> f32 {
    worker_ui::widgets::text_width(ui, text, egui::TextStyle::Body)
}

fn type_items() -> Vec<(StepType, String)> {
    STEP_TYPES
        .iter()
        .map(|&s| (s, step_type_label(s)))
        .collect()
}

/// Step status (`StatusIcon`): CircleCheck / CircleX / spinning LoaderCircle, 14 px; a small dot
/// while the step has not run.
fn status_icon(ui: &mut Ui, p: &Palette, status: Option<StepStatus>) {
    let (rect, resp) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
    let c = rect.center();
    let painter = ui.painter();
    match status {
        Some(StepStatus::Ok) => {
            icons::paint_at(painter, c, ICON_SMALL, Icon::CircleCheck, p.ok);
            resp.on_hover_text(t("macros.status.ok"));
        }
        Some(StepStatus::Fail) => {
            icons::paint_at(painter, c, ICON_SMALL, Icon::CircleX, p.err);
            resp.on_hover_text(t("macros.status.fail"));
        }
        Some(StepStatus::Running) => {
            let angle = icons::spin(ui.ctx());
            icons::paint_rotated(painter, c, ICON_SMALL, Icon::LoaderCircle, p.accent, angle);
            resp.on_hover_text(t("macros.status.running"));
        }
        None => {
            painter.circle_filled(c, 3.0, p.line_strong);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn step_row(
    ui: &mut Ui,
    p: &Palette,
    macro_id: &str,
    index: usize,
    step: &mut StepDraft,
    issues: &[Issue],
    status: Option<StepStatus>,
    (first, last): (bool, bool),
) -> Option<StepAction> {
    let path = format!("steps.{index}");
    let own = issues_under(issues, &path);
    let bad = |field: &str| -> bool {
        let full = format!("{path}.{field}");
        own.iter().any(|i| i.path == full && i.is_error())
    };
    let has_error = own.iter().any(|i| i.is_error());
    let fill = if status == Some(StepStatus::Running) {
        Some(p.accent_soft)
    } else {
        editor::row_tint(p, has_error, false)
    };
    let mut action = None;
    let frame = egui::Frame::NONE
        .fill(fill.unwrap_or(Color32::TRANSPARENT))
        .inner_margin(egui::Margin::symmetric(10, 5));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        // The fields of a step go beside its type when the row is wide; in a narrow pane (a
        // 760-pixel window) they have a line of their own under the type, indented to it, so
        // neither they nor the buttons are pushed out of the pane.
        let narrow = ui.available_width() < NARROW_STEP_W;
        let head = |ui: &mut Ui, step: &mut StepDraft| {
            ui.allocate_ui(vec2(36.0, 22.0), |ui| {
                ui.set_min_size(vec2(36.0, 22.0));
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    status_icon(ui, p, status);
                    ui.label(
                        RichText::new((index + 1).to_string())
                            .small()
                            .color(p.fg_faint),
                    );
                });
            });
            let mut t_now = step.step_type();
            if editor::select(
                ui,
                (macro_id, index, "type"),
                &mut t_now,
                &type_items(),
                120.0,
                true,
            ) {
                *step = change_step_type(step, t_now);
            }
        };
        let buttons = |ui: &mut Ui, action: &mut Option<StepAction>| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if !first && icons::icon_button(ui, Icon::ArrowUp, &t("macros.moveUp"), false).clicked()
            {
                *action = Some(StepAction::Move(-1));
            } else if first {
                ui.add_space(24.0);
            }
            if !last
                && icons::icon_button(ui, Icon::ArrowDown, &t("macros.moveDown"), false).clicked()
            {
                *action = Some(StepAction::Move(1));
            } else if last {
                ui.add_space(24.0);
            }
            if icons::icon_button(ui, Icon::Copy, &t("macros.duplicateStep"), false).clicked() {
                *action = Some(StepAction::Duplicate);
            }
            if icons::icon_button(ui, Icon::Trash2, &t("common.remove"), false).clicked() {
                *action = Some(StepAction::Remove);
            }
        };
        if narrow {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                head(ui, &mut *step);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                    buttons(ui, &mut action);
                });
            });
            ui.horizontal_top(|ui| {
                ui.add_space(36.0 + 8.0);
                let fields_w = ui.available_width();
                ui.vertical(|ui| {
                    ui.set_width(fields_w);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    fields(ui, p, macro_id, index, step, &own, &bad, fields_w);
                });
            });
        } else {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                head(ui, &mut *step);
                // Fields take what the icon buttons leave.
                let fields_w = (ui.available_width() - 4.0 * 26.0 - 12.0).max(FIELDS_MIN_W);
                ui.vertical(|ui| {
                    ui.set_width(fields_w);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    fields(ui, p, macro_id, index, step, &own, &bad, fields_w);
                });
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                    buttons(ui, &mut action);
                });
            });
        }
    });
    let r = ui.min_rect();
    ui.painter().hline(
        r.x_range(),
        r.bottom(),
        Stroke::new(1.0, p.line.gamma_multiply(0.6)),
    );
    action
}

#[allow(clippy::too_many_arguments)]
fn fields(
    ui: &mut Ui,
    p: &Palette,
    macro_id: &str,
    index: usize,
    step: &mut StepDraft,
    own: &[&Issue],
    bad: &dyn Fn(&str) -> bool,
    width: f32,
) {
    let not_pattern = || {
        own.iter()
            .copied()
            .filter(|i| !i.code.starts_with("pattern."))
    };
    match step {
        StepDraft::Connect | StepDraft::Disconnect | StepDraft::Discover => {
            let key = format!("macros.stepHint.{}", step.step_type().name());
            ui.label(RichText::new(t(&key)).color(p.fg_muted));
        }
        StepDraft::Write {
            char_uuid,
            value,
            with_response,
        } => {
            let first_w = UUID_W.min(width);
            // Room for the checkbox (icon + label, whatever the language).
            let cb_w = text_width(ui, &t("macros.field.withResponse")) + 32.0;
            two_part(
                ui,
                width,
                first_w,
                |ui| {
                    editor::uuid_field(
                        ui,
                        char_uuid,
                        Some(crate::names::GattNameKind::Characteristic),
                        false,
                        FieldStyle::default().width(first_w).hint("UUID"),
                    );
                },
                |ui, w| {
                    let gap = ui.spacing().item_spacing.x;
                    // The value field and the check box share a line only when both fit it
                    // (the field at least 80 wide); otherwise the check box goes under the field
                    // and the field takes the whole width, so nothing runs past the pane.
                    let beside = w >= 80.0 + gap + cb_w;
                    let field_w = if beside { w - cb_w - gap } else { w };
                    let add = |ui: &mut Ui| {
                        editor::hex_field(
                            ui,
                            value,
                            true,
                            FieldStyle::default()
                                .width(field_w)
                                .hint("HEX")
                                .invalid(bad("value")),
                        );
                        worker_ui::widgets::checkbox(
                            ui,
                            with_response,
                            RichText::new(t("macros.field.withResponse")),
                        );
                    };
                    if beside {
                        ui.horizontal_top(add);
                    } else {
                        ui.vertical(add);
                    }
                },
            );
            editor::issue_text(ui, own.iter().copied(), describe);
        }
        StepDraft::Read { char_uuid, expect } => {
            let first_w = UUID_W.min(width);
            two_part(
                ui,
                width,
                first_w,
                |ui| {
                    editor::uuid_field(
                        ui,
                        char_uuid,
                        Some(crate::names::GattNameKind::Characteristic),
                        false,
                        FieldStyle::default().width(first_w).hint("UUID"),
                    );
                },
                |ui, w| {
                    let mut text = expect.clone().unwrap_or_default();
                    let hint = t("macros.field.expectPlaceholder");
                    if editor::pattern_field(
                        ui,
                        &mut text,
                        "macros.issue",
                        FieldStyle::default().width(w).hint(&hint),
                    ) {
                        *expect = (!text.is_empty()).then_some(text);
                    }
                },
            );
            editor::issue_text(ui, not_pattern(), describe);
        }
        StepDraft::Subscribe { char_uuid, mode } => {
            let first_w = UUID_W.min(width);
            two_part(
                ui,
                width,
                first_w,
                |ui| {
                    editor::uuid_field(
                        ui,
                        char_uuid,
                        Some(crate::names::GattNameKind::Characteristic),
                        false,
                        FieldStyle::default().width(first_w).hint("UUID"),
                    );
                },
                |ui, _| {
                    let items: Vec<(SubscribeMode, String)> = SUBSCRIBE_MODES
                        .iter()
                        .map(|&m| {
                            (
                                m,
                                t(&format!("macros.subscribeMode.{}", subscribe_mode_name(m)))
                                    .into_owned(),
                            )
                        })
                        .collect();
                    editor::select(ui, (macro_id, index, "mode"), mode, &items, 100.0, true);
                },
            );
            editor::issue_text(ui, own.iter().copied(), describe);
        }
        StepDraft::WaitNotify {
            char_uuid,
            pattern,
            timeout_ms,
        } => {
            let first_w = UUID_W.min(width);
            two_part(
                ui,
                width,
                first_w,
                |ui| {
                    editor::uuid_field(
                        ui,
                        char_uuid,
                        Some(crate::names::GattNameKind::Characteristic),
                        false,
                        FieldStyle::default().width(first_w).hint("UUID"),
                    );
                },
                |ui, w| {
                    // "Timeout [80 px] ms" after the pattern when the pattern keeps at least 80
                    // beside it; otherwise on a line under the pattern, which then takes the
                    // whole width.
                    let gap = ui.spacing().item_spacing.x;
                    let tail = text_width(ui, &t("macros.field.timeout"))
                        + text_width(ui, "ms")
                        + 80.0
                        + 3.0 * gap;
                    let beside = w >= 80.0 + gap + tail;
                    let pattern_w = if beside { w - tail - gap } else { w };
                    let mut pattern_field = |ui: &mut Ui| {
                        let mut text = pattern.clone().unwrap_or_default();
                        let hint = t("macros.field.matchPlaceholder");
                        if editor::pattern_field(
                            ui,
                            &mut text,
                            "macros.issue",
                            FieldStyle::default().width(pattern_w).hint(&hint),
                        ) {
                            *pattern = (!text.is_empty()).then_some(text);
                        }
                    };
                    let mut timeout = |ui: &mut Ui| {
                        ui.label(RichText::new(t("macros.field.timeout")).color(p.fg_muted));
                        editor::int_field(
                            ui,
                            (macro_id, index, "timeout"),
                            timeout_ms,
                            FieldStyle::default().width(80.0).invalid(bad("timeoutMs")),
                        );
                        ui.label(RichText::new("ms").color(p.fg_muted));
                    };
                    if beside {
                        ui.horizontal_top(|ui| {
                            pattern_field(ui);
                            timeout(ui);
                        });
                    } else {
                        ui.vertical(|ui| {
                            pattern_field(ui);
                            ui.horizontal(&mut timeout);
                        });
                    }
                },
            );
            editor::issue_text(ui, not_pattern(), describe);
        }
        StepDraft::Delay { ms } => {
            ui.horizontal(|ui| {
                editor::int_field(
                    ui,
                    (macro_id, index, "delay"),
                    ms,
                    FieldStyle::default().width(96.0).invalid(bad("ms")),
                );
                ui.label(RichText::new("ms").color(p.fg_muted));
            });
            editor::issue_text(ui, own.iter().copied(), describe);
        }
        StepDraft::Comment { text } => {
            let hint = t("macros.field.commentPlaceholder");
            editor::text_field(ui, text, FieldStyle::default().width(width).hint(&hint));
        }
    }
}

fn failures(ui: &mut Ui, p: &Palette, m: &MacroDraft, run: &MacroRun) {
    egui::Frame::NONE
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(t_with(
                    "macros.failures",
                    &[("count", &run.failures.len().to_string())],
                ))
                .strong()
                .color(p.err),
            );
            egui::ScrollArea::vertical()
                .id_salt("macro_failures")
                .max_height(128.0)
                .show(ui, |ui| {
                    for f in run.failures.iter().rev() {
                        let mut head = format!("#{}", f.iteration + 1);
                        if let Some(idx) = f.step_index {
                            head.push_str(&format!(" · {} {}", t("macros.run.step"), idx + 1));
                            if let Some(step) = m.steps.get(idx as usize) {
                                head.push_str(&format!(" ({})", step_type_label(step.step_type())));
                            }
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.label(
                                RichText::new(head)
                                    .family(egui::FontFamily::Monospace)
                                    .color(p.fg),
                            );
                            if let Some(msg) = &f.message {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(": {msg}")).color(p.fg_muted),
                                    )
                                    .selectable(true),
                                );
                            }
                        });
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use worker_ui::test_support::run_frame;

    fn ctx() -> egui::Context {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        crate::theme::apply(&ctx, crate::model::ui::ThemePreference::Light);
        ctx
    }

    /// SPC-1: next to the first field the second one gets what is left; when that is under its
    /// least width it goes under the first and gets the whole width, so nothing is cut or
    /// reaches the step's buttons.
    #[test]
    fn the_second_field_goes_under_the_first_when_it_would_be_cut() {
        let ctx = ctx();
        let probe = |width: f32| {
            let mut tops = (0.0, 0.0);
            let mut given = 0.0;
            run_frame(&ctx, |ui| {
                two_part(
                    ui,
                    width,
                    UUID_W,
                    |ui| {
                        tops.0 = ui.cursor().top();
                        ui.label("first");
                    },
                    |ui, w| {
                        tops.1 = ui.cursor().top();
                        given = w;
                        ui.label("second");
                    },
                );
            });
            (tops, given)
        };
        let ((a, b), w) = probe(600.0);
        assert_eq!(a, b, "beside");
        assert!((SECOND_MIN..600.0 - UUID_W).contains(&w));
        let ((a, b), w) = probe(400.0);
        assert!(b > a, "under");
        assert_eq!(w, 400.0);
    }

    /// FRM-1: the form's label column fits the widest label of the page in the language shown.
    #[test]
    fn the_form_grid_fits_every_label() {
        let ctx = ctx();
        let mut got = None;
        run_frame(&ctx, |ui| {
            let grid = form_grid(ui);
            let widest = [
                "macros.run.target",
                "macros.field.name",
                "macros.field.repeat",
                "macros.field.stopOnError",
                "macros.field.description",
            ]
            .iter()
            .map(|k| worker_ui::widgets::text_width(ui, &t(k), egui::TextStyle::Body))
            .fold(0.0, f32::max);
            got = Some((grid, widest));
        });
        let (grid, widest) = got.unwrap();
        assert!(grid.label_width >= widest, "{grid:?} {widest}");
        assert!(grid.input_width >= 120.0);
    }
}
