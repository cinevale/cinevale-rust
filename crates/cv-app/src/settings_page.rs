//! Settings: a title, a row of tabs, the open tab. A tab shows only when the build has something for it; features
//! add theirs as they land. The base build has About.
//!
//! When the settings file couldn't be used as written, the page says what was done about it (AGENTS.md section 8).

use cv_ui::{Theme, faded};
use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, px,
};

/// A Settings tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// The app, its licence and where it keeps its data.
    About,
}

impl Tab {
    /// The tabs this build has, in order.
    pub const ALL: &[Tab] = &[Tab::About];

    fn title(self) -> &'static str {
        match self {
            Tab::About => "About",
        }
    }
}

/// The Settings page.
pub struct SettingsPage {
    tab: Tab,
    home: SharedString,
    problems: Vec<SharedString>,
}

impl SettingsPage {
    /// The page for an app whose data is in `home`; `problems` are what loading the settings had to fix or refuse.
    #[must_use]
    pub fn new(home: SharedString, problems: Vec<SharedString>) -> Self {
        Self {
            tab: Tab::ALL.first().copied().unwrap_or(Tab::About),
            home,
            problems,
        }
    }

    fn about(&self, cx: &Context<Self>) -> gpui::Div {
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
    }
}

impl Render for SettingsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let tabs = Tab::ALL.iter().map(|&tab| {
            let selected = tab == self.tab;
            let hover = t.control_hover;
            div()
                .id(tab.title())
                .px(px(16.))
                .py(px(8.))
                .rounded_full()
                .cursor_pointer()
                .text_size(t.font_body)
                .when_selected(selected, &t)
                .hover(move |s| s.bg(hover))
                .child(tab.title())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab = tab;
                    cx.notify();
                }))
        });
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
        page.child(match self.tab {
            Tab::About => self.about(cx),
        })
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
