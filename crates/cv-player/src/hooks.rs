//! The player's test-hook commands (`player.<command>`) and its part of the state (`features.player`). Test builds
//! only.

use std::path::PathBuf;
use std::time::Duration;

use cv_app_api::player::{MediaIdentity, OpenOptions, PlayerApi, PlayerState, SeekMode, Source};
use cv_app_api::serde_json::{Value, json};
use gpui::App;

/// `features.player`: what the bar and the tests read.
pub fn state(s: &PlayerState) -> Value {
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
    })
}

/// Runs `player.<name>`; `None` when there's no such command.
pub fn command(player: &dyn PlayerApi, name: &str, args: &[String], cx: &mut App) -> Option<Result<Value, String>> {
    let arg = || args.first().map_or("", String::as_str);
    Some(match name {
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
