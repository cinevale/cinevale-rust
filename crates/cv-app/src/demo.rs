//! The demo feature (Cargo feature `demo`, for development only: never in a build for users). It uses every part of
//! the feature contract, so a change to the contract shows here first: its own settings section, a migration, a
//! service it provides and uses through [`Services`], a page with a header button, a Settings tab, and a shutdown.

use std::cell::RefCell;
use std::rc::Rc;

use cv_app_api::{
    Db, Feature, HeaderButton, InitContext, InitError, Migration, PageSpec, Services, SettingsTabSpec, UiContributions,
};
use cv_core::settings::{Fix, SettingsSection};
use cv_ui::{Icon, Theme};
use gpui::{
    App, AppContext as _, Context, FontWeight, IntoElement, ParentElement, Render, SharedString, Styled, Task, Window,
    div,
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

/// The demo feature. It keeps the database handle `init` gives it, for its page.
#[derive(Default)]
pub struct Demo {
    db: RefCell<Option<Db>>,
    /// Work started by the test commands (a database call, a request), owned here like a real feature's work.
    #[cfg(feature = "test-hooks")]
    test_work: test_work::TestWork,
    /// The room stand-in, in test builds with `CINEVALE_DEMO_SYNC` set.
    #[cfg(feature = "test-hooks")]
    room: Option<Rc<DemoRoom>>,
    /// Stand-ins for web videos, channels, linked titles and downloads, when `CINEVALE_DEMO_MEDIA` names a clip.
    #[cfg(feature = "test-hooks")]
    media: Option<Rc<crate::demo_media::DemoMedia>>,
}

impl Demo {
    /// The demo, with the room stand-in when `CINEVALE_DEMO_SYNC` asks for it (test builds).
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            #[cfg(feature = "test-hooks")]
            room: DemoRoom::from_env(),
            #[cfg(feature = "test-hooks")]
            media: crate::demo_media::DemoMedia::from_env(),
            ..Self::default()
        }
    }
}

/// A stand-in for a room (`watch-party`), for testing that the player sends the user's playback to one
/// (`CINEVALE_DEMO_SYNC=control`: it notes each call and applies it to the player, as a room does; `watch`: this
/// viewer may not control; `free`: free play, where this viewer may sync to the host).
#[cfg(feature = "test-hooks")]
pub struct DemoRoom {
    control: bool,
    free: bool,
    calls: RefCell<Vec<String>>,
    player: RefCell<Option<Rc<dyn cv_app_api::player::PlayerApi>>>,
}

#[cfg(feature = "test-hooks")]
impl DemoRoom {
    fn from_env() -> Option<Rc<Self>> {
        let mode = std::env::var("CINEVALE_DEMO_SYNC").ok()?;
        Some(Rc::new(Self {
            control: mode == "control",
            free: mode == "free",
            calls: RefCell::new(Vec::new()),
            player: RefCell::new(None),
        }))
    }

    fn note(&self, call: String) -> Option<Rc<dyn cv_app_api::player::PlayerApi>> {
        self.calls.borrow_mut().push(call);
        self.player.borrow().clone()
    }
}

#[cfg(feature = "test-hooks")]
impl cv_app_api::player::PlaybackSync for DemoRoom {
    fn play(&self, cx: &mut App) {
        if let Some(player) = self.note("play".to_owned()) {
            player.play(cx);
        }
    }

    fn pause(&self, cx: &mut App) {
        if let Some(player) = self.note("pause".to_owned()) {
            player.pause(cx);
        }
    }

    fn seek(&self, to: std::time::Duration, cx: &mut App) {
        if let Some(player) = self.note(format!("seek {}", to.as_millis())) {
            player.seek(to, cv_app_api::player::SeekMode::Exact, cx);
        }
    }

    fn set_rate(&self, rate: f64, cx: &mut App) {
        if let Some(player) = self.note(format!("rate {rate}")) {
            // A rate the player gave: in range.
            let _ = player.set_speed(rate, cx);
        }
    }

    fn sync_to_host(&self, _cx: &mut App) {
        self.calls.borrow_mut().push("sync".to_owned());
    }

    fn view(&self, _cx: &App) -> cv_app_api::player::SyncView {
        cv_app_api::player::SyncView {
            in_room: true,
            playing: false,
            rate: 1.0,
            can_control: self.control,
            can_sync_to_host: self.free,
            notice: if self.free {
                Some("Free play: you're on your own".to_owned())
            } else {
                (!self.control).then(|| "Only the host controls playback here.".to_owned())
            },
            open_hint: None,
        }
    }
}

/// The pause screen's card, as `media-library` will give one: what's playing, a fact, an overview.
struct DemoPauseCard;

impl cv_app_api::player::PauseScreenSource for DemoPauseCard {
    fn card(
        &self,
        media: &cv_app_api::player::MediaInfo,
        _cx: &mut App,
    ) -> gpui::Task<Option<cv_app_api::player::PauseCard>> {
        gpui::Task::ready(Some(cv_app_api::player::PauseCard {
            logo: None,
            title: media.title.clone(),
            episode: None,
            facts: vec!["Demo".to_owned()],
            description: Some("The demo feature's card: the media library gives the real one.".to_owned()),
        }))
    }
}

impl Feature for Demo {
    fn id(&self) -> &'static str {
        "demo"
    }

    fn migrations(&self) -> &'static [Migration] {
        MIGRATIONS
    }

    fn init(&self, ctx: &mut InitContext<'_>, _cx: &mut App) -> Result<(), InitError> {
        *self.db.borrow_mut() = ctx.db.cloned();
        #[cfg(feature = "test-hooks")]
        self.test_work.set_net(ctx.net.cloned());
        let (settings, fixes) = ctx.settings.section::<DemoSettings>();
        for fix in fixes {
            log::warn!("{fix}");
        }
        ctx.services
            .provide_many::<dyn cv_app_api::player::PauseScreenSource>(Rc::new(DemoPauseCard));
        #[cfg(feature = "test-hooks")]
        if let Some(room) = &self.room {
            ctx.services
                .provide::<dyn cv_app_api::player::PlaybackSync>(room.clone())
                .map_err(|e| InitError(e.to_string().into()))?;
        }
        #[cfg(feature = "test-hooks")]
        if let Some(media) = &self.media {
            use crate::demo_media::{DemoChannels, DemoDownloads, DemoTitles, DemoVideos};
            let provided = ctx
                .services
                .provide::<dyn cv_app_api::media::TitleLinks>(Rc::new(DemoTitles(media.clone())))
                .and_then(|()| {
                    ctx.services
                        .provide::<dyn cv_app_api::media::DownloadClient>(Rc::new(DemoDownloads(media.clone())))
                })
                .and_then(|()| {
                    ctx.services
                        .provide::<dyn cv_app_api::media::LiveChannels>(Rc::new(DemoChannels(media.clone())))
                })
                .and_then(|()| {
                    ctx.services
                        .provide::<dyn cv_app_api::media::WebVideos>(Rc::new(DemoVideos(media.clone())))
                });
            provided.map_err(|e| InitError(e.to_string().into()))?;
        }
        ctx.services
            .provide::<dyn Greeting>(Rc::new(SettingsGreeting(settings.greeting.into())))
            .map_err(|e| InitError(e.to_string().into()))
    }

    fn ui(&self, services: &Services) -> UiContributions {
        #[cfg(feature = "test-hooks")]
        if let Some(room) = &self.room {
            *room.player.borrow_mut() = services.get::<dyn cv_app_api::player::PlayerApi>();
        }
        #[cfg(feature = "test-hooks")]
        if let Some(media) = &self.media {
            media.set_player(services.get::<dyn cv_app_api::player::PlayerApi>());
        }
        let Some(greeting) = services.get::<dyn Greeting>() else {
            return UiContributions::default();
        };
        let page_text = greeting.text();
        UiContributions {
            pages: vec![PageSpec {
                id: "demo",
                view: {
                    let db = self.db.borrow().clone();
                    Rc::new(move |_, cx| {
                        let (text, db) = (page_text.clone(), db.clone());
                        cx.new(|cx| DemoPage::new(text, db, cx)).into()
                    })
                },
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
                    cx.new(|cx| {
                        DemoPage::new(
                            "The demo feature's settings tab: it has nothing to set.".into(),
                            None,
                            cx,
                        )
                    })
                    .into()
                }),
            }],
            overlays: Vec::new(),
            menus: Vec::new(),
            dock: None,
        }
    }

    fn shutdown(&self, _cx: &mut App) {
        log::info!("demo: shutting down");
        #[cfg(feature = "test-hooks")]
        self.test_work.stop();
    }

    #[cfg(feature = "test-hooks")]
    fn hook_state(&self, _cx: &App) -> Option<cv_app_api::serde_json::Value> {
        Some(cv_app_api::serde_json::json!({
            "database": self.db.borrow().is_some(),
            "database_busy": self.test_work.database_busy(),
            "room_calls": self.room.as_ref().map(|r| r.calls.borrow().clone()),
            "media": self.media.as_ref().map(|m| cv_app_api::serde_json::json!({
                "opened": m.opened.borrow().clone(),
                "added": m.added.borrow().clone(),
                "linked": m.linked.borrow().len(),
                "finished": m.finished.get(),
                "size": m.clip_size(),
            })),
        }))
    }

    #[cfg(feature = "test-hooks")]
    fn hook_command(
        &self,
        name: &str,
        args: &[String],
        cx: &mut App,
    ) -> Option<Result<cv_app_api::serde_json::Value, String>> {
        use cv_app_api::serde_json::json;
        let arg = || args.first().map_or("", String::as_str);
        Some(match name {
            "echo" => Ok(json!(args)),
            "busy_db" => {
                let db = self.db.borrow().clone();
                self.test_work.busy_database(db, arg(), cx).map(|()| json!(null))
            }
            "hang_net" => self.test_work.hang_request(arg(), cx).map(|()| json!(null)),
            // The stand-ins: open a web video or a channel by id, the linked title's file; finish the downloads.
            "webvideo" | "channel" | "title" | "finish" => {
                let Some(media) = self.media.clone() else {
                    return Some(Err("set CINEVALE_DEMO_MEDIA to a clip".to_owned()));
                };
                let opened = match name {
                    "webvideo" => arg()
                        .parse::<cv_core::ids::VideoId>()
                        .map_err(|e| e.to_string())
                        .and_then(|id| {
                            cv_app_api::media::WebVideos::open(&crate::demo_media::DemoVideos(media), &id, cx)
                                .map_err(|m| m.to_string())
                        }),
                    "channel" => arg()
                        .parse::<cv_core::ids::ChannelId>()
                        .map_err(|e| e.to_string())
                        .and_then(|id| {
                            cv_app_api::media::LiveChannels::open(&crate::demo_media::DemoChannels(media), &id, 0, cx)
                                .map_err(|m| m.to_string())
                        }),
                    "title" => media.open_title(cx).map_err(|m| m.to_string()),
                    _ => {
                        media.finished.set(true);
                        Ok(())
                    }
                };
                opened.map(|()| json!(null))
            }
            _ => return None,
        })
    }
}

struct DemoPage {
    text: SharedString,
    /// How many times the page was opened, from the database; `None` until the query answers (or without one).
    visits: Option<i64>,
    /// Recording this visit: owned by the page, dropped with it.
    _visit: Option<Task<()>>,
}

impl DemoPage {
    /// The page; with a database, it records this visit and reads the count, without blocking the window.
    fn new(text: SharedString, db: Option<Db>, cx: &mut Context<Self>) -> Self {
        let visit = db.map(|db| {
            cx.spawn(async move |this, cx| {
                let count = db
                    .call(|c| {
                        c.execute("INSERT INTO demo_visit (at) VALUES (unixepoch('subsec') * 1000)", [])?;
                        c.query_row("SELECT count(*) FROM demo_visit", [], |r| r.get::<_, i64>(0))
                    })
                    .await;
                match count {
                    // The page may be gone by now; then there's nothing to show it on.
                    Ok(n) => {
                        let _ = this.update(cx, |page, cx| {
                            page.visits = Some(n);
                            cx.notify();
                        });
                    }
                    Err(e) => log::warn!("demo: {e}"),
                }
            })
        });
        Self {
            text,
            visits: None,
            _visit: visit,
        }
    }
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
            .children(self.visits.map(|n| {
                div()
                    .text_size(t.font_body)
                    .text_color(t.text_tertiary)
                    .child(format!("Opened {n} times (from the database)."))
            }))
    }
}

/// Work the end-to-end tests start, to quit while it runs (`cv-app/tests/hooks.rs`). Test builds only.
#[cfg(feature = "test-hooks")]
mod test_work {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use cv_app_api::{Db, Net, Reach, Request};
    use gpui::{App, Task};

    /// Owner: the demo feature; its tasks are dropped with it, at quit.
    #[derive(Default)]
    pub struct TestWork {
        net: RefCell<Option<Net>>,
        busy: Arc<AtomicBool>,
        tasks: RefCell<Vec<Task<()>>>,
    }

    impl TestWork {
        pub fn set_net(&self, net: Option<Net>) {
            *self.net.borrow_mut() = net;
        }

        /// Drops the tasks: what waits on them stops waiting (the work itself is stopped by its owner: the
        /// database thread finishes the call, the runtime drops the request).
        pub fn stop(&self) {
            self.tasks.borrow_mut().clear();
        }

        /// Whether a `busy_db` call is running on the database thread now.
        pub fn database_busy(&self) -> bool {
            self.busy.load(Ordering::SeqCst)
        }

        /// Holds the database thread for `ms` milliseconds.
        pub fn busy_database(&self, db: Option<Db>, ms: &str, cx: &mut App) -> Result<(), String> {
            let db = db.ok_or("no database")?;
            let ms: u64 = ms
                .parse()
                .map_err(|_| format!("busy_db takes milliseconds, not {ms:?}"))?;
            let busy = self.busy.clone();
            self.tasks.borrow_mut().push(cx.background_executor().spawn(async move {
                let result = db
                    .call(move |_| {
                        busy.store(true, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(ms));
                        busy.store(false, Ordering::SeqCst);
                        Ok(())
                    })
                    .await;
                if let Err(e) = result {
                    log::info!("demo: busy_db: {e}");
                }
            }));
            Ok(())
        }

        /// Starts a request to `url` (a server that never answers, in the tests).
        pub fn hang_request(&self, url: &str, cx: &mut App) -> Result<(), String> {
            let net = self.net.borrow().clone().ok_or("no network")?;
            let request =
                Request::get(url, 1024, Duration::from_secs(300), Reach::UserConfigured).map_err(|e| e.to_string())?;
            self.tasks.borrow_mut().push(cx.background_executor().spawn(async move {
                if let Err(e) = net.fetch(request).await {
                    log::info!("demo: hang_net: {e}");
                }
            }));
            Ok(())
        }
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
        for m in Demo::default().migrations() {
            assert!(m.id.starts_with("demo/"), "{}", m.id);
        }
    }
}
