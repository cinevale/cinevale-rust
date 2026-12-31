//! The player's numbers, each with the C++ line it comes from (`PLAN.md` §3.7).

use std::time::Duration;

/// Controls hide after this long playing with the pointer still (`PlayerView.qml:177`).
pub const CONTROLS_HIDE: Duration = Duration::from_millis(2500);
/// What ← and → skip, in seconds (`PlayerView.qml:261-262`).
pub const SKIP: f64 = 10.0;
/// What ↑ and ↓ change the volume by (`PlayerView.qml:263-264`).
pub const VOLUME_STEP: u8 = 5;
/// The source's own level, where the volume starts (`MpvPlayer.cpp:1112-1120`).
pub const VOLUME_FULL: u8 = 100;
/// The loudest volume: above full, as VLC's slider goes to 125 % (the maintainer's ask, 2026-12-31). gpui-video takes
/// up to 200 %, limiting amplified sound to full scale.
pub const VOLUME_MAX: u8 = 125;
/// The speeds in the Playback ▸ Playback Speed menu: the maintainer's presets (`PLAN.md` §1.1), spanning
/// [`SPEED_RANGE`].
pub const SPEEDS: [f64; 8] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 4.0];
/// The slowest and fastest speed (`PlayerControl.cpp:125`).
pub const SPEED_RANGE: (f64, f64) = (0.25, 4.0);
/// Position reports per second of video (`MpvPlayer.h:270`).
pub const POSITION_STEPS: u32 = 10;
/// How far back a live stream can be rewound (`MpvPlayer.cpp:53`).
pub const LIVE_REWIND: f64 = 60.0;
/// The live back buffer (`MpvPlayer.cpp:824-828`).
pub const LIVE_BACK_BYTES: u64 = 192 * 1024 * 1024;
/// The live cushion, with Settings → Playback → Live TV cushion on (`MpvPlayer.cpp:829`).
pub const LIVE_CUSHION: Duration = Duration::from_secs(10);
/// Under this far behind live counts as live (`PlayerView.qml:109`).
pub const AT_LIVE: f64 = 3.0;
/// A live skip smaller than this does nothing (`PlayerView.qml:148`).
pub const MIN_SKIP: f64 = 0.5;
/// How long a torrent may take to be ready to play (`MpvPlayer.cpp:387`).
pub const TORRENT_READY: Duration = Duration::from_secs(30);
/// How far ahead a backdrop trailer reads (`MpvPlayer.cpp:493`).
pub const BACKDROP_AHEAD: Duration = Duration::from_secs(30);
/// The longest header value from outside, in bytes (`MpvPlayer.cpp:637`).
pub const HEADER_MAX: usize = 500;
/// The longest stream link, in bytes (`PLAN.md` §3.2).
pub const URL_MAX: usize = 8 * 1024;
/// The longest recording title before its date, in characters (`MpvPlayer.cpp:914`).
pub const RECORDING_TITLE_MAX: usize = 80;
/// A recording smaller than this caught nothing (`MpvPlayer.cpp:998`).
pub const RECORDING_EMPTY: u64 = 4 * 1024;
/// The mini player's width: 30 % of the stage, within these bounds, in pixels (`Main.qml:387`).
pub const MINI_WIDTH: (f32, f32) = (240.0, 400.0);
/// The pause screen's fade (`PauseScreen.qml:18`).
pub const PAUSE_FADE: Duration = Duration::from_millis(600);
