//! What a feature adds to the window: pages on the stage, buttons in the header that open them, Settings tabs, and
//! views over the stage.
//! The shell lays them out; features never touch the shell's views.
//!
//! More kinds (header tabs, the `<` drawer, player buttons, the dock) are added with the features that need them.

use std::rc::Rc;

use cv_ui::Icon;
use gpui::{AnyView, App, SharedString, Window};

/// Builds a feature's view when the shell first shows it. The view lives as long as the window.
pub type ViewBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyView>;

/// A page's id, unique across features (`"demo"`, `"downloads"`).
pub type PageId = &'static str;

/// A page on the stage.
#[derive(Clone)]
pub struct PageSpec {
    /// Its id, which header buttons open.
    pub id: PageId,
    /// Builds its view.
    pub view: ViewBuilder,
}

/// A round button in the header that opens a page (and closes it again).
#[derive(Clone)]
pub struct HeaderButton {
    /// The page it opens.
    pub opens: PageId,
    /// Its icon.
    pub icon: Icon,
    /// What it's for, for its tooltip and screen readers.
    pub label: SharedString,
    /// Where it sits: lower first, left of the Settings button.
    pub order: u16,
}

/// A tab in Settings.
#[derive(Clone)]
pub struct SettingsTabSpec {
    /// Its title.
    pub title: SharedString,
    /// Where it sits: lower first; About is always last.
    pub order: u16,
    /// Builds its content.
    pub view: ViewBuilder,
}

/// Everything one feature adds to the window.
#[derive(Clone, Default)]
pub struct UiContributions {
    /// Pages on the stage.
    pub pages: Vec<PageSpec>,
    /// Buttons in the header.
    pub header_buttons: Vec<HeaderButton>,
    /// Tabs in Settings.
    pub settings_tabs: Vec<SettingsTabSpec>,
    /// Views drawn over the stage, filling it (the player). One draws nothing, and so takes no clicks, while it has
    /// nothing to show.
    pub overlays: Vec<ViewBuilder>,
}

/// Whether a view covers the whole stage and window (the full player with something open): the shell then draws the
/// stage under its header, which floats over it without a background and shows only when `header` says (with the
/// player's controls). Set by the player when it changes; read by the shell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StageCover {
    /// The stage is covered.
    pub covered: bool,
    /// The header shows over it.
    pub header: bool,
}

impl gpui::Global for StageCover {}
