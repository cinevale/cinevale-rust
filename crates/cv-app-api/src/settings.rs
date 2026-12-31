//! The app's settings after start: a feature reads its own section and saves it from its Settings tab. Saves run off
//! the UI thread (the file is written whole, synced and renamed, `cv_core::settings`); the last one asked for wins,
//! whatever order they finish in.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use cv_core::settings::{Settings, SettingsSection};
use gpui::{App, Global, Task};

/// The settings, shared with the saves running in the background.
#[derive(Clone)]
pub struct AppSettings {
    inner: Arc<Mutex<Shared>>,
    next: u64,
}

struct Shared {
    settings: Settings,
    /// The newest save written, by section: an older one finishing late is skipped.
    written: HashMap<&'static str, u64>,
}

impl Global for AppSettings {}

impl AppSettings {
    /// The settings the app loaded, for the features to use after start.
    #[must_use]
    pub fn new(settings: Settings) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Shared {
                settings,
                written: HashMap::new(),
            })),
            next: 0,
        }
    }
}

/// The section `S` as saved (its default, fixed values included, when there are no settings).
#[must_use]
pub fn read_settings<S: SettingsSection>(cx: &App) -> S {
    cx.try_global::<AppSettings>().map_or_else(S::default, |app| {
        app.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .settings
            .section::<S>()
            .0
    })
}

/// Saves `value` as the section `S`, off the UI thread. The task says whether it was written ("Settings can't be
/// saved" otherwise, for the user).
pub fn save_settings<S: SettingsSection + Send + 'static>(value: S, cx: &mut App) -> Task<Result<(), String>> {
    let Some(app) = cx.try_global::<AppSettings>().cloned() else {
        return Task::ready(Err("Settings aren't available.".to_owned()));
    };
    let seq = app.next;
    cx.global_mut::<AppSettings>().next += 1;
    cx.background_executor().spawn(async move {
        let mut shared = app.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if shared.written.get(S::NAME).is_some_and(|&newer| newer > seq) {
            return Ok(());
        }
        shared.written.insert(S::NAME, seq);
        shared.settings.save_section(&value).map_err(|e| e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct Section {
        on: bool,
        count: u32,
    }

    impl SettingsSection for Section {
        const NAME: &'static str = "test-section";
    }

    #[gpui::test]
    async fn the_last_save_wins_and_reads_see_it(cx: &mut gpui::TestAppContext) {
        let dir = std::env::temp_dir().join(format!("cv-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        cx.update(|cx| cx.set_global(AppSettings::new(Settings::load_from(path.clone()))));
        assert_eq!(cx.update(|cx| read_settings::<Section>(cx)), Section::default());
        let saves: Vec<_> = (1..=20)
            .map(|n| {
                cx.update(|cx| {
                    save_settings(
                        Section {
                            on: n % 2 == 0,
                            count: n,
                        },
                        cx,
                    )
                })
            })
            .collect();
        for save in saves {
            save.await.unwrap();
        }
        let read = cx.update(|cx| read_settings::<Section>(cx));
        assert_eq!(read, Section { on: true, count: 20 }, "the last asked for");
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("count = 20"), "{written}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
