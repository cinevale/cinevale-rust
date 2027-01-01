//! The menu bar inside the window, for Linux and Windows (macOS has its own at the top of the screen): drawn from
//! the menus the shell installs (`cx.get_menus()`), so one menu model serves both. A click opens a menu, hovering
//! another name while one is open moves to it, a submenu opens beside its row, and a click on an item runs its
//! action in this window. Esc or a click elsewhere closes it.

use cv_ui::{FONT_FAMILY, Icon, Theme, faded, icon};
use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement, IntoElement, Menu, MenuItem, MouseButton, ParentElement,
    Render, SharedString, StatefulInteractiveElement as _, Styled, Window, anchored, deferred, div, px,
};

gpui::actions!(
    menu_bar,
    [
        /// Esc while a menu is open: closes it.
        CloseMenu
    ]
);

/// Esc closes an open menu: bound in the bar's own context, which outranks the shell's Esc while the bar has the
/// keyboard (it has it only while a menu is open).
pub fn bind_keys(cx: &mut gpui::App) {
    cx.bind_keys([gpui::KeyBinding::new("escape", CloseMenu, Some("MenuBar"))]);
}

/// Whether the window draws its own menu bar: everywhere but macOS, and on macOS in test builds when
/// `CINEVALE_MENU_BAR=1` (so it can be checked there).
#[must_use]
pub fn wanted() -> bool {
    cfg!(not(target_os = "macos"))
        || (cfg!(feature = "test-hooks") && std::env::var_os("CINEVALE_MENU_BAR").is_some_and(|v| v == "1"))
}

/// The bar, which menu (and submenu row) is open, and who had the keyboard before it opened.
pub struct MenuBar {
    open: Option<usize>,
    submenu: Option<usize>,
    /// The bar has the keyboard while a menu is open (for Esc); what had it before gets it back.
    focus: FocusHandle,
    before: Option<FocusHandle>,
}

impl MenuBar {
    /// A closed bar.
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            open: None,
            submenu: None,
            focus: cx.focus_handle(),
            before: None,
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.take().is_some()
            && let Some(before) = self.before.take()
        {
            window.focus(&before, cx);
        }
        self.submenu = None;
        cx.notify();
    }

    /// The menu `n`, or closed when it's the one open.
    fn toggle(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.open == Some(n) {
            self.close(window, cx);
            return;
        }
        if self.open.is_none() {
            self.before = window.focused(cx);
            window.focus(&self.focus, cx);
        }
        self.open = Some(n);
        self.submenu = None;
        cx.notify();
    }

    /// One row: a check, the name, the shortcut; greyed when disabled. Runs the action and closes.
    fn action_row(id: SharedString, item: &MenuItem, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let MenuItem::Action {
            name,
            action,
            checked,
            disabled,
            ..
        } = item
        else {
            return None;
        };
        let t = *Theme::get(cx);
        let keys = window.highest_precedence_binding_for_action(action.as_ref()).map(|b| {
            b.keystrokes()
                .iter()
                .map(|k| k.display(cx.platform_info().os).to_string())
                .collect::<Vec<_>>()
                .join(" ")
        });
        let mut row = row(id, &t)
            .child(check(*checked, &t))
            .child(div().flex_1().child(name.clone()))
            .children(keys.map(|k| div().pl(px(24.)).text_color(t.text_secondary).child(k)));
        if *disabled {
            row = row.opacity(0.4).cursor_default();
        } else {
            let action = action.boxed_clone();
            row = row
                .hover(move |s| s.bg(t.control_hover))
                .on_click(cx.listener(move |bar, _, window, cx| {
                    bar.close(window, cx);
                    window.dispatch_action(action.boxed_clone(), cx);
                }));
        }
        Some(row.into_any_element())
    }

    /// A menu's panel: its rows, and the open submenu beside its row.
    fn panel(&self, path: &str, menu: &Menu, top: bool, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = *Theme::get(cx);
        let mut panel = cv_ui::tracked_div(SharedString::from(format!("menu-{path}")))
            .min_w(px(200.))
            .py(px(4.))
            .rounded(px(8.))
            .bg(t.surface)
            .border_1()
            .border_color(t.divider)
            .shadow_lg()
            .font_family(FONT_FAMILY)
            .text_size(t.font_small)
            .text_color(t.text_primary);
        if top {
            panel = panel.on_mouse_down_out(cx.listener(|bar, _, window, cx| bar.close(window, cx)));
        }
        for (n, item) in menu.items.iter().enumerate() {
            let id = SharedString::from(format!("menu-{path}/{}", item_name(item)));
            match item {
                MenuItem::Separator => {
                    panel = panel.child(div().my(px(4.)).h(px(1.)).bg(t.divider));
                }
                MenuItem::Submenu(sub) => {
                    let open = top && self.submenu == Some(n);
                    let mut entry = row(id, &t)
                        .hover(move |s| s.bg(t.control_hover))
                        .when_open(open, &t)
                        .child(check(false, &t))
                        .child(div().flex_1().child(sub.name.clone()))
                        .child(icon(Icon::CaretRight, px(12.), t.text_secondary))
                        .on_hover(cx.listener(move |bar, hovered: &bool, _, cx| {
                            if *hovered && bar.submenu != Some(n) {
                                bar.submenu = Some(n);
                                cx.notify();
                            }
                        }));
                    if open {
                        let sub_path = format!("{path}/{}", sub.name);
                        entry = entry.child(
                            div()
                                .absolute()
                                .top(px(-4.))
                                .left_full()
                                .child(self.panel(&sub_path, sub, false, window, cx)),
                        );
                    }
                    panel = panel.child(entry);
                }
                MenuItem::Action { .. } => {
                    if let Some(row) = Self::action_row(id, item, window, cx) {
                        panel = panel.child(row);
                    }
                }
                // The OS's own menus (Services) have nothing to show here.
                MenuItem::SystemMenu(_) => {}
            }
        }
        panel.into_any_element()
    }
}

/// A menu item's name, for its test id.
fn item_name(item: &MenuItem) -> SharedString {
    match item {
        MenuItem::Action { name, .. } => name.clone(),
        MenuItem::Submenu(m) => m.name.clone(),
        MenuItem::SystemMenu(m) => m.name.clone(),
        MenuItem::Separator => "-".into(),
    }
}

fn row(id: SharedString, t: &Theme) -> gpui::Stateful<gpui::Div> {
    cv_ui::tracked_div(id)
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(10.))
        .h(px(26.))
        .mx(px(4.))
        .rounded(px(4.))
        .cursor_pointer()
        .text_color(t.text_primary)
}

fn check(checked: bool, t: &Theme) -> AnyElement {
    div()
        .size(px(14.))
        .flex_none()
        .children(checked.then(|| icon(Icon::Check, px(14.), t.text_primary)))
        .into_any_element()
}

/// The open submenu's row stays lit.
trait OpenLook {
    fn when_open(self, open: bool, t: &Theme) -> Self;
}

impl OpenLook for gpui::Stateful<gpui::Div> {
    fn when_open(self, open: bool, t: &Theme) -> Self {
        if open { self.bg(t.control_hover) } else { self }
    }
}

impl Render for MenuBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let menus = cx.get_menus().unwrap_or_default();

        if self.open.is_some_and(|n| n >= menus.len()) {
            self.open = None;
        }
        let mut bar = div()
            .id("menu-bar")
            .track_focus(&self.focus)
            .key_context("MenuBar")
            .on_action(cx.listener(|bar, _: &CloseMenu, window, cx| bar.close(window, cx)))
            .flex()
            .flex_row()
            .items_center()
            .h(px(28.))
            .px(px(4.))
            .flex_none()
            .bg(t.page_background())
            .border_b_1()
            .border_color(faded(t.divider, 0.6))
            .font_family(FONT_FAMILY)
            .text_size(t.font_small)
            .text_color(t.text_primary);
        for (n, menu) in menus.iter().enumerate() {
            let open = self.open == Some(n);
            let mut name = cv_ui::tracked_div(SharedString::from(format!("menu-bar-{}", menu.name)))
                .relative()
                .px(px(10.))
                .h(px(24.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |s| s.bg(t.control_hover))
                .when_open(open, &t)
                .child(menu.name.clone())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |bar, _, window, cx| {
                        cx.stop_propagation();
                        bar.toggle(n, window, cx);
                    }),
                )
                .on_hover(cx.listener(move |bar, hovered: &bool, _, cx| {
                    // Moving along the bar while a menu is open opens the one under the pointer.
                    if *hovered && bar.open.is_some() && bar.open != Some(n) {
                        bar.open = Some(n);
                        bar.submenu = None;
                        cx.notify();
                    }
                }));
            if open {
                let panel = self.panel(&menu.name, menu, true, window, cx);
                name = name.child(
                    div()
                        .absolute()
                        .top_full()
                        .left_0()
                        .child(deferred(anchored().child(panel))),
                );
            }
            bar = bar.child(name);
        }
        bar
    }
}
