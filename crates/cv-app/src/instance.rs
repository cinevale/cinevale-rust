//! One running copy per home folder: a second start asks the first to show its window, then leaves.
//!
//! The first copy listens on `<home>/instance.sock` (owner-only, in the owner-only home). A socket path must be short
//! (about 104 bytes on macOS), so with a long home path the socket goes in a folder only this user can use
//! ([`private_runtime_dir`]), under a name made from the home's path; with no such folder there's no single-copy
//! check (never the shared `/tmp`, where another account could take the name first). A socket is only trusted or
//! replaced when it's this user's; a file left by a crash is noticed (nothing answers) and replaced.

use std::io;
#[cfg(unix)]
use std::path::{Path, PathBuf};

use cv_core::home::AppHome;

/// What a start found.
pub enum Claim {
    /// This is the first copy: it listens for later starts.
    First(Listener),
    /// Another copy is running and was asked to show its window: this one should exit.
    Second,
}

/// What another start asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Show the window.
    Show,
}

/// The most requests waiting for the UI; more are dropped (they'd all only say "show").
const WAITING: usize = 4;

#[cfg(unix)]
mod imp {
    use super::{Claim, Request, WAITING};
    use cv_core::task::{StopFlag, Tasks};
    use std::io::{self, BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    /// The listening side, owned by the app. Dropping it stops the listener thread and removes the socket.
    pub struct Listener {
        path: PathBuf,
        tasks: Tasks,
        stop: StopFlag,
        requests: async_channel::Receiver<Request>,
    }

    impl Listener {
        /// Requests from later starts, for the UI to act on.
        #[must_use]
        pub fn requests(&self) -> async_channel::Receiver<Request> {
            self.requests.clone()
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            self.stop.stop();
            // Wake the blocking accept so the thread sees the stop flag.
            let _ = UnixStream::connect(&self.path);
            let stragglers = self.tasks.shutdown();
            if !stragglers.is_empty() {
                log::warn!("instance listener didn't stop in time");
            }
            // Ours: bound by this copy.
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// How long a later start waits for the running copy's answer.
    const ANSWER_TIME: Duration = Duration::from_secs(2);

    /// Asks a running copy to show itself. `Ok(false)`: nothing is listening.
    ///
    /// It waits for the answer before closing: on macOS a connection closed before the listener accepts it is lost,
    /// so a "show" sent and left would never arrive.
    fn ask_running(path: &Path) -> io::Result<bool> {
        match UnixStream::connect(path) {
            Ok(mut stream) => {
                stream.set_write_timeout(Some(ANSWER_TIME))?;
                stream.set_read_timeout(Some(ANSWER_TIME))?;
                stream.write_all(b"show\n")?;
                let mut answer = String::new();
                match BufReader::new(stream.take(16)).read_line(&mut answer) {
                    Ok(_) if answer.trim() == "ok" => {}
                    // Something holds the socket but didn't answer in time: a copy that's stuck or starting. Leave
                    // rather than run a second copy on the same home.
                    _ => eprintln!("Cinevale is already running but didn't answer; not starting another copy."),
                }
                Ok(true)
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => Ok(false),
            Err(e) => Err(e),
        }
    }

    #[cfg(test)]
    pub fn ask_running_for_test(path: &Path) -> io::Result<bool> {
        ask_running(path)
    }

    pub fn claim_at(path: PathBuf) -> io::Result<Claim> {
        // Only this user's socket is asked or replaced: a stranger's (or a symlink to one) could fake an answer or
        // keep every start from running.
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            super::check_ours(&meta, &path)?;
        }
        if ask_running(&path)? {
            return Ok(Claim::Second);
        }
        let listener = match super::bind_fresh(&path) {
            Ok(l) => l,
            // Another copy started at the same moment and bound first: it's the first copy.
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                return if ask_running(&path)? { Ok(Claim::Second) } else { Err(e) };
            }
            Err(e) => return Err(e),
        };
        let (tx, requests) = async_channel::bounded(WAITING);
        let mut tasks = Tasks::new(Duration::from_secs(2));
        let stop = tasks
            .spawn("instance listener", move |stop| {
                for conn in listener.incoming() {
                    if stop.is_stopped() {
                        break;
                    }
                    let Ok(conn) = conn else { continue };
                    // A start that connects and says nothing mustn't hold the listener.
                    if conn.set_read_timeout(Some(Duration::from_secs(1))).is_err() {
                        continue;
                    }
                    let mut line = String::new();
                    // At most a short line: anything longer isn't a start of this app.
                    let Ok(reader) = conn.try_clone() else { continue };
                    if BufReader::new(reader.take(64)).read_line(&mut line).is_ok() && line.trim() == "show" {
                        // Full: a "show" is already waiting, which does the same.
                        let _ = tx.try_send(Request::Show);
                        // The start waits for this before leaving. It may have given up already.
                        let mut conn = conn;
                        let _ = conn.write_all(b"ok\n");
                    }
                }
            })
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Claim::First(Listener {
            path,
            tasks,
            stop,
            requests,
        }))
    }

    use std::io::Read as _;
}

#[cfg(unix)]
pub use imp::Listener;

/// The path of the socket `name` (`instance`, `hooks`) for `home`: `<home>/<name>.sock` when short enough, else in
/// this user's private runtime folder, named after the home. `None`: the path is too long and there's no private
/// folder.
#[cfg(unix)]
#[must_use]
pub fn socket_path(home: &AppHome, name: &str) -> Option<PathBuf> {
    socket_path_for(home.root(), name, private_runtime_dir().as_deref())
}

#[cfg(unix)]
fn socket_path_for(root: &Path, name: &str, private: Option<&Path>) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let inside = root.join(format!("{name}.sock"));
    if inside.as_os_str().len() < 100 {
        return Some(inside);
    }
    let private = private?;
    // shortcut: std's hasher is stable within one build, which is all two copies of the same build need; a build
    // upgrade with a long home path could miss a running older copy once.
    let mut h = std::hash::DefaultHasher::new();
    root.hash(&mut h);
    Some(private.join(format!("cinevale-{name}-{:016x}.sock", h.finish())))
}

/// A folder only this user can use, for sockets: `$XDG_RUNTIME_DIR` (made by the login session on Linux), else on
/// macOS the user's own temporary folder. Checked, not assumed: see [`is_private_dir`].
#[cfg(unix)]
fn private_runtime_dir() -> Option<PathBuf> {
    let xdg = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let candidate = if cfg!(target_vendor = "apple") {
        xdg.or_else(|| Some(std::env::temp_dir()))
    } else {
        xdg
    };
    candidate.filter(|d| is_private_dir(d))
}

/// An absolute path to a real folder (not a symlink), owned by this user, that nobody else can open.
#[cfg(unix)]
#[allow(clippy::verbose_bit_mask, reason = "permission bits read better as octal")]
fn is_private_dir(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    dir.is_absolute()
        && std::fs::symlink_metadata(dir)
            .is_ok_and(|m| m.is_dir() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o077 == 0)
}

/// Refuses a socket path that's a symlink or belongs to another user.
#[cfg(unix)]
fn check_ours(meta: &std::fs::Metadata, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is a symbolic link", path.display()),
        ));
    }
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to another user", path.display()),
        ));
    }
    Ok(())
}

/// Binds an owner-only socket at `path`, first removing a socket file left there by a crash (only a socket of this
/// user's: anything else at that path is refused, not replaced). The caller knows nothing answers there.
///
/// # Errors
/// When the path holds something else, or binding fails (`AddrInUse`: another process bound it first).
#[cfg(unix)]
pub fn bind_fresh(path: &Path) -> io::Result<std::os::unix::net::UnixListener> {
    use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        check_ours(&meta, path)?;
        if !meta.file_type().is_socket() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} isn't a socket", path.display()),
            ));
        }
        std::fs::remove_file(path)?;
    }
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Claims this home for this copy.
///
/// # Errors
/// When the socket can't be checked or made (the app then runs without the single-copy check).
#[cfg(unix)]
pub fn claim(home: &AppHome) -> io::Result<Claim> {
    let path = socket_path(home, "instance").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "the data folder's path is too long for its socket, and there's no private folder for it",
        )
    })?;
    imp::claim_at(path)
}

// shortcut: no single-copy check on Windows yet (a named pipe), added with the Windows build.
/// The listening side (none on this system).
#[cfg(not(unix))]
pub struct Listener;

#[cfg(not(unix))]
impl Listener {
    /// No requests ever come on this system.
    #[must_use]
    pub fn requests(&self) -> async_channel::Receiver<Request> {
        async_channel::bounded(1).1
    }
}

/// Claims this home for this copy (always the first on this system for now).
///
/// # Errors
/// Never on this system.
#[cfg(not(unix))]
pub fn claim(_home: &AppHome) -> io::Result<Claim> {
    Ok(Claim::First(Listener))
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    /// The next request, or a failure after 5 s (instead of a test that hangs).
    fn next_request(listener: &Listener) -> Request {
        let rx = listener.requests();
        let (tx, got) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(rx.recv_blocking());
        });
        got.recv_timeout(std::time::Duration::from_secs(5))
            .expect("no request reached the running copy within 5 s")
            .expect("the request channel closed")
    }

    fn home() -> (tempfile::TempDir, AppHome) {
        let dir = tempfile::tempdir().unwrap();
        let home = AppHome::open_at(dir.path().join("h")).unwrap();
        (dir, home)
    }

    #[test]
    fn a_second_start_asks_the_first_to_show_and_leaves() {
        let (_dir, home) = home();
        let Claim::First(first) = claim(&home).unwrap() else {
            panic!("expected the first copy")
        };
        assert!(matches!(claim(&home).unwrap(), Claim::Second));
        assert_eq!(next_request(&first), Request::Show);
        drop(first);
        assert!(
            !socket_path(&home, "instance").unwrap().exists(),
            "the socket is removed when the first copy quits"
        );
        // With the first gone, the next start is the first again.
        assert!(matches!(claim(&home).unwrap(), Claim::First(_)));
    }

    /// On macOS a connection closed before the listener accepts it is lost, so a start must stay connected until it
    /// hears back. A plain socket stands in for the running copy, accepting late on purpose.
    #[test]
    fn a_start_waits_for_the_answer_before_closing() {
        use std::io::{BufRead, BufReader, Read, Write};
        let (_dir, home) = home();
        let path = socket_path(&home, "instance").unwrap();
        let server = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let asking = std::thread::spawn({
            let path = path.clone();
            move || imp::ask_running_for_test(&path)
        });
        let (conn, _) = server.accept().unwrap();
        let mut line = String::new();
        BufReader::new(conn.try_clone().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "show\n");
        // Still connected: reading more waits (until the timeout) instead of finding the start gone.
        conn.set_read_timeout(Some(std::time::Duration::from_millis(200)))
            .unwrap();
        let mut rest = [0u8; 1];
        let still_there = matches!((&conn).read(&mut rest), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock);
        assert!(still_there, "the start closed before it heard back");
        (&conn).write_all(b"ok\n").unwrap();
        assert!(asking.join().unwrap().unwrap());
    }

    #[test]
    fn a_socket_left_by_a_crash_is_replaced() {
        let (_dir, home) = home();
        let path = socket_path(&home, "instance").unwrap();
        // A crash leaves the file with nobody listening.
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        assert!(matches!(claim(&home).unwrap(), Claim::First(_)));
    }

    #[test]
    fn something_else_at_the_socket_path_is_left_alone() {
        let (_dir, home) = home();
        let path = socket_path(&home, "instance").unwrap();
        std::fs::write(&path, b"not ours").unwrap();
        assert!(claim(&home).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"not ours");
    }

    #[test]
    fn junk_and_silence_on_the_socket_dont_show_or_hang() {
        use std::io::Write;
        let (_dir, home) = home();
        let Claim::First(first) = claim(&home).unwrap() else {
            panic!("expected the first copy")
        };
        let path = socket_path(&home, "instance").unwrap();
        let _silent = std::os::unix::net::UnixStream::connect(&path).unwrap();
        std::os::unix::net::UnixStream::connect(&path)
            .unwrap()
            .write_all(&[b'x'; 200])
            .unwrap();
        // A real start after both still gets through, and is the only request.
        assert!(matches!(claim(&home).unwrap(), Claim::Second));
        assert_eq!(next_request(&first), Request::Show);
        assert!(first.requests().try_recv().is_err());
    }

    #[test]
    fn a_long_home_puts_the_socket_in_the_private_folder_or_nowhere() {
        let long = Path::new("/").join("x".repeat(120));
        let private = Path::new("/run/user/1000");
        let p = socket_path_for(&long, "instance", Some(private)).unwrap();
        assert!(p.starts_with(private) && p.as_os_str().len() < 100);
        assert_eq!(
            Some(p),
            socket_path_for(&long, "instance", Some(private)),
            "the same home gives the same name"
        );
        // No private folder: no single-copy check, rather than a shared folder anyone can write to.
        assert_eq!(socket_path_for(&long, "instance", None), None);
        let short = Path::new("/home/a/.cinevale-next");
        assert_eq!(
            socket_path_for(short, "instance", None),
            Some(short.join("instance.sock"))
        );
    }

    #[test]
    fn only_a_private_folder_of_ours_holds_the_socket() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(is_private_dir(&private));
        // Shared like /tmp (others can enter or write), a symlink to a private folder, or a relative path: no.
        let shared = dir.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(!is_private_dir(&shared));
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&private, &link).unwrap();
        assert!(!is_private_dir(&link));
        assert!(!is_private_dir(Path::new("relative/dir")));
        assert!(
            !is_private_dir(Path::new("/tmp")),
            "the shared temporary folder is never used"
        );
    }

    #[test]
    fn a_symlink_at_the_socket_path_is_neither_asked_nor_replaced() {
        let (_dir, home) = home();
        let path = socket_path(&home, "instance").unwrap();
        let elsewhere = home.root().join("elsewhere.sock");
        let _other = std::os::unix::net::UnixListener::bind(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        let err = claim(&home).err().expect("a symlinked socket path is refused");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(
            std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink(),
            "left as it was"
        );
    }
}
