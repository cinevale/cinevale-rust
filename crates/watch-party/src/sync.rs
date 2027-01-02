//! The sync controller's rules (watch-party PLAN.md section 3.10; the C++ app's `SyncController.cpp` and
//! `PlayerControl::apply`), as a state machine with no I/O: the app's glue hands it what the room and the player look
//! like now, and carries out the [`Action`]s it returns. One 500 ms tick while in a room: the host (or anyone in free
//! play) leads, sending its state every fourth tick or on a change; a member follows the host's last state with
//! [`drift::decide`], jumping or playing a little faster or slower until caught up.
//!
//! Owner: the app's glue (on the main thread) owns one [`SyncCore`] for the app's one player. Nothing here blocks or
//! allocates per frame; a tick is one drift decision. After a crash nothing is left: it lives in memory.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use cv_room_protocol::drift;
use cv_room_protocol::ledger::{MediaPolicy, MemberKey};
use cv_room_protocol::limits::RATE_PERMILLE;
use cv_room_protocol::media::{Control, MediaFile, MediaState, ReadyState};

/// The tick while in a room (`SyncController.cpp:24`).
pub const TICK: Duration = Duration::from_millis(500);

/// How long the player must buffer before the room waits for it. The player also reports blips of a few milliseconds
/// (a read-ahead briefly short, the audio clock catching up) that would pause everyone each time; mpv's
/// `paused-for-cache`, which the Qt app waited on, means a real underrun.
pub const BUFFERING_HOLD_MS: i64 = 500;

/// Whether the player has buffered for [`BUFFERING_HOLD_MS`] without a break; `since` keeps when it started.
pub fn held_buffering(buffering: bool, since: &mut Option<i64>, now_ms: i64) -> bool {
    if !buffering {
        *since = None;
        return false;
    }
    now_ms.saturating_sub(*since.get_or_insert(now_ms)) >= BUFFERING_HOLD_MS
}
/// The host sends its state at least this often, every fourth tick (`SyncController.cpp:23`).
pub const HEARTBEAT: Duration = Duration::from_millis(2000);
/// After a jump, a member lets the player land before measuring again (`SyncController.cpp:25`).
const SETTLE_MS: i64 = 1000;
/// Free play, after "Sync to host": a jump lands a little late while the decoder catches up; that's played away too
/// (`SyncController.cpp:129`).
const CATCH_UP_MS: i64 = 6000;
/// Nearer than this a member seeks exactly even on a stream; further, the keyframe is enough and the nudge closes
/// the rest (`SyncController.cpp:358`).
const EXACT_WITHIN: f64 = 5.0;

/// The room as the controller needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomView {
    /// In a room.
    pub in_room: bool,
    /// We're its host.
    pub host: bool,
    /// Who may control playback.
    pub media: MediaPolicy,
    /// Our key.
    pub me: MemberKey,
    /// The members linked to us.
    pub peers: Vec<MemberKey>,
}

impl RoomView {
    /// Not in a room.
    #[must_use]
    pub fn solo(me: MemberKey) -> Self {
        Self {
            in_room: false,
            host: false,
            media: MediaPolicy::HostOnly,
            me,
            peers: Vec::new(),
        }
    }

    /// In a free-play room: everyone drives their own player.
    #[must_use]
    pub fn free_play(&self) -> bool {
        self.in_room && self.media == MediaPolicy::FreePlay
    }

    /// We drive our own player: solo, host, or free play (`SyncController.cpp:109-112`).
    #[must_use]
    pub fn leading(&self) -> bool {
        !self.in_room || self.host || self.free_play()
    }
}

/// The player as the controller needs it.
#[allow(clippy::struct_excessive_bools, reason = "independent facts about the player")]
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlayerView {
    /// Something is open and playable.
    pub loaded: bool,
    /// Paused.
    pub paused: bool,
    /// Waiting for data.
    pub buffering: bool,
    /// The presented frame's time.
    pub position: Duration,
    /// The length, when known.
    pub duration: Option<Duration>,
    /// Live TV: each viewer's stream has its own timeline.
    pub live: bool,
    /// The speed set (the room's rate), without a nudge.
    pub speed: f64,
    /// What's open, for the host's state; a file of our own has a size.
    pub file: Option<MediaFile>,
}

/// One drift decision: how far behind the room we were and what we did about it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Followed {
    /// How far behind the room (ms; negative = ahead).
    pub drift_ms: i64,
    /// Whether it seeked.
    pub seek: bool,
    /// The speed nudge chosen (1.0 = none).
    pub speed: f64,
}

/// What the glue does for the controller.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Play our player.
    Play,
    /// Pause it.
    Pause,
    /// Seek it; `exact` to the frame, else the nearest keyframe.
    Seek {
        /// Where.
        to: Duration,
        /// To the frame.
        exact: bool,
    },
    /// Set its speed (the room's rate, shown on the bar).
    Speed(f64),
    /// Play at the speed times this, to catch up or fall back a little (1.0 ends it).
    Nudge(f64),
    /// Host: send the room our state.
    Media(MediaState),
    /// Ask the host of a media-Anyone room.
    Control(Control),
    /// Tell the room whether we can play.
    Ready(ReadyState),
}

/// The host's last state, on our clock.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Remote {
    state: MediaState,
    at_ms: i64,
}

impl Remote {
    fn playing(&self) -> bool {
        self.state.playing
    }

    fn rate(&self) -> f64 {
        f64::from(self.state.rate_permille) / 1000.0
    }

    fn position(&self) -> Duration {
        Duration::from_micros(self.state.position_us)
    }
}

/// The controller's state for the app's one player.
#[allow(clippy::struct_excessive_bools, reason = "independent flags")]
#[derive(Debug)]
pub struct SyncCore {
    /// Leading: whether we want to play, and at what rate.
    want_play: bool,
    rate: f64,
    /// Following: the host's last state (kept in free play, for "Sync to host").
    remote: Option<Remote>,
    /// A member without a say paused just its own player.
    local_pause: bool,
    settle_until: Option<i64>,
    nudging: bool,
    /// The nudge we last set (the player clears it on a seek).
    nudge: f64,
    /// The last drift decision: how far behind the room we were (ms, positive = behind), and what we did.
    last: Option<Followed>,
    catch_up_until: Option<i64>,
    ticks: u32,
    /// Host: the last state sent, without its position, to skip sending an unchanged one.
    last_sent: Option<MediaState>,
    /// Each member's ready state, and who plays on a TV.
    ready: HashMap<MemberKey, ReadyState>,
    casting: HashSet<MemberKey>,
    sent_ready: Option<ReadyState>,
    was_leading: bool,
    was_in_room: bool,
}

impl Default for SyncCore {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncCore {
    /// Not in a room, playing nothing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            want_play: false,
            rate: 1.0,
            remote: None,
            local_pause: false,
            settle_until: None,
            nudging: false,
            nudge: 1.0,
            last: None,
            catch_up_until: None,
            ticks: 0,
            last_sent: None,
            ready: HashMap::new(),
            casting: HashSet::new(),
            sent_ready: None,
            was_leading: true,
            was_in_room: false,
        }
    }

    /// Whether the room plays (leading: whether we want to), for the bar.
    #[must_use]
    pub fn playing(&self, room: &RoomView) -> bool {
        if room.leading() {
            self.want_play
        } else {
            self.remote.as_ref().is_some_and(Remote::playing) && !self.local_pause
        }
    }

    /// The room's speed.
    #[must_use]
    pub fn rate(&self, room: &RoomView) -> f64 {
        match (&self.remote, room.leading()) {
            (Some(r), false) => r.rate(),
            _ => self.rate,
        }
    }

    /// Whether we may control playback: leading, or a member of a media-Anyone room.
    #[must_use]
    pub fn can_control(&self, room: &RoomView) -> bool {
        room.leading() || room.media == MediaPolicy::Anyone
    }

    /// Free play right after "Sync to host": following the host until `now_ms` passes the catch-up window.
    #[must_use]
    pub fn catching_up(&self, now_ms: i64) -> bool {
        self.catch_up_until.is_some_and(|t| now_ms < t)
    }

    /// The last drift decision, for tests and diagnostics.
    #[must_use]
    pub fn last_followed(&self) -> Option<Followed> {
        self.last
    }

    /// Paused just for us (a member without control): play catches up with the room.
    #[must_use]
    pub fn paused_alone(&self) -> bool {
        self.local_pause
    }

    /// What the host plays, as its last state said (a member's view).
    #[must_use]
    pub fn host_file(&self, room: &RoomView) -> Option<&MediaFile> {
        if room.leading() {
            return None;
        }
        self.remote.as_ref().and_then(|r| r.state.file.as_ref())
    }

    /// Free play, not the host, with the host's state heard: "Sync to host" is offered.
    #[must_use]
    pub fn can_sync_to_host(&self, room: &RoomView) -> bool {
        room.free_play() && !room.host && self.remote.is_some()
    }

    /// Who the room waits for (`SyncController.cpp:154-174`): nobody outside a room or in free play; a member reads
    /// it from the host's state; the host counts itself when buffering and every member buffering (those without a
    /// file don't hold the room).
    #[must_use]
    pub fn waiting(&self, room: &RoomView, player: &PlayerView) -> Vec<MemberKey> {
        if !room.in_room || room.free_play() {
            return Vec::new();
        }
        if !room.leading() {
            return self.remote.as_ref().map_or_else(Vec::new, |r| r.state.waiting.clone());
        }
        let me = (player.buffering).then_some(room.me);
        me.into_iter()
            .chain(
                room.peers
                    .iter()
                    .filter(|k| self.ready.get(k) == Some(&ReadyState::Buffering))
                    .copied(),
            )
            .collect()
    }

    /// The tick (`SyncController.cpp:33-48`): the host sends its state every fourth; a member follows; free play
    /// after a sync catches up for a while, then goes its own way.
    pub fn tick(&mut self, now_ms: i64, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        if !room.in_room {
            return;
        }
        if room.leading() {
            self.ticks = self.ticks.wrapping_add(1);
            if self.ticks % 4 == 0 {
                self.broadcast(true, None, room, player, out);
            }
        } else {
            self.follow(false, now_ms, room, player, out);
        }
        match self.catch_up_until {
            Some(until) if now_ms > until => {
                self.catch_up_until = None;
                self.apply(room, player, out);
            }
            Some(_) => {
                // The host paused meanwhile: so do we, after too.
                self.want_play = self.remote.as_ref().is_some_and(Remote::playing);
                self.follow(true, now_ms, room, player, out);
            }
            None => {}
        }
    }

    /// The player opened, closed or buffers: the room hears of it, and a member's new file jumps to where the room
    /// is (`SyncController.cpp:92-100`).
    pub fn player_changed(&mut self, now_ms: i64, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        self.report_ready(room, player, out);
        if room.leading() {
            self.apply(room, player, out);
        } else {
            self.follow(false, now_ms, room, player, out);
        }
    }

    /// The room changed (entered, left, a new host, free play): carry on as the room was (`SyncController.cpp:390-425`).
    pub fn room_changed(&mut self, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        let before = self.remote.clone();
        // Entering a room leading (we made it): the room starts as our player is, not as we last wanted outside
        // one, where the player was driven without us.
        if room.in_room && !self.was_in_room && room.leading() {
            self.want_play = player.loaded && !player.paused;
            if player.speed.is_finite() && player.speed > 0.0 {
                self.rate = clamp_rate(player.speed);
            }
        }
        self.was_in_room = room.in_room;
        if !room.in_room || room.leading() {
            self.local_pause = false;
        }
        if !room.in_room {
            self.remote = None;
            self.ready.clear();
            self.casting.clear();
            // The next room starts with "no file".
            self.sent_ready = None;
        }
        if !room.in_room || !room.host {
            // Host again later: the first state goes out in full.
            self.last_sent = None;
        }
        self.report_ready(room, player, out);
        let lead = room.leading();
        if lead && !self.was_leading {
            // Took over, left, or free play: carry on as the room was.
            if let Some(r) = &before {
                self.want_play = r.playing();
                self.rate = r.rate();
            }
            // A free-play member keeps the host's state for "Sync to host".
            if !room.free_play() || room.host {
                self.remote = None;
            }
            self.apply(room, player, out);
        }
        if !room.in_room || room.host {
            self.catch_up_until = None;
        }
        self.was_leading = lead;
    }

    /// The host's state: kept, and a member follows it (`SyncController.cpp:427-455`).
    pub fn on_media(
        &mut self,
        state: MediaState,
        at_ms: i64,
        now_ms: i64,
        room: &RoomView,
        player: &PlayerView,
        out: &mut Vec<Action>,
    ) {
        if room.in_room && room.host {
            return;
        }
        self.remote = Some(Remote { state, at_ms });
        self.follow(false, now_ms, room, player, out);
    }

    /// A member's ready state: the host may have to wait, or may go on (`SyncController.cpp:83-89`).
    pub fn on_ready(
        &mut self,
        key: MemberKey,
        state: ReadyState,
        casting: bool,
        room: &RoomView,
        player: &PlayerView,
        out: &mut Vec<Action>,
    ) {
        self.ready.insert(key, state);
        if casting {
            self.casting.insert(key);
        } else {
            self.casting.remove(&key);
        }
        if room.leading() {
            self.apply(room, player, out);
        }
    }

    /// A member linked or left: someone who was buffering may have gone (`SyncController.cpp:66-70`).
    pub fn peers_changed(&mut self, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        self.ready.retain(|k, _| room.peers.contains(k));
        self.casting.retain(|k| room.peers.contains(k));
        if room.leading() {
            self.apply(room, player, out);
        }
    }

    /// Host of a media-Anyone room: a member's request, done as if ours (`SyncController.cpp:542-554`). Opening a web
    /// video or a channel is the following's part (slice 12).
    pub fn on_control(
        &mut self,
        control: &Control,
        now_ms: i64,
        room: &RoomView,
        player: &PlayerView,
        out: &mut Vec<Action>,
    ) {
        if !room.leading() {
            return;
        }
        match control {
            Control::Play => self.play(now_ms, room, player, out),
            Control::Pause => self.pause(room, player, out),
            Control::Seek { position_us } => self.seek(Duration::from_micros(*position_us), room, player, out),
            Control::Rate { permille } => self.set_rate(f64::from(*permille) / 1000.0, room, player, out),
            Control::WebVideo(_) | Control::Channel(_) => {}
        }
    }

    /// The user's Play (`SyncController.cpp:183-197`): ours when leading; a member that paused just its own goes
    /// back to wherever the room is; one with a say asks the host.
    pub fn play(&mut self, now_ms: i64, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        self.catch_up_until = None;
        if room.leading() {
            self.want_play = true;
            self.apply(room, player, out);
        } else if self.local_pause {
            self.local_pause = false;
            self.settle_until = None;
            self.follow(false, now_ms, room, player, out);
        } else if self.can_control(room) {
            out.push(Action::Control(Control::Play));
        }
    }

    /// The user's Pause (`SyncController.cpp:199-212`): without a say over the room, just ours (the room doesn't
    /// wait for us).
    pub fn pause(&mut self, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        self.catch_up_until = None;
        if room.leading() {
            self.want_play = false;
            self.apply(room, player, out);
        } else if self.can_control(room) {
            out.push(Action::Control(Control::Pause));
        } else {
            self.local_pause = true;
            if !player.paused {
                out.push(Action::Pause);
            }
        }
    }

    /// The user's seek (`SyncController.cpp:214-222`); the host's state goes out with the new position at once.
    pub fn seek(&mut self, to: Duration, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        self.catch_up_until = None;
        if room.leading() {
            out.push(Action::Seek { to, exact: true });
            self.broadcast(true, Some(to), room, player, out);
        } else if self.can_control(room) {
            let position_us = u64::try_from(to.as_micros()).unwrap_or(u64::MAX);
            out.push(Action::Control(Control::Seek { position_us }));
        }
    }

    /// The user's speed, within what the room takes (`SyncController.cpp:224-233`).
    pub fn set_rate(&mut self, rate: f64, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        let rate = clamp_rate(rate);
        self.catch_up_until = None;
        if room.leading() {
            self.rate = rate;
            self.apply(room, player, out);
        } else if self.can_control(room) {
            out.push(Action::Control(Control::Rate {
                permille: permille(rate),
            }));
        }
    }

    /// Free play: jump once to exactly where the host is, then carry on as the host was (`SyncController.cpp:121-133`).
    pub fn sync_to_host(&mut self, now_ms: i64, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        if !self.can_sync_to_host(room) || !player.loaded {
            return;
        }
        let Some(r) = &self.remote else { return };
        self.want_play = r.playing();
        self.rate = r.rate();
        self.settle_until = None;
        self.nudging = false;
        self.catch_up_until = Some(now_ms.saturating_add(CATCH_UP_MS));
        self.follow(true, now_ms, room, player, out);
    }

    /// Leading: our player as we want it, and the state out if it changed (`PlayerControl::apply`).
    fn apply(&mut self, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        if (player.speed - self.rate).abs() > f64::EPSILON {
            out.push(Action::Speed(self.rate));
        }
        let play = self.want_play && player.loaded && self.waiting(room, player).is_empty();
        if play == player.paused {
            out.push(if play { Action::Play } else { Action::Pause });
        }
        self.broadcast(false, None, room, player, out);
    }

    /// Host: the room's state, when it changed or `force`d (`SyncController.cpp:256-295`); `at` is where we're
    /// going (a seek just asked for), else the player's position.
    fn broadcast(
        &mut self,
        force: bool,
        at: Option<Duration>,
        room: &RoomView,
        player: &PlayerView,
        out: &mut Vec<Action>,
    ) {
        if !room.in_room || !room.host {
            // Whoever leads next starts with a full state.
            self.last_sent = None;
            return;
        }
        let waiting = self.waiting(room, player);
        let mut casting: Vec<MemberKey> = self.casting.iter().copied().collect();
        casting.sort();
        let state = MediaState {
            playing: self.want_play && player.loaded && waiting.is_empty(),
            position_us: 0,
            rate_permille: permille(self.rate),
            file: player.loaded.then(|| player.file.clone()).flatten(),
            waiting,
            casting,
        };
        if !force && self.last_sent.as_ref() == Some(&state) {
            return;
        }
        self.last_sent = Some(state.clone());
        let position = at.unwrap_or(player.position);
        out.push(Action::Media(MediaState {
            position_us: u64::try_from(position.as_micros()).unwrap_or(u64::MAX),
            ..state
        }));
    }

    /// A member: our player to where the host is now (`SyncController.cpp:297-366`).
    fn follow(&mut self, force: bool, now_ms: i64, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        let Some(r) = &self.remote else { return };
        if !player.loaded || (room.leading() && !force) || self.local_pause {
            return;
        }
        let (playing, rate) = (r.playing(), r.rate());
        if player.paused == playing {
            out.push(if playing { Action::Play } else { Action::Pause });
        }
        // Live TV: each viewer's stream has its own timeline, so only play and pause are the room's.
        if player.live || self.settle_until.is_some_and(|t| now_ms < t) {
            return;
        }
        let mut target = drift::target(playing, r.position(), r.at_ms, now_ms, rate);
        // Our copy may be shorter than the host's: stop at its end rather than seek past it again on every check.
        if let Some(end) = player.duration.filter(|d| !d.is_zero()) {
            let last = end.saturating_sub(Duration::from_millis(500));
            if target > last {
                if player.position >= end.saturating_sub(Duration::from_millis(1500)) {
                    return;
                }
                target = last;
            }
        }
        let gap = target.as_secs_f64() - player.position.as_secs_f64();
        let step = drift::decide(gap, playing, self.nudging);
        self.last = Some(Followed {
            // A gap of a few hours at most: well inside i64 milliseconds.
            #[allow(clippy::cast_possible_truncation, reason = "a position gap in ms fits i64")]
            drift_ms: (gap * 1000.0).round() as i64,
            seek: step.seek,
            speed: step.speed,
        });
        self.nudging = (step.speed - 1.0).abs() > f64::EPSILON;
        if step.seek {
            // Far off on a stream: the nearest keyframe is enough (an exact seek can rebuffer and pause the room); the
            // nudge closes the rest. A file of our own seeks exactly.
            let own = player.file.as_ref().is_some_and(|f| f.size > 0 && f.source.is_none());
            out.push(Action::Seek {
                to: target,
                exact: own || gap.abs() < EXACT_WITHIN,
            });
            self.settle_until = Some(now_ms.saturating_add(SETTLE_MS));
            // The player clears its nudge on a seek.
            self.nudge = 1.0;
        }
        if (player.speed - rate).abs() > f64::EPSILON {
            out.push(Action::Speed(rate));
        }
        if (step.speed - self.nudge).abs() > f64::EPSILON {
            self.nudge = step.speed;
            out.push(Action::Nudge(step.speed));
        }
    }

    /// Whether we can play, to the room, when it changed (`SyncController.cpp:368-388`).
    fn report_ready(&mut self, room: &RoomView, player: &PlayerView, out: &mut Vec<Action>) {
        if !room.in_room {
            return;
        }
        let state = if !player.loaded {
            ReadyState::NoFile
        } else if player.buffering {
            ReadyState::Buffering
        } else {
            ReadyState::Ready
        };
        if self.sent_ready != Some(state) {
            self.sent_ready = Some(state);
            out.push(Action::Ready(state));
        }
    }
}

/// A speed within what the room takes (0.25 to 4).
fn clamp_rate(rate: f64) -> f64 {
    let (lo, hi) = (f64::from(*RATE_PERMILLE.start()), f64::from(*RATE_PERMILLE.end()));
    if rate.is_finite() {
        (rate * 1000.0).clamp(lo, hi) / 1000.0
    } else {
        1.0
    }
}

/// A speed as the wire carries it.
fn permille(rate: f64) -> u16 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 250-4000 first"
    )]
    let p = (clamp_rate(rate) * 1000.0).round() as u16;
    p
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use ed25519_dalek::SigningKey;

    use super::*;

    fn key(n: u8) -> MemberKey {
        MemberKey::of(&SigningKey::from_bytes(&[n; 32]))
    }

    fn room(host: bool, media: MediaPolicy) -> RoomView {
        RoomView {
            in_room: true,
            host,
            media,
            me: key(1),
            peers: vec![key(2), key(3)],
        }
    }

    fn player(position_s: f64) -> PlayerView {
        PlayerView {
            loaded: true,
            paused: false,
            buffering: false,
            position: Duration::from_secs_f64(position_s),
            duration: Some(Duration::from_secs(600)),
            live: false,
            speed: 1.0,
            file: Some(MediaFile {
                name: "film.mkv".into(),
                size: 1_000,
                source: None,
            }),
        }
    }

    fn host_state(playing: bool, position_s: u64) -> MediaState {
        MediaState {
            playing,
            position_us: position_s * 1_000_000,
            rate_permille: 1000,
            file: None,
            waiting: vec![],
            casting: vec![],
        }
    }

    /// A member at 90 s, the host playing from 100 s a moment ago: far off, so it seeks exactly (a file of its own)
    /// and then waits a second for the player to land before measuring again (`SyncController.cpp:355-361`).
    #[test]
    fn a_member_far_behind_jumps_then_settles() {
        let (r, p) = (room(false, MediaPolicy::HostOnly), player(90.0));
        let mut c = SyncCore::new();
        c.room_changed(&r, &p, &mut vec![]);
        let mut out = vec![];
        c.on_media(host_state(true, 100), 1_000, 1_500, &r, &p, &mut out);
        assert_eq!(
            out,
            vec![Action::Seek {
                to: Duration::from_millis(100_500),
                exact: true
            }]
        );
        out.clear();
        c.tick(2_000, &r, &player(100.5), &mut out);
        assert!(out.is_empty(), "measured again while settling: {out:?}");
    }

    /// Small drift is played away at 1.05 / 0.95, starting above 100 ms and stopping under 30 ms.
    #[test]
    fn small_drift_is_nudged_away() {
        let r = room(false, MediaPolicy::HostOnly);
        let mut c = SyncCore::new();
        c.room_changed(&r, &player(0.0), &mut vec![]);
        let mut out = vec![];
        c.on_media(host_state(true, 100), 1_000, 1_000, &r, &player(99.8), &mut out);
        assert_eq!(out, vec![Action::Nudge(1.05)]);
        out.clear();
        c.tick(1_500, &r, &player(100.45), &mut out);
        assert!(out.is_empty(), "still nudging (50 ms behind, above 30): {out:?}");
        c.tick(2_000, &r, &player(100.98), &mut out);
        assert_eq!(out, vec![Action::Nudge(1.0)], "caught up (20 ms)");
    }

    /// The host's pause reaches a member's player; a member with no say pauses just its own (the room goes on, and
    /// its next Play catches it up).
    #[test]
    fn a_member_follows_pauses_and_can_pause_just_its_own() {
        let r = room(false, MediaPolicy::HostOnly);
        let mut c = SyncCore::new();
        c.room_changed(&r, &player(0.0), &mut vec![]);
        let mut out = vec![];
        c.on_media(host_state(false, 50), 0, 0, &r, &player(50.0), &mut out);
        assert_eq!(out, vec![Action::Pause]);
        out.clear();
        c.on_media(
            host_state(true, 50),
            0,
            0,
            &r,
            &PlayerView {
                paused: true,
                ..player(50.0)
            },
            &mut out,
        );
        assert_eq!(out, vec![Action::Play]);
        out.clear();
        c.pause(&r, &player(50.0), &mut out);
        assert_eq!(out, vec![Action::Pause], "just ours: no say over the room");
        assert!(!c.playing(&r));
        out.clear();
        c.tick(
            500,
            &r,
            &PlayerView {
                paused: true,
                ..player(50.0)
            },
            &mut out,
        );
        assert!(out.is_empty(), "a local pause isn't undone by the room: {out:?}");
        c.play(
            10_000,
            &r,
            &PlayerView {
                paused: true,
                ..player(50.0)
            },
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                Action::Play,
                Action::Seek {
                    to: Duration::from_secs(60),
                    exact: true
                }
            ],
            "Play catches up with the room"
        );
    }

    /// A member of a media-Anyone room asks the host instead of acting; the host does what's asked.
    #[test]
    fn media_anyone_members_ask_and_the_host_acts() {
        let member = room(false, MediaPolicy::Anyone);
        let mut c = SyncCore::new();
        c.room_changed(&member, &player(0.0), &mut vec![]);
        let mut out = vec![];
        c.seek(Duration::from_secs(30), &member, &player(0.0), &mut out);
        c.set_rate(1.5, &member, &player(0.0), &mut out);
        c.pause(&member, &player(0.0), &mut out);
        assert_eq!(
            out,
            vec![
                Action::Control(Control::Seek {
                    position_us: 30_000_000
                }),
                Action::Control(Control::Rate { permille: 1500 }),
                Action::Control(Control::Pause),
            ]
        );
        let host = room(true, MediaPolicy::Anyone);
        let mut h = SyncCore::new();
        h.room_changed(&host, &player(0.0), &mut vec![]);
        let mut out = vec![];
        h.on_control(
            &Control::Seek {
                position_us: 30_000_000,
            },
            0,
            &host,
            &player(0.0),
            &mut out,
        );
        assert_eq!(
            out.first(),
            Some(&Action::Seek {
                to: Duration::from_secs(30),
                exact: true
            })
        );
        assert!(
            matches!(out.last(), Some(Action::Media(m)) if m.position_us == 30_000_000),
            "the host's state goes out with the new place at once: {out:?}"
        );
    }

    /// The host waits while a member buffers: it pauses, and its state says who it waits for; once that member is
    /// ready it plays again (`PlayerControl::apply`).
    #[test]
    fn the_host_waits_for_a_buffering_member() {
        let r = room(true, MediaPolicy::HostOnly);
        let mut c = SyncCore::new();
        c.room_changed(&r, &player(0.0), &mut vec![]);
        let mut out = vec![];
        c.play(
            0,
            &r,
            &PlayerView {
                paused: true,
                ..player(10.0)
            },
            &mut out,
        );
        assert!(out.contains(&Action::Play));
        out.clear();
        c.on_ready(key(2), ReadyState::Buffering, false, &r, &player(10.0), &mut out);
        assert_eq!(out.first(), Some(&Action::Pause));
        assert!(
            matches!(out.last(), Some(Action::Media(m)) if !m.playing && m.waiting == vec![key(2)]),
            "{out:?}"
        );
        out.clear();
        c.on_ready(
            key(2),
            ReadyState::Ready,
            false,
            &r,
            &PlayerView {
                paused: true,
                ..player(10.0)
            },
            &mut out,
        );
        assert_eq!(out.first(), Some(&Action::Play));
        // A member without a file doesn't hold the room.
        out.clear();
        c.on_ready(key(3), ReadyState::NoFile, false, &r, &player(10.0), &mut out);
        assert!(!out.contains(&Action::Pause));
    }

    /// The host's heartbeat: every fourth tick, whether or not anything changed; unchanged states aren't sent
    /// between.
    #[test]
    fn the_host_sends_its_state_every_fourth_tick() {
        let r = room(true, MediaPolicy::HostOnly);
        let mut c = SyncCore::new();
        c.room_changed(&r, &player(0.0), &mut vec![]);
        let mut sent = 0;
        for t in 0..8 {
            let mut out = vec![];
            c.tick(t * 500, &r, &player(10.0), &mut out);
            sent += out.iter().filter(|a| matches!(a, Action::Media(_))).count();
        }
        assert_eq!(sent, 2);
    }

    /// Taking over: the new host carries on as the room was (playing, at its rate), not as its own player was
    /// (`SyncController.cpp:409-416`).
    #[test]
    fn a_new_host_carries_on_as_the_room_was() {
        let member = room(false, MediaPolicy::HostOnly);
        let mut c = SyncCore::new();
        c.room_changed(&member, &player(0.0), &mut vec![]);
        let mut state = host_state(true, 20);
        state.rate_permille = 1500;
        c.on_media(state, 0, 0, &member, &player(20.0), &mut vec![]);
        let host = room(true, MediaPolicy::HostOnly);
        let mut out = vec![];
        c.room_changed(
            &host,
            &PlayerView {
                paused: true,
                ..player(20.0)
            },
            &mut out,
        );
        assert!(c.playing(&host));
        assert!((c.rate(&host) - 1.5).abs() < 1e-9);
        assert!(
            out.contains(&Action::Speed(1.5)) && out.contains(&Action::Play),
            "{out:?}"
        );
    }

    /// Free play: each plays on its own; "Sync to host" jumps once to where the host is and carries on as the host
    /// was, then after the catch-up goes its own way again.
    #[test]
    fn free_play_syncs_once_to_the_host() {
        let r = room(false, MediaPolicy::FreePlay);
        let mut c = SyncCore::new();
        c.room_changed(&r, &player(0.0), &mut vec![]);
        let mut out = vec![];
        c.on_media(host_state(true, 300), 0, 0, &r, &player(10.0), &mut out);
        assert!(out.is_empty(), "free play doesn't follow: {out:?}");
        assert!(c.can_sync_to_host(&r));
        c.sync_to_host(1_000, &r, &player(10.0), &mut out);
        assert!(
            out.contains(&Action::Seek {
                to: Duration::from_secs(301),
                exact: true
            }),
            "{out:?}"
        );
        out.clear();
        c.tick(8_000, &r, &player(308.0), &mut out);
        assert!(!c.can_sync_to_host(&room(true, MediaPolicy::FreePlay)));
    }

    /// Our own copy shorter than the host's: stop at its end rather than seek past it again on every check.
    #[test]
    fn a_shorter_copy_stops_at_its_end() {
        let r = room(false, MediaPolicy::HostOnly);
        let mut c = SyncCore::new();
        c.room_changed(&r, &player(0.0), &mut vec![]);
        let p = PlayerView {
            duration: Some(Duration::from_secs(100)),
            ..player(99.0)
        };
        let mut out = vec![];
        c.on_media(host_state(true, 200), 0, 0, &r, &p, &mut out);
        assert!(out.is_empty(), "{out:?}");
    }

    /// Ready states go out only when they change; entering a room sends the first.
    #[test]
    fn ready_goes_out_when_it_changes() {
        let r = room(false, MediaPolicy::HostOnly);
        let mut c = SyncCore::new();
        let mut out = vec![];
        c.room_changed(&r, &PlayerView::default(), &mut out);
        assert_eq!(out, vec![Action::Ready(ReadyState::NoFile)]);
        out.clear();
        c.player_changed(0, &r, &PlayerView::default(), &mut out);
        assert_eq!(out, vec![]);
        c.player_changed(
            0,
            &r,
            &PlayerView {
                buffering: true,
                ..player(0.0)
            },
            &mut out,
        );
        assert_eq!(out, vec![Action::Ready(ReadyState::Buffering)]);
    }

    /// Making a room while something plays: the room starts playing at our speed, and nothing pauses us.
    #[test]
    fn a_new_rooms_host_carries_on_as_its_player_was() {
        let host = room(true, MediaPolicy::HostOnly);
        let p = PlayerView {
            speed: 1.5,
            ..player(42.0)
        };
        let mut c = SyncCore::new();
        let mut out = vec![];
        c.room_changed(&host, &p, &mut out);
        assert!(c.playing(&host));
        assert!((c.rate(&host) - 1.5).abs() < 1e-9);
        assert!(!out.contains(&Action::Pause), "{out:?}");
        out.clear();
        c.peers_changed(&host, &p, &mut out);
        assert!(
            !out.contains(&Action::Pause) && !out.iter().any(|a| matches!(a, Action::Speed(_))),
            "{out:?}"
        );
    }

    #[test]
    fn speeds_stay_in_the_rooms_range() {
        assert_eq!(permille(10.0), 4000);
        assert_eq!(permille(0.1), 250);
        assert_eq!(permille(f64::NAN), 1000);
        assert_eq!(permille(1.25), 1250);
    }

    /// Blips of buffering don't reach the room; buffering that lasts does, and ends at once.
    #[test]
    fn only_buffering_that_lasts_holds_the_room() {
        let mut since = None;
        assert!(!held_buffering(true, &mut since, 1_000));
        assert!(!held_buffering(true, &mut since, 1_499));
        assert!(!held_buffering(false, &mut since, 1_510), "a blip ends");
        assert!(
            !held_buffering(true, &mut since, 1_520),
            "a new blip starts the wait again"
        );
        assert!(held_buffering(true, &mut since, 2_020));
        assert!(!held_buffering(false, &mut since, 2_030), "ready again at once");
    }
}
