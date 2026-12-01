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
            let steps_issues = issues_at(issues, "steps");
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

fn form(ui: &mut Ui, p: &Palette, m: &mut MacroDraft, issues: &[Issue]) {
    egui::Frame::NONE
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                let name_issues = issues_at(issues, "name");
                editor::labeled(ui, &t("macros.field.name"), None, |ui| {
                    editor::text_field(
                        ui,
                        &mut m.name,
                        FieldStyle::default()
                            .width(320.0)
                            .invalid(!name_issues.is_empty()),
                    );
                    editor::issue_text(ui, name_issues, describe);
                });
                let repeat_issues = issues_at(issues, "repeat");
                editor::labeled(ui, &t("macros.field.repeat"), None, |ui| {
                    editor::int_field(
                        ui,
                        ("macro_repeat", &m.id),
                        &mut m.repeat,
                        FieldStyle::default()
                            .width(112.0)
                            .invalid(!repeat_issues.is_empty()),
                    );
                    editor::issue_text(ui, repeat_issues, describe);
                });
                let hint = if m.stop_on_error {
                    t("macros.field.stopOnErrorOn")
                } else {
                    t("macros.field.stopOnErrorOff")
                };
                let label = if m.stop_on_error {
                    t("common.on")
                } else {
                    t("common.off")
                };
                editor::labeled(ui, &t("macros.field.stopOnError"), Some(&hint), |ui| {
                    editor::toggle(ui, &mut m.stop_on_error, &label);
                });
            });
            editor::labeled(ui, &t("macros.field.description"), None, |ui| {
                editor::text_area(ui, &mut m.description, 2);
            });
        });
    let r = ui.min_rect();
    ui.painter()
        .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
}

fn steps_header(ui: &mut Ui, p: &Palette, state: &mut EditorState, m: &mut MacroDraft) {
    egui::Frame::NONE
        .fill(p.surface_2)
        .inner_margin(egui::Margin::symmetric(12, 5))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t("macros.steps"))
                        .size(12.0)
                        .strong()
                        .color(p.fg_muted),
                );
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

fn text_width(ui: &Ui, text: &str, size: f32) -> f32 {
    ui.painter()
        .layout_no_wrap(
            text.to_owned(),
            egui::FontId::proportional(size),
            Color32::WHITE,
        )
        .size()
        .x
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
            icons::paint_at(painter, c, 14.0, Icon::CircleCheck, p.ok);
            resp.on_hover_text(t("macros.status.ok"));
        }
        Some(StepStatus::Fail) => {
            icons::paint_at(painter, c, 14.0, Icon::CircleX, p.err);
            resp.on_hover_text(t("macros.status.fail"));
        }
        Some(StepStatus::Running) => {
            let angle = icons::spin(ui.ctx());
            icons::paint_rotated(painter, c, 14.0, Icon::LoaderCircle, p.accent, angle);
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
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.allocate_ui(vec2(36.0, 22.0), |ui| {
                ui.set_min_size(vec2(36.0, 22.0));
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    status_icon(ui, p, status);
                    ui.label(
                        RichText::new((index + 1).to_string())
                            .size(11.0)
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
            // Fields take what the icon buttons leave.
            let fields_w = (ui.available_width() - 4.0 * 26.0 - 12.0).max(120.0);
            ui.vertical(|ui| {
                ui.set_width(fields_w);
                ui.spacing_mut().item_spacing.y = 4.0;
                fields(ui, p, macro_id, index, step, &own, &bad, fields_w);
            });
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if !first
                    && icons::icon_button(ui, Icon::ArrowUp, &t("macros.moveUp"), false).clicked()
                {
                    action = Some(StepAction::Move(-1));
                } else if first {
                    ui.add_space(24.0);
                }
                if !last
                    && icons::icon_button(ui, Icon::ArrowDown, &t("macros.moveDown"), false)
                        .clicked()
                {
                    action = Some(StepAction::Move(1));
                } else if last {
                    ui.add_space(24.0);
                }
                if icons::icon_button(ui, Icon::Copy, &t("macros.duplicateStep"), false).clicked() {
                    action = Some(StepAction::Duplicate);
                }
                if icons::icon_button(ui, Icon::Trash2, &t("common.remove"), false).clicked() {
                    action = Some(StepAction::Remove);
                }
            });
        });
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
            ui.label(RichText::new(t(&key)).size(12.0).color(p.fg_muted));
        }
        StepDraft::Write {
            char_uuid,
            value,
            with_response,
        } => {
            ui.horizontal_top(|ui| {
                editor::uuid_field(
                    ui,
                    char_uuid,
                    Some(crate::names::GattNameKind::Characteristic),
                    false,
                    FieldStyle::default().width(288.0).hint("UUID"),
                );
                // Room for the checkbox (icon + label, whatever the language).
                let cb_w = text_width(ui, &t("macros.field.withResponse"), 12.0) + 32.0;
                let rest =
                    (ui.available_width() - cb_w - 2.0 * ui.spacing().item_spacing.x).max(160.0);
                editor::hex_field(
                    ui,
                    value,
                    true,
                    FieldStyle::default()
                        .width(rest)
                        .hint("HEX")
                        .invalid(bad("value")),
                );
                ui.checkbox(
                    with_response,
                    RichText::new(t("macros.field.withResponse")).size(12.0),
                );
            });
            editor::issue_text(ui, own.iter().copied(), describe);
        }
        StepDraft::Read { char_uuid, expect } => {
            ui.horizontal_top(|ui| {
                editor::uuid_field(
                    ui,
                    char_uuid,
                    Some(crate::names::GattNameKind::Characteristic),
                    false,
                    FieldStyle::default().width(288.0).hint("UUID"),
                );
                let rest = (ui.available_width()).max(160.0);
                let mut text = expect.clone().unwrap_or_default();
                let hint = t("macros.field.expectPlaceholder");
                if editor::pattern_field(
                    ui,
                    &mut text,
                    "macros.issue",
                    FieldStyle::default().width(rest).hint(&hint),
                ) {
                    *expect = (!text.is_empty()).then_some(text);
                }
            });
            editor::issue_text(ui, not_pattern(), describe);
        }
        StepDraft::Subscribe { char_uuid, mode } => {
            ui.horizontal_top(|ui| {
                editor::uuid_field(
                    ui,
                    char_uuid,
                    Some(crate::names::GattNameKind::Characteristic),
                    false,
                    FieldStyle::default().width(288.0).hint("UUID"),
                );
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
            });
            editor::issue_text(ui, own.iter().copied(), describe);
        }
        StepDraft::WaitNotify {
            char_uuid,
            pattern,
            timeout_ms,
        } => {
            ui.horizontal_top(|ui| {
                editor::uuid_field(
                    ui,
                    char_uuid,
                    Some(crate::names::GattNameKind::Characteristic),
                    false,
                    FieldStyle::default().width(288.0).hint("UUID"),
                );
                // Room for "Timeout [80 px] ms" after the pattern.
                let tail = text_width(ui, &t("macros.field.timeout"), 12.0)
                    + text_width(ui, "ms", 12.0)
                    + 80.0
                    + 3.0 * ui.spacing().item_spacing.x;
                let rest = (ui.available_width() - tail - ui.spacing().item_spacing.x).max(160.0);
                let mut text = pattern.clone().unwrap_or_default();
                let hint = t("macros.field.matchPlaceholder");
                if editor::pattern_field(
                    ui,
                    &mut text,
                    "macros.issue",
                    FieldStyle::default().width(rest).hint(&hint),
                ) {
                    *pattern = (!text.is_empty()).then_some(text);
                }
                ui.label(
                    RichText::new(t("macros.field.timeout"))
                        .size(12.0)
                        .color(p.fg_muted),
                );
                editor::int_field(
                    ui,
                    (macro_id, index, "timeout"),
                    timeout_ms,
                    FieldStyle::default().width(80.0).invalid(bad("timeoutMs")),
                );
                ui.label(RichText::new("ms").size(12.0).color(p.fg_muted));
            });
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
                ui.label(RichText::new("ms").size(12.0).color(p.fg_muted));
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
                .size(12.0)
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
                                    .size(12.0)
                                    .family(egui::FontFamily::Monospace)
                                    .color(p.fg),
                            );
                            if let Some(msg) = &f.message {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(" — {msg}"))
                                            .size(12.0)
                                            .color(p.fg_muted),
                                    )
                                    .selectable(true),
                                );
                            }
                        });
                    }
                });
        });
}
