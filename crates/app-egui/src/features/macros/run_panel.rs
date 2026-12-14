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
/// The status dot: the room it takes in front of its text and its radius (as `editor::status_dot`).
const STATUS_DOT_W: f32 = 8.0;
const STATUS_DOT_RADIUS: f32 = 3.5;
/// What the target drop-down needs besides its longest entry (padding and the arrow).
const SELECT_EXTRA: f32 = 56.0;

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
                let panel_right = ui.max_rect().right();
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
                        // The toolbar hands its blocks more room than the panel has (the
                        // Run button's group is beside it): never plan past the panel's edge.
                        let room = ui.available_width().min(panel_right - ui.cursor().left());
                        // The drop-down is never narrower than its longest entry and its arrow
                        // need (it grows past the width it is given): the address field gets
                        // what is left of that, so the pair stays inside the room.
                        let widest = items
                            .iter()
                            .map(|(_, label)| {
                                worker_ui::widgets::text_width(ui, label, egui::TextStyle::Body)
                            })
                            .fold(0.0, f32::max);
                        let select_min = widest + SELECT_EXTRA;
                        let address_w = if manual {
                            ADDRESS_W
                                .min(room / 2.0)
                                .min(room - select_min - gap)
                                .max(80.0)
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
                // The hint for the target sits right under the row that holds the input (N9).
                let target_hint = if connected.is_empty() {
                    Some("macros.run.noConnections")
                } else if manual {
                    Some("macros.run.manualHint")
                } else {
                    None
                };
                if let Some(key) = target_hint {
                    ui.add(
                        egui::Label::new(RichText::new(t(key)).small().color(p.fg_faint)).wrap(),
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
    // Comments are not steps that run: a result at a comment's index is not counted.
    let done_steps = run
        .step_results
        .keys()
        .filter(|&&i| {
            draft
                .steps
                .get(i as usize)
                .is_some_and(|s| !matches!(s, StepDraft::Comment { .. }))
        })
        .count();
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
    // A step passed, a step failed or an iteration ended each say so while the run goes on (N3).
    let state_text = t(&format!("macros.state.{}", state_key(run.state)));

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(16.0, 4.0);
        editor::badge(ui, &state_text, color);
        // Each group is ONE label (a text of several colours): a nested `Ui` per group would not
        // be moved to the next line by the wrapping row, it would run past the pane's right edge
        // and every width after it (the progress bar, the form) would follow.
        // A group is ONE widget of one allocated rectangle (a dot, if it has one, then the text of
        // several colours): a wrapping row moves it whole to the next line, and the dot, drawn
        // by the painter as a filled circle (as `editor::status_dot`; a glyph would be larger and
        // vary with the font), is placed from the same rectangle as its text, so it follows the
        // text to a new line and stays at the middle of its height.
        let group = |ui: &mut Ui, dot: Option<egui::Color32>, parts: &[(String, egui::Color32)]| {
            let font = egui::TextStyle::Body.resolve(ui.style());
            let gap = 3.0;
            let mut job = egui::text::LayoutJob::default();
            for (i, (text, color)) in parts.iter().enumerate() {
                let lead = if i == 0 { 0.0 } else { gap };
                job.append(text, lead, egui::TextFormat::simple(font.clone(), *color));
            }
            job.wrap.max_width = f32::INFINITY;
            let galley = ui.painter().layout_job(job);
            let text_x = if dot.is_some() {
                STATUS_DOT_W + gap
            } else {
                0.0
            };
            let size = vec2(text_x + galley.size().x, galley.size().y);
            let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
            if let Some(color) = dot {
                ui.painter().circle_filled(
                    egui::pos2(rect.left() + STATUS_DOT_W / 2.0, rect.center().y),
                    STATUS_DOT_RADIUS,
                    color,
                );
            }
            ui.painter().galley(
                egui::pos2(rect.left() + text_x, rect.top()),
                galley,
                egui::Color32::PLACEHOLDER,
            );
        };
        let iteration = (run.iteration + 1).min(draft.repeat.max(1.0) as u32);
        group(
            ui,
            None,
            &[
                (t("macros.run.iteration").into_owned(), p.fg_muted),
                (iteration.to_string(), p.fg),
                (format!("/ {}", draft.repeat), p.fg_muted),
            ],
        );
        group(
            ui,
            None,
            &[
                (t("macros.run.step").into_owned(), p.fg_muted),
                (
                    run.current_step
                        .map_or_else(|| "–".to_owned(), |s| (s + 1).to_string()),
                    p.fg,
                ),
                (
                    format!("/ {}  ({done_steps}/{total_steps})", draft.steps.len()),
                    p.fg_muted,
                ),
            ],
        );
        group(
            ui,
            None,
            &[
                (t("macros.run.elapsed").into_owned(), p.fg_muted),
                (format_duration(elapsed), p.fg),
            ],
        );
        group(
            ui,
            Some(p.ok),
            &[
                (t("macros.run.passed").into_owned(), p.ok),
                (run.passed_iterations.to_string(), p.ok),
            ],
        );
        let failed = run.failed_iterations > 0;
        let failed_color = if failed { p.err } else { p.fg_muted };
        group(
            ui,
            Some(if failed { p.err } else { p.fg_faint }),
            &[
                (t("macros.run.failed").into_owned(), failed_color),
                (run.failed_iterations.to_string(), failed_color),
            ],
        );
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
