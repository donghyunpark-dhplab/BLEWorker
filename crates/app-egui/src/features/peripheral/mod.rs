//! Peripheral tab: virtual GATT server profiles (list,
//! GATT editor, responders, live values / Notify / subscribers / requests) and the
//! manufacturer-data beacon, with the platform limitations always shown.
//!
//! The server is started from the edited draft, so a profile can be tried without saving;
//! edits never affect an already running server (restart). Switching / creating / duplicating
//! while the draft has unsaved changes asks first.

mod beacon;
mod gatt;
mod live;
mod notice;
mod responders;

use ble_core::CoreError;
use ble_core::types::{PeripheralProfile, PeripheralState};
use eframe::egui::{self, Align, Layout, RichText, Sense, Stroke, Ui, pos2, vec2};

use self::beacon::BeaconState;
use self::live::LiveState;
use self::responders::TesterState;
use crate::bridge::{Bridge, Pending, poll_slot};
use crate::i18n::{t, t_with};
use crate::model::Model;
use crate::model::editor::issues::{Issue, error_count};
use crate::model::peripheral::edit::{
    ProfileDraft, duplicate_profile, new_profile, normalize_profile, to_profile, validate_profile,
};
use crate::model::toast::ToastKind;
use crate::theme::{self, Palette};
use crate::toast;
use crate::widgets;
use crate::widgets::editor::{self as ed, Confirmed, Draft, FieldStyle};
use crate::widgets::icons::{self, ButtonKind, Icon};
use worker_ui::icons::{ICON_SMALL, ICON_XLARGE};

const LIST_MIN_WIDTH: f32 = 180.0;
const LIST_MAX_WIDTH: f32 = 420.0;
const LIST_DEFAULT_WIDTH: f32 = 240.0;

/// Localized issue message.
pub(super) fn describe(i: &Issue) -> String {
    i.describe("peripheral.issue")
}

/// Title + hint in a short block (empty lists inside scrolling panels, where the full-height
/// `EmptyState` would push the rest out of view).
pub(super) fn compact_empty(ui: &mut Ui, title: &str, hint: Option<&str>) {
    let p = theme::current(ui.ctx());
    ui.vertical_centered(|ui| {
        ui.add_space(14.0);
        // `EmptyState` without `icon`: lucide Inbox.
        icons::show(ui, Icon::Inbox, ICON_XLARGE, p.fg_faint);
        ui.add_space(4.0);
        ui.label(RichText::new(title).color(p.fg_muted));
        if let Some(hint) = hint {
            ui.label(RichText::new(hint).color(p.fg_faint));
        }
        ui.add_space(14.0);
    });
}

/// Random-UUID button: bordered icon button with a dice icon, tooltip `label`.
pub(super) fn dice_button(ui: &mut Ui, label: &str) -> egui::Response {
    let p = theme::current(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(24.0, 22.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            egui::CornerRadius::same(3),
            if resp.hovered() {
                p.line_strong
            } else {
                p.surface_3
            },
            Stroke::new(1.0, p.line_strong),
            egui::StrokeKind::Inside,
        );
        icons::paint_at(painter, rect.center(), ICON_SMALL, Icon::Dices, p.fg);
    }
    resp.on_hover_text(label)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageTab {
    Server,
    Beacon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorTab {
    Gatt,
    Responders,
    Live,
}

struct SaveJob {
    profile: PeripheralProfile,
    /// A new profile (created, duplicated): select it once stored.
    select: bool,
    pending: Pending<()>,
}

/// An action waiting for the user to agree to discard unsaved edits.
enum Guarded {
    Select(String),
    Create,
    Duplicate,
}

pub struct PeripheralPage {
    draft: Draft<ProfileDraft>,
    selected: Option<String>,
    /// `PeripheralModel` revision the draft was last synced with.
    synced_rev: u64,
    load: Option<Pending<(Vec<PeripheralProfile>, PeripheralState)>>,
    save: Option<SaveJob>,
    delete: Option<(String, Pending<()>)>,
    start: Option<(PeripheralProfile, Pending<PeripheralState>)>,
    stop: Option<Pending<PeripheralState>>,
    page_tab: PageTab,
    editor_tab: EditorTab,
    guard: Option<Guarded>,
    confirm_delete: bool,
    confirm_revert: bool,
    live: LiveState,
    beacon: BeaconState,
    tester: TesterState,
}

fn load_call(bridge: &Bridge) -> Pending<(Vec<PeripheralProfile>, PeripheralState)> {
    bridge.call(|c| async move {
        let profiles = c.peripheral_profiles_list().await?;
        let state = c.peripheral_state().await?;
        Ok((profiles, state))
    })
}

impl PeripheralPage {
    /// Starts loading the saved profiles and the server state.
    pub fn new(bridge: &Bridge) -> PeripheralPage {
        PeripheralPage {
            draft: Draft::new(normalize_profile),
            selected: None,
            synced_rev: u64::MAX,
            load: Some(load_call(bridge)),
            save: None,
            delete: None,
            start: None,
            stop: None,
            page_tab: PageTab::Server,
            editor_tab: EditorTab::Gatt,
            guard: None,
            confirm_delete: false,
            confirm_revert: false,
            live: LiveState::default(),
            beacon: BeaconState::default(),
            tester: TesterState::default(),
        }
    }

    // ───────────────────────────── commands ─────────────────────────────

    /// Collects finished commands. Called every frame, whichever tab is visible.
    pub fn poll(&mut self, model: &mut Model, now: f64) {
        match poll_slot(&mut self.load) {
            Some(Ok((profiles, state))) => model.peripheral.set_loaded(profiles, state),
            Some(Err(e)) => fail(model, &e, "peripheral.loadFailed", now),
            None => {}
        }
        if let Some(job) = &mut self.save
            && let Some(r) = job.pending.poll()
            && let Some(job) = self.save.take()
        {
            match r {
                Ok(()) => {
                    model.peripheral.upsert(job.profile.clone());
                    if job.select {
                        self.select(model, Some(job.profile.id.clone()));
                    } else {
                        self.draft.commit(ProfileDraft::from(&job.profile));
                        self.synced_rev = model.peripheral.revision();
                    }
                }
                Err(e) => fail(model, &e, "peripheral.saveFailed", now),
            }
        }
        if let Some((id, pending)) = &mut self.delete
            && let Some(r) = pending.poll()
        {
            let id = std::mem::take(id);
            self.delete = None;
            match r {
                Ok(()) => {
                    model.peripheral.remove(&id);
                    self.confirm_delete = false;
                    let next = model.peripheral.profiles().first().map(|p| p.id.clone());
                    self.select(model, next);
                }
                Err(e) => fail(model, &e, "peripheral.deleteFailed", now),
            }
        }
        if let Some((profile, pending)) = &mut self.start
            && let Some(r) = pending.poll()
        {
            let profile = profile.clone();
            self.start = None;
            match r {
                Ok(state) => {
                    model.peripheral.started(profile, state);
                    self.editor_tab = EditorTab::Live;
                }
                Err(e) => fail(model, &e, "peripheral.startFailed", now),
            }
        }
        match poll_slot(&mut self.stop) {
            Some(Ok(state)) => model.peripheral.apply_state(state),
            Some(Err(e)) => fail(model, &e, "peripheral.stopFailed", now),
            None => {}
        }
        self.live.poll(model, now);
        self.beacon.poll(model, now);
        self.sync_with_store(model);
    }

    /// While there are no unsaved edits the draft follows the store (initial load, external
    /// change); the first profile is selected when nothing is.
    fn sync_with_store(&mut self, model: &Model) {
        let m = &model.peripheral;
        if !m.loaded() || self.draft.dirty() || self.synced_rev == m.revision() {
            return;
        }
        self.synced_rev = m.revision();
        let current = self.selected.as_deref().and_then(|id| m.get(id)).cloned();
        match current {
            Some(p) => self.draft.load(Some(ProfileDraft::from(&p))),
            None => {
                let first = m.profiles().first().map(|p| p.id.clone());
                if first.is_some() || self.selected.is_some() {
                    self.select(model, first);
                }
            }
        }
    }

    fn select(&mut self, model: &Model, id: Option<String>) {
        let p = id.as_deref().and_then(|i| model.peripheral.get(i));
        self.draft.load(p.map(ProfileDraft::from));
        self.selected = id.filter(|_| self.draft.draft().is_some());
        self.synced_rev = model.peripheral.revision();
    }

    fn guarded(&mut self, bridge: &Bridge, model: &mut Model, action: Guarded, now: f64) {
        if self.draft.dirty() {
            self.guard = Some(action);
        } else {
            self.perform(bridge, model, action, now);
        }
    }

    fn perform(&mut self, bridge: &Bridge, model: &mut Model, action: Guarded, now: f64) {
        match action {
            Guarded::Select(id) => self.select(model, Some(id)),
            Guarded::Create => {
                let n = (model.peripheral.profiles().len() + 1).to_string();
                let p = new_profile(&t_with("peripheral.newName", &[("n", &n)]));
                self.store(bridge, model, &p, true, now);
            }
            Guarded::Duplicate => {
                let Some(d) = self.draft.draft() else { return };
                let copy = duplicate_profile(
                    &normalize_profile(d),
                    &t_with("peripheral.copyName", &[("name", &d.name)]),
                );
                self.store(bridge, model, &copy, true, now);
            }
        }
    }

    /// Saves `d` (validated by the caller or a fresh factory profile).
    fn store(
        &mut self,
        bridge: &Bridge,
        model: &mut Model,
        d: &ProfileDraft,
        select: bool,
        now: f64,
    ) {
        if self.save.is_some() {
            return;
        }
        match to_profile(d) {
            Ok(profile) => {
                let p = profile.clone();
                self.save = Some(SaveJob {
                    profile,
                    select,
                    pending: bridge
                        .call(move |c| async move { c.peripheral_profiles_save(p).await }),
                });
            }
            Err(e) => internal_error(model, &e, "peripheral.saveFailed", now),
        }
    }

    fn save_draft(&mut self, bridge: &Bridge, model: &mut Model, now: f64) {
        let Some(d) = self.draft.draft() else { return };
        let n = normalize_profile(d);
        if error_count(&validate_profile(&n)) > 0 {
            return;
        }
        self.store(bridge, model, &n, false, now);
    }

    fn start_server(&mut self, bridge: &Bridge, model: &mut Model, now: f64) {
        if self.start.is_some() {
            return;
        }
        let Some(d) = self.draft.draft() else { return };
        let n = normalize_profile(d);
        if error_count(&validate_profile(&n)) > 0 {
            model.toasts.push(
                ToastKind::Warn,
                t("peripheral.fixErrors").into_owned(),
                None,
                now,
            );
            return;
        }
        match to_profile(&n) {
            Ok(profile) => {
                let p = profile.clone();
                self.start = Some((
                    profile,
                    bridge.call(move |c| async move {
                        c.peripheral_start(p).await?;
                        // The backend also emits `peripheral:state`; read it once so the UI is
                        // right even if the event was missed.
                        c.peripheral_state().await
                    }),
                ));
            }
            Err(e) => internal_error(model, &e, "peripheral.startFailed", now),
        }
    }

    fn stop_server(&mut self, bridge: &Bridge) {
        if self.stop.is_none() {
            self.stop = Some(bridge.call(|c| async move {
                c.peripheral_stop().await?;
                c.peripheral_state().await
            }));
        }
    }

    // ───────────────────────────── drawing ─────────────────────────────

    pub fn show(&mut self, ui: &mut Ui, bridge: &Bridge, model: &mut Model) {
        let p = theme::current(ui.ctx());
        let now = ui.input(|i| i.time);
        let info = model.adapter.info.clone();
        let unsupported = info
            .as_ref()
            .is_some_and(|a| !a.available || !a.peripheral_supported);
        let radio_off = info.as_ref().is_some_and(|a| a.available && !a.radio_on);
        let running = model.peripheral.state.running;
        let running_name = model.peripheral.running_name().unwrap_or_default();
        let beacon_running = model.peripheral.beacon_running;
        let busy = self.start.is_some() || self.stop.is_some();

        let mut stop = false;
        ed::page_header(
            ui,
            |ui| {
                ui.label(
                    RichText::new(t("peripheral.title"))
                        .strong()
                        .color(p.fg_muted),
                );
                if running {
                    ed::badge(
                        ui,
                        &format!(
                            "● {}",
                            t_with("peripheral.runningBadge", &[("name", &running_name)])
                        ),
                        p.ok,
                    );
                }
                if beacon_running {
                    ed::badge(ui, &format!("● {}", t("peripheral.beaconBadge")), p.ok);
                }
            },
            |ui| {
                if running {
                    stop = icons::button(
                        ui,
                        ButtonKind::Default,
                        Some(if busy {
                            Icon::LoaderCircle
                        } else {
                            Icon::Square
                        }),
                        &t("peripheral.stop"),
                        !busy,
                    )
                    .clicked();
                }
            },
        );
        if stop {
            self.stop_server(bridge);
        }
        // What the page is, in one line (N8 of the 0.2.0 review).
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(12, 4))
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(t("peripheral.intro"))
                            .small()
                            .color(p.fg_faint),
                    )
                    .wrap(),
                );
            });
        // NTC-1: a blocking band (no adapter, no peripheral role, radio off) comes first; the
        // folded information band about the platform's limits after it.
        if unsupported {
            notice::unsupported(ui, &p, info.as_ref().is_some_and(|a| !a.available));
        } else if radio_off {
            notice::radio_off(ui, &p);
        }
        notice::limitations(ui, info.as_ref());
        let dot = |on: bool| on.then(|| "●".to_owned());
        let tabs = [
            (
                PageTab::Server,
                t("peripheral.tabServer").into_owned(),
                dot(running),
            ),
            (
                PageTab::Beacon,
                t("peripheral.tabBeacon").into_owned(),
                dot(beacon_running),
            ),
        ];
        if let Some(tab) = ed::tab_bar(ui, "peripheral_page_view", self.page_tab, &tabs) {
            self.page_tab = tab;
        }

        match self.page_tab {
            PageTab::Beacon => self.beacon.show(ui, &p, bridge, model),
            PageTab::Server if !model.peripheral.loaded() => {
                widgets::empty_state_icon(ui, Icon::RadioTower, &t("peripheral.notLoaded"), None);
                ui.vertical_centered(|ui| {
                    if icons::button(
                        ui,
                        ButtonKind::Default,
                        None,
                        &t("common.retry"),
                        self.load.is_none(),
                    )
                    .clicked()
                    {
                        self.load = Some(load_call(bridge));
                    }
                });
            }
            PageTab::Server => self.server(ui, &p, bridge, model, unsupported, now),
        }
        self.dialogs(ui.ctx(), bridge, model, now);
    }

    fn server(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        unsupported: bool,
        now: f64,
    ) {
        egui::Panel::left("peripheral_list")
            .resizable(true)
            .default_size(LIST_DEFAULT_WIDTH)
            .size_range(LIST_MIN_WIDTH..=LIST_MAX_WIDTH)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(p.surface))
            .show(ui, |ui| {
                let r = ui.max_rect();
                ui.painter()
                    .vline(r.right() - 0.5, r.y_range(), Stroke::new(1.0, p.line));
                self.list(ui, p, bridge, model, now);
            });
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(p.bg))
            .show(ui, |ui| {
                self.editor_pane(ui, p, bridge, model, unsupported, now)
            });
    }

    fn list(&mut self, ui: &mut Ui, p: &Palette, bridge: &Bridge, model: &mut Model, now: f64) {
        let mut create = false;
        let mut picked: Option<String> = None;
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(t("peripheral.profiles"))
                            .small()
                            .strong()
                            .color(p.fg_muted),
                    );
                    ed::faint(ui, &model.peripheral.profiles().len().to_string());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        create = icons::button(
                            ui,
                            ButtonKind::Default,
                            Some(Icon::Plus),
                            &t("peripheral.new"),
                            self.save.is_none(),
                        )
                        .clicked();
                    });
                });
            });
        let r = ui.min_rect();
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));

        let state = &model.peripheral.state;
        if model.peripheral.profiles().is_empty() {
            widgets::empty_state_icon(
                ui,
                Icon::RadioTower,
                &t("peripheral.empty"),
                Some(&t("peripheral.emptyHint")),
            );
        } else {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for prof in model.peripheral.profiles() {
                        let selected = self.selected.as_deref() == Some(prof.id.as_str());
                        let (name, dirty) = match (selected, self.draft.draft()) {
                            (true, Some(d)) => (d.name.clone(), self.draft.dirty()),
                            _ => (prof.name.clone(), false),
                        };
                        let live = state.running && state.profile_id.as_deref() == Some(&prof.id);
                        if list_row(ui, p, prof, &name, selected, dirty, live).clicked()
                            && !selected
                        {
                            picked = Some(prof.id.clone());
                        }
                    }
                });
        }
        if create {
            self.guarded(bridge, model, Guarded::Create, now);
        }
        if let Some(id) = picked {
            self.guarded(bridge, model, Guarded::Select(id), now);
        }
    }

    fn editor_pane(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        bridge: &Bridge,
        model: &mut Model,
        unsupported: bool,
        now: f64,
    ) {
        let Some(snapshot) = self.draft.draft().cloned() else {
            widgets::empty_state_icon(
                ui,
                Icon::RadioTower,
                &t("peripheral.selectHint"),
                Some(&t("peripheral.selectHintBody")),
            );
            return;
        };
        let dirty = self.draft.dirty();
        let issues = validate_profile(&normalize_profile(&snapshot));
        let errors = error_count(&issues);
        let state = model.peripheral.state.clone();
        let running = state.running;
        let running_is_selected = running && state.profile_id.as_deref() == Some(&snapshot.id);
        let running_name = model.peripheral.running_name().unwrap_or_default();
        let saving = self.save.is_some();
        let busy = self.start.is_some() || self.stop.is_some();

        // Header bar.
        let mut duplicate = false;
        let mut delete = false;
        let mut revert = false;
        let mut save = false;
        let mut start = false;
        let mut stop = false;
        let name_bad = issues.iter().any(|i| i.path == "name");
        crate::widgets::opaque_frame(ui, p.surface_2, egui::Margin::symmetric(12, 0), |ui| {
            ui.set_height(36.0);
            ui.set_width(ui.available_width());
            ui.horizontal_centered(|ui| {
                if let Some(d) = self.draft.draft_mut() {
                    ed::text_field(
                        ui,
                        &mut d.name,
                        FieldStyle::default()
                            .width(240.0)
                            .invalid(name_bad)
                            .hint(&t("peripheral.name")),
                    );
                }
                // Own row so the badges keep their height in the centred header.
                ui.horizontal(|ui| {
                    if dirty {
                        ed::badge(ui, &t("peripheral.unsaved"), p.warn);
                    }
                    if errors > 0 {
                        ed::badge(
                            ui,
                            &t_with("peripheral.errorCount", &[("count", &errors.to_string())]),
                            p.err,
                        );
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if running {
                        stop = icons::button(
                            ui,
                            ButtonKind::Default,
                            Some(if busy {
                                Icon::LoaderCircle
                            } else {
                                Icon::Square
                            }),
                            &t("peripheral.stop"),
                            !busy,
                        )
                        .clicked();
                    } else {
                        let reason = if unsupported {
                            Some(t("peripheral.unsupportedShort"))
                        } else if errors > 0 {
                            Some(t("peripheral.fixErrors"))
                        } else {
                            None
                        };
                        let resp = icons::button(
                            ui,
                            ButtonKind::Primary,
                            Some(if busy { Icon::LoaderCircle } else { Icon::Play }),
                            &t("peripheral.start"),
                            !unsupported && errors == 0 && !busy,
                        );
                        if let Some(r) = reason {
                            resp.clone().on_hover_text(r.as_ref());
                        }
                        start = resp.clicked();
                    }
                    let save_btn = icons::button(
                        ui,
                        ButtonKind::Default,
                        Some(if saving {
                            Icon::LoaderCircle
                        } else {
                            Icon::Save
                        }),
                        &t("common.save"),
                        dirty && errors == 0 && !saving,
                    );
                    let save_btn = widgets::why_disabled(
                        save_btn,
                        widgets::save_blocked(dirty, errors, saving).as_deref(),
                    );
                    save = save_btn.clicked();
                    let revert_btn = icons::button(
                        ui,
                        ButtonKind::Default,
                        Some(Icon::RotateCcw),
                        &t("peripheral.revert"),
                        dirty,
                    );
                    revert = widgets::why_disabled(
                        revert_btn,
                        widgets::revert_blocked(dirty).as_deref(),
                    )
                    .clicked();
                    // Medium icon button.
                    delete = icons::icon_button_md(ui, Icon::Trash2, &t("common.delete"), false)
                        .clicked();
                    duplicate =
                        icons::icon_button_md(ui, Icon::Copy, &t("peripheral.duplicate"), false)
                            .clicked();
                });
            });
        });
        let r = ui.min_rect();
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));

        if running_is_selected {
            notice::banner(ui, p.info, |ui| {
                ui.label(
                    RichText::new(t("peripheral.editWhileRunning"))
                        .small()
                        .color(p.info),
                );
            });
        } else if running {
            notice::banner(ui, p.info, |ui| {
                ui.label(
                    RichText::new(t_with(
                        "peripheral.otherRunning",
                        &[("name", &running_name)],
                    ))
                    .small()
                    .color(p.info),
                );
            });
        }

        let gatt_badge = (errors > 0).then(|| errors.to_string());
        let tabs = [
            (
                EditorTab::Gatt,
                t("peripheral.tabGatt").into_owned(),
                gatt_badge,
            ),
            (
                EditorTab::Responders,
                t("peripheral.tabResponders").into_owned(),
                Some(snapshot.responders.len().to_string()),
            ),
            (
                EditorTab::Live,
                t("peripheral.tabLive").into_owned(),
                running_is_selected.then(|| "●".to_owned()),
            ),
        ];
        if let Some(tab) = ed::tab_bar(ui, "peripheral_editor_view", self.editor_tab, &tabs) {
            self.editor_tab = tab;
        }

        let mut live_start = false;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("peripheral_editor")
            .show(ui, |ui| match self.editor_tab {
                EditorTab::Gatt => {
                    if let Some(d) = self.draft.draft_mut() {
                        gatt::show(ui, p, d, &issues);
                    }
                }
                EditorTab::Responders => {
                    if let Some(d) = self.draft.draft_mut() {
                        responders::show(ui, p, d, &issues, &mut self.tester);
                    }
                }
                EditorTab::Live => {
                    live_start =
                        self.live
                            .show(ui, p, bridge, model, !unsupported && errors == 0 && !busy);
                }
            });

        if save {
            self.save_draft(bridge, model, now);
        }
        if revert {
            self.confirm_revert = true;
        }
        if delete {
            self.confirm_delete = true;
        }
        if duplicate {
            self.guarded(bridge, model, Guarded::Duplicate, now);
        }
        if start || live_start {
            self.start_server(bridge, model, now);
        }
        if stop {
            self.stop_server(bridge);
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context, bridge: &Bridge, model: &mut Model, now: f64) {
        if self.guard.is_some() {
            match ed::confirm_dialog(
                ctx,
                "peripheral_discard",
                &t("peripheral.discardTitle"),
                &t("peripheral.discardBody"),
                &t("peripheral.discard"),
                true,
            ) {
                Some(Confirmed::Yes) => {
                    if let Some(action) = self.guard.take() {
                        self.perform(bridge, model, action, now);
                    }
                }
                Some(Confirmed::No) => self.guard = None,
                None => {}
            }
        }
        if self.confirm_delete {
            let name = self
                .draft
                .draft()
                .map(|d| d.name.clone())
                .unwrap_or_default();
            match ed::confirm_dialog(
                ctx,
                "peripheral_delete",
                &t("peripheral.deleteTitle"),
                &t_with("peripheral.deleteBody", &[("name", &name)]),
                &t("common.delete"),
                true,
            ) {
                Some(Confirmed::Yes) => {
                    if self.delete.is_none()
                        && let Some(d) = self.draft.draft()
                    {
                        let id = d.id.clone();
                        let call_id = id.clone();
                        self.delete = Some((
                            id,
                            bridge.call(move |c| async move {
                                c.peripheral_profiles_delete(call_id).await
                            }),
                        ));
                    }
                }
                Some(Confirmed::No) => self.confirm_delete = false,
                None => {}
            }
        }
        if self.confirm_revert {
            match ed::confirm_dialog(
                ctx,
                "peripheral_revert",
                &t("peripheral.revertTitle"),
                &t("peripheral.revertBody"),
                &t("peripheral.revert"),
                true,
            ) {
                Some(Confirmed::Yes) => {
                    self.draft.revert();
                    self.confirm_revert = false;
                }
                Some(Confirmed::No) => self.confirm_revert = false,
                None => {}
            }
        }
    }
}

/// One profile of the list: name, service / characteristic counts, dirty and running dots.
fn list_row(
    ui: &mut Ui,
    p: &Palette,
    prof: &PeripheralProfile,
    name: &str,
    selected: bool,
    dirty: bool,
    live: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 0.0, p.accent_soft);
    } else if resp.hovered() {
        painter.rect_filled(rect, 0.0, p.surface_2);
    }
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.line.gamma_multiply(0.6)),
    );
    let mut right = rect.right() - 10.0;
    if live {
        painter.circle_filled(pos2(right - 4.0, rect.top() + 13.0), 4.0, p.ok);
        right -= 14.0;
    }
    if dirty {
        painter.circle_filled(pos2(right - 3.0, rect.top() + 13.0), 3.0, p.warn);
        right -= 12.0;
    }
    let name = if name.is_empty() {
        t("peripheral.unnamed").into_owned()
    } else {
        name.to_owned()
    };
    let g = ed::elided(
        painter,
        &name,
        egui::TextStyle::Body.resolve(ui.style()),
        p.fg,
        (right - rect.left() - 10.0).max(20.0),
    );
    painter.galley(pos2(rect.left() + 10.0, rect.top() + 5.0), g, p.fg);
    let chars: usize = prof.services.iter().map(|s| s.characteristics.len()).sum();
    let sub = t_with(
        "peripheral.profileSummary",
        &[
            ("services", &prof.services.len().to_string()),
            ("chars", &chars.to_string()),
        ],
    );
    let g = ed::elided(
        painter,
        &sub,
        egui::TextStyle::Small.resolve(ui.style()),
        p.fg_muted,
        rect.width() - 20.0,
    );
    painter.galley(pos2(rect.left() + 10.0, rect.top() + 23.0), g, p.fg_muted);
    resp
}

fn fail(model: &mut Model, e: &CoreError, title_key: &str, now: f64) {
    toast::push_error(&mut model.toasts, e, Some(t(title_key).into_owned()), now);
}

/// A failure that is not a core error (conversion of an already validated draft).
fn internal_error(model: &mut Model, detail: &str, title_key: &str, now: f64) {
    tracing::warn!("{title_key}: {detail}");
    model.toasts.push(
        ToastKind::Error,
        t(title_key).into_owned(),
        Some(detail.to_owned()),
        now,
    );
}

#[cfg(test)]
mod fit_tests {
    use super::*;
    use crate::fit_tests::{PAGE_H, PAGE_W, bridge};
    use crate::model::peripheral::edit::{new_profile, to_profile};
    use crate::widgets::test_util::assert_fits;
    use ble_core::types::PeripheralState;

    /// Every part of the Peripheral page in a 760-pixel window: the GATT editor, the automatic
    /// responses, the live view (a server is running), and the beacon page with an empty and a
    /// filled form (the start button was cut off at 1100 with an empty form too). The filled form
    /// has a short value: the text of a field longer than the field is clipped on purpose.
    fn fits(what: &str, page_tab: PageTab, editor: EditorTab, running: bool, beacon_data: &str) {
        fits_at(what, PAGE_W, page_tab, editor, running, beacon_data);
    }

    fn fits_at(
        what: &str,
        width: f32,
        page_tab: PageTab,
        editor: EditorTab,
        running: bool,
        beacon_data: &str,
    ) {
        let data = beacon_data.to_owned();
        assert_fits(what, width, PAGE_H, None, move |ctx| {
            let bridge = bridge(ctx);
            let mut model = Model::default();
            let profile = to_profile(&new_profile("Demo server")).expect("a valid profile");
            let mut state = PeripheralState::stopped();
            if running {
                state.running = true;
                state.advertising_status = "started".into();
                state.profile_id = Some(profile.id.clone());
                model
                    .peripheral
                    .set_loaded(vec![profile.clone()], state.clone());
                model.peripheral.started(profile, state);
            } else {
                model.peripheral.set_loaded(vec![profile], state);
            }
            model.peripheral.beacon_draft.data = data.clone();
            let mut page = PeripheralPage::new(&bridge);
            page.page_tab = page_tab;
            page.editor_tab = editor;
            move |ui: &mut Ui| page.show(ui, &bridge, &mut model)
        });
    }

    #[test]
    fn the_gatt_editor_fits_760() {
        fits(
            "peripheral, GATT",
            PageTab::Server,
            EditorTab::Gatt,
            false,
            "",
        );
    }

    #[test]
    fn the_responders_fit_760() {
        fits(
            "peripheral, responders",
            PageTab::Server,
            EditorTab::Responders,
            false,
            "",
        );
    }

    #[test]
    fn the_live_view_fits_760() {
        fits(
            "peripheral, live",
            PageTab::Server,
            EditorTab::Live,
            true,
            "",
        );
    }

    /// The start button was cut off with an empty form in a 1100-pixel window too.
    #[test]
    fn the_beacon_page_fits_1100() {
        fits_at(
            "beacon, empty, 1100",
            1100.0 - 77.0,
            PageTab::Beacon,
            EditorTab::Gatt,
            false,
            "",
        );
    }

    #[test]
    fn the_beacon_page_fits_760() {
        fits("beacon, empty", PageTab::Beacon, EditorTab::Gatt, false, "");
        fits(
            "beacon, filled",
            PageTab::Beacon,
            EditorTab::Gatt,
            false,
            "0102030405",
        );
    }
}
