//! The app's home folder: everything Cinevale saves lives under it (AGENTS.md section 5), owner-only.
//!
//! [`AppHome::path`] only takes a [`RelPath`], a relative path checked to stay inside the home, so no caller can
//! name a file outside it.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::names;

/// Why the home folder can't be used.
#[derive(Debug, thiserror::Error)]
pub enum HomeError {
    /// Neither the override variable nor the user's home directory gave a place for it.
    #[error("no home folder: set {} or HOME", names::HOME_ENV)]
    NoHome,
    /// The override names a relative path; it must be absolute so it doesn't depend on where the app starts.
    #[error("{} must be an absolute path", names::HOME_ENV)]
    NotAbsolute,
    /// The home path is a symbolic link; following it could put the app's files somewhere else.
    #[error("the home folder {0} is a symbolic link")]
    Symlink(PathBuf),
    /// The home path exists but isn't a folder.
    #[error("{0} exists and isn't a folder")]
    NotAFolder(PathBuf),
    /// Another user owns the home folder.
    #[error("the home folder {0} belongs to another user")]
    NotOurs(PathBuf),
    /// Creating, checking or securing the folder failed.
    #[error("the home folder {path} can't be used: {source}")]
    Io {
        /// The folder.
        path: PathBuf,
        /// What failed.
        source: io::Error,
    },
}

/// The app's home folder, created owner-only (`0700` on Unix) and checked to be ours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppHome {
    root: PathBuf,
}

impl AppHome {
    /// Opens the home folder: `$CINEVALE_HOME` if set, else `~/<HOME_DIR_NAME>`. Creates it if missing.
    ///
    /// # Errors
    /// [`HomeError`] when no location is known, or the folder can't be created or isn't safe to use.
    pub fn open() -> Result<Self, HomeError> {
        let root = match std::env::var_os(names::HOME_ENV).filter(|v| !v.is_empty()) {
            Some(dir) => {
                let dir = PathBuf::from(dir);
                if !dir.is_absolute() {
                    return Err(HomeError::NotAbsolute);
                }
                dir
            }
            None => std::env::home_dir()
                .filter(|h| h.is_absolute())
                .ok_or(HomeError::NoHome)?
                .join(names::HOME_DIR_NAME),
        };
        Self::open_at(root)
    }

    /// Opens (creating if needed) the home folder at `root`, an absolute path.
    ///
    /// # Errors
    /// [`HomeError`] when the folder can't be created, is a symbolic link or not a folder, or belongs to someone else.
    pub fn open_at(root: PathBuf) -> Result<Self, HomeError> {
        if !root.is_absolute() {
            return Err(HomeError::NotAbsolute);
        }
        let io = |source| HomeError::Io {
            path: root.clone(),
            source,
        };
        match std::fs::symlink_metadata(&root) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(HomeError::Symlink(root)),
            Ok(meta) if !meta.is_dir() => return Err(HomeError::NotAFolder(root)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => create_private_dir(&root).map_err(io)?,
            Err(e) => return Err(io(e)),
        }
        secure(&root)?;
        Ok(Self { root })
    }

    /// The folder itself.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The full path of `rel` inside the home.
    #[must_use]
    pub fn path(&self, rel: &RelPath) -> PathBuf {
        self.root.join(&rel.0)
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// Checks the folder is ours and makes it owner-only (it may have been created by hand with looser rights).
#[cfg(unix)]
fn secure(root: &Path) -> Result<(), HomeError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let io = |source| HomeError::Io {
        path: root.to_path_buf(),
        source,
    };
    let meta = std::fs::metadata(root).map_err(io)?;
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(HomeError::NotOurs(root.to_path_buf()));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).map_err(io)?;
    }
    Ok(())
}

// shortcut: no ownership or ACL check on Windows yet; add one with the Windows build (the home is under the user's
// profile, which Windows already keeps per user).
#[cfg(not(unix))]
fn secure(_root: &Path) -> Result<(), HomeError> {
    Ok(())
}

/// Why a path isn't a valid [`RelPath`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RelPathError {
    /// The path is empty.
    #[error("empty path")]
    Empty,
    /// The path is absolute, has a drive or root, or goes up with `..`.
    #[error("the path leaves the home folder")]
    Escapes,
    /// The path has a NUL, a backslash, a colon, or an empty or `.` part.
    #[error("the path has a character or part that isn't allowed")]
    BadPart,
}

/// A relative path that stays inside the home: `/`-separated parts, none empty, `.`, `..`, or holding a NUL,
/// backslash or colon (so it means the same on every system and can't name a drive or stream).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RelPath(PathBuf);

impl RelPath {
    /// Checks `path` and makes a [`RelPath`] of it.
    ///
    /// # Errors
    /// [`RelPathError`] when the path is empty, would leave the home, or has a part that isn't allowed.
    pub fn new(path: &str) -> Result<Self, RelPathError> {
        if path.is_empty() {
            return Err(RelPathError::Empty);
        }
        if path.starts_with('/') {
            return Err(RelPathError::Escapes);
        }
        let mut out = PathBuf::new();
        for part in path.split('/') {
            match part {
                ".." => return Err(RelPathError::Escapes),
                "" | "." => return Err(RelPathError::BadPart),
                _ if part.contains(['\0', '\\', ':']) => return Err(RelPathError::BadPart),
                _ => out.push(part),
            }
        }
        Ok(Self(out))
    }

    /// The path, relative.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

impl fmt::Debug for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RelPath({})", self.0.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::path::Component;

    #[test]
    fn rel_paths_that_stay_inside_are_accepted() {
        for ok in ["settings.toml", "cache/tmdb/abc.json", "a b/c-d_e.f"] {
            assert!(RelPath::new(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn rel_paths_that_escape_or_are_odd_are_refused() {
        let cases = [
            ("", RelPathError::Empty),
            ("/etc/passwd", RelPathError::Escapes),
            ("..", RelPathError::Escapes),
            ("a/../../b", RelPathError::Escapes),
            ("a//b", RelPathError::BadPart),
            ("a/", RelPathError::BadPart),
            ("./a", RelPathError::BadPart),
            ("a\0b", RelPathError::BadPart),
            ("a\\..\\b", RelPathError::BadPart),
            ("C:/Windows", RelPathError::BadPart),
            ("C:", RelPathError::BadPart),
            ("file:stream", RelPathError::BadPart),
        ];
        for (path, want) in cases {
            assert_eq!(RelPath::new(path), Err(want), "{path:?}");
        }
    }

    proptest! {
        // Whatever the input, an accepted path joined to a root never leaves that root.
        #[test]
        fn an_accepted_rel_path_never_leaves_the_root(path in "[a-z./\\\\:\0 ]{0,24}") {
            if let Ok(rel) = RelPath::new(&path) {
                let root = Path::new("/root-for-test");
                let joined = root.join(rel.as_path());
                prop_assert!(joined.starts_with(root));
                prop_assert!(joined.components().skip(2).all(|c| matches!(c, Component::Normal(_))));
            }
        }
    }

    #[test]
    fn the_home_is_created_private_and_paths_stay_inside() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("home");
        let home = AppHome::open_at(root.clone()).unwrap();
        assert_eq!(home.root(), root);
        assert_eq!(
            home.path(&RelPath::new("a/b.txt").unwrap()),
            root.join("a").join("b.txt")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_loose_existing_home_is_made_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("home");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        AppHome::open_at(root.clone()).unwrap();
        assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_home_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let real = scratch.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = scratch.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(matches!(AppHome::open_at(link), Err(HomeError::Symlink(_))));
    }

    #[test]
    fn a_file_where_the_home_should_be_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("home");
        std::fs::write(&file, b"x").unwrap();
        assert!(matches!(AppHome::open_at(file), Err(HomeError::NotAFolder(_))));
    }

    #[test]
    fn a_relative_home_is_refused() {
        assert!(matches!(
            AppHome::open_at(PathBuf::from("relative/home")),
            Err(HomeError::NotAbsolute)
        ));
    }
}
