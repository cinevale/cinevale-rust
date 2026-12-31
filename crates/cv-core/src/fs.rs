//! Files written whole (AGENTS.md section 5): beside the target, synced, then renamed into place, so a crash or a stop
//! never leaves half a file at the target. Names from outside are made safe before they become file names.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::task::StopFlag;

/// The chunk size of a stoppable copy: the stop flag is checked between chunks.
pub const COPY_CHUNK: usize = 4 * 1024 * 1024;

/// The longest name [`safe_file_name`] returns, in bytes: room for the rest of the path on systems with short limits.
pub const MAX_NAME_BYTES: usize = 180;

/// Why a file couldn't be written or copied.
#[derive(Debug, thiserror::Error)]
pub enum FsError {
    /// The target path has no file name or parent folder.
    #[error("{0} isn't a file path")]
    NotAFile(PathBuf),
    /// Something is already at the target (or at its `.part` name); it's never overwritten.
    #[error("{0} already exists")]
    Exists(PathBuf),
    /// The copy was stopped; nothing was left at the target or its `.part` name.
    #[error("stopped")]
    Stopped,
    /// Reading, writing, syncing or renaming failed.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// What failed.
        source: io::Error,
    },
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> FsError + '_ {
    move |source| FsError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Writes `bytes` to `path` whole: into a new owner-only file beside it, synced, then renamed over `path`, then the
/// folder synced. A crash at any point leaves either the old file or the new one, never a mix.
///
/// # Errors
/// [`FsError`] when the path has no parent or name, or a step fails (the file beside it is removed then).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), FsError> {
    let (dir, name) = split(path)?;
    let tmp = dir.join(format!(".{name}.tmp-{}", random_hex()?));
    let result = (|| {
        let mut file = create_new_private(&tmp).map_err(io_at(&tmp))?;
        file.write_all(bytes).map_err(io_at(&tmp))?;
        file.sync_all().map_err(io_at(&tmp))?;
        std::fs::rename(&tmp, path).map_err(io_at(path))?;
        sync_dir(dir).map_err(io_at(dir))
    })();
    if result.is_err() {
        // Ours: created above with create_new, so removing it can't touch anyone else's file.
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// The name a stoppable copy to `to` writes before renaming into place (`<to>.part`). Callers that must clean up
/// after a crash record this name before starting the copy.
///
/// # Errors
/// [`FsError::NotAFile`] when `to` has no file name.
pub fn part_path(to: &Path) -> Result<PathBuf, FsError> {
    let (dir, name) = split(to)?;
    Ok(dir.join(format!("{name}.part")))
}

/// Copies `from` to `to` in [`COPY_CHUNK`] pieces into `part_path(to)`, checking `stop` between pieces and calling
/// `progress` with the bytes copied so far. When complete, the part file is synced and moved to `to`.
///
/// Never overwrites: an existing `to` or `part_path(to)` is refused, and the final move fails rather than replace a
/// file that appeared at `to` meanwhile. A stop or an error removes the part file (it's ours: created here).
///
/// # Errors
/// [`FsError::Stopped`] when stopped; [`FsError::Exists`] when the target or its part name exists; otherwise
/// [`FsError::Io`].
pub fn copy_stoppable(from: &Path, to: &Path, stop: &StopFlag, mut progress: impl FnMut(u64)) -> Result<u64, FsError> {
    let part = part_path(to)?;
    if to.symlink_metadata().is_ok() {
        return Err(FsError::Exists(to.to_path_buf()));
    }
    let mut input = File::open(from).map_err(io_at(from))?;
    let mut out = match create_new_private(&part) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(FsError::Exists(part)),
        Err(e) => return Err(io_at(&part)(e)),
    };
    let result = (|| {
        let mut buf = vec![0u8; COPY_CHUNK];
        let mut copied = 0u64;
        loop {
            if stop.is_stopped() {
                return Err(FsError::Stopped);
            }
            let n = input.read(&mut buf).map_err(io_at(from))?;
            if n == 0 {
                break;
            }
            let chunk = buf
                .get(..n)
                .ok_or_else(|| io_at(from)(io::Error::other("read past the buffer")))?;
            out.write_all(chunk).map_err(io_at(&part))?;
            copied += n as u64;
            progress(copied);
        }
        out.sync_all().map_err(io_at(&part))?;
        // A hard link fails if `to` exists, so a file that appeared meanwhile is never replaced; then the part goes.
        match std::fs::hard_link(&part, to) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(FsError::Exists(to.to_path_buf())),
            Err(e) => return Err(io_at(to)(e)),
        }
        std::fs::remove_file(&part).map_err(io_at(&part))?;
        if let Some(dir) = to.parent() {
            sync_dir(dir).map_err(io_at(dir))?;
        }
        Ok(copied)
    })();
    if result.is_err() {
        // Ours: created above with create_new.
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// Makes `name` (from a release, TMDB, a peer...) safe as one file or folder name: `": "` becomes `" - "` and `':'`
/// `'-'`, characters Windows or macOS refuse and control characters are removed, runs of spaces become one, dots and
/// spaces go from both ends, Windows' reserved device names get a `_` in front, and it's cut to [`MAX_NAME_BYTES`] on
/// a character boundary. Never empty, `.` or `..`: those become `_`.
#[must_use]
pub fn safe_file_name(name: &str) -> String {
    let replaced = name.replace(": ", " - ").replace(':', "-");
    let kept: String = replaced
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | '*' | '?' | '"' | '<' | '>' | '|') && !c.is_control())
        .collect();
    let mut out = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    out = trimmed(&out);
    if out.len() > MAX_NAME_BYTES {
        let mut end = MAX_NAME_BYTES;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out = trimmed(&out);
    }
    if out.is_empty() {
        return "_".to_owned();
    }
    let stem = out.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes().get(3).is_some_and(u8::is_ascii_digit));
    if reserved { format!("_{out}") } else { out }
}

fn trimmed(s: &str) -> String {
    s.trim_matches(|c: char| c == '.' || c.is_whitespace()).to_owned()
}

fn split(path: &Path) -> Result<(&Path, String), FsError> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| FsError::NotAFile(path.to_path_buf()))?;
    let dir = path.parent().ok_or_else(|| FsError::NotAFile(path.to_path_buf()))?;
    // `Path::parent` of a bare name is "": the current folder.
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    Ok((dir, name.to_owned()))
}

fn random_hex() -> Result<String, FsError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| FsError::Io {
        path: PathBuf::new(),
        source: io::Error::other(e.to_string()),
    })?;
    Ok(format!("{:016x}", u64::from_le_bytes(bytes)))
}

#[cfg(unix)]
fn create_new_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

#[cfg(not(unix))]
fn create_new_private(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

// Windows can't open a folder to sync it; NTFS journals the rename itself.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn write_atomic_writes_and_replaces_whole_owner_only_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        write_atomic(&path, b"first").unwrap();
        write_atomic(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("settings.toml")]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn write_atomic_into_a_missing_folder_fails_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("x");
        assert!(matches!(write_atomic(&path, b"x"), Err(FsError::Io { .. })));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_copy_lands_whole_and_reports_progress() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from.bin");
        let data: Vec<u8> = (0..(COPY_CHUNK * 2 + 7))
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        std::fs::write(&from, &data).unwrap();
        let to = dir.path().join("to.bin");
        let mut seen = Vec::new();
        let n = copy_stoppable(&from, &to, &StopFlag::new(), |c| seen.push(c)).unwrap();
        assert_eq!(n, data.len() as u64);
        assert_eq!(std::fs::read(&to).unwrap(), data);
        assert_eq!(seen.last().copied(), Some(data.len() as u64));
        assert!(!part_path(&to).unwrap().exists());
    }

    #[test]
    fn a_stopped_copy_leaves_nothing_at_the_target_or_part() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from.bin");
        std::fs::write(&from, vec![1u8; COPY_CHUNK * 3]).unwrap();
        let to = dir.path().join("to.bin");
        let stop = StopFlag::new();
        let s = stop.clone();
        // Stop after the first chunk, as the app quitting midway would.
        let result = copy_stoppable(&from, &to, &stop, move |_| s.stop());
        assert!(matches!(result, Err(FsError::Stopped)));
        assert!(!to.exists());
        assert!(!part_path(&to).unwrap().exists());
    }

    #[test]
    fn a_copy_never_overwrites_the_target_or_a_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from.bin");
        std::fs::write(&from, b"new").unwrap();
        let to = dir.path().join("users-file.mkv");
        std::fs::write(&to, b"the user's").unwrap();
        assert!(matches!(
            copy_stoppable(&from, &to, &StopFlag::new(), |_| ()),
            Err(FsError::Exists(_))
        ));
        assert_eq!(std::fs::read(&to).unwrap(), b"the user's");

        let to2 = dir.path().join("other.mkv");
        let part = part_path(&to2).unwrap();
        std::fs::write(&part, b"someone's part file").unwrap();
        assert!(matches!(
            copy_stoppable(&from, &to2, &StopFlag::new(), |_| ()),
            Err(FsError::Exists(_))
        ));
        assert_eq!(std::fs::read(&part).unwrap(), b"someone's part file");
        assert!(!to2.exists());
    }

    #[test]
    fn safe_names_follow_the_rules() {
        let cases = [
            ("Title: Subtitle", "Title - Subtitle"),
            ("a:b", "a-b"),
            ("../../etc/passwd", "etcpasswd"),
            ("  ..hidden.. ", "hidden"),
            ("a\tb\nc", "abc"),
            ("what?*<>|\"", "what"),
            ("many    spaces", "many spaces"),
            ("", "_"),
            ("..", "_"),
            ("con", "_con"),
            ("COM1.txt", "_COM1.txt"),
            ("COMMANDO", "COMMANDO"),
        ];
        for (input, want) in cases {
            assert_eq!(safe_file_name(input), want, "{input:?}");
        }
    }

    proptest! {
        #[test]
        fn safe_names_are_always_safe(name in "\\PC{0,400}") {
            let out = safe_file_name(&name);
            prop_assert!(!out.is_empty() && out != "." && out != "..");
            prop_assert!(out.len() <= MAX_NAME_BYTES + 1); // the reserved-name "_" may be added in front
            prop_assert!(!out.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']));
            prop_assert!(!out.chars().any(char::is_control));
            prop_assert!(!out.starts_with([' ', '.']) && !out.ends_with([' ', '.']));
        }
    }
}
