//! The player's test-hook commands (`player.<command>`) and its part of the state (`features.player`). Test builds
//! only.

use std::path::PathBuf;
use std::time::Duration;

use cv_app_api::player::{MediaIdentity, OpenOptions, PlayerApi, PlayerState, SeekMode, Shape, Source, Track};
use cv_app_api::serde_json::{Value, json};
use gpui::App;

/// `features.player`: what the bar and the tests read.
pub fn state(s: &PlayerState, ui: &crate::core::Ui) -> Value {
    let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    json!({
        "open": s.open.map(cv_app_api::player::OpenId::get),
        "title": s.media.as_ref().map(|m| m.title.clone()),
        "opening": s.opening,
        "paused": s.paused,
        "buffering": s.buffering,
        "position_ms": ms(s.position),
        "duration_ms": s.duration.map(ms),
        "speed": s.speed,
        "volume": s.volume,
        "muted": s.muted,
        "mode": format!("{:?}", s.mode).to_lowercase(),
        "video_size": s.video_size.map(|(w, h)| format!("{w}x{h}")),
        "decode_path": s.decode_path,
        "audio_tracks": s.audio_tracks.iter().map(|t| t.label.clone()).collect::<Vec<_>>(),
        "subtitle_tracks": s.subtitle_tracks.iter().map(|t| t.label.clone()).collect::<Vec<_>>(),
        "error": s.error.as_ref().map(|e| e.message.what.clone()),
        "audio": s.audio_tracks.iter().find(|t| t.selected).map(|t| t.label.clone()),
        "subtitle": s.subtitle_tracks.iter().find(|t| t.selected).map(|t| t.label.clone()),
        "secondary_subtitle": s.secondary_subtitle.and_then(|id| s.subtitle_tracks.iter().find(|t| t.id == id)).map(|t| t.label.clone()),
        "controls": ui.controls,
        "fullscreen": ui.fullscreen,
        "remaining": ui.remaining,
        "list": ui.list.map(crate::lists::List::name),
        "more": ui.more,
        "qualities": s.qualities.iter().map(crate::lists::quality_text).collect::<Vec<_>>(),
        "quality_playing": s.qualities.iter().find(|q| q.playing).map(crate::lists::quality_text),
        "quality": s.quality,
        "recording": s.recording.is_some(),
        "live": s.live.as_ref().map(|l| json!({
            "behind_ms": ms(l.behind),
            "at_live": l.at_live,
            "back_ms": ms(l.back),
            "ahead_ms": ms(l.ahead),
        })),
        "finishing": ui.finishing,
        "dialog": ui.dialog,
        "dialog_error": ui.dialog_error,
        "link": ui.link,
        "error_next": s.error.as_ref().and_then(|e| e.message.next.clone()),
        "aspect": s.aspect.map(|a| a.to_string()),
        "crop": s.crop.map(|c| c.to_string()),
    })
}

/// Runs `player.<name>`; `None` when there's no such command.
pub fn command(
    handle: &crate::PlayerHandle,
    name: &str,
    args: &[String],
    cx: &mut App,
) -> Option<Result<Value, String>> {
    if let Some(result) = tracks(handle, name, args, cx).or_else(|| others(handle, name, args, cx)) {
        return Some(result);
    }
    let player: &dyn PlayerApi = handle;
    let arg = || args.first().map_or("", String::as_str);
    let number = |what: &str| {
        arg()
            .parse::<f64>()
            .map_err(|_| format!("{name} takes {what}, not {:?}", arg()))
    };
    Some(match name {
        "volume" => number("0 to 125").and_then(|v| {
            if !(0.0..=f64::from(cv_player_rules::limits::VOLUME_MAX)).contains(&v) {
                return Err(format!("volume takes 0 to 125, not {v}"));
            }
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "0 to 125 by the check"
            )]
            player.set_volume(v.round() as u8, cx);
            Ok(Value::Null)
        }),
        "mute" => match arg() {
            "" | "toggle" => {
                let muted = player.state(cx).muted;
                player.set_muted(!muted, cx);
                Ok(Value::Null)
            }
            "on" | "off" => {
                player.set_muted(arg() == "on", cx);
                Ok(Value::Null)
            }
            other => Err(format!("mute takes on, off or toggle, not {other:?}")),
        },
        "rate" => number("a speed like 1.5")
            .and_then(|r| player.set_speed(r, cx).map(|()| Value::Null).map_err(|e| e.to_string())),
        "skip" => number("seconds").map(|s| {
            player.skip(s, cx);
            Value::Null
        }),
        "fullscreen" => {
            handle.toggle_fullscreen(cx);
            Ok(Value::Null)
        }
        // A file on this computer, opened paused as from the Open dialog.
        "file" => open_file(player, arg(), cx),
        "play" => {
            player.play(cx);
            Ok(Value::Null)
        }
        "pause" => {
            player.pause(cx);
            Ok(Value::Null)
        }
        "toggle" => {
            if player.state(cx).paused {
                player.play(cx);
            } else {
                player.pause(cx);
            }
            Ok(Value::Null)
        }
        "seek" => arg()
            .parse::<f64>()
            .ok()
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
            .map(|to| {
                player.seek(to, SeekMode::Exact, cx);
                Value::Null
            })
            .ok_or_else(|| format!("seek takes seconds, not {:?}", arg())),
        "stop" => {
            player.stop(cx);
            Ok(Value::Null)
        }
        _ => return None,
    })
}

/// The track, subtitle and list commands.
fn tracks(handle: &crate::PlayerHandle, name: &str, args: &[String], cx: &mut App) -> Option<Result<Value, String>> {
    let player: &dyn PlayerApi = handle;
    let arg = || args.first().map_or("", String::as_str);
    Some(match name {
        // The track lists with their ids, for `audio` and `sub`.
        "tracks" => {
            let s = player.state(cx);
            let list = |tracks: &[Track]| {
                tracks
                    .iter()
                    .map(|t| json!({ "id": t.id, "label": t.label, "selected": t.selected }))
                    .collect::<Vec<_>>()
            };
            Ok(json!({ "audio": list(&s.audio_tracks), "subtitles": list(&s.subtitle_tracks) }))
        }
        "audio" => arg()
            .parse::<u32>()
            .map_err(|_| format!("audio takes a track id, not {:?}", arg()))
            .and_then(|id| player.select_audio(id, cx).map_err(|e| e.to_string()))
            .map(|()| Value::Null),
        "sub" => match arg() {
            "off" => Ok(None),
            id => id
                .parse::<u32>()
                .map(Some)
                .map_err(|_| format!("sub takes a track id or off, not {id:?}")),
        }
        .and_then(|id| player.select_subtitle(id, cx).map_err(|e| e.to_string()))
        .map(|()| Value::Null),
        // The secondary subtitle track, as Subtitles ▸ Secondary Subtitle Track.
        "sub2" => match arg() {
            "off" => Ok(None),
            id => id
                .parse::<u32>()
                .map(Some)
                .map_err(|_| format!("sub2 takes a track id or off, not {id:?}")),
        }
        .and_then(|id| player.select_secondary_subtitle(id, cx).map_err(|e| e.to_string()))
        .map(|()| Value::Null),
        // A subtitle file, as from "Load from file…" (a failure shows as a toast, as there).
        "subfile" => {
            let path = PathBuf::from(arg());
            if path.is_absolute() {
                handle.load_subtitle_file(&path, cx);
                Ok(Value::Null)
            } else {
                Err("subfile takes an absolute path".to_owned())
            }
        }
        // A folder's videos as the playlist, as Open Folder… once a folder is chosen.
        "folder" => {
            let path = PathBuf::from(arg());
            if path.is_absolute() {
                handle.open_folder(path, cx);
                Ok(Value::Null)
            } else {
                Err("folder takes an absolute path".to_owned())
            }
        }
        // Opens a list over the bar (audio, subtitles, speed, more, aspect, crop), or closes it (none).
        "list" => match arg() {
            "none" => {
                handle.toggle_list(None, cx);
                Ok(Value::Null)
            }
            name => crate::lists::List::named(name)
                .map(|list| {
                    if handle.ui(cx).list != Some(list) {
                        handle.toggle_list(Some(list), cx);
                    }
                    Value::Null
                })
                .ok_or_else(|| format!("list takes audio, subtitles, speed, aspect, crop or none, not {name:?}")),
        },
        _ => return None,
    })
}

/// The dialog, recording, live, shown and shape commands.
fn others(handle: &crate::PlayerHandle, name: &str, args: &[String], cx: &mut App) -> Option<Result<Value, String>> {
    let player: &dyn PlayerApi = handle;
    let arg = || args.first().map_or("", String::as_str);
    Some(match name {
        // A link, typed into the Open dialog and played, as the user would.
        "open" => {
            handle.open_link(arg(), cx);
            Ok(Value::Null)
        }
        // The Open dialog, shown at the next draw.
        "opendialog" => {
            handle.show_open_dialog(cx);
            Ok(Value::Null)
        }
        // The dialog showing, closed as by Esc.
        "dismiss" => {
            handle.dismiss_dialog(cx);
            Ok(Value::Null)
        }
        // Recording: on, off or toggle (as R).
        "record" => match arg() {
            "on" => player.start_recording(cx).map(|()| Value::Null).map_err(|e| e.what),
            "off" => {
                player.stop_recording(cx);
                Ok(Value::Null)
            }
            "" | "toggle" => {
                if player.state(cx).recording.is_some() {
                    player.stop_recording(cx);
                    Ok(Value::Null)
                } else {
                    player.start_recording(cx).map(|()| Value::Null).map_err(|e| e.what)
                }
            }
            other => Err(format!("record takes on, off or toggle, not {other:?}")),
        },
        // Shown or hidden, as a feature would (the library hides the player while it's browsed).
        "shown" => match arg() {
            "on" | "off" => {
                player.set_shown(arg() == "on", cx);
                Ok(Value::Null)
            }
            other => Err(format!("shown takes on or off, not {other:?}")),
        },
        // Back to live, as a click on LIVE.
        "golive" => {
            player.go_live(cx);
            Ok(Value::Null)
        }
        // The picture's shape: 16:9, 2.35:1... or default.
        "aspect" | "crop" => match arg() {
            "default" => Ok(None),
            text => Shape::parse(text).map_err(|e| e.to_string()),
        }
        .map(|shape| {
            if name == "aspect" {
                player.set_aspect(shape, cx);
            } else {
                player.set_crop(shape, cx);
            }
            Value::Null
        }),
        _ => return None,
    })
}

fn open_file(player: &dyn PlayerApi, path: &str, cx: &mut App) -> Result<Value, String> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err("file takes an absolute path".to_owned());
    }
    // A stat on the UI thread: test hooks only (the Open dialog, slice 7, reads it off the UI thread).
    let size = std::fs::metadata(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    let title = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let options = OpenOptions::new(
        MediaIdentity::File {
            path: path.clone(),
            size,
        },
        title,
    );
    let id = player
        .open(Source::File(path), options, cx)
        .map_err(|e| e.to_string())?;
    Ok(json!({ "open": id.get() }))
}
