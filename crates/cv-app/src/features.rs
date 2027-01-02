//! The features this build has, and starting them (`foundation/PLAN.md` §4.1).
//!
//! Adding a feature to the app is one line in [`built`] (behind its Cargo feature) and one in `Cargo.toml`'s
//! `[features]`.

use std::rc::Rc;

use cv_app_api::{Db, Feature, InitContext, Migration, Net, Services, UiContributions, order};
use cv_core::home::AppHome;
use cv_core::settings::{Secrets, Settings};
use gpui::{App, SharedString};

/// Every feature compiled into this build, in the order they're listed (start order is worked out by [`start`]).
#[must_use]
pub fn built() -> Vec<Rc<dyn Feature>> {
    vec![
        // The player is always built, and first: the others find it as a service.
        Rc::new(cv_player::PlayerFeature::default()),
        #[cfg(feature = "demo")]
        Rc::new(crate::demo::Demo::from_env()),
        #[cfg(feature = "watch-party")]
        Rc::new(cv_watch_party::app::WatchParty::default()),
    ]
}

/// The features that started, their services and what they add to the window.
pub struct Started {
    /// In start order; shut down in reverse.
    pub features: Vec<Rc<dyn Feature>>,
    /// Every service they registered.
    pub services: Services,
    /// Their pages, header buttons and Settings tabs, together.
    pub ui: UiContributions,
    /// What went wrong, for Settings and the log.
    pub problems: Vec<SharedString>,
}

/// Every built feature's migrations, in start order (a feature's after those of the features it implies). A broken
/// feature list gives none: [`start`] then starts nothing and says why.
#[must_use]
pub fn migrations(features: &[Rc<dyn Feature>]) -> Vec<Migration> {
    order(features).map_or_else(
        |_| Vec::new(),
        |list| list.iter().flat_map(|f| f.migrations().iter().copied()).collect(),
    )
}

/// Starts `features` in order. A feature that can't start is left out (and so are those that imply it), and why is
/// reported; the rest carry on.
#[allow(
    clippy::too_many_arguments,
    reason = "each is one piece of InitContext, passed straight through"
)]
pub fn start(
    features: &[Rc<dyn Feature>],
    home: &AppHome,
    settings: &mut Settings,
    secrets: &mut Secrets,
    db: Option<&Db>,
    net: Option<&Net>,
    runtime: &tokio::runtime::Handle,
    cx: &mut App,
) -> Started {
    let mut services = Services::new();
    let (started, problems) = start_with(features, |feature| {
        let mut ctx = InitContext {
            home,
            settings,
            secrets,
            services: &mut services,
            db,
            net,
            runtime,
        };
        feature.init(&mut ctx, cx).map_err(|e| e.to_string())
    });
    let mut ui = UiContributions::default();
    for feature in &started {
        let more = feature.ui(&services);
        ui.pages.extend(more.pages);
        ui.header_buttons.extend(more.header_buttons);
        ui.settings_tabs.extend(more.settings_tabs);
        ui.overlays.extend(more.overlays);
        ui.menus.extend(more.menus);
        // One dock per window: the first feature's.
        ui.dock = ui.dock.or(more.dock);
    }
    for p in &problems {
        log::warn!("{p}");
    }
    Started {
        features: started,
        services,
        ui,
        problems,
    }
}

/// The start rules, apart from GPUI: orders the features, calls `init` for each whose implied features started,
/// and returns the started ones (in start order) and the problems.
fn start_with(
    features: &[Rc<dyn Feature>],
    mut init: impl FnMut(&Rc<dyn Feature>) -> Result<(), String>,
) -> (Vec<Rc<dyn Feature>>, Vec<SharedString>) {
    let mut problems: Vec<SharedString> = Vec::new();
    let mut started: Vec<Rc<dyn Feature>> = Vec::new();
    let ordered = match order(features) {
        Ok(list) => list,
        Err(e) => {
            // A broken feature list is a build mistake; the app still runs, as the plain player.
            problems.push(format!("This build's features don't fit together ({e}), so none were started.").into());
            Vec::new()
        }
    };
    for feature in ordered {
        if let Some(missing) = feature
            .implies()
            .iter()
            .find(|need| !started.iter().any(|s| s.id() == **need))
        {
            problems.push(format!("{} didn't start because {missing} couldn't.", feature.id()).into());
            continue;
        }
        match init(&feature) {
            Ok(()) => {
                log::info!("started {}", feature.id());
                started.push(feature);
            }
            Err(e) => problems.push(format!("{} couldn't start: {e}", feature.id()).into()),
        }
    }
    (started, problems)
}

/// The order features stop in: the reverse of their start order.
fn stop_order(features: &[Rc<dyn Feature>]) -> impl Iterator<Item = &Rc<dyn Feature>> {
    features.iter().rev()
}

/// Stops the started features in reverse start order.
pub fn shut_down(features: &[Rc<dyn Feature>], cx: &mut App) {
    for f in stop_order(features) {
        f.shutdown(cx);
        log::info!("stopped {}", f.id());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cv_app_api::InitError;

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

    fn f(id: &'static str, implies: &'static [&'static str]) -> Rc<dyn Feature> {
        Rc::new(F(id, implies))
    }

    fn ids(list: &[Rc<dyn Feature>]) -> Vec<&'static str> {
        list.iter().map(|f| f.id()).collect()
    }

    #[test]
    fn a_failed_feature_is_left_out_with_what_needs_it_and_the_rest_start() {
        let list = vec![
            f("requests", &["manager"]),
            f("manager", &["torrents"]),
            f("torrents", &[]),
            f("library", &[]),
        ];
        let mut tried = Vec::new();
        let (started, problems) = start_with(&list, |feature| {
            tried.push(feature.id());
            if feature.id() == "torrents" {
                Err("no disk".to_owned())
            } else {
                Ok(())
            }
        });
        assert_eq!(
            tried,
            ["torrents", "library"],
            "what implies a failed feature isn't tried"
        );
        assert_eq!(ids(&started), ["library"]);
        assert_eq!(
            problems,
            [
                SharedString::from("torrents couldn't start: no disk"),
                "manager didn't start because torrents couldn't.".into(),
                "requests didn't start because manager couldn't.".into(),
            ]
        );
    }

    #[test]
    fn features_stop_in_reverse_start_order() {
        let (started, problems) = start_with(&[f("b", &["a"]), f("a", &[]), f("c", &[])], |_| Ok(()));
        assert_eq!(problems, Vec::<SharedString>::new());
        assert_eq!(ids(&started), ["a", "b", "c"]);
        assert_eq!(
            stop_order(&started).map(|f| f.id()).collect::<Vec<_>>(),
            ["c", "b", "a"]
        );
    }

    #[test]
    fn a_broken_feature_list_starts_nothing_and_says_so() {
        let mut tried = 0;
        let (started, problems) = start_with(&[f("a", &["b"]), f("b", &["a"])], |_| {
            tried += 1;
            Ok(())
        });
        assert!(started.is_empty() && tried == 0);
        assert_eq!(problems.len(), 1);
    }
}
