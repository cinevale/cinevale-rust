//! The main window: the header (logo, title, Settings) over the stage, which shows the current page, and the toasts
//! over everything. Esc goes back; Cmd+Q (Ctrl+Q elsewhere) quits.

use cv_ui::{FONT_FAMILY, Icon, IconButtonSize, Theme, Toasts, icon_button, logo};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement,
    KeyBinding, ParentElement, Render, StatefulInteractiveElement as _, Styled, Window, actions, div, px,
};

use crate::settings_page::SettingsPage;

actions!(shell, [Back, Quit]);

/// The header's title shows only above this window width (the Qt app's rule).
pub const TITLE_MIN_WIDTH: f32 = 900.;

/// Binds the window's keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", Back, None)]);
    #[cfg(target_os = "macos")]
    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([KeyBinding::new("ctrl-q", Quit, None)]);
}

/// What the stage shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The start page (the player and the library land here).
    Home,
    /// Settings.
    Settings,
}

/// The main window's root view.
pub struct Shell {
    page: Page,
    settings: Entity<SettingsPage>,
    toasts: Entity<Toasts>,
    focus: FocusHandle,
}

impl Shell {
    /// The window's root, showing the start page.
    pub fn new(settings: Entity<SettingsPage>, cx: &mut Context<Self>) -> Self {
        Self {
            page: Page::Home,
            settings,
            toasts: cx.new(Toasts::new),
            focus: cx.focus_handle(),
        }
    }

    /// Shows `page` on the stage.
    pub fn show(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        cx.notify();
    }

    /// Esc: back to the start page from wherever the stage is.
    fn back(&mut self, _: &Back, _: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Home {
            self.show(Page::Home, cx);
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
        let settings_open = self.page == Page::Settings;
        bar.child(div().flex_1()).child(
            icon_button("header-settings", Icon::Gear, IconButtonSize::Normal, cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    // The gear toggles Settings, as in the Qt app.
                    this.show(if settings_open { Page::Home } else { Page::Settings }, cx);
                },
            )),
        )
    }
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let stage = match self.page {
            Page::Home => div().flex_1(),
            Page::Settings => div().flex_1().min_h_0().child(self.settings.clone()),
        };
        div()
            .id("shell")
            .key_context("Shell")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::back))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.page_background())
            .font_family(FONT_FAMILY)
            .text_color(t.text_primary)
            .child(self.header(window, cx))
            .child(stage)
            .child(self.toasts.clone())
    }
}
