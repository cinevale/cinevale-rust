//! The watch-party feature in the app (PLAN.md sections 3.10 and 3.13): [`WatchParty`] starts one [`RoomService`],
//! which runs at most one room (its actor on the app's tokio runtime), brings the room's events to the main thread,
//! and drives the player through [`SyncCore`] on a 500 ms tick. It's the player's [`PlaybackSync`]: while we're in a
//! room the bar's play, pause, seek and speed go through it.
//!
//! Owner: the feature owns the service entity; the service owns the room's event task (dropping it drops the
//! [`Room`], which stops the actor), its tick task and its player subscription. Each create or join bumps a
//! generation, so a late event from an earlier room is dropped. Main thread only; the room's network work happens on
//! the tokio runtime, and nothing here waits on it.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::Duration;

use cv_app_api::player::{MediaIdentity, PlaybackSync, PlayerApi, PlayerEvent, SeekMode, SyncView};
use cv_app_api::{Feature, InitContext, InitError, Services, UiContributions};
use cv_room_protocol::code::InviteCode;
use cv_room_protocol::keys::Secret32;
#[cfg(feature = "test-hooks")]
use cv_room_protocol::ledger::{InvitePolicy, MediaPolicy};
use cv_room_protocol::ledger::{MemberKey, RoomOptions};
use cv_room_protocol::media::MediaFile;
use gpui::{App, AppContext as _, Context, Entity, Subscription, Task};

use crate::engine::{Room, RoomCommand, RoomEvent, RoomHandle};
use crate::sync::{Action, PlayerView, RoomView, SyncCore, TICK};
use crate::transport::peeroxide::{Dht, PeeroxideTransport};

/// Shown when the identity file can't be read (PLAN.md section 3.12).
pub const IDENTITY_BROKEN: &str = "Your room identity file can't be read; move it away to start with a new identity";
/// Chat kept for the room panel; older lines go.
const CHAT_KEPT: usize = 500;

/// The player's service, set once every feature has started; shared by the feature and its room service.
type PlayerCell = Rc<RefCell<Option<Rc<dyn PlayerApi>>>>;

/// The watch-party feature.
#[derive(Default)]
pub struct WatchParty {
    service: RefCell<Option<Entity<RoomService>>>,
    player: PlayerCell,
}

impl Feature for WatchParty {
    fn id(&self) -> &'static str {
        "watch-party"
    }

    fn init(&self, ctx: &mut InitContext<'_>, cx: &mut App) -> Result<(), InitError> {
        let identity = crate::identity::load_or_create(ctx.home);
        let runtime = ctx.runtime.clone();
        let player = Rc::clone(&self.player);
        let service = cx.new(|_| RoomService::new(identity, runtime, dht(), player));
        ctx.services
            .provide::<dyn PlaybackSync>(Rc::new(Sync(service.clone())))
            .map_err(|e| InitError(e.to_string().into()))?;
        *self.service.borrow_mut() = Some(service);
        Ok(())
    }

    fn ui(&self, services: &Services) -> UiContributions {
        // Every feature has started by now, so the player's service is there.
        *self.player.borrow_mut() = services.get::<dyn PlayerApi>();
        UiContributions::default()
    }

    fn shutdown(&self, cx: &mut App) {
        if let Some(service) = self.service.borrow().as_ref() {
            service.update(cx, RoomService::leave);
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

#[derive(Clone, Copy)]
enum Intent {
    Play,
    Pause,
    Seek(Duration),
    Rate(f64),
    SyncToHost,
}

/// A chat line, as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    /// The sender (ours: [`RoomService::me`]).
    pub from: MemberKey,
    /// Their name when it was said.
    pub name: String,
    /// The text.
    pub text: String,
}

/// The room we're in or getting into.
struct Active {
    handle: RoomHandle,
    generation: u64,
    /// Reads the room's events; dropping it drops the room.
    _events: Task<()>,
    _tick: Task<()>,
}

/// One room at a time, and the sync controller for the app's player.
pub struct RoomService {
    identity: Result<Secret32, String>,
    runtime: tokio::runtime::Handle,
    dht: Dht,
    read_player: PlayerCell,
    active: Option<Active>,
    generation: u64,
    core: SyncCore,
    room: RoomView,
    /// Names by key, from each member's link.
    names: Vec<(MemberKey, String)>,
    members: Vec<MemberKey>,
    host: Option<MemberKey>,
    code: Option<InviteCode>,
    joining: bool,
    chat: Vec<ChatLine>,
    requests: Vec<(MemberKey, String)>,
    /// The last notice or error to show, and why a room ended or failed.
    notice: Option<String>,
    ended: Option<String>,
    /// The player as the controller last saw it: loaded, buffering, paused.
    last_player: (bool, bool, bool),
    /// The player as last read outside its own update: `view()` runs while the player renders, so it can't read it.
    seen: PlayerView,
    player_events: Option<Subscription>,
}

impl RoomService {
    fn new(
        identity: Result<Secret32, crate::identity::IdentityError>,
        runtime: tokio::runtime::Handle,
        dht: Dht,
        player: PlayerCell,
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
            generation: 0,
            core: SyncCore::new(),
            room: RoomView::solo(me),
            names: Vec::new(),
            members: Vec::new(),
            host: None,
            code: None,
            joining: false,
            chat: Vec::new(),
            requests: Vec::new(),
            notice: None,
            ended: None,
            last_player: (false, false, true),
            seen: PlayerView::default(),
            player_events: None,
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
        self.start(room, cx);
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
        self.start(room, cx);
        Ok(())
    }

    fn start(&mut self, mut room: Room, cx: &mut Context<Self>) {
        self.leave(cx);
        self.generation += 1;
        let generation = self.generation;
        self.joining = true;
        self.ended = None;
        self.notice = None;
        let handle = room.handle();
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
            _events: events,
            _tick: tick,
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
        }
        self.reset(cx);
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        let me = self.room.me;
        self.room = RoomView::solo(me);
        self.members.clear();
        self.names.clear();
        self.host = None;
        self.code = None;
        self.joining = false;
        self.requests.clear();
        self.room_changed(cx);
        cx.notify();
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
            let me = self.room.me;
            self.push_chat(ChatLine {
                from: me,
                name: String::new(),
                text: text.to_owned(),
            });
            cx.notify();
        }
    }

    fn push_chat(&mut self, line: ChatLine) {
        if self.chat.len() >= CHAT_KEPT {
            self.chat.remove(0);
        }
        self.chat.push(line);
    }

    /// Answers a join request.
    pub fn approve(&mut self, guest: MemberKey, allow: bool) {
        self.send(RoomCommand::Approve { guest, allow });
    }

    fn on_event(&mut self, generation: u64, e: RoomEvent, cx: &mut Context<Self>) {
        if self.active.as_ref().is_none_or(|a| a.generation != generation) {
            return;
        }
        match e {
            RoomEvent::Created { code, .. } | RoomEvent::Joined { code, .. } => {
                self.code = Some(code);
                self.joining = false;
            }
            RoomEvent::Room {
                me,
                host,
                options,
                members,
                ..
            } => {
                self.room.me = me;
                self.room.in_room = true;
                self.room.host = host == me;
                self.room.media = options.media;
                self.host = Some(host);
                self.members = members;
                self.room_changed(cx);
            }
            RoomEvent::Peer { key, name } => {
                self.names.retain(|(k, _)| *k != key);
                self.names.push((key, name));
                if !self.room.peers.contains(&key) {
                    self.room.peers.push(key);
                }
                self.peers_changed(cx);
            }
            RoomEvent::PeerLeft { key, .. } => {
                self.room.peers.retain(|k| *k != key);
                self.peers_changed(cx);
            }
            RoomEvent::Media { state, at_ms } => {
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
                let (player, view) = (self.player(), self.player_view(cx));
                let mut out = Vec::new();
                self.core.on_control(&control, now_ms(), &self.room, &view, &mut out);
                self.run(player.as_ref(), out, cx);
            }
            RoomEvent::Chat { from, name, text } => self.push_chat(ChatLine { from, name, text }),
            RoomEvent::JoinRequest { guest, name } => self.requests.push((guest, name)),
            RoomEvent::JoinClosed { guest } => self.requests.retain(|(k, _)| *k != guest),
            RoomEvent::Code(code) => self.code = code,
            RoomEvent::Notice(n) | RoomEvent::Error(n) => self.notice = Some(n),
            RoomEvent::Closed(why) | RoomEvent::Failed(why) => {
                self.ended = Some(why);
                self.active = None;
                self.reset(cx);
            }
        }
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
        let view = self.read_player(cx);
        self.seen = view.clone();
        view
    }

    fn read_player(&self, cx: &App) -> PlayerView {
        let Some(p) = self.player() else {
            return PlayerView::default();
        };
        let s = p.state(cx);
        let loaded = s.open.is_some() && !s.opening && s.error.is_none();
        let file = s.media.as_ref().map(|m| MediaFile {
            name: m.title.clone(),
            size: match &m.identity {
                MediaIdentity::File { size, .. } => *size,
                _ => 0,
            },
            // Following the host's web video, channel or title is slice 12's.
            source: None,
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
            notice: (!waiting.is_empty()).then(|| format!("Waiting for {}", waiting.join(", "))),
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
            "joining": self.joining,
            "host": self.room.host,
            "me": short(&self.room.me),
            "code": self.code.as_ref().map(InviteCode::as_str),
            "members": self.members.len(),
            "peers": self.room.peers.iter().map(short).collect::<Vec<_>>(),
            "chat": self.chat.iter().map(|c| c.text.clone()).collect::<Vec<_>>(),
            "requests": self.requests.iter().map(|(k, n)| serde_json::json!({"key": hex(k), "name": n})).collect::<Vec<_>>(),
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
            "approve" => {
                let Some((guest, _)) = self.requests.iter().find(|(k, _)| hex(k) == arg(0)).cloned() else {
                    return Some(Err(format!("no request from {}", arg(0))));
                };
                self.approve(guest, arg(1) != "deny");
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

fn hex(k: &MemberKey) -> String {
    k.as_bytes().iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}"); // Writing to a String can't fail.
        s
    })
}
