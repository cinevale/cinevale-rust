//! A pretend player for features' tests (Cargo feature `fake-player`, test builds only): it keeps the
//! [`PlayerApi`] rules (new ids per open, overtaken ids refused, events in order, values clamped) without decoding
//! anything, opens at once, and records every call.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use cv_core::error::UserMessage;
use cv_core::time::UnixMillis;
use cv_player_rules::limits::{SPEED_RANGE, VOLUME_MAX};
use gpui::{AnyView, App, AppContext as _, Context, IntoElement, Render, Subscription, Window};

use super::{
    FailureKind, MediaIdentity, MediaInfo, OpenError, OpenId, OpenOptions, PlayerApi, PlayerError, PlayerEvent,
    PlayerFailure, PlayerListener, PlayerMode, PlayerState, RecordingState, SeekMode, Shape, SidePlayer, Source,
    StreamSource, Track,
};

/// The pretend player. Owner: the test; main thread only.
#[derive(Default)]
pub struct FakePlayer {
    state: RefCell<PlayerState>,
    last: Cell<u64>,
    nudge: Cell<f64>,
    stream: RefCell<Option<StreamSource>>,
    calls: RefCell<Vec<String>>,
    listeners: Rc<RefCell<Vec<(u64, PlayerListener)>>>,
    next_listener: Cell<u64>,
}

impl FakePlayer {
    /// A pretend player with nothing open.
    #[must_use]
    pub fn new() -> Rc<Self> {
        let fake = Rc::new(Self::default());
        fake.nudge.set(1.0);
        fake
    }

    /// Every call so far, in order, as `"name args"`.
    #[must_use]
    pub fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }

    /// The sync nudge in effect (1.0 is none).
    #[must_use]
    pub fn nudge(&self) -> f64 {
        self.nudge.get()
    }

    /// Gives what's open a duration, tracks or a live state, as a real open would.
    pub fn set_media(&self, cx: &mut App, f: impl FnOnce(&mut PlayerState)) {
        f(&mut self.state.borrow_mut());
        self.emit(&PlayerEvent::Changed, cx);
    }

    /// Plays what's open to its end.
    pub fn finish(&self, cx: &mut App) {
        let id = self.state.borrow().open;
        if let Some(id) = id {
            {
                let mut s = self.state.borrow_mut();
                s.paused = true;
                s.position = s.duration.unwrap_or(s.position);
            }
            self.emit(&PlayerEvent::Ended { id }, cx);
        }
    }

    /// What `stream_source` returns.
    pub fn set_stream_source(&self, source: Option<StreamSource>) {
        *self.stream.borrow_mut() = source;
    }

    fn log(&self, call: String) {
        self.calls.borrow_mut().push(call);
    }

    fn fresh_id(&self) -> OpenId {
        let id = OpenId::new(self.last.get()).next();
        self.last.set(id.get());
        id
    }

    fn current(&self, id: OpenId) -> Result<(), OpenError> {
        if id.get() == self.last.get() {
            Ok(())
        } else {
            Err(OpenError::Overtaken)
        }
    }

    /// Calls every listener; listeners added or dropped meanwhile are kept or left out.
    fn emit(&self, event: &PlayerEvent, cx: &mut App) {
        let mut running = std::mem::take(&mut *self.listeners.borrow_mut());
        for (_, f) in &mut running {
            f(event, cx);
        }
        let mut listeners = self.listeners.borrow_mut();
        let added = std::mem::take(&mut *listeners);
        *listeners = running;
        listeners.extend(added);
    }

    /// Ends what's open (stopping a recording), leaving the player empty.
    fn close(&self, cx: &mut App) {
        if self.state.borrow().recording.is_some() {
            self.stop_recording(cx);
        }
        let closed = {
            let mut s = self.state.borrow_mut();
            let id = s.open.take();
            let mode = s.mode;
            *s = PlayerState {
                mode,
                volume: s.volume,
                muted: s.muted,
                ..PlayerState::default()
            };
            id
        };
        if let Some(id) = closed {
            self.emit(&PlayerEvent::Closed { id }, cx);
        }
    }

    fn opened(&self, id: OpenId, options: OpenOptions, cx: &mut App) {
        {
            let mut s = self.state.borrow_mut();
            s.open = Some(id);
            s.media = Some(MediaInfo {
                identity: options.identity,
                title: options.title,
                record_as: options.record_as,
            });
            s.pending = None;
            s.opening = false;
            s.error = None;
            s.paused = !options.play_when_open;
            s.position = options.start.unwrap_or_default();
        }
        self.emit(&PlayerEvent::Opened { id }, cx);
    }

    fn tracks(&self, audio: bool) -> std::cell::RefMut<'_, Vec<Track>> {
        std::cell::RefMut::map(self.state.borrow_mut(), |s| {
            if audio {
                &mut s.audio_tracks
            } else {
                &mut s.subtitle_tracks
            }
        })
    }
}

impl PlayerApi for FakePlayer {
    fn open(&self, source: Source, options: OpenOptions, cx: &mut App) -> Result<OpenId, OpenError> {
        self.log(format!("open {source:?}"));
        self.close(cx);
        let id = self.fresh_id();
        self.emit(
            &PlayerEvent::Opening {
                id,
                identity: options.identity.clone(),
            },
            cx,
        );
        self.opened(id, options, cx);
        Ok(id)
    }

    fn reserve(&self, identity: MediaIdentity, title: &str, cx: &mut App) -> OpenId {
        self.log(format!("reserve {title}"));
        self.close(cx);
        let id = self.fresh_id();
        {
            let mut s = self.state.borrow_mut();
            s.opening = true;
            s.pending = Some(identity.clone());
        }
        self.emit(&PlayerEvent::Opening { id, identity }, cx);
        id
    }

    fn open_reserved(&self, id: OpenId, source: Source, options: OpenOptions, cx: &mut App) -> Result<(), OpenError> {
        self.log(format!("open_reserved {} {source:?}", id.get()));
        self.current(id)?;
        self.opened(id, options, cx);
        Ok(())
    }

    fn fail_reserved(&self, id: OpenId, failure: PlayerFailure, cx: &mut App) -> Result<(), OpenError> {
        self.log(format!("fail_reserved {}", id.get()));
        self.current(id)?;
        let (kind, while_opening) = (failure.kind, failure.while_opening);
        {
            let mut s = self.state.borrow_mut();
            s.opening = false;
            s.error = Some(failure);
        }
        self.emit(
            &PlayerEvent::Failed {
                id,
                kind,
                while_opening,
            },
            cx,
        );
        Ok(())
    }

    fn replace_source(&self, id: OpenId, source: Source, cx: &mut App) -> Result<(), OpenError> {
        self.log(format!("replace_source {} {source:?}", id.get()));
        self.current(id)?;
        if self.state.borrow().recording.is_some() {
            self.stop_recording(cx);
        }
        self.emit(&PlayerEvent::Changed, cx);
        Ok(())
    }

    fn stop(&self, cx: &mut App) {
        self.log("stop".to_owned());
        self.close(cx);
    }

    fn source_gone(&self, id: OpenId, message: UserMessage, cx: &mut App) {
        self.log(format!("source_gone {}", id.get()));
        if self.current(id).is_err() || self.state.borrow().open != Some(id) {
            return;
        }
        self.close(cx);
        self.state.borrow_mut().error = Some(PlayerFailure {
            message,
            kind: FailureKind::SourceGone,
            page: None,
            while_opening: false,
        });
        self.emit(
            &PlayerEvent::Failed {
                id,
                kind: FailureKind::SourceGone,
                while_opening: false,
            },
            cx,
        );
    }

    fn play(&self, cx: &mut App) {
        self.log("play".to_owned());
        self.state.borrow_mut().paused = false;
        self.emit(&PlayerEvent::Changed, cx);
    }

    fn pause(&self, cx: &mut App) {
        self.log("pause".to_owned());
        self.state.borrow_mut().paused = true;
        self.emit(&PlayerEvent::Changed, cx);
    }

    fn seek(&self, to: Duration, mode: SeekMode, cx: &mut App) {
        self.log(format!("seek {to:?} {mode:?}"));
        {
            let mut s = self.state.borrow_mut();
            s.position = s.duration.map_or(to, |d| to.min(d));
        }
        self.emit(&PlayerEvent::Changed, cx);
    }

    fn set_speed(&self, speed: f64, cx: &mut App) -> Result<(), PlayerError> {
        self.log(format!("set_speed {speed}"));
        if !(SPEED_RANGE.0..=SPEED_RANGE.1).contains(&speed) {
            return Err(PlayerError::OutOfRange);
        }
        self.state.borrow_mut().speed = speed;
        self.emit(&PlayerEvent::Changed, cx);
        Ok(())
    }

    fn set_rate_nudge(&self, factor: f64, _cx: &mut App) {
        self.log(format!("set_rate_nudge {factor}"));
        self.nudge.set(if factor.is_finite() {
            factor.clamp(0.9, 1.1)
        } else {
            1.0
        });
    }

    fn set_volume(&self, volume: u8, cx: &mut App) {
        self.log(format!("set_volume {volume}"));
        self.state.borrow_mut().volume = volume.min(VOLUME_MAX);
        self.emit(&PlayerEvent::Changed, cx);
    }

    fn set_muted(&self, muted: bool, cx: &mut App) {
        self.log(format!("set_muted {muted}"));
        self.state.borrow_mut().muted = muted;
        self.emit(&PlayerEvent::Changed, cx);
    }

    fn select_audio(&self, id: u32, cx: &mut App) -> Result<(), PlayerError> {
        self.log(format!("select_audio {id}"));
        {
            let mut tracks = self.tracks(true);
            if !tracks.iter().any(|t| t.id == id) {
                return Err(PlayerError::NoSuchTrack(id));
            }
            for t in tracks.iter_mut() {
                t.selected = t.id == id;
            }
        }
        self.emit(&PlayerEvent::Changed, cx);
        Ok(())
    }

    fn select_subtitle(&self, id: Option<u32>, cx: &mut App) -> Result<(), PlayerError> {
        self.log(format!("select_subtitle {id:?}"));
        {
            let mut tracks = self.tracks(false);
            if let Some(id) = id
                && !tracks.iter().any(|t| t.id == id)
            {
                return Err(PlayerError::NoSuchTrack(id));
            }
            for t in tracks.iter_mut() {
                t.selected = Some(t.id) == id;
            }
        }
        {
            let mut s = self.state.borrow_mut();
            if id.is_some() && s.secondary_subtitle == id {
                // The newest choice wins, as the player does.
                s.secondary_subtitle = None;
            }
        }
        self.emit(&PlayerEvent::Changed, cx);
        Ok(())
    }

    fn select_secondary_subtitle(&self, id: Option<u32>, cx: &mut App) -> Result<(), PlayerError> {
        self.log(format!("select_secondary_subtitle {id:?}"));
        {
            let mut s = self.state.borrow_mut();
            if s.open.is_none() {
                return Err(PlayerError::NothingOpen);
            }
            if let Some(id) = id {
                let track = s
                    .subtitle_tracks
                    .iter()
                    .find(|t| t.id == id)
                    .ok_or(PlayerError::NoSuchTrack(id))?;
                if track.selected {
                    return Err(PlayerError::SameTrack(id));
                }
            }
            s.secondary_subtitle = id;
        }
        self.emit(&PlayerEvent::Changed, cx);
        Ok(())
    }

    fn add_subtitle(&self, path: &Path, cx: &mut App) -> Result<u32, PlayerError> {
        self.log(format!("add_subtitle {}", path.display()));
        if self.state.borrow().open.is_none() {
            return Err(PlayerError::NothingOpen);
        }
        let id = {
            let mut tracks = self.tracks(false);
            let id = tracks.iter().map(|t| t.id).max().unwrap_or(0) + 1;
            for t in tracks.iter_mut() {
                t.selected = false;
            }
            tracks.push(Track {
                id,
                label: cv_player_rules::track_label(id, None, path.file_name().and_then(|n| n.to_str())),
                selected: true,
                codec: String::new(),
                stream_index: None,
                file: Some(path.to_owned()),
            });
            id
        };
        self.emit(&PlayerEvent::Changed, cx);
        Ok(id)
    }

    fn set_aspect(&self, shape: Option<Shape>, cx: &mut App) {
        self.log(format!("set_aspect {shape:?}"));
        self.state.borrow_mut().aspect = shape;
        self.emit(&PlayerEvent::Changed, cx);
    }

    fn set_crop(&self, shape: Option<Shape>, cx: &mut App) {
        self.log(format!("set_crop {shape:?}"));
        self.state.borrow_mut().crop = shape;
        self.emit(&PlayerEvent::Changed, cx);
    }

    fn set_fill(&self, fill: bool, cx: &mut App) {
        self.log(format!("set_fill {fill}"));
        self.state.borrow_mut().fill = fill;
        self.emit(&PlayerEvent::Changed, cx);
    }

    fn skip(&self, seconds: f64, cx: &mut App) {
        self.log(format!("skip {seconds}"));
        let (live, to) = {
            let s = self.state.borrow();
            let to = Duration::try_from_secs_f64((s.position.as_secs_f64() + seconds).max(0.0)).unwrap_or_default();
            (s.live.is_some(), to)
        };
        // Live skips are the real player's (the live clock); here a file's skip is a clamped seek.
        if !live {
            self.seek(to, SeekMode::Exact, cx);
        }
    }

    fn go_live(&self, _cx: &mut App) {
        self.log("go_live".to_owned());
    }

    fn start_recording(&self, cx: &mut App) -> Result<(), UserMessage> {
        self.log("start_recording".to_owned());
        if self.state.borrow().open.is_none() {
            return Err(UserMessage::just("Nothing is playing."));
        }
        self.state.borrow_mut().recording = Some(RecordingState { since: UnixMillis(0) });
        self.emit(&PlayerEvent::Changed, cx);
        Ok(())
    }

    fn stop_recording(&self, cx: &mut App) {
        self.log("stop_recording".to_owned());
        if self.state.borrow_mut().recording.take().is_some() {
            self.emit(&PlayerEvent::RecordingSaved { file: None }, cx);
        }
    }

    fn state(&self, _cx: &App) -> PlayerState {
        self.state.borrow().clone()
    }

    fn subscribe(&self, _cx: &mut App, f: PlayerListener) -> Subscription {
        let key = self.next_listener.get();
        self.next_listener.set(key + 1);
        self.listeners.borrow_mut().push((key, f));
        let listeners = Rc::downgrade(&self.listeners);
        Subscription::new(move || {
            if let Some(listeners) = listeners.upgrade() {
                listeners.borrow_mut().retain(|(k, _)| *k != key);
            }
        })
    }

    fn stream_source(&self, _cx: &App) -> Option<StreamSource> {
        self.stream.borrow().clone()
    }

    fn set_shown(&self, shown: bool, cx: &mut App) {
        self.log(format!("set_shown {shown}"));
        self.state.borrow_mut().mode = if shown { PlayerMode::Full } else { PlayerMode::Hidden };
        self.emit(&PlayerEvent::Changed, cx);
    }

    fn chrome_visible(&self, _cx: &App) -> bool {
        true
    }

    fn side_player(&self, cx: &mut App) -> Rc<dyn SidePlayer> {
        self.log("side_player".to_owned());
        Rc::new(FakeSidePlayer(FakePlayer::new(), cx.new(|_| Blank).into()))
    }
}

/// The side player's stand-in: a second [`FakePlayer`], shown as nothing.
pub struct FakeSidePlayer(Rc<FakePlayer>, AnyView);

/// Draws nothing.
struct Blank;

impl Render for Blank {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl SidePlayer for FakeSidePlayer {
    fn open(&self, source: Source, options: OpenOptions, cx: &mut App) -> Result<OpenId, OpenError> {
        self.0.open(source, options, cx)
    }
    fn play(&self, cx: &mut App) {
        self.0.play(cx);
    }
    fn pause(&self, cx: &mut App) {
        self.0.pause(cx);
    }
    fn seek(&self, to: Duration, mode: SeekMode, cx: &mut App) {
        self.0.seek(to, mode, cx);
    }
    fn set_volume(&self, volume: u8, cx: &mut App) {
        self.0.set_volume(volume, cx);
    }
    fn set_muted(&self, muted: bool, cx: &mut App) {
        self.0.set_muted(muted, cx);
    }
    fn set_fill(&self, fill: bool, cx: &mut App) {
        self.0.set_fill(fill, cx);
    }
    fn state(&self, cx: &App) -> PlayerState {
        self.0.state(cx)
    }
    fn view(&self) -> AnyView {
        self.1.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    use crate::player::{CachePolicy, OpenOptions};

    fn file(name: &str) -> (Source, OpenOptions) {
        let path = std::path::PathBuf::from(format!("/films/{name}.mkv"));
        let identity = MediaIdentity::File {
            path: path.clone(),
            size: 1,
        };
        (Source::File(path), OpenOptions::new(identity, name))
    }

    type Seen = Rc<RefCell<Vec<PlayerEvent>>>;

    /// The player as features see it, and every event it sent.
    fn player(cx: &mut App) -> (Rc<FakePlayer>, Rc<dyn PlayerApi>, Seen, Subscription) {
        let fake = FakePlayer::new();
        let api: Rc<dyn PlayerApi> = fake.clone();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = seen.clone();
        let sub = api.subscribe(cx, Box::new(move |e, _| log.borrow_mut().push(e.clone())));
        (fake, api, seen, sub)
    }

    #[test]
    fn every_open_gets_a_newer_id_and_opens_paused_where_asked() {
        TestAppContext::single().update(|cx| {
            let (_fake, api, seen, _sub) = player(cx);
            let (src, opts) = file("a");
            let a = api.open(src, opts, cx).unwrap();
            assert!(api.state(cx).paused, "opens paused");
            let (src, mut opts) = file("b");
            opts.play_when_open = true;
            opts.start = Some(Duration::from_secs(30));
            opts.cache = CachePolicy::Live;
            let b = api.open(src, opts, cx).unwrap();
            assert!(b > a);
            let s = api.state(cx);
            assert!(!s.paused);
            assert_eq!(s.position, Duration::from_secs(30));
            assert_eq!(s.open, Some(b));
            let kinds: Vec<_> = seen.borrow().iter().map(std::mem::discriminant).collect();
            let want: Vec<_> = [
                PlayerEvent::Opening {
                    id: a,
                    identity: MediaIdentity::Link,
                },
                PlayerEvent::Opened { id: a },
                PlayerEvent::Closed { id: a },
                PlayerEvent::Opening {
                    id: b,
                    identity: MediaIdentity::Link,
                },
                PlayerEvent::Opened { id: b },
            ]
            .iter()
            .map(std::mem::discriminant)
            .collect();
            assert_eq!(kinds, want);
        });
    }

    #[test]
    fn an_overtaken_reservation_can_neither_open_nor_fail() {
        TestAppContext::single().update(|cx| {
            let (_fake, api, seen, _sub) = player(cx);
            let first = api.reserve(MediaIdentity::Link, "first", cx);
            let second = api.reserve(MediaIdentity::Link, "second", cx);
            let (src, opts) = file("late");
            assert_eq!(
                api.open_reserved(first, src, opts.clone(), cx),
                Err(OpenError::Overtaken)
            );
            let failure = PlayerFailure {
                message: UserMessage::just("no"),
                kind: FailureKind::Lookup,
                page: None,
                while_opening: true,
            };
            assert_eq!(api.fail_reserved(first, failure.clone(), cx), Err(OpenError::Overtaken));
            assert_eq!(
                api.replace_source(first, Source::File("/x".into()), cx),
                Err(OpenError::Overtaken)
            );
            assert!(api.state(cx).opening, "the second is still opening");
            api.fail_reserved(second, failure, cx).unwrap();
            assert_eq!(api.state(cx).error.map(|e| e.kind), Some(FailureKind::Lookup));
            assert!(matches!(seen.borrow().last(), Some(PlayerEvent::Failed { id, .. }) if *id == second));
        });
    }

    #[test]
    fn a_source_gone_for_an_old_open_is_ignored() {
        TestAppContext::single().update(|cx| {
            let (_fake, api, _seen, _sub) = player(cx);
            let (src, opts) = file("a");
            let a = api.open(src, opts.clone(), cx).unwrap();
            let (src, opts) = file("b");
            let b = api.open(src, opts, cx).unwrap();
            api.source_gone(a, UserMessage::just("gone"), cx);
            assert_eq!(api.state(cx).open, Some(b));
            api.source_gone(b, UserMessage::just("gone"), cx);
            let s = api.state(cx);
            assert_eq!(s.open, None);
            assert_eq!(s.error.map(|e| e.kind), Some(FailureKind::SourceGone));
        });
    }

    #[test]
    fn values_are_kept_in_range() {
        TestAppContext::single().update(|cx| {
            let (fake, api, _seen, _sub) = player(cx);
            let (src, opts) = file("a");
            api.open(src, opts, cx).unwrap();
            fake.set_media(cx, |s| s.duration = Some(Duration::from_secs(100)));
            assert_eq!(api.set_speed(5.0, cx), Err(PlayerError::OutOfRange));
            assert_eq!(api.set_speed(f64::NAN, cx), Err(PlayerError::OutOfRange));
            api.set_speed(2.0, cx).unwrap();
            api.set_volume(255, cx);
            assert_eq!(api.state(cx).volume, cv_player_rules::limits::VOLUME_MAX);
            api.set_rate_nudge(2.0, cx);
            assert!((fake.nudge() - 1.1).abs() < 1e-9);
            api.set_rate_nudge(f64::NAN, cx);
            assert!((fake.nudge() - 1.0).abs() < 1e-9);
            api.seek(Duration::from_secs(500), SeekMode::Exact, cx);
            assert_eq!(api.state(cx).position, Duration::from_secs(100));
            api.skip(-1000.0, cx);
            assert_eq!(api.state(cx).position, Duration::ZERO);
        });
    }

    #[test]
    fn tracks_and_subtitle_files() {
        TestAppContext::single().update(|cx| {
            let (fake, api, _seen, _sub) = player(cx);
            assert_eq!(api.add_subtitle(Path::new("/s.srt"), cx), Err(PlayerError::NothingOpen));
            let (src, opts) = file("a");
            api.open(src, opts, cx).unwrap();
            fake.set_media(cx, |s| {
                s.audio_tracks = vec![
                    Track {
                        id: 1,
                        label: "English".into(),
                        selected: true,
                        codec: "aac".into(),
                        stream_index: Some(1),
                        file: None,
                    },
                    Track {
                        id: 2,
                        label: "Français".into(),
                        selected: false,
                        codec: "aac".into(),
                        stream_index: Some(2),
                        file: None,
                    },
                ];
            });
            assert_eq!(api.select_audio(9, cx), Err(PlayerError::NoSuchTrack(9)));
            api.select_audio(2, cx).unwrap();
            let audio = api.state(cx).audio_tracks;
            assert!(!audio[0].selected && audio[1].selected);
            let id = api.add_subtitle(Path::new("/subs/film.en.srt"), cx).unwrap();
            let subs = api.state(cx).subtitle_tracks;
            assert_eq!(
                (subs[0].id, subs[0].selected, subs[0].label.as_str()),
                (id, true, "film.en.srt")
            );
            api.select_subtitle(None, cx).unwrap();
            assert!(!api.state(cx).subtitle_tracks[0].selected);
        });
    }

    #[test]
    fn a_secondary_subtitle_is_never_the_selected_track() {
        TestAppContext::single().update(|cx| {
            let (_fake, api, _seen, _sub) = player(cx);
            assert_eq!(
                api.select_secondary_subtitle(Some(1), cx),
                Err(PlayerError::NothingOpen)
            );
            let (src, opts) = file("a");
            api.open(src, opts, cx).unwrap();
            let en = api.add_subtitle(Path::new("/subs/film.en.srt"), cx).unwrap();
            let fr = api.add_subtitle(Path::new("/subs/film.fr.srt"), cx).unwrap();
            assert_eq!(
                api.select_secondary_subtitle(Some(fr), cx),
                Err(PlayerError::SameTrack(fr))
            );
            assert_eq!(
                api.select_secondary_subtitle(Some(9), cx),
                Err(PlayerError::NoSuchTrack(9))
            );
            api.select_secondary_subtitle(Some(en), cx).unwrap();
            assert_eq!(api.state(cx).secondary_subtitle, Some(en));
            // Picking the secondary's track as the primary turns the secondary off.
            api.select_subtitle(Some(en), cx).unwrap();
            assert_eq!(api.state(cx).secondary_subtitle, None);
            api.select_secondary_subtitle(Some(fr), cx).unwrap();
            api.select_secondary_subtitle(None, cx).unwrap();
            assert_eq!(api.state(cx).secondary_subtitle, None);
        });
    }

    #[test]
    fn a_recording_ends_before_the_next_open_and_a_dropped_subscription_hears_nothing() {
        TestAppContext::single().update(|cx| {
            let (_fake, api, seen, sub) = player(cx);
            assert!(api.start_recording(cx).is_err(), "nothing open");
            let (src, opts) = file("a");
            let a = api.open(src, opts, cx).unwrap();
            api.start_recording(cx).unwrap();
            let (src, opts) = file("b");
            api.open(src, opts, cx).unwrap();
            let events = seen.borrow().clone();
            let saved = events
                .iter()
                .position(|e| matches!(e, PlayerEvent::RecordingSaved { .. }))
                .unwrap();
            let closed = events.iter().position(|e| *e == PlayerEvent::Closed { id: a }).unwrap();
            assert!(saved < closed, "{events:?}");
            drop(sub);
            let before = seen.borrow().len();
            api.pause(cx);
            assert_eq!(seen.borrow().len(), before);
        });
    }

    #[test]
    fn the_side_player_is_a_separate_player() {
        TestAppContext::single().update(|cx| {
            let (_fake, api, _seen, _sub) = player(cx);
            let side = api.side_player(cx);
            let (src, opts) = file("trailer");
            side.open(src, opts, cx).unwrap();
            side.set_volume(10, cx);
            assert_eq!(side.state(cx).volume, 10);
            assert_eq!(api.state(cx).open, None, "the app's player is untouched");
            assert_eq!(api.state(cx).volume, 100);
        });
    }
}
