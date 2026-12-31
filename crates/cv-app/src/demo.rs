//! The demo feature (Cargo feature `demo`, for development only: never in a build for users). It uses every part of
//! the feature contract, so a change to the contract shows here first: its own settings section, a migration, a
//! service it provides and uses through [`Services`], a page with a header button, a Settings tab, and a shutdown.

use std::rc::Rc;

use cv_app_api::{
    Feature, HeaderButton, InitContext, InitError, Migration, PageSpec, Services, SettingsTabSpec, UiContributions,
};
use cv_core::settings::{Fix, SettingsSection};
use cv_ui::{Icon, Theme};
use gpui::{
    App, AppContext as _, Context, FontWeight, IntoElement, ParentElement, Render, SharedString, Styled, Window, div,
};
use serde::{Deserialize, Serialize};

/// A service the demo provides, looked up by its trait as other features would.
pub trait Greeting {
    /// The text to show.
    fn text(&self) -> SharedString;
}

struct SettingsGreeting(SharedString);

impl Greeting for SettingsGreeting {
    fn text(&self) -> SharedString {
        self.0.clone()
    }
}

/// The demo's section of `settings.toml`: `[demo] greeting = "..."`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DemoSettings {
    /// What its page says.
    pub greeting: String,
}

impl Default for DemoSettings {
    fn default() -> Self {
        Self {
            greeting: "Hello from the demo feature.".to_owned(),
        }
    }
}

impl SettingsSection for DemoSettings {
    const NAME: &'static str = "demo";

    fn validate(&mut self) -> Vec<Fix> {
        if self.greeting.chars().count() > 200 || self.greeting.trim().is_empty() {
            *self = Self::default();
            return vec![Fix::default_used(Self::NAME, "greeting")];
        }
        Vec::new()
    }
}

const MIGRATIONS: &[Migration] = &[Migration {
    id: "demo/0001-visit",
    sql: "CREATE TABLE demo_visit (at INTEGER NOT NULL) STRICT",
}];

/// The demo feature.
pub struct Demo;

impl Feature for Demo {
    fn id(&self) -> &'static str {
        "demo"
    }

    fn migrations(&self) -> &'static [Migration] {
        MIGRATIONS
    }

    fn init(&self, ctx: &mut InitContext<'_>, _cx: &mut App) -> Result<(), InitError> {
        let (settings, fixes) = ctx.settings.section::<DemoSettings>();
        for fix in fixes {
            log::warn!("{fix}");
        }
        ctx.services
            .provide::<dyn Greeting>(Rc::new(SettingsGreeting(settings.greeting.into())))
            .map_err(|e| InitError(e.to_string().into()))
    }

    fn ui(&self, services: &Services) -> UiContributions {
        let Some(greeting) = services.get::<dyn Greeting>() else {
            return UiContributions::default();
        };
        let page_text = greeting.text();
        UiContributions {
            pages: vec![PageSpec {
                id: "demo",
                view: Rc::new(move |_, cx| {
                    cx.new(|_| DemoPage {
                        text: page_text.clone(),
                    })
                    .into()
                }),
            }],
            header_buttons: vec![HeaderButton {
                opens: "demo",
                icon: Icon::Info,
                label: "Demo".into(),
                order: 900,
            }],
            settings_tabs: vec![SettingsTabSpec {
                title: "Demo".into(),
                order: 900,
                view: Rc::new(|_, cx| {
                    cx.new(|_| DemoPage {
                        text: "The demo feature's settings tab: it has nothing to set.".into(),
                    })
                    .into()
                }),
            }],
        }
    }

    fn shutdown(&self, _cx: &mut App) {
        log::info!("demo: shutting down");
    }
}

struct DemoPage {
    text: SharedString,
}

impl Render for DemoPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        div()
            .px(t.margin)
            .flex()
            .flex_col()
            .gap(t.gap)
            .child(
                div()
                    .text_size(t.font_title)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Demo"),
            )
            .child(
                div()
                    .text_size(t.font_body)
                    .text_color(t.text_secondary)
                    .child(self.text.clone()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_settings_fall_back_when_out_of_range() {
        let mut s = DemoSettings {
            greeting: "x".repeat(201),
        };
        assert_eq!(s.validate().len(), 1);
        assert_eq!(s, DemoSettings::default());
        let mut ok = DemoSettings {
            greeting: "Hi".to_owned(),
        };
        assert_eq!(ok.validate(), Vec::new());
    }

    #[test]
    fn its_migration_ids_follow_the_rule() {
        for m in Demo.migrations() {
            assert!(m.id.starts_with("demo/"), "{}", m.id);
        }
    }
}
