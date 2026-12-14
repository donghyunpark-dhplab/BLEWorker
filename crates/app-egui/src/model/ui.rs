//! Shell UI state.

use serde::{Deserialize, Serialize};

/// Navigation tabs, in nav-rail order (main entries, then settings at the bottom).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tab {
    #[default]
    Scan,
    Radar,
    Gatt,
    Peripheral,
    Macros,
    Defs,
    Settings,
}

impl Tab {
    /// Upper group of the nav rail.
    pub const MAIN: [Tab; 6] = [
        Tab::Scan,
        Tab::Radar,
        Tab::Gatt,
        Tab::Peripheral,
        Tab::Macros,
        Tab::Defs,
    ];
    pub const ALL: [Tab; 7] = [
        Tab::Scan,
        Tab::Radar,
        Tab::Gatt,
        Tab::Peripheral,
        Tab::Macros,
        Tab::Defs,
        Tab::Settings,
    ];

    /// Id as stored in settings (`TAB_IDS`).
    pub fn id(self) -> &'static str {
        match self {
            Tab::Scan => "scan",
            Tab::Radar => "radar",
            Tab::Gatt => "gatt",
            Tab::Peripheral => "peripheral",
            Tab::Macros => "macros",
            Tab::Defs => "defs",
            Tab::Settings => "settings",
        }
    }

    pub fn parse(s: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.id() == s)
    }

    /// Nav label key (`nav.*`).
    pub fn label_key(self) -> &'static str {
        match self {
            Tab::Scan => "nav.scan",
            Tab::Radar => "nav.radar",
            Tab::Gatt => "nav.gatt",
            Tab::Peripheral => "nav.peripheral",
            Tab::Macros => "nav.macros",
            Tab::Defs => "nav.defs",
            Tab::Settings => "nav.settings",
        }
    }

    /// Page title key (`<area>.title`).
    pub fn title_key(self) -> &'static str {
        match self {
            Tab::Scan => "scan.title",
            Tab::Radar => "radar.title",
            Tab::Gatt => "gatt.title",
            Tab::Peripheral => "peripheral.title",
            Tab::Macros => "macros.title",
            Tab::Defs => "defs.title",
            Tab::Settings => "settings.title",
        }
    }
}

/// What the user picked in Settings; `System` follows the OS (live).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

impl ThemePreference {
    pub const ALL: [ThemePreference; 3] = [
        ThemePreference::System,
        ThemePreference::Dark,
        ThemePreference::Light,
    ];

    pub fn id(self) -> &'static str {
        match self {
            ThemePreference::System => "system",
            ThemePreference::Dark => "dark",
            ThemePreference::Light => "light",
        }
    }

    pub fn parse(s: &str) -> Option<ThemePreference> {
        ThemePreference::ALL.into_iter().find(|t| t.id() == s)
    }

    pub fn label_key(self) -> &'static str {
        match self {
            ThemePreference::System => "settings.themeSystem",
            ThemePreference::Dark => "settings.themeDark",
            ThemePreference::Light => "settings.themeLight",
        }
    }
}

/// What is actually drawn (egui resolves `System` from the OS theme winit reports; dark when
/// the OS does not say — `fallback_theme` in [`crate::theme::apply`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolvedTheme {
    Dark,
    Light,
}

/// Screen state shared across tabs (uiStore). Not persisted: a device from a previous session is
/// meaningless after restart.
#[derive(Debug, Default)]
pub struct UiModel {
    /// Device selected in the scanner / radar (shared between both).
    pub selected_address: Option<String>,
    /// Tab switch requested by a screen (e.g. Connections after connecting); the shell applies
    /// it at the start of the next frame.
    pub goto_tab: Option<Tab>,
}

pub const LOG_DOCK_MIN_HEIGHT: f32 = 120.0;
pub const LOG_DOCK_DEFAULT_HEIGHT: f32 = 260.0;
/// Height of the dock when collapsed (header row only).
pub const LOG_DOCK_HEADER_HEIGHT: f32 = 34.0;
/// Minimum height kept for the work area above the dock.
pub const WORK_AREA_MIN: f32 = 160.0;
/// The dock starts open only if the screen above it keeps at least this height (decision 4-7):
/// the scan toolbar, the table head and about 15 rows, and the top of the settings page.
pub const WORK_AREA_FOR_OPEN_DOCK: f32 = 440.0;

/// Log dock height / collapse, including the splitter drag rules.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DockModel {
    /// Expanded height (persisted), ≥ [`LOG_DOCK_MIN_HEIGHT`].
    pub height: f32,
    pub collapsed: bool,
    /// The user opened or folded the dock (kept in the settings); until then the app decides
    /// once, by the window height ([`DockModel::settle`]).
    pub chosen: bool,
    /// Height when the current drag started.
    drag_start: Option<f32>,
}

impl Default for DockModel {
    fn default() -> Self {
        DockModel::new(LOG_DOCK_DEFAULT_HEIGHT, None)
    }
}

impl DockModel {
    /// `collapsed`: the user's saved choice, `None` if they never made one.
    pub fn new(height: f32, collapsed: Option<bool>) -> DockModel {
        DockModel {
            height: clean_height(height),
            collapsed: collapsed.unwrap_or(false),
            chosen: collapsed.is_some(),
            drag_start: None,
        }
    }

    /// Without a choice of the user's, opens the dock only if the screen above it keeps
    /// [`WORK_AREA_FOR_OPEN_DOCK`] of `total` (dock + work area); otherwise folds it. Call every
    /// frame: it follows the window until the user chooses.
    pub fn settle(&mut self, total: f32) {
        if !self.chosen && self.drag_start.is_none() {
            self.collapsed =
                total - self.height.min(Self::max_height(total)) < WORK_AREA_FOR_OPEN_DOCK;
        }
    }

    /// The choice to keep in the settings: `None` until the user made one.
    pub fn saved_choice(&self) -> Option<bool> {
        self.chosen.then_some(self.collapsed)
    }

    /// Largest expanded height for an area of `total` px (dock + work area).
    pub fn max_height(total: f32) -> f32 {
        (total - WORK_AREA_MIN).max(LOG_DOCK_MIN_HEIGHT)
    }

    /// Height to draw now.
    pub fn shown_height(&self, total: f32) -> f32 {
        if self.collapsed {
            LOG_DOCK_HEADER_HEIGHT
        } else {
            self.height.min(Self::max_height(total))
        }
    }

    /// Opens the dock as the user's choice (e.g. a click on the log count).
    pub fn open(&mut self) {
        self.collapsed = false;
        self.chosen = true;
    }

    pub fn toggle(&mut self) {
        self.collapsed = !self.collapsed;
        self.chosen = true;
    }

    pub fn is_dragging(&self) -> bool {
        self.drag_start.is_some()
    }

    pub fn drag_begin(&mut self) {
        self.chosen = true;
        self.drag_start = Some(if self.collapsed {
            LOG_DOCK_HEADER_HEIGHT
        } else {
            self.height
        });
    }

    /// `dy` = total pointer movement since [`Self::drag_begin`] (down = positive).
    /// Dragging below 60 % of the minimum collapses; dragging back up re-expands.
    pub fn drag_to(&mut self, dy: f32, total: f32) {
        let Some(start) = self.drag_start else { return };
        let next = start - dy;
        if next < LOG_DOCK_MIN_HEIGHT * 0.6 {
            self.collapsed = true;
            return;
        }
        self.collapsed = false;
        self.height = clean_height(next.min(Self::max_height(total)));
    }

    pub fn drag_end(&mut self) {
        self.drag_start = None;
    }
}

/// Rounds and clamps a stored height. Non-finite → default.
pub fn clean_height(px: f32) -> f32 {
    if px.is_finite() {
        px.round().max(LOG_DOCK_MIN_HEIGHT)
    } else {
        LOG_DOCK_DEFAULT_HEIGHT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_ids_round_trip_in_nav_order() {
        let ids: Vec<_> = Tab::ALL.iter().map(|t| t.id()).collect();
        assert_eq!(
            ids,
            [
                "scan",
                "radar",
                "gatt",
                "peripheral",
                "macros",
                "defs",
                "settings"
            ]
        );
        for t in Tab::ALL {
            assert_eq!(Tab::parse(t.id()), Some(t));
        }
        assert_eq!(Tab::parse("nope"), None);
        assert_eq!(&Tab::ALL[..6], &Tab::MAIN[..]);
    }

    #[test]
    fn theme_preference_ids() {
        assert_eq!(
            ThemePreference::parse("light"),
            Some(ThemePreference::Light)
        );
        assert_eq!(ThemePreference::parse("blue"), None);
    }

    #[test]
    fn dock_drag_resizes_clamps_and_collapses() {
        let total = 700.0;
        let mut d = DockModel::new(260.0, Some(false));
        d.drag_begin();
        d.drag_to(-100.0, total); // up 100 px → taller
        assert_eq!(d.height, 360.0);
        d.drag_to(-1000.0, total); // clamped by the work-area minimum
        assert_eq!(d.height, total - WORK_AREA_MIN);
        d.drag_to(150.0, total); // 260 - 150 = 110 ≥ 72 → min height
        assert!(!d.collapsed);
        assert_eq!(d.height, LOG_DOCK_MIN_HEIGHT);
        d.drag_to(200.0, total); // 60 < 72 → collapse, keep height
        assert!(d.collapsed);
        assert_eq!(d.height, LOG_DOCK_MIN_HEIGHT);
        d.drag_end();
        assert!(!d.is_dragging());
        assert_eq!(d.shown_height(total), LOG_DOCK_HEADER_HEIGHT);

        // Drag a collapsed dock open: starts from the header height.
        d.drag_begin();
        d.drag_to(-200.0, total);
        assert!(!d.collapsed);
        assert_eq!(d.height, 200.0 + LOG_DOCK_HEADER_HEIGHT);
        d.drag_end();
        d.drag_to(-50.0, total); // no drag in progress → ignored
        assert_eq!(d.height, 200.0 + LOG_DOCK_HEADER_HEIGHT);
    }

    /// The header band is as high as the fields in it (the search field is 34 high): they are
    /// not cut at the top.
    #[test]
    fn the_dock_header_is_as_high_as_a_field() {
        assert_eq!(LOG_DOCK_HEADER_HEIGHT, worker_ui::theme::FIELD_HEIGHT);
    }

    #[test]
    fn dock_shown_height_and_toggle() {
        let mut d = DockModel::new(500.0, Some(false));
        assert_eq!(d.shown_height(1000.0), 500.0);
        assert_eq!(d.shown_height(400.0), 240.0);
        assert_eq!(d.shown_height(100.0), LOG_DOCK_MIN_HEIGHT);
        d.toggle();
        assert_eq!(d.shown_height(1000.0), LOG_DOCK_HEADER_HEIGHT);
        assert_eq!(
            DockModel::new(10.4, Some(false)).height,
            LOG_DOCK_MIN_HEIGHT
        );
        assert_eq!(
            DockModel::new(f32::NAN, Some(false)).height,
            LOG_DOCK_DEFAULT_HEIGHT
        );
        assert_eq!(DockModel::new(300.6, Some(false)).height, 301.0);
    }

    /// Decision 4-7: without a choice the dock opens only when the screen above keeps
    /// WORK_AREA_FOR_OPEN_DOCK; a choice is kept and wins over the window height.
    #[test]
    fn dock_opens_by_height_until_the_user_chooses() {
        let mut d = DockModel::new(LOG_DOCK_DEFAULT_HEIGHT, None);
        // 1100 x 720 window: about 690 for dock + work area.
        d.settle(690.0);
        assert!(d.collapsed, "a 720 px window starts with the dock folded");
        assert_eq!(d.saved_choice(), None);
        d.settle(LOG_DOCK_DEFAULT_HEIGHT + WORK_AREA_FOR_OPEN_DOCK);
        assert!(!d.collapsed, "a tall window starts with it open");
        d.toggle();
        assert_eq!(d.saved_choice(), Some(true));
        d.settle(2000.0);
        assert!(d.collapsed, "the user's choice stays");
        let mut kept = DockModel::new(LOG_DOCK_DEFAULT_HEIGHT, Some(false));
        kept.settle(300.0);
        assert!(!kept.collapsed);
    }
}
