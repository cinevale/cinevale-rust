//! The watch-party feature in the app (PLAN.md sections 3.10 and 3.13): [`WatchParty`] starts one [`RoomService`],
//! which runs at most one room (its actor on the app's tokio runtime), brings the room's events to the main thread,
//! and drives the player through [`SyncCore`] on a 500 ms tick. It's the player's [`PlaybackSync`]: while we're in a
//! room the bar's play, pause, seek and speed go through it.
//!
//! Owner: the feature owns the service entity; the service owns the room's event task (dropping it drops the
//! [`Room`], which stops the actor), its tick task and its player subscription. Each create or join bumps a
//! generation, so a late event from an earlier room is dropped. Main thread only; the room's network work happens on
//! the tokio runtime, and nothing here waits on it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::Duration;

use cv_app_api::media::{
    DownloadClient, LiveChannels, OpenDownloadError, RoomShare, ShareOffer, TitleLinks, WebVideos,
};
use cv_app_api::player::{
    CachePolicy, MediaIdentity, OpenOptions, PlaybackSync, PlayerApi, PlayerEvent, RecordKind, SeekMode, Source,
    SyncView,
};
use cv_app_api::{
    Db, DockSpec, Feature, InitContext, InitError, Migration, Services, SettingsTabSpec, UiContributions,
};
use cv_core::error::UserMessage;
use cv_core::ids::InfoHash;
use cv_room_protocol::code::InviteCode;
use cv_room_protocol::keys::Secret32;
use cv_room_protocol::ledger::{InvitePolicy, MediaPolicy, MemberKey, RoomOptions};
use cv_room_protocol::media::{Channel, Control, MediaFile, MediaSource, Share};
use gpui::{App, AppContext as _, Context, Entity, Subscription, Task};

use crate::engine::{Room, RoomCommand, RoomEvent, RoomHandle};
use crate::share::{Follower, Pending};
use crate::sync::{Action, PlayerView, RoomView, SyncCore, TICK, held_buffering};
use crate::transport::peeroxide::{Dht, PeeroxideTransport};

/// Shown when the identity file can't be read (PLAN.md section 3.12).
pub const IDENTITY_BROKEN: &str = "Your room identity file can't be read; move it away to start with a new identity";
/// Chat kept for the room panel; older lines go.
const CHAT_KEPT: usize = 500;

/// The player's service, set once every feature has started; shared by the feature and its room service.
type PlayerCell = Rc<RefCell<Option<Rc<dyn PlayerApi>>>>;

/// Other features' services the room uses, each optional (PLAN.md section 3.11); set once every feature has started.
#[derive(Default, Clone)]
struct Providers {
    titles: Option<Rc<dyn TitleLinks>>,
    downloads: Option<Rc<dyn DownloadClient>>,
    channels: Option<Rc<dyn LiveChannels>>,
    videos: Option<Rc<dyn WebVideos>>,
}

type ProvidersCell = Rc<RefCell<Providers>>;

/// How often offers taken are checked for a finished download (and once shortly after start).
const RESUME_EVERY: Duration = Duration::from_secs(30);

/// The watch-party feature.
#[derive(Default)]
pub struct WatchParty {
    service: RefCell<Option<Entity<RoomService>>>,
    player: PlayerCell,
    providers: ProvidersCell,
}

impl Feature for WatchParty {
    fn id(&self) -> &'static str {
        "watch-party"
    }

    fn migrations(&self) -> &'static [Migration] {
        crate::share::MIGRATIONS
    }

    fn init(&self, ctx: &mut InitContext<'_>, cx: &mut App) -> Result<(), InitError> {
        let identity = crate::identity::load_or_create(ctx.home);
        let runtime = ctx.runtime.clone();
        let player = Rc::clone(&self.player);
        let providers = Rc::clone(&self.providers);
        let db = ctx.db.cloned();
        let service = cx.new(|cx| RoomService::new(identity, runtime, dht(), player, providers, db, cx));
        ctx.services
            .provide::<dyn PlaybackSync>(Rc::new(Sync(service.clone())))
            .map_err(|e| InitError(e.to_string().into()))?;
        ctx.services
            .provide::<dyn RoomShare>(Rc::new(Shares(service.clone())))
            .map_err(|e| InitError(e.to_string().into()))?;
        *self.service.borrow_mut() = Some(service);
        Ok(())
    }

    fn ui(&self, services: &Services) -> UiContributions {
        // Every feature has started by now, so the player's and the providers' services are there.
        *self.player.borrow_mut() = services.get::<dyn PlayerApi>();
        *self.providers.borrow_mut() = Providers {
            titles: services.get::<dyn TitleLinks>(),
            downloads: services.get::<dyn DownloadClient>(),
            channels: services.get::<dyn LiveChannels>(),
            videos: services.get::<dyn WebVideos>(),
        };
        let Some(service) = self.service.borrow().clone() else {
            return UiContributions::default();
        };
        UiContributions {
            dock: Some(DockSpec {
                icon: cv_ui::Icon::Door,
                label: "Room".into(),
                order: 900,
                view: Rc::new(move |_, cx| {
                    let service = service.clone();
                    cx.new(|cx| crate::panel::RoomPanel::new(service, cx)).into()
                }),
            }),
            settings_tabs: vec![SettingsTabSpec {
                title: "Profile".into(),
                order: 10,
                view: Rc::new(|_, cx| {
                    let settings = cv_app_api::read_settings::<crate::profile::ProfileSettings>(cx);
                    cx.new(|cx| crate::profile::ProfileTab::new(&settings, cx)).into()
                }),
            }],
            ..UiContributions::default()
        }
    }

    fn shutdown(&self, cx: &mut App) {
        if let Some(service) = self.service.borrow().as_ref() {
            service.update(cx, RoomService::leave);
            // The goodbye goes out before the runtime stops (which would cut it off), bounded by the engine's own
            // shutdown bound: the others see us go at once instead of by timeouts.
            service.read(cx).wait_for_goodbye();
        }
    }

    #[cfg(feature = "test-hooks")]
    fn hook_state(&self, cx: &App) -> Option<serde_json::Value> {
        self.service.borrow().as_ref().map(|s| s.read(cx).hook_state(cx))
    }

    #[cfg(feature = "test-hooks")]
    fn hook_command(&self, name: &str, args: &[String], cx: &mut App) -> Option<Result<serde_json::Value, String>> {
        let service = self.service.borrow().clone()?;
        service.update(cx, |s, cx| s.hook_command(name, args, cx))
    }
}

/// The DHT rooms meet on: the public one, or (test builds) a loopback one named by `CINEVALE_ROOM_DHT`.
fn dht() -> Dht {
    #[cfg(feature = "test-hooks")]
    if let Ok(list) = std::env::var("CINEVALE_ROOM_DHT") {
        let nodes: Vec<std::net::SocketAddr> = list.split(',').filter_map(|a| a.trim().parse().ok()).collect();
        if !nodes.is_empty() {
            return Dht::Loopback(nodes);
        }
    }
    Dht::Public
}

/// The player's [`PlaybackSync`]: the service, asked on the main thread.
struct Sync(Entity<RoomService>);

impl PlaybackSync for Sync {
    fn play(&self, cx: &mut App) {
        self.0.update(cx, |s, cx| s.intent(Intent::Play, cx));
    }

    fn pause(&self, cx: &mut App) {
        self.0.update(cx, |s, cx| s.intent(Intent::Pause, cx));
    }

    fn seek(&self, to: Duration, cx: &mut App) {
        self.0.update(cx, |s, cx| s.intent(Intent::Seek(to), cx));
    }

    fn set_rate(&self, rate: f64, cx: &mut App) {
        self.0.update(cx, |s, cx| s.intent(Intent::Rate(rate), cx));
    }

    fn sync_to_host(&self, cx: &mut App) {
        self.0.update(cx, |s, cx| s.intent(Intent::SyncToHost, cx));
    }

    fn view(&self, cx: &App) -> SyncView {
        self.0.read(cx).sync_view()
    }
}

/// The room for a title page's Share button.
struct Shares(Entity<RoomService>);

impl RoomShare for Shares {
    fn can_share(&self, cx: &App) -> bool {
        self.0.read(cx).can_share()
    }

    fn share(&self, offer: ShareOffer, cx: &mut App) -> Result<(), UserMessage> {
        self.0.update(cx, |s, cx| s.share(&offer, cx))
    }
}

#[derive(Clone, Copy)]
enum Intent {
    Play,
    Pause,
    Seek(Duration),
    Rate(f64),
    SyncToHost,
}

/// What kind of line the chat shows (`RoomDock.qml:21-27`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// Ours: on the right.
    Me,
    /// A member's: on the left, their name above.
    Peer,
    /// A note from the app (connected, disconnected): dim and centred.
    System,
    /// A title a member offered: its card.
    Share,
}

/// A chat line, as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    /// Its kind.
    pub kind: LineKind,
    /// The sender's label when it was said (`name (a1b2c3)`); empty for ours and the app's.
    pub who: String,
    /// The text.
    pub text: String,
    /// The offer, on a [`LineKind::Share`] line.
    pub share: Option<Share>,
}

/// Where the service stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// In no room.
    Idle,
    /// Opening a room.
    Creating,
    /// Asking to join one.
    Joining,
    /// In a room.
    InRoom,
}

/// A join request waiting for an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The guest's key.
    pub key: MemberKey,
    /// The name they typed (cleaned).
    pub name: String,
    /// We answered; waiting for the room to close it.
    pub answering: bool,
}

/// A member linked to us, as the room menu lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRow {
    /// Their key.
    pub key: MemberKey,
    /// `name (a1b2c3)`.
    pub label: String,
    /// They're the host.
    pub host: bool,
    /// Their messages are hidden, for us alone.
    pub muted: bool,
}

/// The room we're in or getting into.
struct Active {
    handle: RoomHandle,
    generation: u64,
    /// Reads the room's events; dropping it drops the room (at once, with no goodbye).
    events: Task<()>,
    _tick: Task<()>,
    finished: tokio::sync::watch::Receiver<bool>,
}

/// A room we left, kept until it has said goodbye and ended on its own (the engine bounds that, `SHUTDOWN_TIMEOUT`):
/// dropping its events task before would drop the room mid-goodbye, and the others would only notice by timeouts.
struct Leaving {
    _events: Task<()>,
    finished: tokio::sync::watch::Receiver<bool>,
}

/// One room at a time, and the sync controller for the app's player.
pub struct RoomService {
    identity: Result<Secret32, String>,
    runtime: tokio::runtime::Handle,
    dht: Dht,
    read_player: PlayerCell,
    active: Option<Active>,
    /// The room left last, until it ends (a newer leave replaces it: by then it has long ended).
    leaving: Option<Leaving>,
    generation: u64,
    core: SyncCore,
    room: RoomView,
    /// Names by key, from each member's link.
    names: Vec<(MemberKey, String)>,
    members: Vec<MemberKey>,
    host: Option<MemberKey>,
    code: Option<InviteCode>,
    phase: Phase,
    options: Option<RoomOptions>,
    invites_open: bool,
    chat: Vec<ChatLine>,
    requests: Vec<Request>,
    /// Members whose messages we hide (not told; ours alone).
    muted: Vec<MemberKey>,
    /// The panel's error line: the last notice or error, and why a room ended or failed.
    notice: Option<String>,
    ended: Option<String>,
    /// The player as the controller last saw it: loaded, buffering, paused.
    last_player: (bool, bool, bool),
    /// When the player started buffering (ms), for [`held_buffering`].
    buffering_since: Option<i64>,
    /// The player as last read outside its own update: `view()` runs while the player renders, so it can't read it.
    seen: PlayerView,
    player_events: Option<Subscription>,
    providers: ProvidersCell,
    db: Option<Db>,
    /// Offers seen in this room, by file (PLAN.md section 3.11).
    offers: Vec<Share>,
    /// What pressing Add on a card did, by torrent: why not (the button stays), or that it's on its way.
    outcomes: Vec<(InfoHash, String, bool)>,
    follower: Follower,
    /// The host's source we last opened by following (a member's own open of something else is asked of the host).
    followed: Option<MediaSource>,
    /// What we last asked the host to open (a media-Anyone room), so it's asked once.
    asked: Option<MediaSource>,
    /// Checks offers taken for a finished download.
    _resume: Task<()>,
    /// Recording a taken offer in `party_share`, one per torrent (owned here, dropped with the service).
    recording: HashMap<InfoHash, Task<()>>,
    /// One run of linking finished offers at a time; `resuming` is set while it runs.
    resume_run: Option<Task<()>>,
    resuming: Rc<Cell<bool>>,
}

impl RoomService {
    fn new(
        identity: Result<Secret32, crate::identity::IdentityError>,
        runtime: tokio::runtime::Handle,
        dht: Dht,
        player: PlayerCell,
        providers: ProvidersCell,
        db: Option<Db>,
        cx: &mut Context<Self>,
    ) -> Self {
        let identity = identity.map_err(|e| {
            log::warn!("watch-party: identity: {e}");
            IDENTITY_BROKEN.to_owned()
        });
        // Before a room there's no key of ours in it; a placeholder that matches nobody.
        let me = MemberKey::of(&ed25519_dalek::SigningKey::from_bytes(&[0; 32]));
        Self {
            identity,
            runtime,
            dht,
            read_player: player,
            active: None,
            leaving: None,
            generation: 0,
            core: SyncCore::new(),
            room: RoomView::solo(me),
            names: Vec::new(),
            members: Vec::new(),
            host: None,
            code: None,
            phase: Phase::Idle,
            options: None,
            invites_open: true,
            chat: Vec::new(),
            requests: Vec::new(),
            muted: Vec::new(),
            notice: None,
            ended: None,
            last_player: (false, false, true),
            buffering_since: None,
            seen: PlayerView::default(),
            player_events: None,
            providers,
            db,
            offers: Vec::new(),
            outcomes: Vec::new(),
            follower: Follower::default(),
            followed: None,
            asked: None,
            recording: HashMap::new(),
            resume_run: None,
            resuming: Rc::new(Cell::new(false)),
            _resume: cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                loop {
                    // The service is gone: nothing left to resume.
                    if this.update(cx, RoomService::resume_taken).is_err() {
                        return;
                    }
                    cx.background_executor().timer(RESUME_EVERY).await;
                }
            }),
        }
    }

    fn player(&self) -> Option<Rc<dyn PlayerApi>> {
        self.read_player.borrow().clone()
    }

    /// Creates a room and enters it as its host.
    ///
    /// # Errors
    /// What to show: the identity can't be read, or no random numbers.
    pub fn create(&mut self, name: &str, options: RoomOptions, cx: &mut Context<Self>) -> Result<(), String> {
        let identity = self.identity.as_ref().map_err(Clone::clone)?;
        let dht = self.dht.clone();
        let _inside = self.runtime.enter();
        let room = Room::create(spawner(dht), identity, name, options).map_err(|e| e.to_string())?;
        self.start(room, Phase::Creating, cx);
        Ok(())
    }

    /// Joins the room behind `code`.
    ///
    /// # Errors
    /// What to show: not an invite code, or the identity can't be read.
    pub fn join(&mut self, name: &str, code: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let identity = self.identity.as_ref().map_err(Clone::clone)?;
        let dht = self.dht.clone();
        let _inside = self.runtime.enter();
        let room = Room::join(spawner(dht), identity, name, code).map_err(|e| e.to_string())?;
        self.start(room, Phase::Joining, cx);
        Ok(())
    }

    /// Creates a room with the panel's switches, under the Profile name; a failure shows in the panel.
    pub fn create_from_panel(&mut self, invite_all: bool, media: MediaPolicy, cx: &mut Context<Self>) {
        let options = RoomOptions {
            invite: if invite_all {
                InvitePolicy::Anyone
            } else {
                InvitePolicy::HostOnly
            },
            media,
        };
        let name = username(cx);
        if let Err(e) = self.create(&name, options, cx) {
            self.fail_now(e, cx);
        }
    }

    /// Joins with the code typed in the panel, under the Profile name; a failure shows in the panel.
    pub fn join_from_panel(&mut self, code: &str, cx: &mut Context<Self>) {
        let name = username(cx);
        if let Err(e) = self.join(&name, code, cx) {
            self.fail_now(e, cx);
        }
    }

    /// A create or join that failed before reaching the network.
    fn fail_now(&mut self, why: String, cx: &mut Context<Self>) {
        self.notice = Some(why.clone());
        tell_if_closed(why, cx);
        cx.notify();
    }

    fn start(&mut self, mut room: Room, phase: Phase, cx: &mut Context<Self>) {
        self.leave(cx);
        self.generation += 1;
        let generation = self.generation;
        self.phase = phase;
        self.ended = None;
        self.notice = None;
        let handle = room.handle();
        let finished = room.finished();
        let events = cx.spawn(async move |this, cx| {
            while let Some(e) = room.next_event().await {
                // The service is gone: the room goes with this task.
                if this.update(cx, |s, cx| s.on_event(generation, e, cx)).is_err() {
                    return;
                }
            }
            // The room ended: its last events were read above.
            let _ = this.update(cx, |s, cx| s.room_gone(generation, cx));
        });
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |s, cx| s.tick(generation, cx)).is_err() {
                    return;
                }
            }
        });
        self.active = Some(Active {
            handle,
            generation,
            events,
            _tick: tick,
            finished,
        });
        if self.player_events.is_none()
            && let Some(player) = self.player()
        {
            let this = cx.weak_entity();
            self.player_events = Some(player.subscribe(
                cx,
                Box::new(move |e, cx| {
                    if matches!(
                        e,
                        PlayerEvent::Changed | PlayerEvent::Opened { .. } | PlayerEvent::Closed { .. }
                    ) {
                        // The player tells its listeners at once, often inside our own update (`run`): later, when neither
                        // is leased. The service is gone at quit: nothing to tell.
                        let this = this.clone();
                        cx.defer(move |cx| {
                            let _ = this.update(cx, RoomService::player_changed);
                        });
                    }
                }),
            ));
        }
        cx.notify();
    }

    /// Leaves the room we're in (a goodbye on every link, within 3 s, off the main thread).
    pub fn leave(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.active.take() {
            // Gone already: nothing to say goodbye to.
            let _ = active.handle.send(RoomCommand::Leave);
            self.leaving = Some(Leaving {
                _events: active.events,
                finished: active.finished,
            });
        }
        self.reset(cx);
    }

    /// At quit: waits (at most the engine's shutdown bound) for the room just left to say goodbye and end. Blocks the
    /// calling thread: only for the quit path, which stops everything after.
    fn wait_for_goodbye(&self) {
        let Some(mut finished) = self.leaving.as_ref().map(|l| l.finished.clone()) else {
            return;
        };
        let bound = crate::engine::SHUTDOWN_TIMEOUT + Duration::from_millis(500);
        let waited = self.runtime.block_on(async move {
            tokio::time::timeout(bound, async { finished.wait_for(|done| *done).await.map(|_| ()) }).await
        });
        if waited.is_err() {
            log::warn!("watch-party: the room didn't finish its goodbye in time");
        }
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        let me = self.room.me;
        self.room = RoomView::solo(me);
        self.members.clear();
        self.names.clear();
        self.host = None;
        self.code = None;
        self.phase = Phase::Idle;
        self.options = None;
        self.invites_open = true;
        self.requests.clear();
        // Each room starts with an empty chat and nobody hidden (`RoomDock.qml:34`), and its own offers.
        self.chat.clear();
        self.muted.clear();
        self.offers.clear();
        self.outcomes.clear();
        self.follower.reset();
        self.followed = None;
        self.asked = None;
        self.publish(cx);
        self.room_changed(cx);
        cx.notify();
    }

    /// The header's number (requests waiting) and line (peers, while in a room).
    fn publish(&self, cx: &mut App) {
        cv_app_api::set_dock_badge(self.requests.len(), cx);
        let status = (self.phase == Phase::InRoom).then(|| {
            let n = self.room.peers.len();
            if n == 1 {
                "1 peer connected".into()
            } else {
                format!("{n} peers connected").into()
            }
        });
        cv_app_api::set_dock_status(status, cx);
    }

    fn send(&mut self, command: RoomCommand) {
        if let Some(active) = &self.active
            && let Err(e) = active.handle.send(command)
        {
            self.notice = Some(e.to_string());
        }
    }

    /// Sends a chat message.
    pub fn chat(&mut self, text: &str, cx: &mut Context<Self>) {
        self.send(RoomCommand::Chat(text.to_owned()));
        if self.active.is_some() {
            self.push_chat(ChatLine {
                kind: LineKind::Me,
                who: String::new(),
                text: text.to_owned(),
                share: None,
            });
            cx.notify();
        }
    }

    fn system_line(&mut self, text: String) {
        self.push_chat(ChatLine {
            kind: LineKind::System,
            who: String::new(),
            text,
            share: None,
        });
    }

    fn push_chat(&mut self, line: ChatLine) {
        if self.chat.len() >= CHAT_KEPT {
            self.chat.remove(0);
        }
        self.chat.push(line);
    }

    /// Answers a join request; its buttons wait until the room closes it.
    pub fn approve(&mut self, guest: MemberKey, allow: bool, cx: &mut Context<Self>) {
        if let Some(r) = self.requests.iter_mut().find(|r| r.key == guest) {
            r.answering = true;
        }
        self.send(RoomCommand::Approve { guest, allow });
        cx.notify();
    }

    /// Host: removes `member` (and, where anyone may let people in, everyone they brought in).
    pub fn kick(&mut self, member: MemberKey) {
        self.send(RoomCommand::Kick(member));
    }

    /// Host: hands the host role to `member`.
    pub fn make_host(&mut self, member: MemberKey) {
        self.send(RoomCommand::Handover(member));
    }

    /// Host: a new invite code (the old one stops working).
    pub fn new_code(&mut self) {
        self.send(RoomCommand::NewCode);
    }

    /// Host: nobody new can ask to join until a new code.
    pub fn close_invites(&mut self) {
        self.send(RoomCommand::CloseInvites);
    }

    /// Host: ends the room for everyone.
    pub fn end_room(&mut self) {
        self.send(RoomCommand::End);
    }

    /// Hides or shows `member`'s messages, for us alone (they aren't told and still see ours).
    pub fn set_muted(&mut self, member: MemberKey, muted: bool, cx: &mut Context<Self>) {
        self.muted.retain(|k| *k != member);
        if muted {
            self.muted.push(member);
        }
        cx.notify();
    }

    /// Where the service stands.
    #[must_use]
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// We're the host.
    #[must_use]
    pub fn is_host(&self) -> bool {
        self.room.in_room && self.room.host
    }

    /// The invite code to show.
    #[must_use]
    pub fn code(&self) -> Option<&str> {
        self.code.as_ref().map(InviteCode::as_str)
    }

    /// Whether invitations are open.
    #[must_use]
    pub fn invites_open(&self) -> bool {
        self.invites_open
    }

    /// The room's options, once in it.
    #[must_use]
    pub fn options(&self) -> Option<RoomOptions> {
        self.options
    }

    /// Members linked to us, in the order they came.
    #[must_use]
    pub fn peers(&self) -> Vec<PeerRow> {
        self.room
            .peers
            .iter()
            .map(|k| PeerRow {
                key: *k,
                label: self.label(k),
                host: self.host == Some(*k),
                muted: self.muted.contains(k),
            })
            .collect()
    }

    /// The host's label, or "away" while the room waits for someone to take over.
    #[must_use]
    pub fn host_label(&self) -> String {
        match self.host {
            Some(h) if self.room.peers.contains(&h) => self.label(&h),
            _ => "away".to_owned(),
        }
    }

    /// Join requests waiting, oldest first.
    #[must_use]
    pub fn requests(&self) -> &[Request] {
        &self.requests
    }

    /// The chat, oldest first (the last [`CHAT_KEPT`]).
    #[must_use]
    pub fn chat_lines(&self) -> &[ChatLine] {
        &self.chat
    }

    /// The panel's error line.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.notice.as_deref().or(self.ended.as_deref())
    }

    /// Clears the error line (a new attempt).
    pub fn clear_error(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        self.ended = None;
        cx.notify();
    }

    /// Whether we may offer a title: in a room, as the host or where anyone controls playback (`index.js:124`).
    #[must_use]
    pub fn can_share(&self) -> bool {
        self.phase == Phase::InRoom && (self.room.host || self.room.media == MediaPolicy::Anyone)
    }

    /// Offers a title to every member.
    ///
    /// # Errors
    /// What to show: not in a room, not allowed, or an offer a peer would refuse.
    pub fn share(&mut self, offer: &ShareOffer, cx: &mut Context<Self>) -> Result<(), UserMessage> {
        if !self.can_share() {
            return Err(UserMessage::new(
                "Only the host can share in this room.",
                "Ask the host to share it.",
            ));
        }
        let Some(share) = crate::share::offer_to_share(offer) else {
            return Err(UserMessage::new(
                "This title can't be shared.",
                "Check its file, then try again.",
            ));
        };
        let label = crate::share::card_label(&share);
        self.send(RoomCommand::Share(share));
        self.system_line(format!("You shared {label}"));
        cx.notify();
        Ok(())
    }

    /// Whether this build can take an offer (it downloads).
    #[must_use]
    pub fn can_take(&self) -> bool {
        self.providers.borrow().downloads.is_some()
    }

    /// Whether we have the offered file already.
    #[must_use]
    pub fn have(&self, share: &Share, cx: &App) -> bool {
        let titles = self.providers.borrow().titles.clone();
        titles.is_some_and(|t| t.find(&crate::share::to_title(&share.title), share.size, cx).is_some())
    }

    /// What pressing Add did for `hash`, and whether it was added.
    #[must_use]
    pub fn outcome(&self, hash: InfoHash) -> Option<(&str, bool)> {
        self.outcomes
            .iter()
            .find(|(h, _, _)| *h == hash)
            .map(|(_, text, added)| (text.as_str(), *added))
    }

    /// Adds an offered title to our collection: its download starts, and the file is linked to the title once it's
    /// there (the row in `party_share` survives a restart).
    pub fn take(&mut self, share: &Share, cx: &mut Context<Self>) {
        let downloads = self.providers.borrow().downloads.clone();
        let Some(downloads) = downloads else { return };
        let result = downloads.add_by_info_hash(share.info_hash, &share.name, cx);
        let (text, added) = match result {
            Ok(()) => {
                if let Some(db) = self.db.clone() {
                    let share = share.clone();
                    let hash = share.info_hash;
                    let task = cx.spawn(async move |_, cx| {
                        if let Err(e) = crate::share::record(&db, &share, now_ms()).await {
                            log::warn!("watch-party: offer not recorded: {e}");
                            cx.update(|cx| {
                                cv_app_api::notify_user(
                                    "It's downloading, but won't be added to your collection after a restart.",
                                    cx,
                                );
                            });
                        }
                    });
                    self.recording.insert(hash, task);
                }
                ("Added: it's downloading.".to_owned(), true)
            }
            Err(m) => (m.to_string(), false),
        };
        self.outcomes.retain(|(h, _, _)| *h != share.info_hash);
        self.outcomes.push((share.info_hash, text, added));
        cx.notify();
    }

    /// Links offers taken whose download finished, then forgets them (only after the link).
    fn resume_taken(&mut self, cx: &mut Context<Self>) {
        let (Some(db), Some(downloads), Some(titles)) = (
            self.db.clone(),
            self.providers.borrow().downloads.clone(),
            self.providers.borrow().titles.clone(),
        ) else {
            return;
        };
        // A run still going (a slow disk): the next tick tries again.
        if self.resuming.get() {
            return;
        }
        self.resuming.set(true);
        let resuming = self.resuming.clone();
        self.resume_run = Some(cx.spawn(async move |this, cx| {
            let _running = Finally(resuming);
            let rows: Vec<Pending> = match crate::share::pending(&db).await {
                Ok(rows) => rows,
                Err(e) => {
                    log::warn!("watch-party: offers taken not read: {e}");
                    return;
                }
            };
            for row in rows {
                let linked = cx.update(|cx| {
                    let path = downloads.completed(row.info_hash, row.size, cx)?;
                    Some(titles.link(&row.title, &path, cx))
                });
                match linked {
                    Some(Ok(())) => {
                        if let Err(e) = crate::share::forget(&db, row.info_hash).await {
                            log::warn!("watch-party: linked offer not forgotten: {e}");
                            continue;
                        }
                        let text = format!("{} is in your collection now", row.title_text);
                        // The service is gone: the file is linked anyway.
                        let _ = this.update(cx, |s, cx| {
                            if s.phase == Phase::InRoom {
                                s.system_line(text);
                                cx.notify();
                            } else {
                                cv_app_api::notify_user(text, cx);
                            }
                        });
                    }
                    Some(Err(m)) => log::warn!("watch-party: downloaded offer not linked: {m}"),
                    None => {}
                }
            }
        }));
    }

    /// A member: opens the host's web video, channel or title when it changes (PLAN.md section 3.11).
    fn follow(&mut self, host: Option<&MediaSource>, size: u64, name: &str, cx: &mut Context<Self>) {
        if self.room.leading() || self.room.free_play() {
            return;
        }
        let ours = self.seen.file.as_ref().and_then(|f| f.source.clone());
        let Some(source) = self.follower.step(host, ours.as_ref(), now_ms()) else {
            return;
        };
        self.followed = Some(source.clone());
        self.open_source(&source, size, name, cx);
    }

    /// Opens `source` through the feature that owns it; what can't be opened says so (once per source, as the
    /// follower paces it).
    fn open_source(&mut self, source: &MediaSource, size: u64, name: &str, cx: &mut Context<Self>) {
        let p = self.providers.borrow().clone();
        let result: Result<(), Option<UserMessage>> = match source {
            MediaSource::WebVideo(id) => match &p.videos {
                Some(v) => v.open(id, cx).map_err(Some),
                None => Err(None),
            },
            MediaSource::Channel(c) => match &p.channels {
                Some(ch) => ch.open(&c.id, c.stream, cx).map_err(Some),
                None => Err(None),
            },
            MediaSource::Title(link) => {
                let title = crate::share::to_title(link);
                let local = p.titles.as_ref().and_then(|t| t.find(&title, size, cx));
                if let Some(path) = local {
                    self.open_file(path, size, name, cx).map_err(Some)
                } else if let (Some(d), Some(offer)) = (&p.downloads, crate::share::offer_for(&self.offers, link, size))
                {
                    // The room waits at the download's edge: the player reports buffering there.
                    match d.open_streaming(offer.info_hash, size, name, cx) {
                        Ok(()) | Err(OpenDownloadError::NotYet) => Ok(()),
                        Err(OpenDownloadError::Failed(m)) => Err(Some(m)),
                    }
                } else {
                    Err(None)
                }
            }
        };
        if let Err(Some(m)) = result {
            self.notice = Some(m.to_string());
            tell_if_closed(m.to_string(), cx);
            cx.notify();
        }
    }

    fn open_file(&self, path: std::path::PathBuf, size: u64, name: &str, cx: &mut App) -> Result<(), UserMessage> {
        let Some(player) = self.player() else {
            return Ok(());
        };
        let options = OpenOptions {
            identity: MediaIdentity::File {
                path: path.clone(),
                size,
            },
            title: name.to_owned(),
            start: None,
            play_when_open: false,
            live: false,
            referrer: None,
            user_agent: None,
            cache: CachePolicy::Default,
            record_as: RecordKind::File,
        };
        player.open(Source::File(path), options, cx).map(|_| ()).map_err(|e| {
            UserMessage::new(
                format!("Couldn't open the host's title: {e}."),
                "Check the file is there.",
            )
        })
    }

    /// A member of a media-Anyone room who opens a web video or channel themselves asks the host to open it for the
    /// room, once (`SyncController.cpp:522-540`).
    fn ask_host_to_open(&mut self, view: &PlayerView) {
        if !self.room.in_room || self.room.leading() || self.room.media != MediaPolicy::Anyone {
            return;
        }
        let Some(ours) = view.file.as_ref().and_then(|f| f.source.clone()) else {
            return;
        };
        let host = self.core_host_source();
        if Some(&ours) == host.as_ref() || Some(&ours) == self.followed.as_ref() || Some(&ours) == self.asked.as_ref() {
            return;
        }
        let control = match &ours {
            MediaSource::WebVideo(id) => Control::WebVideo(id.clone()),
            MediaSource::Channel(c) => Control::Channel(c.clone()),
            MediaSource::Title(_) => return,
        };
        self.asked = Some(ours);
        self.send(RoomCommand::Control(control));
    }

    fn core_host_source(&self) -> Option<MediaSource> {
        self.core.host_file(&self.room).and_then(|f| f.source.clone())
    }

    /// `name (a1b2c3)`: six characters of key, twelve when another member linked to us has the same name.
    fn label(&self, k: &MemberKey) -> String {
        let name = self.names.iter().find(|(key, _)| key == k).map(|(_, n)| n.as_str());
        let twin = name.is_some_and(|n| {
            self.names
                .iter()
                .any(|(other, m)| other != k && m == n && self.room.peers.contains(other))
        });
        let id: String = hex(k).chars().take(if twin { 12 } else { 6 }).collect();
        match name {
            Some(n) if !n.is_empty() => format!("{n} ({id})"),
            _ => id,
        }
    }

    #[allow(clippy::too_many_lines, reason = "one arm per room event")]
    fn on_event(&mut self, generation: u64, e: RoomEvent, cx: &mut Context<Self>) {
        if self.active.as_ref().is_none_or(|a| a.generation != generation) {
            return;
        }
        match e {
            RoomEvent::Created { code, .. } | RoomEvent::Joined { code, .. } => {
                self.code = Some(code);
                self.phase = Phase::InRoom;
                // A new room: earlier errors no longer apply.
                self.notice = None;
                self.ended = None;
            }
            RoomEvent::Room {
                me,
                host,
                options,
                members,
                open,
            } => {
                self.room.me = me;
                self.room.in_room = true;
                self.room.host = host == me;
                self.room.media = options.media;
                self.options = Some(options);
                self.invites_open = open;
                self.host = Some(host);
                self.members = members;
                self.room_changed(cx);
            }
            RoomEvent::Peer { key, name } => {
                self.names.retain(|(k, _)| *k != key);
                self.names.push((key, name));
                if !self.room.peers.contains(&key) {
                    self.room.peers.push(key);
                    let label = self.label(&key);
                    self.system_line(format!("{label} connected"));
                }
                self.peers_changed(cx);
            }
            RoomEvent::PeerLeft { key, .. } => {
                if self.room.peers.contains(&key) {
                    let label = self.label(&key);
                    self.system_line(format!("{label} disconnected"));
                }
                self.room.peers.retain(|k| *k != key);
                self.peers_changed(cx);
            }
            RoomEvent::Media { state, at_ms } => {
                let host_source = state.file.as_ref().and_then(|f| f.source.clone());
                let host_size = state.file.as_ref().map_or(0, |f| f.size);
                let host_name = state.file.as_ref().map_or_else(String::new, |f| f.name.clone());
                self.follow(host_source.as_ref(), host_size, &host_name, cx);
                let (player, view) = (self.player(), self.player_view(cx));
                let mut out = Vec::new();
                self.core.on_media(state, at_ms, now_ms(), &self.room, &view, &mut out);
                self.run(player.as_ref(), out, cx);
            }
            RoomEvent::Ready { key, state, casting } => {
                let (player, view) = (self.player(), self.player_view(cx));
                let mut out = Vec::new();
                self.core.on_ready(key, state, casting, &self.room, &view, &mut out);
                self.run(player.as_ref(), out, cx);
            }
            RoomEvent::Control { control, .. } => {
                // A member of a media-Anyone room asks the host to open a web video or channel; the host's next state
                // brings it to everyone (`SyncController.cpp:381-387`).
                match &control {
                    Control::WebVideo(id) if self.is_host() => {
                        self.open_source(&MediaSource::WebVideo(id.clone()), 0, "", cx);
                    }
                    Control::Channel(c) if self.is_host() => {
                        self.open_source(&MediaSource::Channel(c.clone()), 0, "", cx);
                    }
                    _ => {}
                }
                let (player, view) = (self.player(), self.player_view(cx));
                let mut out = Vec::new();
                self.core.on_control(&control, now_ms(), &self.room, &view, &mut out);
                self.run(player.as_ref(), out, cx);
            }
            RoomEvent::Chat { from, name, text } => {
                if !self.muted.contains(&from) {
                    if !self.names.iter().any(|(k, _)| *k == from) {
                        self.names.push((from, name));
                    }
                    let who = self.label(&from);
                    self.push_chat(ChatLine {
                        kind: LineKind::Peer,
                        who,
                        text,
                        share: None,
                    });
                }
            }
            RoomEvent::Share { from, name, share } => {
                // A hidden member's offers are hidden like their chat (`P2PBridge.cpp:396-400`).
                if !self.muted.contains(&from) {
                    if !self.names.iter().any(|(k, _)| *k == from) {
                        self.names.push((from, name));
                    }
                    let who = self.label(&from);
                    crate::share::keep_offer(&mut self.offers, share.clone());
                    self.push_chat(ChatLine {
                        kind: LineKind::Share,
                        who,
                        text: crate::share::card_label(&share),
                        share: Some(share),
                    });
                }
            }
            RoomEvent::JoinRequest { guest, name } => {
                if !self.requests.iter().any(|r| r.key == guest) {
                    let label = if name.is_empty() { short(&guest) } else { name.clone() };
                    self.requests.push(Request {
                        key: guest,
                        name,
                        answering: false,
                    });
                    tell_if_closed(format!("{label} wants to join. Open the room to answer."), cx);
                }
            }
            RoomEvent::JoinClosed { guest } => {
                self.requests.retain(|r| r.key != guest);
            }
            RoomEvent::Code(code) => self.code = code,
            RoomEvent::Notice(n) | RoomEvent::Error(n) => {
                tell_if_closed(n.clone(), cx);
                self.notice = Some(n);
            }
            RoomEvent::Closed(why) | RoomEvent::Failed(why) => {
                tell_if_closed(why.clone(), cx);
                self.active = None;
                self.reset(cx);
                self.notice = None;
                self.ended = Some(why);
            }
        }
        self.publish(cx);
        cx.notify();
    }

    fn room_gone(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self.active.as_ref().is_some_and(|a| a.generation == generation) {
            self.active = None;
            self.reset(cx);
        }
    }

    fn room_changed(&mut self, cx: &mut Context<Self>) {
        let (player, view) = (self.player(), self.player_view(cx));
        let mut out = Vec::new();
        self.core.room_changed(&self.room, &view, &mut out);
        self.run(player.as_ref(), out, cx);
    }

    fn peers_changed(&mut self, cx: &mut Context<Self>) {
        let (player, view) = (self.player(), self.player_view(cx));
        let mut out = Vec::new();
        self.core.peers_changed(&self.room, &view, &mut out);
        self.run(player.as_ref(), out, cx);
    }

    fn player_changed(&mut self, cx: &mut Context<Self>) {
        let view = self.player_view(cx);
        // Outside a room the player is driven without us.
        if !self.room.in_room {
            return;
        }
        self.ask_host_to_open(&view);
        let now = (view.loaded, view.buffering, view.paused);
        if now == self.last_player {
            return;
        }
        self.last_player = now;
        let player = self.player();
        let mut out = Vec::new();
        self.core.player_changed(now_ms(), &self.room, &view, &mut out);
        self.run(player.as_ref(), out, cx);
        cx.notify();
    }

    fn tick(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self.active.as_ref().is_none_or(|a| a.generation != generation) {
            return;
        }
        // Buffering that has now lasted long enough reaches the room here: the player doesn't change meanwhile.
        self.player_changed(cx);
        let (player, view) = (self.player(), self.player_view(cx));
        let mut out = Vec::new();
        self.core.tick(now_ms(), &self.room, &view, &mut out);
        self.run(player.as_ref(), out, cx);
    }

    fn intent(&mut self, intent: Intent, cx: &mut Context<Self>) {
        let (player, view) = (self.player(), self.player_view(cx));
        // Outside a room the user's playback is the player's own.
        if !self.room.in_room {
            if let Some(p) = &player {
                match intent {
                    Intent::Play => p.play(cx),
                    Intent::Pause => p.pause(cx),
                    Intent::Seek(to) => p.seek(to, SeekMode::Exact, cx),
                    Intent::Rate(r) => {
                        if let Err(e) = p.set_speed(r, cx) {
                            log::warn!("watch-party: speed {r}: {e}");
                        }
                    }
                    Intent::SyncToHost => {}
                }
            }
            return;
        }
        let mut out = Vec::new();
        match intent {
            Intent::Play => self.core.play(now_ms(), &self.room, &view, &mut out),
            Intent::Pause => self.core.pause(&self.room, &view, &mut out),
            Intent::Seek(to) => self.core.seek(to, &self.room, &view, &mut out),
            Intent::Rate(r) => self.core.set_rate(r, &self.room, &view, &mut out),
            Intent::SyncToHost => self.core.sync_to_host(now_ms(), &self.room, &view, &mut out),
        }
        self.run(player.as_ref(), out, cx);
        cx.notify();
    }

    /// Carries out the controller's actions on the player and the room.
    fn run(&mut self, player: Option<&Rc<dyn PlayerApi>>, actions: Vec<Action>, cx: &mut Context<Self>) {
        for a in actions {
            match a {
                Action::Play => {
                    if let Some(p) = &player {
                        p.play(cx);
                    }
                }
                Action::Pause => {
                    if let Some(p) = &player {
                        p.pause(cx);
                    }
                }
                Action::Seek { to, exact } => {
                    if let Some(p) = &player {
                        p.seek(to, if exact { SeekMode::Exact } else { SeekMode::Keyframe }, cx);
                    }
                }
                Action::Speed(rate) => {
                    if let Some(p) = &player
                        && let Err(e) = p.set_speed(rate, cx)
                    {
                        // The room's rates are within the player's range; a mismatch is logged, not shown.
                        log::warn!("watch-party: speed {rate}: {e}");
                    }
                }
                Action::Nudge(factor) => {
                    if let Some(p) = &player {
                        p.set_rate_nudge(factor, cx);
                    }
                }
                Action::Media(state) => self.send(RoomCommand::Media(state)),
                Action::Control(control) => self.send(RoomCommand::Control(control)),
                Action::Ready(state) => self.send(RoomCommand::Ready { state, casting: false }),
            }
        }
    }

    /// Reads the player and keeps what it saw for [`Self::sync_view`].
    fn player_view(&mut self, cx: &App) -> PlayerView {
        let mut view = self.read_player(cx);
        view.buffering = held_buffering(view.buffering, &mut self.buffering_since, now_ms());
        self.seen = view.clone();
        view
    }

    fn read_player(&self, cx: &App) -> PlayerView {
        let Some(p) = self.player() else {
            return PlayerView::default();
        };
        let s = p.state(cx);
        let loaded = s.open.is_some() && !s.opening && s.error.is_none();
        let titles = self.providers.borrow().titles.clone();
        let file = s.media.as_ref().map(|m| MediaFile {
            name: m.title.clone(),
            size: match &m.identity {
                MediaIdentity::File { size, .. } => *size,
                _ => 0,
            },
            // What members can open for themselves, by ID: never a path or URL.
            source: match &m.identity {
                MediaIdentity::VideoLink { id } => Some(MediaSource::WebVideo(id.clone())),
                MediaIdentity::Channel { id, stream } => Some(MediaSource::Channel(Channel {
                    id: id.clone(),
                    stream: *stream,
                })),
                MediaIdentity::File { path, .. } => titles
                    .as_ref()
                    .and_then(|t| t.title_of(path, cx))
                    .map(|t| MediaSource::Title(crate::share::to_link(&t))),
                MediaIdentity::Link => None,
            },
        });
        PlayerView {
            loaded,
            paused: s.paused,
            buffering: s.buffering,
            position: s.position,
            duration: s.duration,
            live: s.live.is_some(),
            speed: s.speed,
            file,
        }
    }

    /// What the bar shows while we're in a room (`SyncController.cpp` `waitingFor`).
    /// Called by the player while it renders or updates: never reads the player (a second lease panics).
    fn sync_view(&self) -> SyncView {
        let view = &self.seen;
        if !self.room.in_room {
            return SyncView {
                in_room: false,
                playing: view.loaded && !view.paused,
                rate: view.speed,
                can_control: true,
                can_sync_to_host: false,
                notice: None,
                open_hint: None,
            };
        }
        let waiting: Vec<String> = self
            .core
            .waiting(&self.room, view)
            .iter()
            .map(|k| {
                if *k == self.room.me {
                    "you".to_owned()
                } else {
                    self.name_of(k)
                }
            })
            .collect();
        SyncView {
            in_room: true,
            playing: self.core.playing(&self.room),
            rate: self.core.rate(&self.room),
            can_control: self.core.can_control(&self.room),
            can_sync_to_host: self.core.can_sync_to_host(&self.room),
            notice: bar_notice(
                &waiting,
                self.core.host_file(&self.room),
                view,
                self.core.paused_alone(),
                self.core.can_control(&self.room),
            ),
            open_hint: None,
        }
    }

    fn name_of(&self, k: &MemberKey) -> String {
        self.names
            .iter()
            .find(|(key, _)| key == k)
            .map_or_else(|| short(k), |(_, n)| format!("{n} ({})", short(k)))
    }

    #[cfg(feature = "test-hooks")]
    fn hook_state(&self, cx: &App) -> serde_json::Value {
        let view = self.read_player(cx);
        serde_json::json!({
            "in_room": self.room.in_room,
            "joining": matches!(self.phase, Phase::Joining | Phase::Creating),
            "phase": format!("{:?}", self.phase),
            "invites_open": self.invites_open,
            "host": self.room.host,
            "me": short(&self.room.me),
            "code": self.code.as_ref().map(InviteCode::as_str),
            "members": self.members.len(),
            "peers": self.room.peers.iter().map(short).collect::<Vec<_>>(),
            "chat": self.chat.iter().map(|c| c.text.clone()).collect::<Vec<_>>(),
            // The room left last ended on its own (its goodbye out), rather than being cut off.
            "left_cleanly": self.leaving.as_ref().map(|l| *l.finished.borrow()),
            "catching_up": self.core.catching_up(now_ms()),
            "followed": self.core.last_followed().map(|f| serde_json::json!({
                "drift_ms": f.drift_ms, "seek": f.seek, "speed": f.speed,
            })),
            "requests": self.requests.iter().map(|r| serde_json::json!({"key": hex(&r.key), "name": r.name, "answering": r.answering})).collect::<Vec<_>>(),
            "people": self.peers().iter().map(|p| serde_json::json!({"key": hex(&p.key), "label": p.label, "host": p.host, "muted": p.muted})).collect::<Vec<_>>(),
            "error": self.error(),
            "offers": self.offers.iter().map(crate::share::card_label).collect::<Vec<_>>(),
            "can_share": self.can_share(),
            "notice": self.notice,
            "ended": self.ended,
            "playing": self.core.playing(&self.room),
            "rate": self.core.rate(&self.room),
            "waiting": self.core.waiting(&self.room, &view).iter().map(short).collect::<Vec<_>>(),
        })
    }

    #[cfg(feature = "test-hooks")]
    fn hook_command(
        &mut self,
        name: &str,
        args: &[String],
        cx: &mut Context<Self>,
    ) -> Option<Result<serde_json::Value, String>> {
        let arg = |i: usize| args.get(i).map_or("", String::as_str);
        let done = serde_json::Value::Null;
        Some(match name {
            // create <name> [host|anyone|free] [host|anyone]: media policy, then invite policy.
            "create" => {
                let media = match arg(1) {
                    "anyone" => MediaPolicy::Anyone,
                    "free" => MediaPolicy::FreePlay,
                    _ => MediaPolicy::HostOnly,
                };
                let invite = if arg(2) == "anyone" {
                    InvitePolicy::Anyone
                } else {
                    InvitePolicy::HostOnly
                };
                self.create(arg(0), RoomOptions { invite, media }, cx).map(|()| done)
            }
            "join" => self.join(arg(0), arg(1), cx).map(|()| done),
            // approve <hexkey> [deny]; decline <hexkey>.
            "approve" | "decline" => {
                let Some(guest) = self.requests.iter().find(|r| hex(&r.key) == arg(0)).map(|r| r.key) else {
                    return Some(Err(format!("no request from {}", arg(0))));
                };
                self.approve(guest, name == "approve" && arg(1) != "deny", cx);
                Ok(done)
            }
            "sync-to-host" => {
                self.intent(Intent::SyncToHost, cx);
                Ok(done)
            }
            // kick|handover|mute|unmute <hexkey>: a member linked to us.
            "kick" | "handover" | "mute" | "unmute" => {
                let Some(member) = self.room.peers.iter().copied().find(|k| hex(k) == arg(0)) else {
                    return Some(Err(format!("no member {}", arg(0))));
                };
                match name {
                    "kick" => self.kick(member),
                    "handover" => self.make_host(member),
                    m => self.set_muted(member, m == "mute", cx),
                }
                Ok(done)
            }
            // share <movie|tv> <tmdb> <season|-> <episode|-> <fingerprint hex> <info-hash hex> <size> <name> <title>
            "share" => {
                let offer = match hook_offer(args) {
                    Ok(o) => o,
                    Err(e) => return Some(Err(e)),
                };
                self.share(&offer, cx).map(|()| done).map_err(|m| m.to_string())
            }
            "new-code" => {
                self.new_code();
                Ok(done)
            }
            "close-invites" => {
                self.close_invites();
                Ok(done)
            }
            "end" => {
                self.end_room();
                Ok(done)
            }
            "chat" => {
                self.chat(arg(0), cx);
                Ok(done)
            }
            "leave" => {
                self.leave(cx);
                Ok(done)
            }
            _ => return None,
        })
    }
}

/// The bar's line while in a room: why the room isn't playing, or why our copy may not match (`PlayerView.qml:434-451`).
fn bar_notice(
    waiting: &[String],
    host_file: Option<&MediaFile>,
    ours: &PlayerView,
    paused_alone: bool,
    can_control: bool,
) -> Option<String> {
    if !waiting.is_empty() {
        return Some(format!("Waiting for {}", waiting.join(", ")));
    }
    let our_size = ours.file.as_ref().map_or(0, |f| f.size);
    if let Some(host) = host_file.filter(|h| h.size > 0 && our_size > 0 && h.size != our_size) {
        #[allow(clippy::cast_precision_loss, reason = "shown to two decimals")]
        let gb = host.size as f64 / 1_073_741_824.0;
        return Some(format!(
            "Your file isn't the same size as the host's ({}, {gb:.2} GB): it may be a different version.",
            host.name
        ));
    }
    if paused_alone {
        return Some("Paused just for you. Press play to catch up with the room.".to_owned());
    }
    (!can_control).then(|| "The host controls playback in this room. You can still pause for yourself.".to_owned())
}

/// Clears a "running" flag when dropped, so a run that ends early (or is cancelled) never stays marked as running.
struct Finally(Rc<Cell<bool>>);
impl Drop for Finally {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// A toast for what the panel shows, while it's closed: the panel never opens by itself, since another member can cause
/// it, and opening it would move the keys someone is typing (`RoomDock.qml:28-33`).
fn tell_if_closed(message: String, cx: &mut App) {
    if !cv_app_api::dock_open(cx) {
        cv_app_api::notify_user(message, cx);
    }
}

/// A share from the hooks' arguments (see `share` in `hook_command`).
#[cfg(feature = "test-hooks")]
fn hook_offer(args: &[String]) -> Result<ShareOffer, String> {
    use cv_core::ids::{Fingerprint, MediaKind, SeasonEpisode, TmdbId};
    let arg = |i: usize| args.get(i).map_or("", String::as_str);
    let bytes = |s: &str| -> Result<Vec<u8>, String> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(s.get(i..i + 2).unwrap_or(""), 16).map_err(|e| e.to_string()))
            .collect()
    };
    let kind = match arg(0) {
        "movie" => MediaKind::Movie,
        "tv" => MediaKind::Series,
        k => return Err(format!("not a kind: {k}")),
    };
    let tmdb = TmdbId::new(arg(1).parse().map_err(|_| "not a TMDB id")?).map_err(|e| e.to_string())?;
    let episode = match (arg(2), arg(3)) {
        ("-", "-") => None,
        (s, e) => Some(
            SeasonEpisode::new(
                s.parse().map_err(|_| "not a season")?,
                e.parse().map_err(|_| "not an episode")?,
            )
            .map_err(|e| e.to_string())?,
        ),
    };
    let fingerprint = Fingerprint(bytes(arg(4))?.try_into().map_err(|_| "a fingerprint is 32 bytes")?);
    let info_hash = InfoHash(bytes(arg(5))?.try_into().map_err(|_| "an info hash is 20 bytes")?);
    Ok(ShareOffer {
        title: cv_app_api::media::TitleFile {
            kind,
            tmdb,
            episode,
            fingerprint,
        },
        info_hash,
        size: arg(6).parse().map_err(|_| "not a size")?,
        name: arg(7).to_owned(),
        title_text: arg(8).to_owned(),
        year: None,
    })
}

/// The name from Settings ▸ Profile.
fn username(cx: &App) -> String {
    crate::profile::clean_name(&cv_app_api::read_settings::<crate::profile::ProfileSettings>(cx).username)
}

/// A transport spawner for rooms on `dht`.
fn spawner(
    dht: Dht,
) -> impl FnOnce(
    ed25519_dalek::SigningKey,
    crate::transport::KeyFirewall,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<PeeroxideTransport, crate::transport::TransportError>> + Send>,
> + Send
+ 'static {
    move |key, firewall| Box::pin(async move { PeeroxideTransport::spawn(&key, dht, Some(firewall)).await })
}

/// Now, in Unix ms.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// A key's first 12 hex characters, as the app shows it.
fn short(k: &MemberKey) -> String {
    hex(k).chars().take(12).collect()
}

/// A key in full, as hex.
#[must_use]
pub fn key_hex(k: &MemberKey) -> String {
    hex(k)
}

/// A torrent's info hash, as hex.
#[must_use]
pub fn hash_hex(h: &InfoHash) -> String {
    h.0.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}"); // Writing to a String can't fail.
        s
    })
}

fn hex(k: &MemberKey) -> String {
    k.as_bytes().iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}"); // Writing to a String can't fail.
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: u64) -> MediaFile {
        MediaFile {
            name: name.to_owned(),
            size,
            source: None,
        }
    }

    fn ours(size: u64) -> PlayerView {
        PlayerView {
            file: Some(file("mine.mkv", size)),
            ..PlayerView::default()
        }
    }

    #[test]
    fn the_bar_says_the_most_pressing_thing_first() {
        let host = file("Film.mkv", 2 * 1_073_741_824);
        let waiting = ["Sam (a1b2c3)".to_owned()];
        assert_eq!(
            bar_notice(&waiting, Some(&host), &ours(5), true, false).as_deref(),
            Some("Waiting for Sam (a1b2c3)"),
        );
        assert_eq!(
            bar_notice(&[], Some(&host), &ours(5), true, false).as_deref(),
            Some("Your file isn't the same size as the host's (Film.mkv, 2.00 GB): it may be a different version."),
        );
        let same = ours(2 * 1_073_741_824);
        assert_eq!(
            bar_notice(&[], Some(&host), &same, true, false).as_deref(),
            Some("Paused just for you. Press play to catch up with the room."),
        );
        assert_eq!(
            bar_notice(&[], Some(&host), &same, false, false).as_deref(),
            Some("The host controls playback in this room. You can still pause for yourself."),
        );
        assert_eq!(bar_notice(&[], Some(&host), &same, false, true), None);
        assert_eq!(
            bar_notice(&[], Some(&file("Stream", 0)), &ours(5), false, true),
            None,
            "a size nobody knows isn't a mismatch"
        );
    }
}
