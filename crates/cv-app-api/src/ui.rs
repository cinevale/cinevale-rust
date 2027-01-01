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

/// Builds a feature's menus for the menu bar from the app's state now; called again whenever a feature asks
/// ([`refresh_menus`]). The shell merges menus of the same name and adds its own (the app menu, Edit, Window, Help).
pub type MenuBuilder = Rc<dyn Fn(&App) -> Vec<gpui::Menu>>;

/// Asks the shell to build the menu bar again: something a feature's menus show changed. Each ask counts one up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MenusChanged(pub u64);

impl gpui::Global for MenusChanged {}

/// Asks for the menu bar to be built again (once this update is over).
pub fn refresh_menus(cx: &mut App) {
    cx.default_global::<MenusChanged>().0 += 1;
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
    /// Menus for the menu bar (VLC's: the player's File, Playback, Audio, Video and Subtitles).
    pub menus: Vec<MenuBuilder>,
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

/// Which page the stage shows, set by the shell when it changes: the full player belongs to the start page; over any
/// other page the player is the mini player while something plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StagePage {
    /// The start page shows.
    pub home: bool,
}

impl gpui::Global for StagePage {}

/// Asks the shell to show the start page (a new open, a click on the mini player). Each ask counts one up; the shell
/// shows the start page whenever it changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShowHome(pub u64);

impl gpui::Global for ShowHome {}

/// Shows the start page.
pub fn show_home(cx: &mut gpui::App) {
    cx.default_global::<ShowHome>().0 += 1;
}

/// Short messages for the user from any feature (a subtitle file that couldn't be read, a recording saved), shown by
/// the shell as toasts in order. Add with [`notify_user`]; the shell takes them as they arrive.
#[derive(Clone, Default)]
pub struct Notices(pub Vec<cv_ui::Toast>);

impl gpui::Global for Notices {}

/// Shows `message` to the user as a toast.
pub fn notify_user(message: impl Into<gpui::SharedString>, cx: &mut gpui::App) {
    cx.default_global::<Notices>().0.push(cv_ui::Toast {
        message: message.into(),
        action: None,
        kind: None,
    });
}

/// Shows `message` as a running notice of `kind` (a delay, a level): it replaces the last one of that kind at once.
pub fn notify_user_as(kind: &'static str, message: impl Into<gpui::SharedString>, cx: &mut gpui::App) {
    cx.default_global::<Notices>()
        .0
        .push(cv_ui::Toast::of_kind(kind, message));
}

/// Shows `message` as a toast with a button labelled `label` that runs `run` (the toast closes after).
pub fn notify_user_with(
    message: impl Into<gpui::SharedString>,
    label: impl Into<gpui::SharedString>,
    run: impl Fn(&mut gpui::App) + 'static,
    cx: &mut gpui::App,
) {
    cx.default_global::<Notices>()
        .0
        .push(cv_ui::Toast::with_action(message, label, run));
}
