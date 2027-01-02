//! Settings ▸ Profile (`SettingsPage.qml:91-119`): the name other room members see. Shown only in builds with rooms;
//! saved as the `profile` section at each change (the newest save wins).

use cv_core::settings::SettingsSection;
use cv_ui::{FONT_FAMILY, TextField, TextFieldEvent, Theme};
use gpui::{
    AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement, Render, Styled, Subscription, Task,
    Window, div, px,
};
use serde::{Deserialize, Serialize};

/// The longest name: what peers show (`PeerName::MaxLength`), which they enforce too.
pub const MAX_USERNAME: usize = 24;

/// The `profile` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileSettings {
    /// The name shown to room members as `name (a1b2c3)`; empty shows only the key.
    pub username: String,
}

impl SettingsSection for ProfileSettings {
    const NAME: &'static str = "profile";

    fn validate(&mut self) -> Vec<cv_core::settings::Fix> {
        let clean = clean_name(&self.username);
        if clean == self.username {
            return Vec::new();
        }
        self.username = clean;
        vec![cv_core::settings::Fix::default_used(Self::NAME, "username")]
    }
}

/// A name as it's saved and sent: trimmed, at most [`MAX_USERNAME`] characters, no control characters.
#[must_use]
pub fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(MAX_USERNAME)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The Profile tab.
pub struct ProfileTab {
    field: Entity<TextField>,
    saving: Option<Task<()>>,
    _changes: Subscription,
}

impl ProfileTab {
    /// The tab showing `settings`.
    pub fn new(settings: &ProfileSettings, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| {
            let mut f = TextField::new("Anonymous", cx).max_chars(MAX_USERNAME);
            f.set_text(&settings.username, cx);
            f
        });
        let changes = cx.subscribe(&field, |this, _, e: &TextFieldEvent, cx| {
            if let TextFieldEvent::Changed(text) = e {
                this.save(text, cx);
            }
        });
        Self {
            field,
            saving: None,
            _changes: changes,
        }
    }

    fn save(&mut self, text: &str, cx: &mut Context<Self>) {
        let save = cv_app_api::save_settings(
            ProfileSettings {
                username: clean_name(text),
            },
            cx,
        );
        self.saving = Some(cx.spawn(async move |_, cx| {
            if let Err(e) = save.await {
                log::warn!("watch-party: profile not saved: {e}");
                cx.update(|cx| {
                    cv_app_api::notify_user("Couldn't save your name. Check the home folder can be written.", cx);
                });
            }
        }));
        cx.notify();
    }
}

impl Render for ProfileTab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let text = self.field.read(cx).text().trim().to_owned();
        let count = self.field.read(cx).text().chars().count();
        let about = if text.is_empty() {
            "Without a name, others see only your device ID.".to_owned()
        } else {
            format!("Others see you as “{text} (a1b2c3)”, where a1b2c3 is your device ID.")
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .max_w(px(480.))
            .font_family(FONT_FAMILY)
            .child(
                div()
                    .text_size(t.font_title)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_primary)
                    .pb(px(10.))
                    .child("Profile"),
            )
            .child(div().text_color(t.text_secondary).child("Username"))
            .child(self.field.clone())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(16.))
                    .text_size(t.font_small)
                    .text_color(t.text_tertiary)
                    .child(div().flex_1().child(about))
                    .child(format!("{count}/{MAX_USERNAME}")),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_trimmed_capped_and_free_of_control_characters() {
        assert_eq!(clean_name("  Sam  "), "Sam");
        assert_eq!(clean_name("a\u{7}b\nc"), "abc");
        assert_eq!(clean_name(&"é".repeat(40)).chars().count(), MAX_USERNAME);
        let mut s = ProfileSettings {
            username: " Sam\u{1b} ".into(),
        };
        assert_eq!(s.validate().len(), 1);
        assert_eq!(s.username, "Sam");
        assert!(s.validate().is_empty(), "a clean name needs no fix");
    }
}
