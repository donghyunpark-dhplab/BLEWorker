//! Tab pages, one module per tab. A tab without an implementation shows a placeholder page.

pub mod defs;
pub mod gatt;
pub mod log;
pub mod macros;
pub mod peripheral;
pub mod radar;
pub mod scan;
pub mod settings;

use eframe::egui::Ui;

use crate::i18n::{t, t_with};
use crate::model::ui::Tab;
use crate::widgets::{self, icons::Icon};

/// Nav-rail icon of a tab, also the icon of its placeholder page.
pub fn tab_icon(tab: Tab) -> Icon {
    match tab {
        Tab::Scan => Icon::ScanSearch,
        Tab::Radar => Icon::Radar,
        Tab::Gatt => Icon::Cable,
        Tab::Peripheral => Icon::RadioTower,
        Tab::Macros => Icon::Workflow,
        Tab::Defs => Icon::BookOpen,
        Tab::Settings => Icon::Settings,
    }
}

/// Page shown for tabs that are not implemented yet.
#[allow(
    dead_code,
    reason = "every tab has its page since stage 3 (Peripheral); kept for new tabs"
)]
pub fn placeholder(ui: &mut Ui, tab: Tab) {
    let title = t(tab.title_key());
    widgets::section_header(ui, &title, |_| {});
    widgets::empty_state_icon(
        ui,
        tab_icon(tab),
        &t_with("common.placeholderTitle", &[("area", &title)]),
        Some(&t("common.placeholderBody")),
    );
}
