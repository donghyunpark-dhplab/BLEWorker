//! Fold of `macro:progress` events into a per-run view model.
//! Event semantics (contract type `MacroProgress` / ARCHITECTURE §3.8):
//!
//! * `running`: a step started (`step_index`) or the run / iteration started (`None`)
//! * `stepOk` / `stepFail`: result of one step
//! * `iterationDone`: one iteration finished (passed / failed counts are updated)
//! * `done` / `failed` / `stopped`: terminal
//!
//! Missing events are tolerated (no `running` per step) and so are out-of-order starts: a
//! progress event for an unknown run simply creates it.

use std::collections::BTreeMap;

use ble_core::types::{MacroProgress, MacroRunState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepResult {
    Ok,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroFailure {
    pub iteration: u32,
    pub step_index: Option<u32>,
    pub message: Option<String>,
}

pub const MAX_FAILURES: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub struct MacroRun {
    pub run_id: String,
    pub macro_id: String,
    pub address: String,
    pub state: MacroRunState,
    pub iteration: u32,
    /// Step currently executing (last `running` with a step), `None` between steps.
    pub current_step: Option<u32>,
    /// Results of the steps of the current iteration.
    pub step_results: BTreeMap<u32, StepResult>,
    pub message: Option<String>,
    pub elapsed_ms: f64,
    pub passed_iterations: u32,
    pub failed_iterations: u32,
    pub failures: Vec<MacroFailure>,
    pub finished: bool,
    /// Local wall-clock ms of the run start (derived from the first event).
    pub started_at: f64,
    /// Local wall-clock ms of the last event.
    pub updated_at: f64,
}

#[cfg(test)]
pub fn is_terminal_state(s: MacroRunState) -> bool {
    matches!(
        s,
        MacroRunState::Done | MacroRunState::Failed | MacroRunState::Stopped
    )
}

impl MacroRun {
    fn from_first(p: &MacroProgress, now: f64) -> MacroRun {
        MacroRun {
            run_id: p.run_id.clone(),
            macro_id: p.macro_id.clone(),
            address: p.address.clone(),
            state: p.state,
            iteration: p.iteration,
            current_step: None,
            step_results: BTreeMap::new(),
            message: None,
            elapsed_ms: 0.0,
            passed_iterations: 0,
            failed_iterations: 0,
            failures: Vec::new(),
            finished: false,
            started_at: now - p.elapsed_ms,
            updated_at: now,
        }
    }

    /// Folds one event into the run.
    pub fn apply(&mut self, p: &MacroProgress, now: f64) {
        let new_iteration = p.iteration != self.iteration;
        if new_iteration {
            self.step_results.clear();
            self.current_step = None;
        }
        self.state = p.state;
        self.iteration = p.iteration;
        // An iteration's verdict ("pass" / "fail", the backend's own word) is not kept: the
        // counts say it, and shown after the run it read as a stray English word.
        self.message = match &p.message {
            _ if p.state == MacroRunState::IterationDone => None,
            Some(m) => Some(m.clone()),
            None if matches!(p.state, MacroRunState::Running | MacroRunState::Done) => None,
            None => self.message.take(),
        };
        self.elapsed_ms = p.elapsed_ms;
        self.passed_iterations = p.passed_iterations;
        self.failed_iterations = p.failed_iterations;
        self.updated_at = now;

        match p.state {
            MacroRunState::Running => {
                if p.step_index.is_some() {
                    self.current_step = p.step_index;
                }
            }
            MacroRunState::StepOk => {
                if let Some(i) = p.step_index {
                    self.step_results.insert(i, StepResult::Ok);
                }
                self.current_step = None;
            }
            MacroRunState::StepFail => {
                if let Some(i) = p.step_index {
                    self.step_results.insert(i, StepResult::Fail);
                }
                self.current_step = None;
                self.failures.push(MacroFailure {
                    iteration: p.iteration,
                    step_index: p.step_index,
                    message: p.message.clone(),
                });
                if self.failures.len() > MAX_FAILURES {
                    let excess = self.failures.len() - MAX_FAILURES;
                    self.failures.drain(..excess);
                }
            }
            MacroRunState::IterationDone => self.current_step = None,
            MacroRunState::Done | MacroRunState::Failed | MacroRunState::Stopped => {
                self.current_step = None;
                self.finished = true;
            }
        }
    }
}

/// Creates the run from its first event, or folds the event into `prev`.
pub fn apply_progress(prev: Option<MacroRun>, p: &MacroProgress, now: f64) -> MacroRun {
    let mut run = prev.unwrap_or_else(|| MacroRun::from_first(p, now));
    run.apply(p, now);
    run
}

/// 0..1 progress through `repeat` iterations (finished iterations only; the current one counts
/// partially).
pub fn run_fraction(run: &MacroRun, repeat: f64, step_count: usize) -> f64 {
    if repeat <= 0.0 {
        return 0.0;
    }
    if run.state == MacroRunState::Done {
        return 1.0;
    }
    let done = f64::from(run.passed_iterations + run.failed_iterations);
    let partial = if step_count > 0 {
        (run.step_results.len() as f64 / step_count as f64).min(1.0)
    } else {
        0.0
    };
    let in_iteration = if run.state == MacroRunState::IterationDone {
        0.0
    } else {
        partial
    };
    ((done + in_iteration) / repeat).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use MacroRunState::*;

    fn ev(state: MacroRunState) -> MacroProgress {
        MacroProgress {
            run_id: "r1".into(),
            macro_id: "m1".into(),
            address: "AA:BB:CC:DD:EE:FF".into(),
            state,
            iteration: 0,
            step_index: None,
            message: None,
            elapsed_ms: 0.0,
            passed_iterations: 0,
            failed_iterations: 0,
        }
    }

    fn play(events: Vec<MacroProgress>) -> MacroRun {
        let mut run = None;
        for (i, e) in events.iter().enumerate() {
            run = Some(apply_progress(run.take(), e, 1_000_000.0 + i as f64 * 10.0));
        }
        run.expect("at least one event")
    }

    #[test]
    fn creates_the_run_from_the_first_event_and_derives_the_start_time() {
        let mut e = ev(Running);
        e.elapsed_ms = 250.0;
        let r = apply_progress(None, &e, 10_000.0);
        assert_eq!((r.run_id.as_str(), r.macro_id.as_str()), ("r1", "m1"));
        assert!(!r.finished);
        assert_eq!(r.started_at, 9750.0);
        assert_eq!(r.current_step, None);
    }

    /// An iteration's verdict is not kept: after a run that went well no message is left over
    /// (it read "pass" under the progress bar).
    #[test]
    fn a_finished_run_keeps_no_iteration_verdict() {
        let verdict = MacroProgress {
            message: Some("pass".into()),
            ..ev(IterationDone)
        };
        let r = play(vec![ev(Running), verdict.clone()]);
        assert_eq!(r.message, None);
        let r = play(vec![ev(Running), verdict, ev(Done)]);
        assert!(r.finished);
        assert_eq!(r.message, None);
    }

    #[test]
    fn tracks_the_running_step_and_per_step_results() {
        let step = |state, i, ms| MacroProgress {
            step_index: Some(i),
            elapsed_ms: ms,
            ..ev(state)
        };
        let r = play(vec![
            ev(Running),
            step(Running, 0, 1.0),
            step(StepOk, 0, 5.0),
            step(Running, 1, 6.0),
        ]);
        assert_eq!(r.current_step, Some(1));
        assert_eq!(r.step_results, BTreeMap::from([(0, StepResult::Ok)]));
        assert_eq!(r.state, Running);
    }

    #[test]
    fn records_failures_with_the_message_and_keeps_counting_iterations() {
        let r = play(vec![
            MacroProgress {
                step_index: Some(0),
                ..ev(Running)
            },
            MacroProgress {
                step_index: Some(0),
                message: Some("timeout waiting for notify".into()),
                elapsed_ms: 2000.0,
                ..ev(StepFail)
            },
            MacroProgress {
                failed_iterations: 1,
                elapsed_ms: 2001.0,
                ..ev(IterationDone)
            },
        ]);
        assert_eq!(r.step_results, BTreeMap::from([(0, StepResult::Fail)]));
        assert_eq!(
            r.failures,
            vec![MacroFailure {
                iteration: 0,
                step_index: Some(0),
                message: Some("timeout waiting for notify".into())
            }]
        );
        assert_eq!((r.failed_iterations, r.passed_iterations), (1, 0));
        assert_eq!(r.current_step, None);
        assert!(!r.finished);
    }

    #[test]
    fn resets_step_results_when_the_next_iteration_starts() {
        let r = play(vec![
            MacroProgress {
                step_index: Some(0),
                ..ev(StepOk)
            },
            MacroProgress {
                passed_iterations: 1,
                ..ev(IterationDone)
            },
            MacroProgress {
                iteration: 1,
                step_index: Some(0),
                passed_iterations: 1,
                ..ev(Running)
            },
        ]);
        assert_eq!(r.iteration, 1);
        assert!(r.step_results.is_empty());
        assert_eq!(r.current_step, Some(0));
    }

    #[test]
    fn finishes_on_terminal_states() {
        for s in [Done, Failed, Stopped] {
            let r = play(vec![
                MacroProgress {
                    step_index: Some(0),
                    ..ev(Running)
                },
                MacroProgress {
                    passed_iterations: 2,
                    message: Some("m".into()),
                    elapsed_ms: 99.0,
                    ..ev(s)
                },
            ]);
            assert_eq!(r.state, s);
            assert!(r.finished && is_terminal_state(s));
            assert_eq!(r.current_step, None);
            assert_eq!(r.passed_iterations, 2);
            assert_eq!(r.elapsed_ms, 99.0);
            assert_eq!(r.message.as_deref(), Some("m"));
        }
    }

    #[test]
    fn keeps_the_last_message_when_a_later_event_has_none() {
        // An ending event without a message keeps the earlier one (an iteration's verdict and a
        // clean `done` do not, see `a_finished_run_keeps_no_iteration_verdict`); `running`
        // clears it.
        let r = play(vec![
            MacroProgress {
                message: Some("note".into()),
                ..ev(StepOk)
            },
            ev(Stopped),
        ]);
        assert_eq!(r.message.as_deref(), Some("note"));
        let r = play(vec![
            MacroProgress {
                message: Some("note".into()),
                ..ev(StepOk)
            },
            ev(Running),
        ]);
        assert_eq!(r.message, None);
    }

    #[test]
    fn caps_the_failure_list() {
        let events = (0..MAX_FAILURES + 20)
            .map(|i| MacroProgress {
                step_index: Some(0),
                iteration: i as u32,
                message: Some(format!("f{i}")),
                ..ev(StepFail)
            })
            .collect();
        let r = play(events);
        assert_eq!(r.failures.len(), MAX_FAILURES);
        assert_eq!(
            r.failures.last().and_then(|f| f.message.as_deref()),
            Some(format!("f{}", MAX_FAILURES + 19).as_str())
        );
    }

    #[test]
    fn run_fraction_combines_finished_iterations_and_current_steps() {
        let r = play(vec![
            MacroProgress {
                passed_iterations: 1,
                ..ev(IterationDone)
            },
            MacroProgress {
                iteration: 1,
                step_index: Some(0),
                passed_iterations: 1,
                ..ev(StepOk)
            },
        ]);
        assert!((run_fraction(&r, 4.0, 2) - (1.0 + 0.5) / 4.0).abs() < 1e-9);
        let done = play(vec![MacroProgress {
            passed_iterations: 4,
            ..ev(Done)
        }]);
        assert_eq!(run_fraction(&done, 4.0, 2), 1.0);
        assert_eq!(run_fraction(&r, 0.0, 2), 0.0);
    }
}
