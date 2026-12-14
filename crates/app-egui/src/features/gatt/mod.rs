//! Connections tab: one sub-tab per connection → header (state,
//! MTU, pairing, actions), GATT tree, characteristic detail (Read / Write / subscribe, latest +
//! decoded value, history, descriptors). State lives in `model::conn` (derived from
//! `central:connection` + `log:batch`), so nothing is lost while the tab is hidden.
//!
//! Drawing functions read the model and return [`Action`]s; they are applied after the frame's
//! drawing, so no command or model change happens while the model is borrowed for display.

mod bits;
mod detail;
mod dialogs;
mod tree;

use std::collections::{HashMap, HashSet};

use ble_core::types::{BackendKind, ConnectionInfo, ConnectionState, GattService, SubscribeMode};
use eframe::egui::{self, RichText, Stroke, Ui};

use crate::bridge::{Bridge, Pending};
use crate::i18n::{t, t_with};
use crate::model::Model;
use crate::model::adapter::AdapterModel;
use crate::model::conn::ConnModel;
use crate::model::conn::view::{address_tail, count_chars, normalize_address_input};
use crate::model::toast::ToastKind;
use crate::model::ui::Tab;
use crate::names::GattNameKind;
use crate::theme::{self, Palette};
use crate::widgets::icons::{self, ButtonKind, Icon};
use crate::{toast, widgets};
use worker_ui::tabs::{TAB_MAX_WIDTH, Tab as WorkerTab, tab_strip};
use worker_ui::widgets::StateColor;

use bits::{badge, neutral_badge};

const TREE_DEFAULT_W: f32 = 420.0;
const TREE_MIN_W: f32 = 280.0;
const TREE_MAX_W: f32 = 760.0;

/// The tree's width range on a page `page_w` wide: in a narrow window (where 55 % of the page
/// is less than the default) it is held to 55 % at most, the rest stays for the detail.
fn tree_range(page_w: f32) -> std::ops::RangeInclusive<f32> {
    let narrow_max = page_w * 0.55;
    if narrow_max < TREE_DEFAULT_W {
        TREE_MIN_W.min(narrow_max)..=narrow_max
    } else {
        TREE_MIN_W..=TREE_MAX_W
    }
}

/// Display name of a UUID: user definition > curated alias > SIG table.
pub fn uuid_name(uuid: &str, kind: GattNameKind) -> Option<String> {
    crate::model::defs::uuid_display_name(uuid, Some(kind)).map(|c| c.into_owned())
}

/// The name cell of a UUID that [`uuid_name`] has no name for. A standard (16-bit) UUID gets an
/// empty cell, so only its number shows: the public build has no SIG name table, and those
/// UUIDs are not unknown, only unnamed (N5). Any other UUID reads "Unknown Service" and so on.
pub fn unnamed(uuid: &str, kind: GattNameKind) -> String {
    if crate::names::uuid16(uuid).is_some() {
        return String::new();
    }
    let key = match kind {
        GattNameKind::Service => "gatt.unknownService",
        GattNameKind::Characteristic => "gatt.unknownCharacteristic",
        GattNameKind::Descriptor => "gatt.unknownDescriptor",
    };
    t(key).into_owned()
}

/// Backend of the shown adapter (`None` until the first `adapter_info`).
fn backend(adapter: &AdapterModel) -> Option<BackendKind> {
    adapter.info.as_ref().map(|i| i.backend)
}

/// i18n keys of the platform notes: the title, then the bullets. Only BlueZ has limits worth
/// a note here (docs/ARCHITECTURE.md §12.1); WinRT and the simulator have none.
fn platform_note_keys(
    backend: Option<BackendKind>,
) -> Option<(&'static str, &'static [&'static str])> {
    match backend {
        Some(BackendKind::Bluez) => Some((
            "gatt.limitsLinux.title",
            &[
                "gatt.limitsLinux.cccd",
                "gatt.limitsLinux.indicate",
                "gatt.limitsLinux.rediscover",
                "gatt.limitsLinux.mtu",
                "gatt.limitsLinux.disconnect",
            ],
        )),
        _ => None,
    }
}

/// Platform limitations of this tab as an amber strip: title and bullet points; empty when the
/// backend has none.
fn platform_notes(adapter: &AdapterModel) -> Vec<String> {
    let Some((title, items)) = platform_note_keys(backend(adapter)) else {
        return Vec::new();
    };
    std::iter::once(title)
        .chain(items.iter().copied())
        .map(|k| t(k).into_owned())
        .collect()
}

/// Body of the "Remove pairing?" dialog: BlueZ removes the device object, WinRT the bond.
fn unpair_body_key(adapter: &AdapterModel) -> &'static str {
    if backend(adapter) == Some(BackendKind::Bluez) {
        "gatt.unpairConfirmBodyBluez"
    } else {
        "gatt.unpairConfirmBody"
    }
}

/// A command of this tab (arguments included).
#[derive(Debug, Clone, PartialEq)]
enum Req {
    Connect,
    Disconnect,
    /// `toast`: confirm the result (header menu; the empty-state button does not).
    Discover {
        cached: bool,
        toast: bool,
    },
    Pair {
        pin: Option<String>,
    },
    Unpair,
    Read {
        handle: u16,
    },
    Write {
        handle: u16,
        value: String,
        with_response: bool,
    },
    Subscribe {
        handle: u16,
        mode: SubscribeMode,
    },
    DescRead {
        char_handle: u16,
        desc: u16,
    },
    DescWrite {
        char_handle: u16,
        desc: u16,
        value: String,
    },
}

enum Out {
    Unit,
    Info(ConnectionInfo),
    Services(Vec<GattService>),
}

struct Op {
    address: String,
    req: Req,
    /// `ConnModel::event_seq` when the command was issued.
    seq: u64,
    pending: Pending<Out>,
}

/// What the drawing code asks for.
enum Action {
    Select(String),
    SelectHandle(String, u16),
    Run(String, Req),
    Copy(String),
    Goto(Tab),
    OpenPair(String, String),
    ConfirmUnpair(String, String),
}

/// Write editor state per (address, handle); survives switching characteristics.
#[derive(Debug, Clone)]
struct Draft {
    format: crate::model::conn::value_input::ValueFormat,
    text: String,
    with_response: bool,
}

pub struct GattPage {
    /// Fake backend: show the mock PIN hint in the pairing dialog.
    sim: bool,
    ops: Vec<Op>,
    connect_text: String,
    drafts: HashMap<(String, u16), Draft>,
    /// Open descriptor editors: (address, descriptor handle) → text.
    desc_edit: HashMap<(String, u16), String>,
    /// Collapsed services: (address, service handle).
    collapsed: HashSet<(String, u16)>,
    history_open: bool,
    pair: Option<dialogs::PairDialog>,
    unpair: Option<(String, String)>,
    /// Last seen (shared scanner/radar selection, is it connected) — follow it when it changes.
    followed: (Option<String>, bool),
}

impl GattPage {
    pub fn new(sim: bool) -> GattPage {
        GattPage {
            sim,
            ops: Vec::new(),
            connect_text: String::new(),
            drafts: HashMap::new(),
            desc_edit: HashMap::new(),
            collapsed: HashSet::new(),
            history_open: false,
            pair: None,
            unpair: None,
            followed: (None, false),
        }
    }

    fn busy(&self, address: &str, f: impl Fn(&Req) -> bool) -> bool {
        self.ops.iter().any(|o| o.address == address && f(&o.req))
    }

    fn start(&mut self, bridge: &Bridge, model: &Model, address: String, req: Req) {
        if self
            .ops
            .iter()
            .any(|o| o.address == address && o.req == req)
        {
            return; // same command already running
        }
        let seq = model.conn.event_seq(&address);
        let a = address.clone();
        let pending =
            match req.clone() {
                Req::Connect => bridge
                    .call(move |c| async move { c.central_connect(a, None).await.map(Out::Info) }),
                Req::Disconnect => bridge
                    .call(move |c| async move { c.central_disconnect(a).await.map(|_| Out::Unit) }),
                Req::Discover { cached, .. } => bridge.call(move |c| async move {
                    c.central_discover(a, cached).await.map(Out::Services)
                }),
                Req::Pair { pin } => bridge
                    .call(move |c| async move { c.central_pair(a, pin).await.map(|_| Out::Unit) }),
                Req::Unpair => bridge
                    .call(move |c| async move { c.central_unpair(a).await.map(|_| Out::Unit) }),
                Req::Read { handle } => bridge.call(move |c| async move {
                    c.central_read(a, handle).await.map(|_| Out::Unit)
                }),
                Req::Write {
                    handle,
                    value,
                    with_response,
                } => bridge.call(move |c| async move {
                    c.central_write(a, handle, value, with_response)
                        .await
                        .map(|_| Out::Unit)
                }),
                Req::Subscribe { handle, mode } => bridge.call(move |c| async move {
                    c.central_subscribe(a, handle, mode)
                        .await
                        .map(|_| Out::Unit)
                }),
                Req::DescRead { char_handle, desc } => bridge.call(move |c| async move {
                    c.central_read_descriptor(a, char_handle, desc)
                        .await
                        .map(|_| Out::Unit)
                }),
                Req::DescWrite {
                    char_handle,
                    desc,
                    value,
                } => bridge.call(move |c| async move {
                    c.central_write_descriptor(a, char_handle, desc, value)
                        .await
                        .map(|_| Out::Unit)
                }),
            };
        self.ops.push(Op {
            address,
            req,
            seq,
            pending,
        });
    }

    /// Collects finished commands. Called every frame, whichever tab is visible.
    pub fn poll(&mut self, model: &mut Model, now: f64) {
        let mut i = 0;
        while i < self.ops.len() {
            let Some(result) = self.ops[i].pending.poll() else {
                i += 1;
                continue;
            };
            let op = self.ops.swap_remove(i);
            match result {
                Ok(out) => self.succeeded(model, op, out, now),
                Err(e) => {
                    let key = match op.req {
                        Req::Connect => "gatt.connectFailed",
                        Req::Disconnect => "gatt.disconnectFailed",
                        Req::Discover { .. } => "gatt.discoverFailed",
                        Req::Pair { .. } => "gatt.pairFailed",
                        Req::Unpair => "gatt.unpairFailed",
                        Req::Read { .. } => "gatt.readFailed",
                        Req::Write { .. } => "gatt.writeFailed",
                        Req::Subscribe { .. } => "gatt.subscribeFailed",
                        Req::DescRead { .. } => "gatt.descReadFailed",
                        Req::DescWrite { .. } => "gatt.descWriteFailed",
                    };
                    if matches!(op.req, Req::Connect) {
                        toast::push_error_with_advice(
                            &mut model.toasts,
                            &e,
                            t(key).into_owned(),
                            &t("gatt.connectingHint"),
                            now,
                        );
                    } else {
                        toast::push_error(&mut model.toasts, &e, Some(t(key).into_owned()), now);
                    }
                }
            }
        }
    }

    fn succeeded(&mut self, model: &mut Model, op: Op, out: Out, now: f64) {
        let conn = &mut model.conn;
        match (op.req, out) {
            (Req::Connect, Out::Info(info)) => {
                if self.connect_text.trim().is_empty()
                    || normalize_address_input(&self.connect_text).as_deref()
                        == Some(op.address.as_str())
                {
                    self.connect_text.clear();
                }
                conn.apply_connect_result(op.seq, info);
            }
            (Req::Discover { toast, .. }, Out::Services(services)) => {
                if toast {
                    let detail = discovered_text(&services);
                    model.toasts.push(ToastKind::Success, detail, None, now);
                }
                conn.apply_discover_result(&op.address, op.seq, services);
            }
            (Req::Subscribe { handle, mode }, _) => {
                conn.apply_subscribe_result(&op.address, op.seq, handle, mode);
            }
            (Req::Pair { .. }, _) => {
                let name = conn
                    .get(&op.address)
                    .and_then(|c| c.name.clone())
                    .unwrap_or_else(|| op.address.clone());
                model.toasts.push(
                    ToastKind::Success,
                    t("gatt.pairedToast").into_owned(),
                    Some(name),
                    now,
                );
                if self.pair.as_ref().is_some_and(|d| d.address == op.address) {
                    self.pair = None;
                }
            }
            (Req::Unpair, _) => {
                model.toasts.push(
                    ToastKind::Success,
                    t("gatt.unpairedToast").into_owned(),
                    None,
                    now,
                );
            }
            (Req::DescWrite { desc, .. }, _) => {
                self.desc_edit.remove(&(op.address, desc));
            }
            _ => {}
        }
    }

    fn apply(&mut self, ui: &Ui, bridge: &Bridge, model: &mut Model, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Select(addr) => model.conn.select(Some(&addr)),
                Action::SelectHandle(addr, h) => model.conn.select_handle(&addr, Some(h)),
                Action::Run(addr, req) => self.start(bridge, model, addr, req),
                Action::Copy(text) => crate::features::scan::copy_text(ui, model, text),
                Action::Goto(tab) => model.ui.goto_tab = Some(tab),
                Action::OpenPair(address, name) => {
                    self.pair = Some(dialogs::PairDialog::new(address, name));
                }
                Action::ConfirmUnpair(address, name) => self.unpair = Some((address, name)),
            }
        }
    }

    /// Follows the scanner/radar selection (`uiStore.selectedAddress`) when that device is
    /// connected — e.g. "Connect" on an already connected device opens its sub-tab here.
    fn follow_shared_selection(&mut self, model: &mut Model) {
        let shared = model.ui.selected_address.clone();
        let connected = shared
            .as_deref()
            .is_some_and(|a| model.conn.get(a).is_some());
        let now = (shared, connected);
        if now != self.followed {
            if let (Some(a), true) = (&now.0, now.1) {
                model.conn.select(Some(a));
            }
            self.followed = now;
        }
    }

    pub fn show(&mut self, ui: &mut Ui, bridge: &Bridge, model: &mut Model) {
        let p = theme::current(ui.ctx());
        self.follow_shared_selection(model);
        let mut actions = Vec::new();

        widgets::section_header(ui, &t("gatt.title"), |ui| {
            self.connect_by_address(ui, model, &mut actions);
        });
        let notes = platform_notes(&model.adapter);
        if let Some((title, items)) = notes.split_first() {
            egui::Frame::NONE
                .fill(p.warn.gamma_multiply(0.1))
                .inner_margin(egui::Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(title).strong().color(p.warn));
                    for item in items {
                        ui.add(
                            egui::Label::new(RichText::new(format!("•  {item}")).color(p.fg_muted))
                                .wrap(),
                        );
                    }
                });
        }

        let current = model.conn.selected().map(|c| c.address.clone());
        match current {
            None => {
                if widgets::empty_state_action(
                    ui,
                    Icon::Cable,
                    &t("gatt.emptyTitle"),
                    Some(&t("gatt.emptyHint")),
                    Some((
                        ButtonKind::Default,
                        Some(Icon::ScanSearch),
                        &t("gatt.openScanner"),
                    )),
                ) {
                    actions.push(Action::Goto(Tab::Scan));
                }
            }
            Some(address) => {
                self.sub_tabs(ui, &p, &model.conn, &address, &mut actions);
                if let Some(info) = model.conn.get(&address) {
                    self.connection_view(ui, &p, model, info, &mut actions);
                }
            }
        }

        self.apply(ui, bridge, model, actions);
        self.dialogs(ui.ctx(), &p, bridge, model);
    }

    /// Address field + Connect (`ConnectByAddress`). The header lays out right to left.
    fn connect_by_address(&mut self, ui: &mut Ui, model: &Model, actions: &mut Vec<Action>) {
        let address = normalize_address_input(&self.connect_text);
        let invalid = !self.connect_text.trim().is_empty() && address.is_none();
        let busy = address
            .as_deref()
            .is_some_and(|a| self.busy(a, |r| *r == Req::Connect));
        let label = if busy {
            t("gatt.state.connecting")
        } else {
            t("gatt.connect")
        };
        // Connect is the page's main action only while nothing is connected (CK-4, decision
        // 4-8); with a connection open the window's primary button belongs to that connection
        // (BTN-2), so Connect is a secondary button then.
        let kind = if model.conn.selected().is_none() {
            ButtonKind::Primary
        } else {
            ButtonKind::Default
        };
        let go = icons::button(
            ui,
            kind,
            Some(if busy { Icon::LoaderCircle } else { Icon::Plug }),
            &label,
            address.is_some() && !busy,
        );
        // BTN-4. While connecting the label itself says so.
        let reason = address.is_none().then(|| t("gatt.blocked_enterAddress"));
        let go = widgets::why_disabled(go, reason.as_deref()).clicked();
        let edit = egui::TextEdit::singleline(&mut self.connect_text)
            .font(egui::TextStyle::Monospace)
            .hint_text("AA:BB:CC:DD:EE:FF")
            .desired_width(150.0);
        let resp = ui
            .add(worker_ui::widgets::text_edit(ui, edit, invalid))
            .on_hover_text(if invalid {
                t("gatt.invalidAddress")
            } else {
                t("gatt.connectAddress")
            });
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if let Some(a) = address
            && (go || enter)
            && !busy
        {
            if model.conn.is_connected(&a) {
                actions.push(Action::Select(a));
                self.connect_text.clear();
            } else {
                actions.push(Action::Run(a, Req::Connect));
            }
        }
    }

    /// One tab per connection (`worker_ui::tabs::tab_strip`, TAB-1..3): state dot, "name · EE:FF"
    /// (or the address) cut with "…" at the strip's maximum width, close (= disconnect). The
    /// chosen tab is filled, and the strip scrolls by whole tabs.
    fn sub_tabs(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        conn: &ConnModel,
        current: &str,
        actions: &mut Vec<Action>,
    ) {
        let infos: Vec<&ConnectionInfo> = conn.connections().collect();
        let names: Vec<String> = infos.iter().map(|c| tab_name(c)).collect();
        let states: Vec<std::borrow::Cow<'static, str>> =
            infos.iter().map(|c| t(state_key(c.state))).collect();
        let tabs: Vec<WorkerTab<'_>> = infos
            .iter()
            .zip(names.iter().zip(&states))
            .map(|(c, (name, state))| {
                WorkerTab::new(name).state(state_of(c.state), Some(state.as_ref()))
            })
            .collect();
        let active = infos.iter().position(|c| c.address == current);
        let frame = egui::Frame::NONE
            .fill(p.surface)
            .inner_margin(egui::Margin::symmetric(4, 2))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                tab_strip(
                    ui,
                    "gatt_tabs",
                    &tabs,
                    active,
                    TAB_MAX_WIDTH,
                    &t("gatt.tabClose_tip"),
                )
            });
        let strip = frame.inner;
        if let Some(c) = strip.selected.and_then(|i| infos.get(i)) {
            actions.push(Action::Select(c.address.clone()));
        }
        if let Some(c) = strip.closed.and_then(|i| infos.get(i)) {
            actions.push(Action::Run(c.address.clone(), Req::Disconnect));
        }
        let r = frame.response.rect;
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
    }

    fn connection_view(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        model: &Model,
        info: &ConnectionInfo,
        actions: &mut Vec<Action>,
    ) {
        self.header(ui, p, info, actions);
        let address = &info.address;
        match (&info.state, info.services.as_deref()) {
            (ConnectionState::Connecting, _) => {
                widgets::empty_state_icon(
                    ui,
                    Icon::LoaderCircle,
                    &t_with("gatt.connectingTitle", &[("address", address)]),
                    Some(&t("gatt.connectingHint")),
                );
            }
            (_, None) => {
                let busy = self.busy(address, |r| matches!(r, Req::Discover { .. }));
                let label = if busy {
                    t("common.loading")
                } else {
                    t("gatt.discoverNow")
                };
                // `Button loading`: the spinner takes the icon's place.
                let icon = if busy {
                    Icon::LoaderCircle
                } else {
                    Icon::RefreshCw
                };
                if widgets::empty_state_action(
                    ui,
                    Icon::ListTree,
                    &t("gatt.notDiscoveredTitle"),
                    None,
                    Some((ButtonKind::Primary, Some(icon), &label)),
                ) && !busy
                {
                    actions.push(Action::Run(
                        address.clone(),
                        Req::Discover {
                            cached: false,
                            toast: false,
                        },
                    ));
                }
            }
            (_, Some([])) => {
                widgets::empty_state_icon(ui, Icon::Link2Off, &t("gatt.noServices"), None);
            }
            (_, Some(services)) => {
                let selected = model.conn.selected_handle(address);
                egui::Panel::left("gatt_tree")
                    .resizable(true)
                    // In a narrow window the tree is at most 55 % of the page, so the detail beside
                    // it keeps a width its controls fit (a wide window is not limited by this).
                    .default_size(TREE_DEFAULT_W.min(ui.available_width() * 0.55))
                    .size_range(tree_range(ui.available_width()))
                    .show_separator_line(false)
                    .frame(egui::Frame::NONE.fill(p.surface))
                    .show(ui, |ui| {
                        let r = ui.max_rect();
                        ui.painter()
                            .vline(r.right() - 0.5, r.y_range(), Stroke::new(1.0, p.line));
                        tree::show(
                            ui,
                            p,
                            &model.conn,
                            address,
                            services,
                            selected,
                            &mut self.collapsed,
                            actions,
                        );
                    });
                egui::CentralPanel::no_frame()
                    .frame(egui::Frame::NONE.fill(p.bg))
                    .show(ui, |ui| {
                        let found = selected
                            .and_then(|h| crate::model::conn::view::find_char(Some(services), h));
                        match found {
                            Some((service, chr)) => {
                                detail::show(ui, p, self, model, info, service, chr, actions)
                            }
                            None => {
                                widgets::empty_state_icon(
                                    ui,
                                    Icon::MousePointerClick,
                                    &t("gatt.selectCharTitle"),
                                    Some(&t("gatt.selectCharHint")),
                                );
                            }
                        }
                    });
            }
        }
    }

    /// Name, state, address (+ copy), MTU / paired / counts badges, re-discover menu,
    /// pair / unpair, disconnect.
    fn header(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        info: &ConnectionInfo,
        actions: &mut Vec<Action>,
    ) {
        let address = &info.address;
        let connected = info.state == ConnectionState::Connected;
        let frame = egui::Frame::NONE
            .fill(p.surface)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // A toolbar, so the buttons go to their own row in a narrow window instead of
                // running over the chips (SPC-1, 760 px).
                worker_ui::toolbar::toolbar(
                    ui,
                    ("gatt_conn_head", address),
                    &[false, false],
                    &[false],
                    |ui, block, group| match (block, group) {
                        (worker_ui::toolbar::Block::Left, 0) => {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.horizontal(|ui| {
                                    let name = info
                                        .name
                                        .clone()
                                        .unwrap_or_else(|| t("gatt.unnamed").into_owned());
                                    ui.label(RichText::new(name).heading().strong().color(p.fg));
                                    let color = if connected { p.ok } else { p.warn };
                                    badge(ui, &t(state_key(info.state)), color);
                                });
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(address).monospace().color(p.fg_muted),
                                        )
                                        .selectable(true),
                                    );
                                    if icons::icon_button(
                                        ui,
                                        Icon::Copy,
                                        &t("gatt.copyAddress"),
                                        false,
                                    )
                                    .clicked()
                                    {
                                        actions.push(Action::Copy(address.clone()));
                                    }
                                });
                            });
                        }
                        (worker_ui::toolbar::Block::Left, _) => {
                            let mtu = match info.mtu {
                                Some(m) => t_with("gatt.mtu", &[("mtu", &m.to_string())]),
                                None => t("gatt.mtuUnknown").into_owned(),
                            };
                            neutral_badge(ui, p, &mtu).on_hover_text(t("gatt.mtuHint"));
                            if info.paired {
                                badge(ui, &t("gatt.paired"), p.ok)
                                    .on_hover_text(t("gatt.pairedHint"));
                            } else {
                                neutral_badge(ui, p, &t("gatt.notPaired"))
                                    .on_hover_text(t("gatt.notPairedHint"));
                            }
                            if let Some(s) = info.services.as_deref() {
                                let text = t_with(
                                    "gatt.servicesCount",
                                    &[
                                        ("services", &s.len().to_string()),
                                        ("chars", &count_chars(Some(s)).to_string()),
                                    ],
                                );
                                neutral_badge(ui, p, &text);
                            }
                        }
                        // Left to right, as a toolbar group must be: a right-to-left layout takes
                        // all the room the group is given and is then measured that wide.
                        (worker_ui::toolbar::Block::Right, _) => {
                            self.header_actions(ui, p, info, actions);
                        }
                    },
                );
            });
        let r = frame.response.rect;
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, p.line));
    }

    /// Left to right: Re-discover, Pair/Unpair, Disconnect (Disconnect at the right end).
    fn header_actions(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        info: &ConnectionInfo,
        actions: &mut Vec<Action>,
    ) {
        let address = &info.address;
        let connected = info.state == ConnectionState::Connected;
        let discovering = self.busy(address, |r| matches!(r, Req::Discover { .. }));
        let label = if discovering {
            t("common.loading")
        } else {
            t("gatt.rediscover")
        };
        // Menu button with a refresh icon, spinning while loading.
        let icon = if discovering {
            Icon::LoaderCircle
        } else {
            Icon::RefreshCw
        };
        let menu = icons::button(
            ui,
            ButtonKind::Default,
            Some(icon),
            &label,
            connected && !discovering,
        );
        egui::Popup::menu(&menu)
            .align(egui::RectAlign::BOTTOM_END)
            .show(|ui| {
                ui.set_min_width(260.0);
                for (cached, label, hint) in [
                    (
                        false,
                        "gatt.rediscoverUncached",
                        "gatt.rediscoverUncachedHint",
                    ),
                    (true, "gatt.rediscoverCached", "gatt.rediscoverCachedHint"),
                ] {
                    let resp = ui.add(
                        egui::Button::new(menu_item_job(ui.style(), p, &t(label), &t(hint)))
                            .frame(false)
                            .wrap(),
                    );
                    if resp.clicked() {
                        actions.push(Action::Run(
                            address.clone(),
                            Req::Discover {
                                cached,
                                toast: true,
                            },
                        ));
                    }
                }
            });
        let name = info.name.clone().unwrap_or_else(|| address.clone());
        if info.paired {
            let busy = self.busy(address, |r| *r == Req::Unpair);
            let icon = if busy {
                Icon::LoaderCircle
            } else {
                Icon::ShieldOff
            };
            let unpair = icons::button(
                ui,
                ButtonKind::Default,
                Some(icon),
                &t("gatt.unpair"),
                connected && !busy,
            );
            let reason = (!connected).then(|| t("gatt.blocked_notConnected"));
            if widgets::why_disabled(unpair, reason.as_deref()).clicked() {
                actions.push(Action::ConfirmUnpair(address.clone(), name));
            }
        } else if icons::button(
            ui,
            ButtonKind::Default,
            Some(Icon::ShieldCheck),
            &t("gatt.pair"),
            connected,
        )
        .clicked()
        {
            actions.push(Action::OpenPair(address.clone(), name));
        }
        let disconnecting = self.busy(address, |r| *r == Req::Disconnect);
        let label = if info.state == ConnectionState::Connecting {
            t("common.cancel")
        } else {
            t("gatt.disconnect")
        };
        let icon = if disconnecting {
            Icon::LoaderCircle
        } else {
            Icon::Unplug
        };
        if icons::button(ui, ButtonKind::Default, Some(icon), &label, !disconnecting).clicked() {
            actions.push(Action::Run(address.clone(), Req::Disconnect));
        }
    }

    /// Whether the pairing dialog or the unpair confirmation is open (the window behind a card is
    /// disabled, SRF-2).
    pub fn card_open(&self) -> bool {
        self.pair.is_some() || self.unpair.is_some()
    }

    fn dialogs(&mut self, ctx: &egui::Context, p: &Palette, bridge: &Bridge, model: &mut Model) {
        let mut close = false;
        let mut submit = None;
        if let Some(d) = &mut self.pair {
            // The connection went away: nothing left to pair.
            if model.conn.get(&d.address).is_none() {
                close = true;
            } else {
                let busy = self
                    .ops
                    .iter()
                    .any(|o| o.address == d.address && matches!(o.req, Req::Pair { .. }));
                match dialogs::pair(ctx, p, d, busy, self.sim) {
                    dialogs::DialogResult::Submit if !busy => {
                        let pin = Some(d.pin.trim().to_owned()).filter(|s| !s.is_empty());
                        submit = Some((d.address.clone(), pin));
                    }
                    dialogs::DialogResult::Cancel => close = true,
                    _ => {}
                }
            }
        }
        if close {
            self.pair = None;
        }
        if let Some((address, pin)) = submit {
            self.start(bridge, model, address, Req::Pair { pin });
        }
        if let Some((address, name)) = self.unpair.clone() {
            match dialogs::confirm_unpair(ctx, p, &name, unpair_body_key(&model.adapter)) {
                dialogs::DialogResult::Submit => {
                    self.unpair = None;
                    self.start(bridge, model, address, Req::Unpair);
                }
                dialogs::DialogResult::Cancel => self.unpair = None,
                dialogs::DialogResult::None => {}
            }
        }
    }
}

/// Menu entry: label, hint below in faint text.
fn menu_item_job(
    style: &egui::Style,
    p: &Palette,
    label: &str,
    hint: &str,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        label,
        0.0,
        egui::TextFormat::simple(egui::TextStyle::Body.resolve(style), p.fg),
    );
    job.append(
        &format!("\n{hint}"),
        0.0,
        egui::TextFormat::simple(egui::TextStyle::Small.resolve(style), p.fg_faint),
    );
    job
}

fn discovered_text(services: &[GattService]) -> String {
    t_with(
        "gatt.discovered",
        &[
            ("services", &services.len().to_string()),
            ("chars", &count_chars(Some(services)).to_string()),
        ],
    )
}

fn state_key(s: ConnectionState) -> &'static str {
    match s {
        ConnectionState::Connecting => "gatt.state.connecting",
        ConnectionState::Connected => "gatt.state.connected",
        ConnectionState::Disconnected => "gatt.state.disconnected",
    }
}

/// "name · EE:FF", or the address when the device has no name.
fn tab_name(c: &ConnectionInfo) -> String {
    match &c.name {
        Some(n) => format!("{n} · {}", address_tail(&c.address)),
        None => c.address.clone(),
    }
}

/// The tab's state dot: connected green, connecting yellow, disconnected gray.
fn state_of(s: ConnectionState) -> StateColor {
    match s {
        ConnectionState::Connected => StateColor::Green,
        ConnectionState::Connecting => StateColor::Yellow,
        ConnectionState::Disconnected => StateColor::Gray,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::AdapterInfo;
    use worker_ui::test_support::run_frame;

    fn ctx() -> egui::Context {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        crate::theme::apply(&ctx, crate::model::ui::ThemePreference::Light);
        ctx
    }

    /// N5: a standard UUID without a name leaves the name cell empty (the public build has no SIG
    /// table); a vendor UUID without a name still says it is unknown.
    #[test]
    fn an_unnamed_standard_uuid_leaves_the_name_empty() {
        let standard = "00002a24-0000-1000-8000-00805f9b34fb";
        assert_eq!(unnamed(standard, GattNameKind::Characteristic), "");
        assert_eq!(unnamed(standard, GattNameKind::Service), "");
        let vendor = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
        assert_eq!(
            unnamed(vendor, GattNameKind::Service),
            t("gatt.unknownService")
        );
        assert!(!unnamed(vendor, GattNameKind::Descriptor).is_empty());
    }

    /// TAB-1: a connected tab has the green dot, a connecting one the yellow, a closed one gray.
    #[test]
    fn tab_dots_follow_the_state() {
        assert_eq!(state_of(ConnectionState::Connected), StateColor::Green);
        assert_eq!(state_of(ConnectionState::Connecting), StateColor::Yellow);
        assert_eq!(state_of(ConnectionState::Disconnected), StateColor::Gray);
    }

    /// TAB-2: a long device name is cut at the strip's maximum width; a short one is narrower.
    #[test]
    fn tabs_stop_at_the_maximum_width() {
        let ctx = ctx();
        let long =
            "A very long device name that goes on and on and on and on and on and on".repeat(3);
        let mut tabs = Vec::new();
        run_frame(&ctx, |ui| {
            let list = [WorkerTab::new(&long), WorkerTab::new("Tag")];
            tabs = tab_strip(ui, "t", &list, Some(0), TAB_MAX_WIDTH, "Close").tabs;
        });
        assert!(tabs[0].width() <= TAB_MAX_WIDTH + 0.5, "{tabs:?}");
        assert!(tabs[1].width() < tabs[0].width());
    }

    /// SPC-1: the connection header's buttons end at the window's right edge, Disconnect last, at 1100
    /// and at 760 px, after the connection goes from Connecting to Connected (a right-to-left
    /// group was measured as wide as the room it was given, and kept that width).
    #[test]
    fn the_header_keeps_disconnect_in_the_window() {
        use crate::bridge::{Backend, Bridge};
        let words: Vec<String> = crate::i18n::Locale::ALL
            .iter()
            .map(|l| crate::i18n::t_in(*l, "gatt.disconnect").into_owned())
            .collect();
        for width in [1100.0, 760.0] {
            let ctx = ctx();
            let dir = std::env::temp_dir()
                .join(format!("app-egui-gatt-head-{width}-{}", std::process::id()));
            let bridge = Bridge::start(dir, ctx.clone(), Backend::Null).expect("bridge");
            let mut model = Model::default();
            let mut page = GattPage::new(true);
            let mut info = ConnectionInfo {
                address: "00:00:5E:00:53:01".to_owned(),
                name: Some("NUS Dev Board".to_owned()),
                state: ConnectionState::Connecting,
                mtu: None,
                paired: false,
                services: None,
            };
            let mut right = None;
            for frame in 0..8 {
                if frame == 0 || frame == 3 {
                    if frame == 3 {
                        info.state = ConnectionState::Connected;
                        info.mtu = Some(247);
                        info.services = Some(Vec::new());
                    }
                    model.conn.apply(info.clone());
                    model.conn.select(Some(&info.address));
                }
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 720.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        page.show(ui, &bridge, &mut model);
                    });
                });
                out.textures_delta.clear();
                right = None;
                crate::widgets::test_util::for_each_text(&out, &mut |t| {
                    if words.iter().any(|w| t.galley.text().ends_with(w.as_str())) {
                        right = Some(t.pos.x + t.galley.size().x);
                    }
                });
            }
            let right = right.expect("Disconnect is drawn");
            // In the window, and at its right end: the right block ends at the right edge.
            assert!(
                right <= width && right > width - 60.0,
                "Disconnect ends at {right} in {width}"
            );
        }
    }

    #[test]
    fn a_tab_is_named_by_the_device_name_and_the_end_of_its_address() {
        let mut c = ConnectionInfo {
            address: "AA:BB:CC:DD:EE:FF".to_owned(),
            name: None,
            state: ConnectionState::Connected,
            mtu: None,
            paired: false,
            services: None,
        };
        assert_eq!(tab_name(&c), "AA:BB:CC:DD:EE:FF");
        c.name = Some("Tag".to_owned());
        assert_eq!(tab_name(&c), format!("Tag · {}", address_tail(&c.address)));
    }

    fn adapter(backend: BackendKind) -> AdapterModel {
        let mut m = AdapterModel::default();
        m.set_info(AdapterInfo {
            available: true,
            radio_on: true,
            backend,
            ..AdapterInfo::unavailable()
        });
        m
    }

    #[test]
    fn linux_notes_only_for_bluez() {
        assert!(platform_notes(&AdapterModel::default()).is_empty());
        for b in [BackendKind::Winrt, BackendKind::Sim, BackendKind::None] {
            assert!(platform_notes(&adapter(b)).is_empty(), "{b:?}");
        }
        // Title + five limits.
        assert_eq!(platform_notes(&adapter(BackendKind::Bluez)).len(), 6);
    }

    #[test]
    fn note_and_unpair_keys_exist_in_both_languages() {
        let (title, items) = platform_note_keys(Some(BackendKind::Bluez)).expect("bluez notes");
        let unpair = [
            unpair_body_key(&adapter(BackendKind::Bluez)),
            unpair_body_key(&adapter(BackendKind::Winrt)),
        ];
        assert_eq!(unpair[0], "gatt.unpairConfirmBodyBluez");
        assert_eq!(unpair[1], "gatt.unpairConfirmBody");
        for key in std::iter::once(title)
            .chain(items.iter().copied())
            .chain(unpair)
        {
            for l in crate::i18n::Locale::ALL {
                assert_ne!(crate::i18n::t_in(l, key), key, "{key} missing in {l:?}");
            }
        }
    }
}
