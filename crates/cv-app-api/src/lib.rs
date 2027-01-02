//! The one way a feature plugs into Cinevale (`communications/plans/app/foundation/PLAN.md` §4).
//!
//! Each feature is a crate with one type implementing [`Feature`]. The app collects the features built in, puts them
//! in order ([`order`]: a feature after the ones it implies), and for each: registers its database migrations, runs
//! [`Feature::init`] (where it registers [`Services`] and starts its owned work), and shows its
//! [`UiContributions`]. At quit it calls [`Feature::shutdown`] in reverse order.
//!
//! Features never import each other's crates (except where one implies another): they talk through service traits
//! registered in [`Services`].

pub mod media;
pub mod player;
mod services;
pub mod settings;
mod ui;

use std::rc::Rc;

use cv_core::home::AppHome;
use cv_core::settings::{Secrets, Settings};
pub use cv_net::{Net, NetError, Reach, Redirects, Request, Response};
use gpui::{App, SharedString};

pub use cv_db::{Db, DbError, Migration};
#[cfg(feature = "test-hooks")]
pub use serde_json;
pub use services::{ServiceError, Services};
pub use settings::{AppSettings, read_settings, save_settings};
pub use ui::{
    DockBadge, DockOpen, DockSpec, DockStatus, HeaderButton, MenuBuilder, MenusChanged, Notices, PageId, PageSpec,
    SettingsTabSpec, ShowHome, StageCover, StagePage, UiContributions, ViewBuilder, dock_open, notify_user,
    notify_user_as, notify_user_with, refresh_menus, set_dock_badge, set_dock_open, set_dock_status, show_home,
};

/// What [`Feature::init`] gets.
pub struct InitContext<'a> {
    /// The app's home folder.
    pub home: &'a AppHome,
    /// The settings: the feature reads and writes its own section.
    pub settings: &'a mut Settings,
    /// The secrets: the feature reads and writes only its own keys.
    pub secrets: &'a mut Secrets,
    /// Services provided by the features before this one, and where this one registers its own.
    pub services: &'a mut Services,
    /// The database, with every built feature's migrations applied; `None` when it couldn't be opened (a feature
    /// that needs it fails its `init` saying so).
    pub db: Option<&'a Db>,
    /// HTTP with the app's limits and rules; `None` when TLS couldn't be set up (a feature that needs it fails its
    /// `init` saying so).
    pub net: Option<&'a Net>,
    /// The app's async runtime, for a feature's own async work (owned tasks, stopped at its shutdown).
    pub runtime: &'a tokio::runtime::Handle,
}

/// Why a feature couldn't start. The app carries on without it and says why in Settings.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InitError(pub SharedString);

/// Asked before quitting, when a feature has something running the user should know about ("Stop playing on the
/// TV?").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuitPrompt {
    /// The question.
    pub title: SharedString,
    /// What quitting will do.
    pub message: SharedString,
}

/// A part of the app that a build can leave out.
pub trait Feature: 'static {
    /// Its name, as in the build's feature list (`watch-party`).
    fn id(&self) -> &'static str;

    /// The features it needs, started before it.
    fn implies(&self) -> &'static [&'static str] {
        &[]
    }

    /// Its database migrations, in order.
    fn migrations(&self) -> &'static [Migration] {
        &[]
    }

    /// Starts it, on the main thread: reads its settings, registers its services, starts its owned work.
    ///
    /// # Errors
    /// [`InitError`] when it can't start; the app runs without it and shows why.
    fn init(&self, ctx: &mut InitContext<'_>, cx: &mut App) -> Result<(), InitError>;

    /// What it adds to the window. Called once, after every feature's `init`.
    fn ui(&self, _services: &Services) -> UiContributions {
        UiContributions::default()
    }

    /// Whether closing the window should hide it instead of quitting (downloads running, the tray).
    fn keeps_running(&self, _cx: &App) -> bool {
        false
    }

    /// A question to ask before quitting, if quitting now would stop something the user cares about.
    fn quit_guard(&self, _cx: &App) -> Option<QuitPrompt> {
        None
    }

    /// Stops it at quit, quickly: features stop in reverse start order.
    fn shutdown(&self, _cx: &mut App) {}

    /// Test hooks: this feature's part of the app's state tree (`features.<id>`), for `state` and `wait`.
    #[cfg(feature = "test-hooks")]
    fn hook_state(&self, _cx: &App) -> Option<serde_json::Value> {
        None
    }

    /// Test hooks: runs this feature's command `<id>.<name>`; `None` when it has no such command.
    #[cfg(feature = "test-hooks")]
    fn hook_command(&self, _name: &str, _args: &[String], _cx: &mut App) -> Option<Result<serde_json::Value, String>> {
        None
    }
}

/// Why the features can't be put in order.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OrderError {
    /// Two features have the same id.
    #[error("two features are called {0}")]
    Duplicate(&'static str),
    /// A feature implies one that isn't built (the build's feature list is wrong).
    #[error("{feature} needs {missing}, which isn't in this build")]
    Missing {
        /// The feature.
        feature: &'static str,
        /// What it needs.
        missing: &'static str,
    },
    /// Features imply each other in a circle.
    #[error("{0} implies itself through other features")]
    Cycle(&'static str),
}

/// Puts features in start order: each after the ones it implies, otherwise in the order given.
///
/// # Errors
/// [`OrderError`] for a duplicate id, a missing implied feature, or a cycle.
pub fn order(features: &[Rc<dyn Feature>]) -> Result<Vec<Rc<dyn Feature>>, OrderError> {
    let ids: Vec<&'static str> = features.iter().map(|f| f.id()).collect();
    for (i, id) in ids.iter().enumerate() {
        if ids.iter().skip(i + 1).any(|other| other == id) {
            return Err(OrderError::Duplicate(id));
        }
    }
    for f in features {
        if let Some(missing) = f.implies().iter().find(|need| !ids.contains(need)) {
            return Err(OrderError::Missing {
                feature: f.id(),
                missing,
            });
        }
    }
    // Depth-first, keeping the given order among features that don't depend on each other.
    let mut ordered: Vec<Rc<dyn Feature>> = Vec::with_capacity(features.len());
    let mut visiting: Vec<&'static str> = Vec::new();
    for f in features {
        visit(f, features, &mut ordered, &mut visiting)?;
    }
    Ok(ordered)
}

/// Puts `f` in `ordered` after what it implies (depth-first); `visiting` catches cycles.
fn visit(
    f: &Rc<dyn Feature>,
    all: &[Rc<dyn Feature>],
    ordered: &mut Vec<Rc<dyn Feature>>,
    visiting: &mut Vec<&'static str>,
) -> Result<(), OrderError> {
    if ordered.iter().any(|o| o.id() == f.id()) {
        return Ok(());
    }
    if visiting.contains(&f.id()) {
        return Err(OrderError::Cycle(f.id()));
    }
    visiting.push(f.id());
    for need in f.implies() {
        if let Some(dep) = all.iter().find(|d| d.id() == *need) {
            visit(dep, all, ordered, visiting)?;
        }
    }
    visiting.pop();
    ordered.push(f.clone());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct F(&'static str, &'static [&'static str]);

    impl Feature for F {
        fn id(&self) -> &'static str {
            self.0
        }
        fn implies(&self) -> &'static [&'static str] {
            self.1
        }
        fn init(&self, _: &mut InitContext<'_>, _: &mut App) -> Result<(), InitError> {
            Ok(())
        }
    }

    fn ids(list: &[Rc<dyn Feature>]) -> Vec<&'static str> {
        list.iter().map(|f| f.id()).collect()
    }

    fn feats(list: &[(&'static str, &'static [&'static str])]) -> Vec<Rc<dyn Feature>> {
        list.iter()
            .map(|&(id, imp)| Rc::new(F(id, imp)) as Rc<dyn Feature>)
            .collect()
    }

    #[test]
    fn a_feature_starts_after_what_it_implies() {
        // The media manager implies the catalogue, local files and torrents; the catalogue implies the library.
        let list = feats(&[
            ("media-manager", &["movie-catalog", "local-files", "torrents"]),
            ("torrents", &[]),
            ("movie-catalog", &["media-library"]),
            ("local-files", &["media-library"]),
            ("media-library", &[]),
        ]);
        assert_eq!(
            ids(&order(&list).unwrap()),
            [
                "media-library",
                "movie-catalog",
                "local-files",
                "torrents",
                "media-manager"
            ]
        );
    }

    #[test]
    fn independent_features_keep_their_given_order() {
        let list = feats(&[("tray", &[]), ("watch-party", &[]), ("live-tv", &[])]);
        assert_eq!(ids(&order(&list).unwrap()), ["tray", "watch-party", "live-tv"]);
    }

    #[test]
    fn a_bad_feature_list_is_refused() {
        assert_eq!(
            order(&feats(&[("a", &[]), ("a", &[])])).err(),
            Some(OrderError::Duplicate("a"))
        );
        assert_eq!(
            order(&feats(&[("requests", &["media-manager"])])).err(),
            Some(OrderError::Missing {
                feature: "requests",
                missing: "media-manager"
            })
        );
        assert!(matches!(
            order(&feats(&[("a", &["b"]), ("b", &["a"])])),
            Err(OrderError::Cycle(_))
        ));
    }
}
