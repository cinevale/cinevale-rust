//! The install identity: a 32-byte seed from the OS's random source, made once at `<home>/identity.key` and the same on
//! every later start. Room key pairs are derived from it (`cv_room_protocol::keys::room_signing_key`), so a room knows
//! a returning member. Held as a [`Secret32`]; never logged.
//!
//! The file is `{"version":1,"seed":"<64 hex>"}` (PLAN.md section 3.12), owner-only. A file that is there but can't be
//! used is never replaced: that would silently give the user a new identity in every room. They are told to move it
//! away ([`IdentityError::Damaged`]).

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use cv_core::fs::{FsError, write_atomic};
use cv_core::home::{AppHome, RelPath};
use cv_room_protocol::keys::Secret32;
use zeroize::{Zeroize, Zeroizing};

/// The identity file's name in the home.
pub const FILE: &str = "identity.key";
/// The largest identity file read; a real one is 84 bytes.
const MAX_LEN: u64 = 4096;

/// Why the identity can't be used.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// The file is there but isn't a valid identity (not a regular file, too big, not the format). Left as it is.
    #[error("Your room identity file can't be read; move it away to start with a new identity ({path}: {why})")]
    Damaged {
        /// The file.
        path: PathBuf,
        /// What's wrong with it (never its contents).
        why: &'static str,
    },
    /// The OS's random source failed.
    #[error("no random numbers for a new room identity: {0}")]
    Random(String),
    /// Reading or writing failed.
    #[error("the room identity file {path} can't be used: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// What failed.
        source: io::Error,
    },
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OnDisk<'a> {
    version: u32,
    #[serde(borrow)]
    seed: &'a str,
}

/// Loads the identity from `<home>/identity.key`, or makes a new one there if there is none.
///
/// # Errors
/// [`IdentityError::Damaged`] when the file is there but unusable (it's left alone); otherwise reading, writing or
/// the random source failing.
pub fn load_or_create(home: &AppHome) -> Result<Secret32, IdentityError> {
    let path = home.path(&rel(FILE));
    match load(&path) {
        Err(IdentityError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => create(home, &path),
        other => other,
    }
}

fn rel(name: &str) -> RelPath {
    // Constant names with no separator or odd character always pass.
    RelPath::new(name).unwrap_or_else(|_| unreachable!("{name} is a plain file name"))
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> IdentityError + '_ {
    move |source| IdentityError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn load(path: &Path) -> Result<Secret32, IdentityError> {
    let damaged = |why| IdentityError::Damaged {
        path: path.to_path_buf(),
        why,
    };
    let mut file = open_no_follow(path).map_err(|e| {
        if is_symlink_refusal(&e) {
            damaged("a symbolic link")
        } else {
            io_at(path)(e)
        }
    })?;
    let meta = file.metadata().map_err(io_at(path))?;
    if !meta.is_file() {
        return Err(damaged("not a regular file"));
    }
    if meta.len() > MAX_LEN {
        return Err(damaged("too large"));
    }
    make_private(&file, &meta).map_err(io_at(path))?;
    let mut bytes = Zeroizing::new(Vec::new());
    (&mut file)
        .take(MAX_LEN + 1)
        .read_to_end(&mut bytes)
        .map_err(io_at(path))?;
    if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_LEN) {
        return Err(damaged("too large"));
    }
    let on_disk: OnDisk<'_> = serde_json::from_slice(&bytes).map_err(|_| damaged("not an identity file"))?;
    if on_disk.version != 1 {
        return Err(damaged("an unknown version"));
    }
    parse_hex(on_disk.seed).ok_or_else(|| damaged("not a 64-digit hex seed"))
}

fn parse_hex(hex: &str) -> Option<Secret32> {
    let (pairs, rest) = hex.as_bytes().as_chunks::<2>();
    if pairs.len() != 32 || !rest.is_empty() {
        return None;
    }
    let digit = |c: u8| char::from(c).to_digit(16).and_then(|d| u8::try_from(d).ok());
    let mut bytes = [0u8; 32];
    for (byte, [hi, lo]) in bytes.iter_mut().zip(pairs) {
        let (Some(hi), Some(lo)) = (digit(*hi), digit(*lo)) else {
            bytes.zeroize();
            return None;
        };
        *byte = hi << 4 | lo;
    }
    let seed = Secret32::new(bytes);
    bytes.zeroize();
    Some(seed)
}

/// Makes a new identity: written whole beside the target, then linked into place, which fails rather than replace a
/// file another start put there meanwhile (that one is loaded instead).
fn create(home: &AppHome, path: &Path) -> Result<Secret32, IdentityError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| IdentityError::Random(e.to_string()))?;
    let seed = Secret32::new(bytes);
    bytes.zeroize();
    let mut text = Zeroizing::new(String::with_capacity(84));
    text.push_str("{\"version\":1,\"seed\":\"");
    for b in seed.expose() {
        // Writing to a String can't fail.
        let _ = std::fmt::Write::write_fmt(&mut *text, format_args!("{b:02x}"));
    }
    text.push_str("\"}\n");

    // Ours: a leftover from a start that crashed here is replaced.
    let new = home.path(&rel(".identity.key.new"));
    write_atomic(&new, text.as_bytes()).map_err(|e| match e {
        FsError::Io { path, source } => IdentityError::Io { path, source },
        other => io_at(&new)(io::Error::other(other.to_string())),
    })?;
    let linked = std::fs::hard_link(&new, path);
    std::fs::remove_file(&new).map_err(io_at(&new))?;
    match linked {
        Ok(()) => {
            sync_dir(home.root()).map_err(io_at(home.root()))?;
            Ok(seed)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => load(path),
        Err(e) => Err(io_at(path)(e)),
    }
}

#[cfg(unix)]
fn open_no_follow(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags};
    // No FIFO can block the start: a non-blocking open; the file is checked to be regular right after.
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    Ok(File::from(fd))
}

// shortcut: Windows follows reparse points here; open with FILE_FLAG_OPEN_REPARSE_POINT with the Windows build.
#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(unix)]
fn is_symlink_refusal(e: &io::Error) -> bool {
    rustix::io::Errno::from_io_error(e) == Some(rustix::io::Errno::LOOP)
}

#[cfg(not(unix))]
fn is_symlink_refusal(_e: &io::Error) -> bool {
    false
}

/// Owner-only, through the open file (so a swapped path can't redirect it).
#[cfg(unix)]
fn make_private(file: &File, meta: &std::fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o777 == 0o600 {
        return Ok(());
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn make_private(_file: &File, _meta: &std::fs::Metadata) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

// Windows can't open a folder to sync it; NTFS journals the link itself.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, AppHome) {
        let scratch = tempfile::tempdir().unwrap();
        let home = AppHome::open_at(scratch.path().join("home")).unwrap();
        (scratch, home)
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().fold(String::new(), |mut s, b| {
            std::fmt::Write::write_fmt(&mut s, format_args!("{b:02x}")).unwrap();
            s
        })
    }

    #[test]
    fn made_once_owner_only_then_the_same_on_every_start() {
        let (_scratch, home) = home();
        let first = load_or_create(&home).unwrap();
        let path = home.root().join(FILE);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            format!("{{\"version\":1,\"seed\":\"{}\"}}\n", hex(first.expose()))
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let again = load_or_create(&home).unwrap();
        assert_eq!(again.expose(), first.expose());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "the file was rewritten");
        let names: Vec<_> = std::fs::read_dir(home.root())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE], "something else was left in the home");
        // Two installs don't share an identity.
        let (_other_scratch, other) = super::tests::home();
        assert_ne!(load_or_create(&other).unwrap().expose(), first.expose());
    }

    #[test]
    fn the_seed_never_shows_in_debug_or_errors() {
        let (_scratch, home) = home();
        let seed = load_or_create(&home).unwrap();
        let digits = hex(seed.expose());
        assert!(!format!("{seed:?}").contains(&digits[..16]));
        // A file with a real seed but a version we don't know: the error doesn't quote it.
        let path = home.root().join(FILE);
        std::fs::write(&path, format!("{{\"version\":2,\"seed\":\"{digits}\"}}")).unwrap();
        let err = load_or_create(&home).unwrap_err();
        for shown in [format!("{err}"), format!("{err:?}")] {
            assert!(!shown.contains(&digits[..16]), "{shown}");
        }
    }

    #[test]
    fn a_damaged_file_is_an_error_and_left_as_it_is() {
        let good = "ab".repeat(32);
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty", vec![]),
            (
                "short",
                format!("{{\"version\":1,\"seed\":\"{}\"}}", &good[..62]).into_bytes(),
            ),
            (
                "not hex",
                format!("{{\"version\":1,\"seed\":\"{}zz\"}}", &good[..62]).into_bytes(),
            ),
            ("raw bytes", vec![7; 32]),
            (
                "other version",
                format!("{{\"version\":2,\"seed\":\"{good}\"}}").into_bytes(),
            ),
            (
                "unknown field",
                format!("{{\"version\":1,\"seed\":\"{good}\",\"x\":1}}").into_bytes(),
            ),
            (
                "too large",
                format!("{{\"version\":1,\"seed\":\"{good}\"}}{}", " ".repeat(5000)).into_bytes(),
            ),
        ];
        for (what, bytes) in cases {
            let (_scratch, home) = home();
            let path = home.root().join(FILE);
            std::fs::write(&path, &bytes).unwrap();
            let err = load_or_create(&home).unwrap_err();
            assert!(matches!(err, IdentityError::Damaged { .. }), "{what}: {err:?}");
            assert!(
                err.to_string()
                    .starts_with("Your room identity file can't be read; move it away"),
                "{err}"
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{what}: the file was changed");
        }
    }

    #[test]
    fn a_folder_where_the_file_should_be_is_damaged() {
        let (_scratch, home) = home();
        std::fs::create_dir(home.root().join(FILE)).unwrap();
        assert!(matches!(load_or_create(&home), Err(IdentityError::Damaged { .. })));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_or_fifo_is_refused_without_following_or_blocking() {
        let (scratch, home) = home();
        let path = home.root().join(FILE);
        // Another user's planted link to a valid identity elsewhere.
        let elsewhere = scratch.path().join("planted");
        std::fs::write(
            &elsewhere,
            format!("{{\"version\":1,\"seed\":\"{}\"}}", "cd".repeat(32)),
        )
        .unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        assert!(matches!(load_or_create(&home), Err(IdentityError::Damaged { .. })));
        assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink());

        std::fs::remove_file(&path).unwrap();
        rustix::fs::mkfifoat(rustix::fs::CWD, &path, rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR).unwrap();
        assert!(matches!(load_or_create(&home), Err(IdentityError::Damaged { .. })));
    }

    #[cfg(unix)]
    #[test]
    fn a_loose_file_is_made_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (_scratch, home) = home();
        let seed = load_or_create(&home).unwrap();
        let path = home.root().join(FILE);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(load_or_create(&home).unwrap().expose(), seed.expose());
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_file_that_appears_while_making_one_wins() {
        let (_scratch, home) = home();
        let path = home.root().join(FILE);
        // Another start got there first, between our load and our link.
        let theirs = "ef".repeat(32);
        std::fs::write(&path, format!("{{\"version\":1,\"seed\":\"{theirs}\"}}")).unwrap();
        let seed = create(&home, &path).unwrap();
        assert_eq!(hex(seed.expose()), theirs);
        assert!(!home.root().join(".identity.key.new").exists());
    }
}
