//! Recording's file work (`PLAN.md` §3.5): the folder, a free name, what a finished recording leaves (the file and
//! its note, or nothing), and the `.part` files a crash left. Plain functions on paths, run off the UI thread by the
//! core; the recording itself is gpui-video's.
//!
//! Every file here is in `<home>/recordings` and named by the app: nothing else in that folder is touched.

use std::io;
use std::path::{Path, PathBuf};

use cv_app_api::player::RecordKind;
use cv_core::time::UnixMillis;
use cv_player_rules::LocalStamp;
use cv_player_rules::recording_file_name;
use gpui_video::Recorded;

/// The recordings folder, in the app's home.
pub const DIR: &str = "recordings";

/// What the note beside a recording says (`<name>.json`): what `media-library` lists it by.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    /// What was playing.
    pub title: String,
    /// What it was recorded from.
    pub source: RecordKind,
    /// When recording started.
    pub started: UnixMillis,
    /// How long it is, in seconds.
    pub duration: f64,
}

impl Note {
    /// The note as written: `{"version":1,"title":…,"source":"file"|"live"|"stream","started":<ms>,"duration":<s>}`.
    #[must_use]
    pub fn to_json(&self) -> Vec<u8> {
        let source = match self.source {
            RecordKind::File => "file",
            RecordKind::Live => "live",
            RecordKind::Stream => "stream",
        };
        let duration = if self.duration.is_finite() {
            self.duration.max(0.0)
        } else {
            0.0
        };
        let note = serde_json::json!({
            "version": 1,
            "title": self.title,
            "source": source,
            "started": self.started.0,
            "duration": (duration * 1000.0).round() / 1000.0,
        });
        note.to_string().into_bytes()
    }
}

/// How a finished recording ended up.
#[derive(Debug, PartialEq)]
pub enum Settled {
    /// Saved, with its note.
    Saved(PathBuf),
    /// Nothing was caught: no file is left.
    Nothing,
    /// Writing failed (the reason, for the log); no file is left.
    Failed(String),
}

/// How wide a recording's picture is at most.
pub const PICTURE_WIDTH: u32 = 640;

/// The picture's path for the recording at `media`: the same name, `.jpg`.
#[must_use]
pub fn picture_path(media: &Path) -> PathBuf {
    media.with_extension("jpg")
}

/// The note's path for the recording at `media`: the same name, `.json`.
#[must_use]
pub fn note_path(media: &Path) -> PathBuf {
    media.with_extension("json")
}

/// The recording's local start time, for its name.
#[must_use]
pub fn local_stamp() -> LocalStamp {
    let now = jiff::ZonedDateTime::now();
    // Each part is in its calendar range (month 1-12, hour 0-23...), so it fits a u8; 0 would only show a bug.
    let part = |n: i8| u8::try_from(n).unwrap_or(0);
    LocalStamp {
        year: i32::from(now.year()),
        month: part(now.month()),
        day: part(now.day()),
        hour: part(now.hour()),
        minute: part(now.minute()),
        second: part(now.second()),
    }
}

/// Makes the recordings folder owner-only (as the home is), making it if missing. A folder that's a link (the user
/// pointing it at another disk) is left as they set it.
///
/// # Errors
/// When it can't be made or its permissions set.
pub fn make_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let meta = std::fs::symlink_metadata(dir)?;
        if meta.is_dir() && meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// The path for a new recording of `title` started at `stamp`: the first name in `dir` that's free, with its `.part`
/// free too (` (2)`, ` (3)`... for two in the same second).
///
/// # Errors
/// When the folder can't be read, or a hundred names are taken.
pub fn free_path(dir: &Path, title: &str, stamp: &LocalStamp) -> io::Result<PathBuf> {
    for n in 1..=100 {
        let path = dir.join(recording_file_name(title, stamp, n));
        let part = part_path(&path);
        let taken = [path.as_path(), part.as_path(), &note_path(&path), &picture_path(&path)];
        if !taken
            .iter()
            .try_fold(false, |any, p| p.try_exists().map(|e| any || e))?
        {
            return Ok(path);
        }
    }
    Err(io::Error::other("no free recording name"))
}

/// Snapshots' folder in the app home, beside the recordings (pictures aren't recordings: the library doesn't list
/// them).
pub const SNAPSHOTS_DIR: &str = "snapshots";

/// A free name for a snapshot of `title` taken at `stamp`: the recording's name as a `.png` (`… (2).png` and on when
/// taken; a `.part` being written counts as taken).
///
/// # Errors
/// When the folder can't be read, or after 100 names.
pub fn free_snapshot_path(dir: &Path, title: &str, stamp: &LocalStamp) -> io::Result<PathBuf> {
    for n in 1..=100 {
        let path = dir.join(recording_file_name(title, stamp, n)).with_extension("png");
        if !path.try_exists()? && !part_path(&path).try_exists()? {
            return Ok(path);
        }
    }
    Err(io::Error::other("no free snapshot name"))
}

/// gpui-video's name for a recording still being written.
fn part_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

/// After the finish: nothing caught leaves nothing (gpui-video kept no file); a recording gets its picture
/// (`<name>.jpg`, a frame near its end, G7) and then its note, atomically, with the length the recorder reports. The
/// note last: it's what makes the recording "saved", so a crash before it leaves a recording without one, which the
/// library lists by name and date. A picture that can't be made is only logged.
#[must_use]
pub fn settle(finished: Result<Recorded, String>, note: &Note) -> Settled {
    let (path, length) = match finished {
        Ok(Recorded::Saved { path, length }) => (path, length),
        Ok(Recorded::Nothing) => return Settled::Nothing,
        Err(why) => return Settled::Failed(why),
    };
    if let Err(e) = gpui_video::save_thumbnail(&path, &picture_path(&path), PICTURE_WIDTH) {
        log::warn!("player: no picture for the recording: {e}");
    }
    let note = Note {
        duration: length.as_secs_f64(),
        ..note.clone()
    };
    match cv_core::fs::write_atomic(&note_path(&path), &note.to_json()) {
        Ok(()) => Settled::Saved(path),
        // The recording is kept: listed by its name and date without a note.
        Err(e) => Settled::Failed(format!("the note: {e}")),
    }
}

/// Removes the `.part` files directly in `dir`: recordings a crash or a kill left unfinished (gpui-video's name for
/// them, in the app's own folder). Nothing else is touched; links aren't followed. Returns what was removed.
#[must_use]
pub fn remove_parts(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "part"))
        .filter(|p| std::fs::remove_file(p).is_ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp() -> LocalStamp {
        LocalStamp {
            year: 2026,
            month: 12,
            day: 31,
            hour: 9,
            minute: 5,
            second: 7,
        }
    }

    fn note() -> Note {
        Note {
            title: "Big \"Buck\" Bunny".into(),
            source: RecordKind::Stream,
            started: UnixMillis(1_798_700_000_000),
            duration: 12.345_678,
        }
    }

    #[test]
    fn a_snapshot_never_takes_a_name_already_there() {
        let dir = tempfile::tempdir().unwrap();
        let first = free_snapshot_path(dir.path(), "Big Buck Bunny", &stamp()).unwrap();
        assert_eq!(first.file_name().unwrap(), "Big Buck Bunny 2026-12-31 09.05.07.png");
        std::fs::write(&first, b"theirs").unwrap();
        let second = free_snapshot_path(dir.path(), "Big Buck Bunny", &stamp()).unwrap();
        assert_eq!(
            second.file_name().unwrap(),
            "Big Buck Bunny 2026-12-31 09.05.07 (2).png"
        );
        std::fs::write(part_path(&second), b"").unwrap();
        let third = free_snapshot_path(dir.path(), "Big Buck Bunny", &stamp()).unwrap();
        assert_eq!(third.file_name().unwrap(), "Big Buck Bunny 2026-12-31 09.05.07 (3).png");
        assert_eq!(std::fs::read(&first).unwrap(), b"theirs");
    }

    #[test]
    fn a_free_name_skips_files_parts_and_notes_already_there() {
        let dir = tempfile::tempdir().unwrap();
        let first = free_path(dir.path(), "Big Buck Bunny", &stamp()).unwrap();
        assert_eq!(first.file_name().unwrap(), "Big Buck Bunny 2026-12-31 09.05.07.mkv");
        // The user's own file at that name is never overwritten.
        std::fs::write(&first, b"theirs").unwrap();
        let second = free_path(dir.path(), "Big Buck Bunny", &stamp()).unwrap();
        assert_eq!(
            second.file_name().unwrap(),
            "Big Buck Bunny 2026-12-31 09.05.07 (2).mkv"
        );
        std::fs::write(part_path(&second), b"").unwrap();
        std::fs::write(
            note_path(&free_path(dir.path(), "Big Buck Bunny", &stamp()).unwrap()),
            b"{}",
        )
        .unwrap();
        let fourth = free_path(dir.path(), "Big Buck Bunny", &stamp()).unwrap();
        assert_eq!(
            fourth.file_name().unwrap(),
            "Big Buck Bunny 2026-12-31 09.05.07 (4).mkv"
        );
        assert_eq!(std::fs::read(&first).unwrap(), b"theirs");
    }

    #[test]
    fn a_title_never_becomes_a_path() {
        let dir = tempfile::tempdir().unwrap();
        for title in ["../../etc/passwd", "/abs", "a\\b", "..", "\0x", "a/b"] {
            let path = free_path(dir.path(), title, &stamp()).unwrap();
            assert_eq!(
                path.parent(),
                Some(dir.path()),
                "{title:?} stays in the folder: {}",
                path.display()
            );
        }
    }

    #[test]
    fn nothing_caught_leaves_nothing_and_a_recording_gets_its_note() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(settle(Ok(Recorded::Nothing), &note()), Settled::Nothing);

        let big = dir.path().join("big.mkv");
        std::fs::write(&big, vec![0; 8192]).unwrap();
        let saved = Recorded::Saved {
            path: big.clone(),
            length: std::time::Duration::from_millis(12_345_678 / 1000),
        };
        // Not a real video: no picture, which is only logged; the note is still written.
        assert_eq!(settle(Ok(saved), &note()), Settled::Saved(big.clone()));
        assert!(!picture_path(&big).exists());
        let written: serde_json::Value = serde_json::from_slice(&std::fs::read(note_path(&big)).unwrap()).unwrap();
        assert_eq!(
            written,
            serde_json::json!({
                "version": 1,
                "title": "Big \"Buck\" Bunny",
                "source": "stream",
                "started": 1_798_700_000_000_i64,
                // The length the recorder reports, not the note's own.
                "duration": 12.345,
            })
        );
        assert_eq!(
            settle(Err("disk full".into()), &note()),
            Settled::Failed("disk full".into())
        );
    }

    #[test]
    fn a_bad_duration_is_written_as_zero() {
        for bad in [f64::NAN, f64::INFINITY, -3.0] {
            let note = Note {
                duration: bad,
                ..note()
            };
            let written: serde_json::Value = serde_json::from_slice(&note.to_json()).unwrap();
            assert_eq!(written["duration"], 0.0, "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_folder_is_made_owner_only_and_a_link_is_left_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        let made = home.path().join("recordings");
        make_dir(&made).unwrap();
        assert_eq!(std::fs::metadata(&made).unwrap().permissions().mode() & 0o777, 0o700);
        std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o755)).unwrap();
        make_dir(&made).unwrap();
        assert_eq!(
            std::fs::metadata(&made).unwrap().permissions().mode() & 0o777,
            0o700,
            "tightened"
        );
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::set_permissions(elsewhere.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = home.path().join("linked");
        std::os::unix::fs::symlink(elsewhere.path(), &link).unwrap();
        make_dir(&link).unwrap();
        assert_eq!(
            std::fs::metadata(elsewhere.path()).unwrap().permissions().mode() & 0o777,
            0o755,
            "the user's folder isn't changed"
        );
    }

    #[test]
    fn only_part_files_directly_in_the_folder_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("a 2026-12-31 09.05.07.mkv.part");
        let kept = dir.path().join("a 2026-12-31 09.05.07.mkv");
        let theirs = dir.path().join("notes.txt");
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let deeper = sub.join("deep.part");
        let part_dir = dir.path().join("folder.part");
        std::fs::create_dir(&part_dir).unwrap();
        for f in [&part, &kept, &theirs, &deeper] {
            std::fs::write(f, b"x").unwrap();
        }
        #[cfg(unix)]
        {
            // A link named .part is left alone, and what it points at is never touched.
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("precious.part");
            std::fs::write(&target, b"keep").unwrap();
            std::os::unix::fs::symlink(&target, dir.path().join("link.part")).unwrap();
            let removed = remove_parts(dir.path());
            assert_eq!(removed, vec![part.clone()]);
            assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        }
        assert!(!part.exists());
        assert!(kept.exists() && theirs.exists() && deeper.exists() && part_dir.exists());
        assert_eq!(remove_parts(&dir.path().join("missing")), Vec::<PathBuf>::new());
    }
}
