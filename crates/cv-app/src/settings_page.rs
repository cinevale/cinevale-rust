//! Settings: a title, a row of tabs, the open tab, and Back (as Escape). A tab shows only when the build has something for it: features add
//! theirs ([`cv_app_api::SettingsTabSpec`]), and About is always last.
//!
//! When the settings file couldn't be used as written, or a feature couldn't start, the page says so (AGENTS.md
//! section 8).

use cv_app_api::{SettingsTabSpec, ViewBuilder};
use cv_ui::{ButtonKind, Theme, button, faded};
use gpui::{
    AnyView, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, px,
};

/// One tab: a feature's, built the first time it's opened, or About.
enum Content {
    Feature { build: ViewBuilder, view: Option<AnyView> },
    About,
}

struct Tab {
    title: SharedString,
    content: Content,
}

/// The Settings page.
pub struct SettingsPage {
    tabs: Vec<Tab>,
    open: usize,
    home: SharedString,
    problems: Vec<SharedString>,
}

impl SettingsPage {
    /// The page for an app whose data is in `home`, with the features' `tabs` (any order: sorted here) before About;
    /// `problems` are what loading the settings or starting the features had to refuse.
    #[must_use]
    pub fn new(home: SharedString, mut tabs: Vec<SettingsTabSpec>, problems: Vec<SharedString>) -> Self {
        tabs.sort_by_key(|t| t.order);
        let mut all: Vec<Tab> = tabs
            .into_iter()
            .map(|t| Tab {
                title: t.title,
                content: Content::Feature {
                    build: t.view,
                    view: None,
                },
            })
            .collect();
        all.push(Tab {
            title: "About".into(),
            content: Content::About,
        });
        Self {
            tabs: all,
            open: 0,
            home,
            problems,
        }
    }

    /// Opens on About (Help ▸ About Cinevale).
    pub fn show_about(&mut self) {
        self.open = self.tabs.len().saturating_sub(1);
    }

    /// Opens on the first tab (Settings…).
    pub fn show_first(&mut self) {
        self.open = 0;
    }

    fn about(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let t = *Theme::get(cx);
        let para = |text: SharedString| div().text_size(t.font_body).text_color(t.text_secondary).child(text);
        div()
            .flex()
            .flex_col()
            .gap(t.gap)
            .child(
                div()
                    .text_size(t.font_body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_primary)
                    .child(format!("Cinevale {}", env!("CARGO_PKG_VERSION"))),
            )
            .child(para(
                "Free software under the GNU General Public License, version 3. You build it yourself from its source."
                    .into(),
            ))
            .child(para(
                format!("Your settings and data are kept in {}.", self.home).into(),
            ))
            .child(para(
                "Be Vietnam Pro: SIL Open Font License 1.1. Phosphor icons: MIT License.".into(),
            ))
            .into_any_element()
    }

    /// The open tab's content, building a feature's view the first time.
    fn content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(tab) = self.tabs.get_mut(self.open) else {
            return div().into_any_element();
        };
        match &mut tab.content {
            Content::Feature { build, view } => {
                view.get_or_insert_with(|| build(window, cx)).clone().into_any_element()
            }
            Content::About => self.about(cx),
        }
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                let hover = t.control_hover;
                cv_ui::tracked_div(("settings-tab", i))
                    .px(px(16.))
                    .py(px(8.))
                    .rounded_full()
                    .cursor_pointer()
                    .text_size(t.font_body)
                    .when_selected(i == self.open, &t)
                    .hover(move |s| s.bg(hover))
                    .child(tab.title.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open = i;
                        cx.notify();
                    }))
            })
            .collect();
        let mut page = div()
            .id("settings")
            .size_full()
            .overflow_y_scroll()
            .px(t.margin)
            .pb(t.margin)
            .flex()
            .flex_col()
            .gap(t.row_gap)
            .child(
                div()
                    .text_size(t.font_title)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Settings"),
            )
            .child(div().flex().flex_row().gap(px(8.)).children(tabs));
        if !self.problems.is_empty() {
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(t.gap)
                    .rounded(t.radius_tile)
                    .border_1()
                    .border_color(faded(t.danger, 0.5))
                    .children(
                        self.problems
                            .iter()
                            .map(|p| div().text_size(t.font_body).text_color(t.danger).child(p.clone())),
                    ),
            );
        }
        page.child(self.content(window, cx)).child(
            div().flex().flex_row().child(
                button("settings-back", "Back", None, ButtonKind::Secondary, cx)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::shell::Back), cx)),
            ),
        )
    }
}

/// How a tab looks when selected or not.
trait TabLook {
    fn when_selected(self, selected: bool, t: &Theme) -> Self;
}

impl TabLook for gpui::Stateful<gpui::Div> {
    fn when_selected(self, selected: bool, t: &Theme) -> Self {
        if selected {
            self.bg(t.surface)
                .border_1()
                .border_color(t.divider)
                .text_color(t.text_primary)
        } else {
            self.text_color(t.text_secondary)
        }
    }
}
