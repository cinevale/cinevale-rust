//! The main window: the header (logo, title, the features' buttons, Settings) over the stage, which shows the current
//! page with the features' overlays (the player) over it, and the toasts over everything. Esc goes back; Cmd+Q (Ctrl+Q elsewhere) quits.

use cv_app_api::{HeaderButton, Notices, PageId, PageSpec, ShowHome, StageCover, StagePage, ViewBuilder};
use cv_ui::{FONT_FAMILY, Icon, IconButtonSize, Theme, Toasts, icon_button, logo};
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, KeyBinding, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Window,
    actions, div, px,
};

use crate::settings_page::SettingsPage;

actions!(shell, [Back, Quit]);

/// The header's title shows only above this window width (the Qt app's rule).
pub const TITLE_MIN_WIDTH: f32 = 900.;

/// Binds the window's keys.
pub fn bind_keys(cx: &mut App) {
    // In the Shell context, not none: a binding without one outranks every view's own Esc (the player's dialogs).
    cx.bind_keys([KeyBinding::new("escape", Back, Some("Shell"))]);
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
    /// Shows the start page when the player asks (a new open, the mini player clicked).
    _show_home: gpui::Subscription,
}

impl Shell {
    /// The window's root, showing the start page, with the features' `pages` and header `buttons` (any order:
    /// sorted here) and the `overlays` over the stage. A button whose page no feature provides is dropped.
    pub fn new(
        settings: Entity<SettingsPage>,
        pages: Vec<PageSpec>,
        mut buttons: Vec<HeaderButton>,
        overlays: Vec<ViewBuilder>,
        cx: &mut Context<Self>,
    ) -> Self {
        buttons.retain(|b| pages.iter().any(|p| p.id == b.opens));
        cx.set_global(StagePage { home: true });
        buttons.sort_by_key(|b| b.order);
        Self {
            page: Page::Home,
            settings,
            pages: pages.into_iter().map(|spec| FeaturePage { spec, view: None }).collect(),
            buttons,
            overlays: overlays.into_iter().map(|b| (b, None)).collect(),
            toasts: cx.new(Toasts::new),
            focus: cx.focus_handle(),
            _cover: cx.observe_global::<StageCover>(|_, cx| cx.notify()),
            _notices: cx.observe_global::<Notices>(Self::show_notices),
            _show_home: cx.observe_global::<ShowHome>(|this, cx| this.show(Page::Home, cx)),
        }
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

    /// The toast showing, if any (for the test hooks).
    #[cfg(feature = "test-hooks")]
    pub fn toast(&self, cx: &App) -> Option<SharedString> {
        self.toasts.read(cx).current().cloned()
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
        bar.child(
            icon_button("header-settings", Icon::Gear, IconButtonSize::Normal, "Settings", cx)
                .on_click(cx.listener(|this, _, _, cx| this.toggle(Page::Settings, cx))),
        )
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

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Every view renders in the frame the root starts: positions from earlier frames stop counting.
        #[cfg(feature = "test-hooks")]
        cv_ui::test_ids::begin_frame(cx);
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
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.page_background())
            .font_family(FONT_FAMILY)
            .text_color(t.text_primary);
        let root = if cover.covered {
            // The picture fills the window; the header floats over it, without a background.
            root.child(stage.absolute().inset_0())
                .children(header.map(|h| div().absolute().top_0().left_0().right_0().child(h)))
        } else {
            root.children(header).child(stage.flex_1().min_h_0())
        };
        root.child(self.toasts.clone())
    }
}
