//! Target selection, run / stop and live progress.

use std::time::Duration;

use ble_core::types::{ConnectionState, MacroRunState};
use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, Ui, vec2};

use super::MacrosPage;
use crate::i18n::t;
use crate::model::Model;
use crate::model::fmt::{format_duration, now_ms};
use crate::model::macros::edit::{MacroDraft, StepDraft, normalize_address};
use crate::model::macros::run::{MacroRun, run_fraction};
use crate::theme::Palette;
use crate::widgets::editor::{self, FieldStyle};
use crate::widgets::icons::{self, ButtonKind, Icon};
use worker_ui::toolbar::{Block, toolbar};

/// Width of the manual address field next to the target list.
const ADDRESS_W: f32 = 176.0;

/// What the user asked for in the panel this frame.
pub enum RunAction {
    Run(String),
    Stop(String),
}

/// The state colour of a run (STS-3, COL-1): running green, finished or stopped gray, finished
/// with failed iterations yellow, failed red. Never the accent (that is for what is chosen).
pub(super) fn state_color(_p: &Palette, state: MacroRunState, failed_iterations: u32) -> Color32 {
    use worker_ui::theme::{STATE_GRAY, STATE_GREEN, STATE_RED, STATE_YELLOW};
    match state {
        MacroRunState::Done if failed_iterations > 0 => STATE_YELLOW,
        MacroRunState::Done | MacroRunState::Stopped => STATE_GRAY,
        MacroRunState::Failed => STATE_RED,
        _ => STATE_GREEN,
    }
}

impl MacrosPage {
    pub(super) fn run_panel(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        model: &Model,
        draft: &MacroDraft,
        run: Option<&MacroRun>,
        busy: bool,
    ) -> Option<RunAction> {
        let mut action = None;
        let connected: Vec<(String, String)> = model
            .conn
            .connections()
            .filter(|c| c.state == ConnectionState::Connected)
            .map(|c| {
                let label = match &c.name {
                    Some(n) if !n.is_empty() => format!("{n} · {}", c.address),
                    _ => c.address.clone(),
                };
                (c.address.clone(), label)
            })
            .collect();
        // Preselect the only connected device when nothing is chosen yet.
        if self.target.is_empty()
            && let [(address, _)] = connected.as_slice()
        {
            self.target.clone_from(address);
        }
        let in_list = connected.iter().position(|(a, _)| *a == self.target);
        let manual = self.manual_target || in_list.is_none();
        let normalized = normalize_address(&self.target);
        let running = run.is_some_and(|r| !r.finished);

        egui::Frame::NONE
            .fill(p.surface)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                // SPC-1: the target on the left and the run button at the right wrap by group
                // (N15), so neither is cut at a narrow width; the hint has a line of its own.
                let grid = super::editor::form_grid(ui);
                toolbar(ui, "macro_run_bar", &[false], &[false], |ui, block, _| {
                    if block == Block::Right {
                        if running {
                            if let Some(r) = run
                                && icons::button(
                                    ui,
                                    ButtonKind::Default,
                                    Some(Icon::Square),
                                    &t("macros.run.stop"),
                                    true,
                                )
                                .clicked()
                            {
                                action = Some(RunAction::Stop(r.run_id.clone()));
                            }
                        } else {
                            // BTN-4: with no step there is nothing to run; the reason is the
                            // disabled button's tooltip (not a second line over the steps).
                            let no_steps = draft.steps.is_empty();
                            let run_btn = icons::button(
                                ui,
                                ButtonKind::Primary,
                                Some(if busy { Icon::LoaderCircle } else { Icon::Play }),
                                &t("macros.run.start"),
                                normalized.is_some() && !busy && !no_steps,
                            );
                            let reason = no_steps.then(|| t("macros.issue.noSteps"));
                            if crate::widgets::why_disabled(run_btn, reason.as_deref()).clicked()
                                && let Some(a) = &normalized
                            {
                                action = Some(RunAction::Run(a.clone()));
                            }
                        }
                        return;
                    }
                    // The same label and input columns as the form under it (FRM-1).
                    let manual_idx = connected.len();
                    let mut items: Vec<(usize, String)> = connected
                        .iter()
                        .enumerate()
                        .map(|(i, (_, label))| (i, label.clone()))
                        .collect();
                    items.push((manual_idx, t("macros.run.manual").into_owned()));
                    let mut idx = if manual {
                        manual_idx
                    } else {
                        in_list.unwrap_or(manual_idx)
                    };
                    grid.row(ui, &t("macros.run.target"), None, None, |ui| {
                        let gap = ui.spacing().item_spacing.x;
                        let room = ui.available_width();
                        let address_w = if manual {
                            ADDRESS_W.min(room / 2.0)
                        } else {
                            0.0
                        };
                        let select_w =
                            (room - address_w - if manual { gap } else { 0.0 }).max(80.0);
                        if editor::select(ui, "macro_target", &mut idx, &items, select_w, !running)
                        {
                            if idx == manual_idx {
                                self.manual_target = true;
                                self.target.clear();
                            } else {
                                self.manual_target = false;
                                self.target.clone_from(&connected[idx].0);
                            }
                        }
                        if manual {
                            let invalid = !self.target.is_empty() && normalized.is_none();
                            crate::widgets::fixed_width(ui, address_w, |ui| {
                                editor::text_field(
                                    ui,
                                    &mut self.target,
                                    FieldStyle::default()
                                        .width(address_w)
                                        .mono()
                                        .hint("AA:BB:CC:DD:EE:FF")
                                        .invalid(invalid)
                                        .enabled(!running),
                                )
                                .on_hover_text(t("macros.run.address"))
                            });
                        }
                    });
                });
                if connected.is_empty() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(t("macros.run.noConnections"))
                                .small()
                                .color(p.fg_faint),
                        )
                        .wrap(),
                    );
                }

                if let Some(run) = run {
                    progress(ui, p, draft, run, running);
                }
            });
        let r = ui.min_rect();
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
        action
    }
}

fn progress(ui: &mut Ui, p: &Palette, draft: &MacroDraft, run: &MacroRun, running: bool) {
    let total_steps = draft
        .steps
        .iter()
        .filter(|s| !matches!(s, StepDraft::Comment { .. }))
        .count();
    let done_steps = run.step_results.len();
    let elapsed = if running {
        run.elapsed_ms.max(now_ms() - run.started_at)
    } else {
        run.elapsed_ms
    };
    if running {
        // Live elapsed time while the tab is visible.
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }
    let fraction = run_fraction(run, draft.repeat, draft.steps.len());
    let color = state_color(p, run.state, run.failed_iterations);
    let state_text = if running && run.state != MacroRunState::Running {
        t("macros.state.running")
    } else {
        t(&format!("macros.state.{}", state_key(run.state)))
    };

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(16.0, 4.0);
        editor::badge(ui, &state_text, color);
        let muted = |ui: &mut Ui, label: &str, value: String, tail: Option<String>| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                ui.label(RichText::new(label).color(p.fg_muted));
                ui.label(RichText::new(value).strong().color(p.fg));
                if let Some(tail) = tail {
                    ui.label(RichText::new(tail).color(p.fg_muted));
                }
            });
        };
        let iteration = (run.iteration + 1).min(draft.repeat.max(1.0) as u32);
        muted(
            ui,
            &t("macros.run.iteration"),
            iteration.to_string(),
            Some(format!("/ {}", draft.repeat)),
        );
        muted(
            ui,
            &t("macros.run.step"),
            run.current_step
                .map_or_else(|| "–".to_owned(), |s| (s + 1).to_string()),
            Some(format!(
                "/ {}  ({done_steps}/{total_steps})",
                draft.steps.len()
            )),
        );
        muted(ui, &t("macros.run.elapsed"), format_duration(elapsed), None);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            editor::status_dot(ui, p.ok);
            ui.label(RichText::new(format!("{} ", t("macros.run.passed"))).color(p.ok));
            ui.label(
                RichText::new(run.passed_iterations.to_string())
                    .strong()
                    .color(p.ok),
            );
        });
        let failed_color = if run.failed_iterations > 0 {
            p.err
        } else {
            p.fg_muted
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            editor::status_dot(
                ui,
                if run.failed_iterations > 0 {
                    p.err
                } else {
                    p.fg_faint
                },
            );
            ui.label(RichText::new(format!("{} ", t("macros.run.failed"))).color(failed_color));
            ui.label(
                RichText::new(run.failed_iterations.to_string())
                    .strong()
                    .color(failed_color),
            );
        });
        ui.label(
            RichText::new(&run.address)
                .small()
                .family(egui::FontFamily::Monospace)
                .color(p.fg_faint),
        );
    });

    // Progress bar.
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(3), p.surface_3);
    let fill_color = match run.state {
        MacroRunState::Failed => p.err,
        MacroRunState::Stopped => p.warn,
        _ if run.failed_iterations > 0 => p.warn,
        _ => p.accent,
    };
    let mut fill = rect;
    fill.set_width(rect.width() * fraction as f32);
    ui.painter()
        .rect_filled(fill, CornerRadius::same(3), fill_color);

    if run.finished
        && let Some(msg) = &run.message
    {
        ui.add(
            egui::Label::new(RichText::new(msg).color(p.fg_muted))
                .wrap()
                .selectable(true),
        );
    }
}

/// Suffix of `macros.state.<key>`.
fn state_key(s: MacroRunState) -> &'static str {
    match s {
        MacroRunState::Running => "running",
        MacroRunState::StepOk => "stepOk",
        MacroRunState::StepFail => "stepFail",
        MacroRunState::IterationDone => "iterationDone",
        MacroRunState::Done => "done",
        MacroRunState::Failed => "failed",
        MacroRunState::Stopped => "stopped",
    }
}
