//! The menu bar inside the window, for Linux and Windows (macOS has its own at the top of the screen): drawn from
//! the menus the shell installs (`cx.get_menus()`), so one menu model serves both. A click opens a menu, hovering
//! another name while one is open moves to it, a submenu opens beside its row, and a click on an item runs its
//! action in this window. Esc or a click elsewhere closes it.
//!
//! By keyboard, as on Windows: F10 opens the first menu; ← → move along the bar (→ on a submenu opens it, ← leaves
//! it); ↑ ↓ move through the items, skipping separators and greyed ones; Enter runs the one lit.

use cv_ui::{FONT_FAMILY, Icon, Theme, faded, icon};
use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement, IntoElement, Menu, MenuItem, MouseButton, ParentElement,
    Render, SharedString, StatefulInteractiveElement as _, Styled, Window, anchored, deferred, div, px,
};

gpui::actions!(
    menu_bar,
    [
        /// Esc while a menu is open: closes it.
        CloseMenu,
        /// F10: opens the first menu.
        OpenMenuBar,
        /// ↑ in an open menu.
        MenuUp,
        /// ↓ in an open menu.
        MenuDown,
        /// ← in an open menu.
        MenuLeft,
        /// → in an open menu.
        MenuRight,
        /// Enter in an open menu: runs the item lit.
        MenuRun
    ]
);

/// The bar's keys: bound in its own context, which outranks the shell's (Esc) and the player's (arrows) while the
/// bar has the keyboard, which it has only while a menu is open. F10 opens it from anywhere.
pub fn bind_keys(cx: &mut gpui::App) {
    let bar = Some("MenuBar");
    cx.bind_keys([
        gpui::KeyBinding::new("escape", CloseMenu, bar),
        gpui::KeyBinding::new("up", MenuUp, bar),
        gpui::KeyBinding::new("down", MenuDown, bar),
        gpui::KeyBinding::new("left", MenuLeft, bar),
        gpui::KeyBinding::new("right", MenuRight, bar),
        gpui::KeyBinding::new("enter", MenuRun, bar),
        gpui::KeyBinding::new("space", MenuRun, bar),
        gpui::KeyBinding::new("f10", OpenMenuBar, None),
    ]);
}

/// Whether an item can be lit by the keyboard: an action that isn't greyed, or a submenu.
fn selectable(item: &MenuItem) -> bool {
    match item {
        MenuItem::Action { disabled, .. } => !disabled,
        MenuItem::Submenu(_) => true,
        MenuItem::Separator | MenuItem::SystemMenu(_) => false,
    }
}

/// The next item ↓ (or ↑ when `up`) lights from `from`, wrapping around; the first (or last) with none lit. `None`
/// when nothing can be lit.
fn step(items: &[MenuItem], from: Option<usize>, up: bool) -> Option<usize> {
    let n = items.len();
    if n == 0 {
        return None;
    }
    let start = match (from, up) {
        (Some(i), false) => i + 1,
        (Some(i), true) => i + n - 1,
        (None, false) => 0,
        (None, true) => n - 1,
    };
    (0..n)
        .map(|k| if up { (start + n - k) % n } else { (start + k) % n })
        .find(|&i| items.get(i).is_some_and(selectable))
}

/// Whether the window draws its own menu bar: everywhere but macOS, and on macOS in test builds when
/// `CINEVALE_MENU_BAR=1` (so it can be checked there).
#[must_use]
pub fn wanted() -> bool {
    cfg!(not(target_os = "macos"))
        || (cfg!(feature = "test-hooks") && std::env::var_os("CINEVALE_MENU_BAR").is_some_and(|v| v == "1"))
}

/// The bar, which menu (and submenu row) is open, which rows the keyboard lit, and who had the keyboard before it
/// opened.
pub struct MenuBar {
    open: Option<usize>,
    submenu: Option<usize>,
    /// The row lit in the open menu, and in its open submenu (the keyboard is in the submenu when that's some).
    lit: Option<usize>,
    sub_lit: Option<usize>,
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
            lit: None,
            sub_lit: None,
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
        self.lit = None;
        self.sub_lit = None;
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
        self.lit = None;
        self.sub_lit = None;
        cx.notify();
    }

    /// F10: the first menu, with its first item lit; closes the bar when open.
    pub fn open_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_some() {
            self.close(window, cx);
            return;
        }
        self.toggle(0, window, cx);
        self.arrow(Arrow::Down, window, cx);
    }

    /// An arrow or Enter in an open menu.
    fn arrow(&mut self, arrow: Arrow, window: &mut Window, cx: &mut Context<Self>) {
        let menus = cx.get_menus().unwrap_or_default();
        let Some(open) = self.open else { return };
        let Some(menu) = menus.get(open) else { return };
        let sub = self.lit.and_then(|n| match menu.items.get(n) {
            Some(MenuItem::Submenu(sub)) => Some(sub),
            _ => None,
        });
        let in_sub = self.sub_lit.is_some() && self.submenu.is_some();
        match arrow {
            Arrow::Up | Arrow::Down if in_sub => {
                if let Some(sub) = sub {
                    self.sub_lit = step(&sub.items, self.sub_lit, arrow == Arrow::Up);
                }
            }
            Arrow::Up | Arrow::Down => {
                self.lit = step(&menu.items, self.lit, arrow == Arrow::Up);
                self.submenu = None;
            }
            // Into the submenu lit, its first item lit.
            Arrow::Right | Arrow::Run if !in_sub && sub.is_some() => {
                self.submenu = self.lit;
                self.sub_lit = sub.and_then(|sub| step(&sub.items, None, false));
            }
            Arrow::Left if in_sub => {
                self.submenu = None;
                self.sub_lit = None;
            }
            Arrow::Left | Arrow::Right => {
                let count = menus.len();
                let next = if arrow == Arrow::Left {
                    open + count - 1
                } else {
                    open + 1
                } % count;
                self.toggle(next, window, cx);
                self.arrow(Arrow::Down, window, cx);
                return;
            }
            Arrow::Run => {
                let item = if in_sub {
                    sub.zip(self.sub_lit).and_then(|(sub, n)| sub.items.get(n))
                } else {
                    self.lit.and_then(|n| menu.items.get(n))
                };
                if let Some(MenuItem::Action { action, .. }) = item {
                    let action = action.boxed_clone();
                    self.close(window, cx);
                    window.dispatch_action(action, cx);
                }
                return;
            }
        }
        cx.notify();
    }

    /// For the test hooks: the menu open, the item lit in it, and the one lit in its submenu, by name.
    #[cfg(feature = "test-hooks")]
    pub fn hook_state(&self, cx: &gpui::App) -> serde_json::Value {
        let menus = cx.get_menus().unwrap_or_default();
        let menu = self.open.and_then(|n| menus.get(n));
        let lit = menu.zip(self.lit).and_then(|(m, n)| m.items.get(n));
        let sub_lit = match lit {
            Some(MenuItem::Submenu(sub)) => self.sub_lit.and_then(|n| sub.items.get(n)).map(item_name),
            _ => None,
        };
        serde_json::json!({
            "open": menu.map(|m| m.name.to_string()),
            "lit": lit.map(|i| item_name(i).to_string()),
            "sub_lit": sub_lit.map(|n| n.to_string()),
        })
    }

    /// One row: a check, the name, the shortcut; greyed when disabled. Runs the action and closes.
    fn action_row(
        id: SharedString,
        item: &MenuItem,
        lit: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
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
            .when_open(lit, &t)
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
        let lit = if top { self.lit } else { self.sub_lit };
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
                        .when_open(open || lit == Some(n), &t)
                        .child(check(false, &t))
                        .child(div().flex_1().child(sub.name.clone()))
                        .child(icon(Icon::CaretRight, px(12.), t.text_secondary))
                        .on_hover(cx.listener(move |bar, hovered: &bool, _, cx| {
                            if *hovered && bar.submenu != Some(n) {
                                bar.submenu = Some(n);
                                bar.lit = Some(n);
                                bar.sub_lit = None;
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
                    if let Some(row) = Self::action_row(id, item, lit == Some(n), window, cx) {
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

/// A key that moves through an open menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arrow {
    Up,
    Down,
    Left,
    Right,
    Run,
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
            .on_action(cx.listener(|bar, _: &MenuUp, window, cx| bar.arrow(Arrow::Up, window, cx)))
            .on_action(cx.listener(|bar, _: &MenuDown, window, cx| bar.arrow(Arrow::Down, window, cx)))
            .on_action(cx.listener(|bar, _: &MenuLeft, window, cx| bar.arrow(Arrow::Left, window, cx)))
            .on_action(cx.listener(|bar, _: &MenuRight, window, cx| bar.arrow(Arrow::Right, window, cx)))
            .on_action(cx.listener(|bar, _: &MenuRun, window, cx| bar.arrow(Arrow::Run, window, cx)))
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
                        bar.lit = None;
                        bar.sub_lit = None;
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

#[cfg(test)]
mod tests {
    use super::*;

    gpui::actions!(menu_bar_test, [Thing]);

    fn items() -> Vec<MenuItem> {
        vec![
            MenuItem::action("First", Thing),
            MenuItem::separator(),
            MenuItem::action("Greyed", Thing).disabled(true),
            MenuItem::submenu(Menu::new("Sub").items([MenuItem::action("Inner", Thing)])),
            MenuItem::action("Last", Thing),
        ]
    }

    #[test]
    fn the_arrows_skip_separators_and_greyed_items_and_wrap() {
        let items = items();
        assert_eq!(step(&items, None, false), Some(0));
        assert_eq!(
            step(&items, Some(0), false),
            Some(3),
            "past the separator and the greyed one"
        );
        assert_eq!(step(&items, Some(3), false), Some(4));
        assert_eq!(step(&items, Some(4), false), Some(0), "wraps");
        assert_eq!(step(&items, None, true), Some(4));
        assert_eq!(step(&items, Some(0), true), Some(4), "wraps up");
        assert_eq!(step(&items, Some(3), true), Some(0));
        let none_lit = [MenuItem::separator(), MenuItem::action("Greyed", Thing).disabled(true)];
        assert_eq!(step(&none_lit, None, false), None);
        assert_eq!(step(&[], None, false), None);
    }
}
