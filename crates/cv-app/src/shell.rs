//! The main window: the header (logo, title, the features' buttons, Settings) over the stage, which shows the current
//! page with the features' overlays (the player) over it, a feature's dock on the right (the room), and the toasts
//! over everything. Esc goes back; Cmd+Q (Ctrl+Q elsewhere) quits; Cmd+B (Ctrl+B) toggles the dock.

use cv_app_api::{
    DockBadge, DockOpen, DockSpec, DockStatus, HeaderButton, MenuBuilder, MenusChanged, Notices, PageId, PageSpec,
    ShowHome, StageCover, StagePage, ViewBuilder, dock_open, set_dock_open,
};
use cv_ui::{FONT_FAMILY, Icon, IconButtonSize, Theme, Toasts, icon_button, logo};
use gpui::{
    AnyView, App, AppContext as _, Context, CursorStyle, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, KeyBinding, Menu, MenuItem, MouseButton, MouseMoveEvent, ParentElement, Render,
    SharedString, StatefulInteractiveElement as _, Styled, Window, actions, div, prelude::FluentBuilder as _, px,
};

use crate::menu_bar::MenuBar;
use crate::settings_page::SettingsPage;

actions!(
    shell,
    [
        /// Esc: back to the start page.
        Back,
        /// Quit Cinevale.
        Quit,
        /// The app menu's (or File's) Settings….
        ShowSettings,
        /// Help ▸ About Cinevale.
        ShowAbout,
        /// Window ▸ Minimize.
        Minimize,
        /// Window ▸ Zoom.
        Zoom,
        /// Cmd+B (Ctrl+B): show or hide the dock.
        ToggleDock
    ]
);

/// The menu bar's menus in VLC's order; a feature's menu of another name goes before Window.
const MENU_ORDER: [&str; 9] = [
    "File",
    "Edit",
    "View",
    "Playback",
    "Audio",
    "Video",
    "Subtitles",
    "Window",
    "Help",
];

/// The header's title shows only above this window width (the Qt app's rule).
pub const TITLE_MIN_WIDTH: f32 = 900.;
/// The dock's narrowest (`Main.qml:490`).
pub const DOCK_MIN: f32 = 280.;
/// The dock's width until it's dragged (`Main.qml:489`).
const DOCK_DEFAULT: f32 = 380.;
/// The stage's narrowest beside the dock: the dock gives way first (`Main.qml:339`).
const STAGE_MIN: f32 = 480.;
/// Below this window width the dock takes the whole width (`Main.qml:85-87`): the stage's minimum and the dock's
/// side by side, plus room to drag.
pub const DOCK_FULL_BELOW: f32 = 780.;

/// The dock's width in a `window` wide window when `wanted`: at least [`DOCK_MIN`], at most 60 % of the window and
/// what leaves the stage [`STAGE_MIN`].
#[must_use]
pub fn dock_width(window: f32, wanted: f32) -> f32 {
    let max = (window * 0.6).min(window - STAGE_MIN).max(DOCK_MIN);
    wanted.clamp(DOCK_MIN, max)
}

/// Binds the window's keys.
pub fn bind_keys(cx: &mut App) {
    // In the Shell context, not none: a binding without one outranks every view's own Esc (the player's dialogs).
    cx.bind_keys([KeyBinding::new("escape", Back, Some("Shell"))]);
    crate::menu_bar::bind_keys(cx);
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-,", ShowSettings, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("ctrl-,", ShowSettings, None),
    ]);
}

/// What the stage shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The start page (the player and the library land here).
    Home,
    /// Settings.
    Settings,
    /// A feature's page.
    Feature(PageId),
}

/// A feature's page and its view, built the first time it's shown.
struct FeaturePage {
    spec: PageSpec,
    view: Option<AnyView>,
}

/// The main window's root view.
pub struct Shell {
    page: Page,
    /// The page the keyboard was last given to (see `render`).
    focused_for: Page,
    settings: Entity<SettingsPage>,
    pages: Vec<FeaturePage>,
    buttons: Vec<HeaderButton>,
    /// Over the stage, each built the first time the shell draws.
    overlays: Vec<(ViewBuilder, Option<AnyView>)>,
    toasts: Entity<Toasts>,
    focus: FocusHandle,
    /// Redraws when the player starts or stops covering the stage.
    _cover: gpui::Subscription,
    /// Shows the features' notices as toasts.
    _notices: gpui::Subscription,
    /// The features' menus, and the rebuild when they ask.
    menus: Vec<MenuBuilder>,
    _menus: gpui::Subscription,
    /// Shows the start page when the player asks (a new open, the mini player clicked).
    _show_home: gpui::Subscription,
    /// The menu bar in the window (Linux, Windows), drawn from the installed menus.
    menu_bar: Option<Entity<MenuBar>>,
    /// A feature's dock and its view, built the first time it shows.
    dock: Option<(DockSpec, Option<AnyView>)>,
    /// The width the user dragged the dock to (kept within [`dock_width`] as the window changes).
    dock_wanted: f32,
    /// The dock's line is being dragged.
    resizing: bool,
    /// Redraws when the dock opens, closes or its number changes.
    _dock: [gpui::Subscription; 3],
}

impl Shell {
    /// The window's root, showing the start page, with the features' `pages` and header `buttons` (any order:
    /// sorted here) and the `overlays` over the stage. A button whose page no feature provides is dropped.
    pub fn new(
        settings: Entity<SettingsPage>,
        pages: Vec<PageSpec>,
        mut buttons: Vec<HeaderButton>,
        overlays: Vec<ViewBuilder>,
        menus: Vec<MenuBuilder>,
        dock: Option<DockSpec>,
        cx: &mut Context<Self>,
    ) -> Self {
        buttons.retain(|b| pages.iter().any(|p| p.id == b.opens));
        // Bound only with a dock, with no context (as the player's keys, which outrank any context's) and after the
        // features' keys, so the later binding wins: the room's Cmd+B (`Main.qml:89-93`) over the player's Add
        // Bookmark, which keeps it in builds without rooms.
        if dock.is_some() {
            #[cfg(target_os = "macos")]
            cx.bind_keys([KeyBinding::new("cmd-b", ToggleDock, None)]);
            #[cfg(not(target_os = "macos"))]
            cx.bind_keys([KeyBinding::new("ctrl-b", ToggleDock, None)]);
        }
        cx.set_global(StagePage { home: true });
        buttons.sort_by_key(|b| b.order);
        Self {
            page: Page::Home,
            focused_for: Page::Home,
            settings,
            pages: pages.into_iter().map(|spec| FeaturePage { spec, view: None }).collect(),
            buttons,
            overlays: overlays.into_iter().map(|b| (b, None)).collect(),
            toasts: cx.new(Toasts::new),
            focus: cx.focus_handle(),
            _cover: cx.observe_global::<StageCover>(|_, cx| cx.notify()),
            _notices: cx.observe_global::<Notices>(Self::show_notices),
            _show_home: cx.observe_global::<ShowHome>(|this, cx| this.show(Page::Home, cx)),
            menus,
            _menus: cx.observe_global::<MenusChanged>(Self::install_menus),
            menu_bar: crate::menu_bar::wanted().then(|| cx.new(MenuBar::new)),
            dock: dock.map(|d| (d, None)),
            dock_wanted: DOCK_DEFAULT,
            resizing: false,
            _dock: [
                cx.observe_global::<DockOpen>(|_, cx| cx.notify()),
                cx.observe_global::<DockBadge>(|_, cx| cx.notify()),
                cx.observe_global::<DockStatus>(|_, cx| cx.notify()),
            ],
        }
    }

    /// Shows or hides the dock; the keyboard comes back here when it hides (the room's fields are gone).
    fn set_dock(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock.is_none() {
            return;
        }
        set_dock_open(open, cx);
        if !open {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn toggle_dock(&mut self, _: &ToggleDock, window: &mut Window, cx: &mut Context<Self>) {
        self.set_dock(!dock_open(cx), window, cx);
    }

    /// Whether the dock shows now (never in full screen: that's for the video).
    fn dock_showing(&self, window: &Window, cx: &App) -> bool {
        self.dock.is_some() && dock_open(cx) && !window.is_fullscreen()
    }

    /// Whether the dock takes the whole width (a narrow window).
    fn dock_full(window: &Window) -> bool {
        window.viewport_size().width < px(DOCK_FULL_BELOW)
    }

    /// The dock's state, for the test hooks.
    #[cfg(feature = "test-hooks")]
    pub fn dock_state(&self, window: &Window, cx: &App) -> Option<serde_json::Value> {
        self.dock.as_ref().map(|_| {
            let w = f32::from(window.viewport_size().width);
            serde_json::json!({
                "open": self.dock_showing(window, cx),
                "full": Self::dock_full(window),
                "width": if Self::dock_full(window) { w } else { dock_width(w, self.dock_wanted) },
            })
        })
    }

    /// Moves the features' notices to the toasts. Only a non-empty list is taken: taking changes the global, which
    /// calls this again.
    fn show_notices(&mut self, cx: &mut Context<Self>) {
        if cx.try_global::<Notices>().is_none_or(|n| n.0.is_empty()) {
            return;
        }
        let notices = std::mem::take(&mut cx.global_mut::<Notices>().0);
        self.toasts.update(cx, |toasts, cx| {
            for notice in notices {
                toasts.show(notice, cx);
            }
        });
    }

    /// Builds the menu bar: the shell's menus and the features', merged by name in VLC's order.
    pub fn install_menus(&mut self, cx: &mut Context<Self>) {
        let mut menus: Vec<Menu> = Vec::new();
        for builder in &self.menus {
            for menu in builder(cx) {
                match menus.iter_mut().find(|m| m.name == menu.name) {
                    Some(same) => same.items.extend(menu.items),
                    None => menus.push(menu),
                }
            }
        }
        for (name, items) in shell_menus() {
            match menus.iter_mut().find(|m| m.name == name) {
                Some(same) => same.items.extend(items),
                None => menus.push(Menu::new(name).items(items)),
            }
        }
        let rank = |name: &str| {
            MENU_ORDER
                .iter()
                .position(|n| *n == name)
                .unwrap_or(MENU_ORDER.len() - 2)
        };
        menus.sort_by_key(|m| rank(&m.name));
        // macOS: the first menu is the app's (About, Settings…, Services, Quit).
        #[cfg(target_os = "macos")]
        menus.insert(
            0,
            Menu::new("Cinevale").items([
                MenuItem::action("About Cinevale", ShowAbout),
                MenuItem::separator(),
                MenuItem::action("Settings…", ShowSettings),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", gpui::SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Quit Cinevale", Quit),
            ]),
        );
        cx.set_menus(menus);
        if let Some(bar) = &self.menu_bar {
            bar.update(cx, |_, cx| cx.notify());
        }
    }

    fn show_settings(&mut self, _: &ShowSettings, _: &mut Window, cx: &mut Context<Self>) {
        self.settings.update(cx, |page, _| page.show_first());
        self.show(Page::Settings, cx);
    }

    fn show_about(&mut self, _: &ShowAbout, _: &mut Window, cx: &mut Context<Self>) {
        self.settings.update(cx, |page, _| page.show_about());
        self.show(Page::Settings, cx);
    }

    /// Shows `page` on the stage.
    pub fn show(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        let shows = StagePage {
            home: page == Page::Home,
        };
        if cx.try_global::<StagePage>() != Some(&shows) {
            cx.set_global(shows);
        }
        cx.notify();
    }

    /// Shows `page`, or the start page if it's showing already (header buttons toggle their page).
    fn toggle(&mut self, page: Page, cx: &mut Context<Self>) {
        self.show(if self.page == page { Page::Home } else { page }, cx);
    }

    /// The page showing, as the test hooks name it: `home`, `settings` or the feature page's id.
    #[cfg(feature = "test-hooks")]
    pub fn page_name(&self) -> &'static str {
        match self.page {
            Page::Home => "home",
            Page::Settings => "settings",
            Page::Feature(id) => id,
        }
    }

    /// The in-window menu bar's state, if it has one (for the test hooks).
    #[cfg(feature = "test-hooks")]
    pub fn menu_bar_state(&self, cx: &App) -> Option<serde_json::Value> {
        self.menu_bar.as_ref().map(|bar| bar.read(cx).hook_state(cx))
    }

    /// The toast showing, if any (for the test hooks).
    #[cfg(feature = "test-hooks")]
    pub fn toast(&self, cx: &App) -> Option<SharedString> {
        self.toasts.read(cx).current().cloned()
    }

    /// Esc: the full-width dock closes first, then the stage goes back to the start page, then the side dock closes
    /// (`Main.qml:103-112`).
    fn back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        let showing = self.dock_showing(window, cx);
        if showing && Self::dock_full(window) {
            self.set_dock(false, window, cx);
        } else if self.page != Page::Home {
            self.show(Page::Home, cx);
        } else if showing {
            self.set_dock(false, window, cx);
        }
    }

    fn header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let wide = window.viewport_size().width > px(TITLE_MIN_WIDTH);
        let mut bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(t.gap)
            .h(t.header_height)
            .px(t.margin)
            .flex_none()
            .child(logo(px(22.), cx));
        if wide {
            bar = bar.child(
                div()
                    .text_size(t.font_header)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_primary)
                    .child("Cinevale"),
            );
        }
        bar = bar.child(div().flex_1());
        for b in &self.buttons {
            let page = Page::Feature(b.opens);
            bar = bar.child(
                icon_button(
                    SharedString::from(format!("header-{}", b.opens)),
                    b.icon,
                    IconButtonSize::Normal,
                    b.label.clone(),
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(page, cx))),
            );
        }
        if let Some((dock, _)) = &self.dock {
            let waiting = cx.try_global::<DockBadge>().map_or(0, |b| b.0);
            let shortcut = if cfg!(target_os = "macos") { "⌘B" } else { "Ctrl+B" };
            let label: SharedString = if waiting > 0 {
                format!("{}, {} waiting to join ({shortcut})", dock.label, waiting).into()
            } else {
                format!("{} ({shortcut})", dock.label).into()
            };
            // The room panel lists them too: only where there's room for it (`Main.qml:559`).
            let status = cx.try_global::<DockStatus>().and_then(|s| s.0.clone());
            if window.viewport_size().width >= px(1200.)
                && let Some(status) = status
            {
                bar = bar.child(div().text_size(t.font_body).text_color(t.text_secondary).child(status));
            }
            let open = dock_open(cx);
            let button = icon_button("header-dock", dock.icon, IconButtonSize::Normal, label, cx)
                .when(open, |b| b.bg(t.control_hover))
                .on_click(cx.listener(|this, _, window, cx| this.set_dock(!dock_open(cx), window, cx)));
            let mut slot = div().relative().child(button);
            if waiting > 0 {
                slot = slot.child(
                    div()
                        .absolute()
                        .top(px(-4.))
                        .right(px(-4.))
                        .min_w(px(18.))
                        .h(px(18.))
                        .px(px(4.))
                        .rounded(px(9.))
                        .bg(t.accent)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(t.font_small)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.on_accent)
                        .child(waiting.to_string()),
                );
            }
            bar = bar.child(slot);
        }
        bar.child(
            icon_button("header-settings", Icon::Gear, IconButtonSize::Normal, "Settings", cx)
                .on_click(cx.listener(|this, _, _, cx| this.toggle(Page::Settings, cx))),
        )
    }

    /// The dock: the line on its left (drag to resize) and the feature's view, or `None` while it's hidden.
    fn dock_column(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<(gpui::AnyElement, bool)> {
        if !self.dock_showing(window, cx) {
            return None;
        }
        let t = *Theme::get(cx);
        let full = Self::dock_full(window);
        let header = full.then(|| self.header(window, cx).into_any_element());
        let (spec, built) = self.dock.as_mut()?;
        let make = spec.view.clone();
        let view = built.get_or_insert_with(|| make(window, cx)).clone();
        let width = dock_width(f32::from(window.viewport_size().width), self.dock_wanted);
        let mut column = div().id("dock").flex().flex_col().h_full().min_h_0().bg(t.surface);
        column = if full {
            column.flex_1().min_w_0()
        } else {
            column.w(px(width)).flex_none()
        };
        let mut column = column.children(header);
        if full {
            column = column.child(div().mx(t.margin).h(px(1.)).bg(t.divider).flex_none());
        }
        let column = column.child(
            div()
                .flex_1()
                .min_h_0()
                .pt(t.margin)
                .px(t.margin)
                .pb(t.margin)
                .child(view),
        );
        let handle = (!full).then(|| {
            let hot = self.resizing;
            div()
                .relative()
                .w(px(1.))
                .h_full()
                .flex_none()
                .bg(if hot { t.text_secondary } else { t.divider })
                .child(
                    // 13 px to grab, over a 1 px line (`Main.qml:331`).
                    div()
                        .id("dock-handle")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(-6.))
                        .w(px(13.))
                        .cursor(CursorStyle::ResizeColumn)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.resizing = true;
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                )
        });
        Some((
            div()
                .flex()
                .flex_row()
                .h_full()
                .when(full, |d| d.flex_1().min_w_0())
                .children(handle)
                .child(column)
                .into_any_element(),
            full,
        ))
    }

    /// The stage's content, building a feature page's view the first time.
    fn stage(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        match self.page {
            Page::Home => div().into_any_element(),
            Page::Settings => self.settings.clone().into_any_element(),
            Page::Feature(id) => match self.pages.iter_mut().find(|p| p.spec.id == id) {
                Some(p) => p
                    .view
                    .get_or_insert_with(|| (p.spec.view)(window, cx))
                    .clone()
                    .into_any_element(),
                None => div().into_any_element(),
            },
        }
    }
}

/// The shell's own menu items: Edit (for text fields), Window, Help; elsewhere than macOS, File's Settings… and
/// Quit (macOS has them in the app menu).
fn shell_menus() -> Vec<(&'static str, Vec<MenuItem>)> {
    use cv_ui::edit::{Copy, Cut, Paste, SelectAll};
    let mut menus = vec![
        (
            "Edit",
            vec![
                MenuItem::os_action("Cut", Cut, gpui::OsAction::Cut),
                MenuItem::os_action("Copy", Copy, gpui::OsAction::Copy),
                MenuItem::os_action("Paste", Paste, gpui::OsAction::Paste),
                MenuItem::os_action("Select All", SelectAll, gpui::OsAction::SelectAll),
            ],
        ),
        (
            "Window",
            vec![MenuItem::action("Minimize", Minimize), MenuItem::action("Zoom", Zoom)],
        ),
        ("Help", vec![MenuItem::action("About Cinevale", ShowAbout)]),
    ];
    if !cfg!(target_os = "macos") {
        menus.push((
            "File",
            vec![
                MenuItem::separator(),
                MenuItem::action("Settings…", ShowSettings),
                MenuItem::action("Quit", Quit),
            ],
        ));
    }
    menus
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Every view renders in the frame the root starts: positions from earlier frames stop counting.
        #[cfg(feature = "test-hooks")]
        cv_ui::test_ids::begin_frame(window, cx);
        // Another page took the stage: the keyboard comes here, so Esc goes back, rather than staying with what the
        // start page had (the player's link field, hidden now), however the page was opened.
        if self.focused_for != self.page {
            self.focused_for = self.page;
            if self.page != Page::Home {
                window.focus(&self.focus, cx);
            }
        }
        let t = *Theme::get(cx);
        let stage = self.stage(window, cx);
        let overlays: Vec<AnyView> = self
            .overlays
            .iter_mut()
            .map(|(build, view)| view.get_or_insert_with(|| build(window, cx)).clone())
            .collect();
        let cover = cx.try_global::<StageCover>().copied().unwrap_or_default();
        // In full screen only the stage shows; over the full player the header comes and goes with its controls.
        let header = (!window.is_fullscreen() && (!cover.covered || cover.header))
            .then(|| self.header(window, cx).into_any_element());
        let stage = div()
            .relative()
            .child(stage)
            .children(overlays.into_iter().map(|v| div().absolute().inset_0().child(v)));
        let root = div()
            .id("shell")
            .key_context("Shell")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::back))
            .on_action(cx.listener(Self::show_settings))
            .on_action(cx.listener(Self::show_about))
            .on_action(cx.listener(|_, _: &Minimize, window, _| window.minimize_window()))
            .on_action(cx.listener(|_, _: &Zoom, window, _| window.zoom_window()))
            .on_action(cx.listener(|shell, _: &crate::menu_bar::OpenMenuBar, window, cx| {
                if let Some(bar) = shell.menu_bar.clone().filter(|_| !window.is_fullscreen()) {
                    bar.update(cx, |bar, cx| bar.open_first(window, cx));
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.page_background())
            .font_family(FONT_FAMILY)
            .text_color(t.text_primary);
        let content = div().relative().flex_1().h_full().min_h_0().flex().flex_col();
        // On the start page the player fills the window and the header floats over it, never a band of its own
        // (`Main.qml` overlaySlot: see-through over the player, whether or not something plays).
        let content = if cover.covered || self.page == Page::Home {
            // The picture fills the window below the menu bar; the header floats over it, without a background.
            content
                .child(stage.absolute().inset_0())
                .children(header.map(|h| div().absolute().top_0().left_0().right_0().child(h)))
        } else {
            content.children(header).child(stage.flex_1().min_h_0())
        };
        let menu_bar = self.menu_bar.clone().filter(|_| !window.is_fullscreen());
        // The stage on the left, the dock on the right; a narrow window gives the dock all of it.
        let body = match self.dock_column(window, cx) {
            Some((dock, true)) => div().flex_1().min_h_0().flex().flex_row().child(dock),
            Some((dock, false)) => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(content.min_w_0())
                .child(dock),
            None => div().flex_1().min_h_0().flex().flex_row().child(content.min_w_0()),
        };
        let root = root
            .on_action(cx.listener(Self::toggle_dock))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if !this.resizing {
                    return;
                }
                if ev.pressed_button == Some(MouseButton::Left) {
                    // The dock sits against the window's right edge.
                    let w = f32::from(window.viewport_size().width);
                    this.dock_wanted = dock_width(w, w - f32::from(ev.position.x));
                } else {
                    this.resizing = false;
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.resizing {
                        this.resizing = false;
                        cx.notify();
                    }
                }),
            );
        root.children(menu_bar).child(body).child(self.toasts.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    #[test]
    fn the_dock_keeps_within_its_limits_and_gives_way_before_the_stage() {
        assert!((dock_width(1600., 380.) - 380.).abs() < 0.01, "as dragged");
        assert!((dock_width(1600., 100.) - DOCK_MIN).abs() < 0.01, "never under 280");
        assert!((dock_width(1600., 1400.) - 960.).abs() < 0.01, "60 % of the window");
        assert!((dock_width(900., 800.) - 420.).abs() < 0.01, "the stage keeps 480");
        assert!(
            (dock_width(700., 600.) - DOCK_MIN).abs() < 0.01,
            "280 even when that squeezes the stage"
        );
    }

    #[gpui::test]
    fn the_menu_bar_merges_the_features_menus_in_vlcs_order(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::DARK));
        let player: MenuBuilder = Rc::new(|_| {
            vec![
                Menu::new("Playback").items([MenuItem::action("Play", Back)]),
                Menu::new("File").items([MenuItem::action("Open File…", Back)]),
                Menu::new("Video").items([MenuItem::action("Full Screen", Back)]),
            ]
        });
        let other: MenuBuilder = Rc::new(|_| vec![Menu::new("File").items([MenuItem::action("Open Folder…", Back)])]);
        cx.add_window(|_, cx| {
            let settings = cx.new(|_| SettingsPage::new("".into(), Vec::new(), Vec::new()));
            let mut shell = Shell::new(
                settings,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                vec![player, other],
                None,
                cx,
            );
            shell.install_menus(cx);
            shell
        });
        let menus = cx.update(|cx| cx.get_menus()).expect("a menu bar");
        let names: Vec<String> = menus.iter().map(|m| m.name.to_string()).collect();
        let expected: &[&str] = if cfg!(target_os = "macos") {
            &["Cinevale", "File", "Edit", "Playback", "Video", "Window", "Help"]
        } else {
            &["File", "Edit", "Playback", "Video", "Window", "Help"]
        };
        assert_eq!(names, expected);
        let file = menus.iter().find(|m| m.name == "File").expect("File");
        let items: Vec<String> = file
            .items
            .iter()
            .filter_map(|i| match i {
                MenuItem::Action { name, .. } => Some(name.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(
            items[..2],
            ["Open File…", "Open Folder…"],
            "two features' File menus are one"
        );
    }
}
