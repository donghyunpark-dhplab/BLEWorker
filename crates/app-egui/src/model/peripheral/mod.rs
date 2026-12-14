//! Peripheral (virtual GATT server) and beacon state:
//! saved profiles, the live [`PeripheralState`] fed by `peripheral:state`, the profile the
//! running server was started with, the beacon on/off state and form, and the recent client
//! requests (derived from `log:batch`, shown in the live panel).

pub mod edit;

use std::collections::VecDeque;

use serde_json::{Value, json};

use ble_core::types::{BeaconConfig, LogEntry, LogOp, LogRole, PeripheralProfile, PeripheralState};

use crate::model::editor::uuid_input::normalize_uuid_input;

/// Recent client requests kept for the live panel.
pub const MAX_REQUESTS: usize = 200;

/// Beacon form text, kept as typed so invalid input is not lost.
#[derive(Debug, Clone, PartialEq)]
pub struct BeaconDraft {
    pub company_id: String,
    pub data: String,
}

impl Default for BeaconDraft {
    fn default() -> Self {
        BeaconDraft {
            company_id: "FFFF".into(),
            data: String::new(),
        }
    }
}

/// Longest stored beacon input text; anything longer in the file is treated as corrupt.
const MAX_DRAFT_TEXT: usize = 4096;

impl BeaconDraft {
    /// Reads the `beacon` object of `ui-settings.json`. Field by field: a bad field keeps its default and is
    /// noted in `problems`.
    pub fn from_json(v: &Value, problems: &mut Vec<String>) -> BeaconDraft {
        let mut d = BeaconDraft::default();
        let Some(obj) = v.as_object() else {
            problems.push(format!("beacon: invalid value {v}"));
            return d;
        };
        let text = |key: &str| -> Option<Result<String, &Value>> {
            obj.get(key).map(|v| match v.as_str() {
                Some(s) if s.len() <= MAX_DRAFT_TEXT => Ok(s.to_owned()),
                _ => Err(v),
            })
        };
        for (key, slot) in [("companyId", &mut d.company_id), ("data", &mut d.data)] {
            match text(key) {
                Some(Ok(s)) => *slot = s,
                Some(Err(bad)) => problems.push(format!("beacon.{key}: invalid value {bad}")),
                None => {}
            }
        }
        d
    }

    pub fn to_json(&self) -> Value {
        json!({ "companyId": self.company_id, "data": self.data })
    }
}

/// A Read / Write request a remote client made to the running server.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientRequest {
    pub seq: u64,
    pub ts_ms: f64,
    pub write: bool,
    pub address: Option<String>,
    pub char_uuid: Option<String>,
    pub value: Option<String>,
    pub message: Option<String>,
    pub ok: bool,
}

#[derive(Debug)]
pub struct PeripheralModel {
    profiles: Vec<PeripheralProfile>,
    loaded: bool,
    /// Bumped whenever `profiles` changes (the page re-syncs its draft).
    revision: u64,
    pub state: PeripheralState,
    /// The profile the running server was started with (may be an unsaved draft).
    running_profile: Option<PeripheralProfile>,
    /// True while a beacon started from this app is advertising (no event exists for it).
    pub beacon_running: bool,
    /// Config of the running beacon.
    pub beacon_config: Option<BeaconConfig>,
    pub beacon_draft: BeaconDraft,
    requests: VecDeque<ClientRequest>,
}

impl Default for PeripheralModel {
    fn default() -> Self {
        PeripheralModel {
            profiles: Vec::new(),
            loaded: false,
            revision: 0,
            state: PeripheralState::stopped(),
            running_profile: None,
            beacon_running: false,
            beacon_config: None,
            beacon_draft: BeaconDraft::default(),
            requests: VecDeque::new(),
        }
    }
}

impl PeripheralModel {
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn profiles(&self) -> &[PeripheralProfile] {
        &self.profiles
    }

    pub fn get(&self, id: &str) -> Option<&PeripheralProfile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// Profiles and state loaded (`load`).
    pub fn set_loaded(&mut self, profiles: Vec<PeripheralProfile>, state: PeripheralState) {
        self.profiles = profiles;
        self.loaded = true;
        self.revision += 1;
        self.apply_state(state);
    }

    /// A saved profile (insert or replace by id).
    pub fn upsert(&mut self, profile: PeripheralProfile) {
        match self.profiles.iter_mut().find(|p| p.id == profile.id) {
            Some(p) => *p = profile,
            None => self.profiles.push(profile),
        }
        self.revision += 1;
    }

    pub fn remove(&mut self, id: &str) {
        self.profiles.retain(|p| p.id != id);
        self.revision += 1;
    }

    /// `peripheral:state` (and polled states).
    pub fn apply_state(&mut self, state: PeripheralState) {
        if !state.running {
            self.running_profile = None;
        }
        self.state = state;
    }

    /// The server was started with `profile`; `state` is the state read right after.
    pub fn started(&mut self, profile: PeripheralProfile, state: PeripheralState) {
        self.running_profile = state.running.then_some(profile);
        self.state = state;
        self.requests.clear();
    }

    /// The beacon started with `config` / was stopped.
    pub fn beacon_started(&mut self, config: BeaconConfig) {
        self.beacon_running = true;
        self.beacon_config = Some(config);
    }

    pub fn beacon_stopped(&mut self) {
        self.beacon_running = false;
        self.beacon_config = None;
    }

    /// The profile of the running server: the one it was started with, else the saved one
    /// with its id.
    pub fn live_profile(&self) -> Option<&PeripheralProfile> {
        if !self.state.running {
            return None;
        }
        self.running_profile
            .as_ref()
            .or_else(|| self.state.profile_id.as_deref().and_then(|id| self.get(id)))
    }

    pub fn running_name(&self) -> Option<String> {
        self.live_profile().map(|p| p.name.clone())
    }

    /// Collects client read / write requests from a log batch (newest last).
    pub fn ingest_log(&mut self, entries: &[LogEntry]) {
        for e in entries {
            if e.role != LogRole::Peripheral
                || !matches!(e.op, LogOp::ReadRequest | LogOp::WriteRequest)
            {
                continue;
            }
            if self.requests.len() >= MAX_REQUESTS {
                self.requests.pop_front();
            }
            self.requests.push_back(ClientRequest {
                seq: e.seq,
                ts_ms: e.ts_ms,
                write: e.op == LogOp::WriteRequest,
                address: e.address.clone(),
                char_uuid: e.char_uuid.clone(),
                value: e.value.clone(),
                message: e.message.clone(),
                ok: e.ok,
            });
        }
    }

    /// Newest first.
    pub fn requests(&self) -> impl Iterator<Item = &ClientRequest> {
        self.requests.iter().rev()
    }
}

/// Current value of `uuid` in `state` (canonical comparison).
pub fn value_of<'a>(state: &'a PeripheralState, uuid: &str) -> Option<&'a str> {
    let want = normalize_uuid_input(uuid)?;
    state
        .values
        .iter()
        .find(|(k, _)| normalize_uuid_input(k).as_deref() == Some(want.as_str()))
        .map(|(_, v)| v.as_str())
}

/// Clients subscribed to `uuid`.
pub fn subscribers_of<'a>(state: &'a PeripheralState, uuid: &str) -> &'a [String] {
    let want = normalize_uuid_input(uuid);
    state
        .subscribers
        .iter()
        .find(|s| normalize_uuid_input(&s.char_uuid) == want)
        .map_or(&[], |s| s.clients.as_slice())
}

/// Every subscribed client with the characteristics it subscribed to, in first-seen order.
pub fn clients_by_address(state: &PeripheralState) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for s in &state.subscribers {
        for c in &s.clients {
            match out.iter_mut().find(|(a, _)| a == c) {
                Some((_, chars)) => chars.push(s.char_uuid.clone()),
                None => out.push((c.clone(), vec![s.char_uuid.clone()])),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::{LogDir, PeripheralSubscriber};

    fn profile(id: &str, name: &str) -> PeripheralProfile {
        PeripheralProfile {
            id: id.into(),
            name: name.into(),
            services: vec![],
            responders: vec![],
            connectable: true,
            discoverable: true,
        }
    }

    fn running(id: &str) -> PeripheralState {
        PeripheralState {
            running: true,
            advertising_status: "started".into(),
            profile_id: Some(id.into()),
            subscribers: vec![
                PeripheralSubscriber {
                    char_uuid: "0000fff1-0000-1000-8000-00805f9b34fb".into(),
                    clients: vec!["A".into(), "B".into()],
                },
                PeripheralSubscriber {
                    char_uuid: "0000fff2-0000-1000-8000-00805f9b34fb".into(),
                    clients: vec!["A".into()],
                },
            ],
            values: [(
                "0000fff1-0000-1000-8000-00805f9b34fb".to_owned(),
                "01".to_owned(),
            )]
            .into_iter()
            .collect(),
        }
    }

    #[test]
    fn store_crud_and_running_profile() {
        let mut m = PeripheralModel::default();
        assert!(!m.loaded() && m.live_profile().is_none());
        m.set_loaded(vec![profile("a", "A")], PeripheralState::stopped());
        let rev = m.revision();
        m.upsert(profile("b", "B"));
        m.upsert(profile("a", "A2"));
        assert_eq!(m.profiles().len(), 2);
        assert_eq!(m.get("a").map(|p| p.name.as_str()), Some("A2"));
        assert!(m.revision() > rev);

        // Started from an unsaved draft: the live profile is that draft.
        m.started(profile("a", "draft"), running("a"));
        assert_eq!(m.running_name().as_deref(), Some("draft"));
        // A state event keeps it; stopping drops it.
        m.apply_state(running("a"));
        assert_eq!(m.running_name().as_deref(), Some("draft"));
        m.apply_state(PeripheralState::stopped());
        assert!(m.live_profile().is_none());
        // Running but started elsewhere: falls back to the saved profile.
        m.apply_state(running("b"));
        assert_eq!(m.running_name().as_deref(), Some("B"));
        m.remove("b");
        assert!(m.live_profile().is_none());

        m.beacon_started(BeaconConfig {
            company_id: 0x4c,
            data: "01".into(),
        });
        assert!(m.beacon_running && m.beacon_config.is_some());
        m.beacon_stopped();
        assert!(!m.beacon_running && m.beacon_config.is_none());
        assert_eq!(m.beacon_draft.company_id, "FFFF");
    }

    #[test]
    fn beacon_draft_json_is_lenient_per_field() {
        let d = BeaconDraft {
            company_id: "004C".into(),
            data: "02 15 zz".into(), // as typed, even if invalid
        };
        let mut problems = Vec::new();
        assert_eq!(BeaconDraft::from_json(&d.to_json(), &mut problems), d);
        assert!(problems.is_empty());

        let v = json!({ "companyId": 5, "data": "AB" });
        let got = BeaconDraft::from_json(&v, &mut problems);
        assert_eq!((got.company_id.as_str(), got.data.as_str()), ("FFFF", "AB"));
        assert_eq!(
            problems,
            vec!["beacon.companyId: invalid value 5".to_owned()]
        );

        problems.clear();
        let got = BeaconDraft::from_json(&json!({}), &mut problems);
        assert_eq!(got, BeaconDraft::default());
        assert!(problems.is_empty(), "missing fields are not problems");
        BeaconDraft::from_json(&json!([1]), &mut problems);
        assert_eq!(problems.len(), 1);
        problems.clear();
        let long = json!({ "data": "A".repeat(MAX_DRAFT_TEXT + 1) });
        assert_eq!(BeaconDraft::from_json(&long, &mut problems).data, "");
        assert_eq!(problems.len(), 1);
    }

    #[test]
    fn state_lookups() {
        let s = running("a");
        assert_eq!(value_of(&s, "FFF1"), Some("01"));
        assert_eq!(value_of(&s, "fff2"), None);
        assert_eq!(subscribers_of(&s, "0xfff1"), ["A", "B"]);
        assert!(subscribers_of(&s, "fff3").is_empty());
        assert_eq!(
            clients_by_address(&s),
            vec![
                (
                    "A".to_owned(),
                    vec![
                        "0000fff1-0000-1000-8000-00805f9b34fb".to_owned(),
                        "0000fff2-0000-1000-8000-00805f9b34fb".to_owned()
                    ]
                ),
                (
                    "B".to_owned(),
                    vec!["0000fff1-0000-1000-8000-00805f9b34fb".to_owned()]
                ),
            ]
        );
    }

    #[test]
    fn collects_client_requests() {
        let entry = |seq: u64, role: LogRole, op: LogOp| LogEntry {
            seq,
            ts_ms: seq as f64,
            role,
            dir: LogDir::Rx,
            op,
            address: Some("A".into()),
            service_uuid: None,
            char_uuid: Some("c".into()),
            handle: None,
            value: Some("01".into()),
            decoded: None,
            origin: None,
            ok: true,
            message: None,
            duration_ms: None,
        };
        let mut m = PeripheralModel::default();
        m.ingest_log(&[
            entry(1, LogRole::Peripheral, LogOp::ReadRequest),
            entry(2, LogRole::Central, LogOp::Read),
            entry(3, LogRole::Peripheral, LogOp::WriteRequest),
            entry(4, LogRole::Peripheral, LogOp::NotifySent),
        ]);
        let got: Vec<(u64, bool)> = m.requests().map(|r| (r.seq, r.write)).collect();
        assert_eq!(got, vec![(3, true), (1, false)]);
        let many: Vec<LogEntry> = (10..10 + MAX_REQUESTS as u64 + 5)
            .map(|s| entry(s, LogRole::Peripheral, LogOp::ReadRequest))
            .collect();
        m.ingest_log(&many);
        assert_eq!(m.requests().count(), MAX_REQUESTS);
        assert_eq!(m.requests().last().map(|r| r.seq), Some(15));
        m.started(profile("a", "A"), running("a"));
        assert_eq!(
            m.requests().count(),
            0,
            "a new run starts with an empty list"
        );
    }
}
