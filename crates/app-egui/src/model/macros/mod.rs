//! Macros: the saved macro list plus live run state fed by
//! `macro:progress`. Progress is collected from start-up on, even while the Macros tab has never
//! been opened ([`crate::model::Model::apply`] routes the events here).

pub mod edit;
pub mod run;

use std::collections::HashMap;

use ble_core::types::{MacroDef, MacroProgress};

use self::run::MacroRun;

/// Keep at most this many runs in memory; the oldest finished ones are dropped first.
pub const MAX_RUNS: usize = 30;

#[derive(Debug, Default)]
pub struct MacroModel {
    macros: Vec<MacroDef>,
    loaded: bool,
    /// Bumped whenever the saved list changes (screens re-sync their draft).
    rev: u64,
    runs: HashMap<String, MacroRun>,
    /// Run ids in order of first appearance (oldest first).
    run_order: Vec<String>,
}

impl MacroModel {
    pub fn macros(&self) -> &[MacroDef] {
        &self.macros
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn revision(&self) -> u64 {
        self.rev
    }

    /// `macros_list` finished.
    pub fn set_list(&mut self, macros: Vec<MacroDef>) {
        self.macros = macros;
        self.loaded = true;
        self.rev += 1;
    }

    /// `macros_save` succeeded: replaces the macro with that id or appends it.
    pub fn upsert(&mut self, def: MacroDef) {
        self.rev += 1;
        match self.macros.iter().position(|m| m.id == def.id) {
            Some(at) => self.macros[at] = def,
            None => self.macros.push(def),
        }
    }

    /// `macros_delete` succeeded.
    pub fn remove(&mut self, id: &str) {
        self.rev += 1;
        self.macros.retain(|m| m.id != id);
    }

    pub fn get(&self, id: &str) -> Option<&MacroDef> {
        self.macros.iter().find(|m| m.id == id)
    }

    /// `macro:progress`; `now` = wall-clock ms.
    pub fn apply_progress(&mut self, p: &MacroProgress, now: f64) {
        match self.runs.get_mut(&p.run_id) {
            Some(run) => run.apply(p, now),
            None => {
                self.runs
                    .insert(p.run_id.clone(), run::apply_progress(None, p, now));
                self.run_order.push(p.run_id.clone());
                self.prune();
            }
        }
    }

    fn prune(&mut self) {
        let mut i = 0;
        while i < self.run_order.len() && self.run_order.len() > MAX_RUNS {
            let id = &self.run_order[i];
            if self.runs.get(id).is_some_and(|r| r.finished) {
                let id = self.run_order.remove(i);
                self.runs.remove(&id);
            } else {
                i += 1;
            }
        }
    }

    /// Most recent run of a macro (the last to appear), or `None`.
    pub fn latest_run(&self, macro_id: &str) -> Option<&MacroRun> {
        self.run_order
            .iter()
            .rev()
            .filter_map(|id| self.runs.get(id))
            .find(|r| r.macro_id == macro_id)
    }

    #[cfg(test)]
    pub fn run_count(&self) -> usize {
        self.runs.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::MacroRunState;

    fn ev(run: &str, macro_id: &str, state: MacroRunState) -> MacroProgress {
        MacroProgress {
            run_id: run.into(),
            macro_id: macro_id.into(),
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

    fn def(id: &str) -> MacroDef {
        MacroDef {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            repeat: 1,
            stop_on_error: true,
            steps: vec![],
        }
    }

    #[test]
    fn list_upsert_and_remove() {
        let mut m = MacroModel::default();
        assert!(!m.loaded());
        m.set_list(vec![def("a")]);
        assert!(m.loaded());
        m.upsert(def("b"));
        let mut a = def("a");
        a.name = "renamed".into();
        m.upsert(a);
        assert_eq!(m.macros().len(), 2);
        assert_eq!(m.get("a").map(|x| x.name.as_str()), Some("renamed"));
        m.remove("a");
        assert!(m.get("a").is_none());
    }

    #[test]
    fn latest_run_follows_the_newest_event_source() {
        let mut m = MacroModel::default();
        m.apply_progress(&ev("r1", "m1", MacroRunState::Running), 1.0);
        m.apply_progress(&ev("r1", "m1", MacroRunState::Done), 2.0);
        m.apply_progress(&ev("r2", "m1", MacroRunState::Running), 3.0);
        assert_eq!(m.latest_run("m1").map(|r| r.run_id.as_str()), Some("r2"));
        assert!(m.latest_run("other").is_none());
        m.apply_progress(&ev("r2", "m1", MacroRunState::Stopped), 4.0);
        assert!(m.latest_run("m1").is_some_and(|r| r.finished));
    }

    #[test]
    fn prunes_the_oldest_finished_runs() {
        let mut m = MacroModel::default();
        // The very first run stays unfinished; every other one finishes.
        m.apply_progress(&ev("run0", "m", MacroRunState::Running), 0.0);
        for i in 1..=MAX_RUNS + 5 {
            let id = format!("run{i}");
            m.apply_progress(&ev(&id, "m", MacroRunState::Done), i as f64);
        }
        assert_eq!(m.run_count(), MAX_RUNS);
        assert!(m.latest_run("m").is_some());
        assert!(
            m.runs.contains_key("run0"),
            "unfinished runs are never dropped"
        );
        assert!(
            !m.runs.contains_key("run1"),
            "oldest finished run was dropped"
        );
    }
}
