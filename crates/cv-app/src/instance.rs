//! One running copy per home folder: a second start asks the first to show its window, then leaves.
//!
//! The first copy listens on `<home>/instance.sock` (owner-only, in the owner-only home). A socket path must be short
//! (about 104 bytes on macOS), so with a long home path the socket goes in the temporary folder under a name made from
//! the home's path. A socket file left by a crash is noticed (nothing answers) and replaced.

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
    use std::os::unix::net::{UnixListener, UnixStream};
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
        if ask_running(&path)? {
            return Ok(Claim::Second);
        }
        // Nothing answered: a socket file left by a crash is ours to replace (it's in our owner-only home or named
        // after it), anything else at that path isn't.
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            use std::os::unix::fs::FileTypeExt;
            if !meta.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} isn't a socket", path.display()),
                ));
            }
            std::fs::remove_file(&path)?;
        }
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            // Another copy started at the same moment and bound first: it's the first copy.
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                return if ask_running(&path)? { Ok(Claim::Second) } else { Err(e) };
            }
            Err(e) => return Err(e),
        };
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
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

/// The socket's path for `home`: in it when short enough, else in the temporary folder, named after the home.
#[cfg(unix)]
#[must_use]
pub fn socket_path(home: &AppHome) -> PathBuf {
    socket_path_for(home.root(), &std::env::temp_dir())
}

#[cfg(unix)]
fn socket_path_for(root: &Path, temp: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let inside = root.join("instance.sock");
    if inside.as_os_str().len() < 100 {
        return inside;
    }
    // shortcut: std's hasher is stable within one build, which is all two copies of the same build need; a build
    // upgrade with a long home path could miss a running older copy once.
    let mut h = std::hash::DefaultHasher::new();
    root.hash(&mut h);
    temp.join(format!("cinevale-{:016x}.sock", h.finish()))
}

/// Claims this home for this copy.
///
/// # Errors
/// When the socket can't be checked or made (the app then runs without the single-copy check).
#[cfg(unix)]
pub fn claim(home: &AppHome) -> io::Result<Claim> {
    imp::claim_at(socket_path(home))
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
            !socket_path(&home).exists(),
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
        let path = socket_path(&home);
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
        let path = socket_path(&home);
        // A crash leaves the file with nobody listening.
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        assert!(matches!(claim(&home).unwrap(), Claim::First(_)));
    }

    #[test]
    fn something_else_at_the_socket_path_is_left_alone() {
        let (_dir, home) = home();
        let path = socket_path(&home);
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
        let path = socket_path(&home);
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
    fn a_long_home_puts_the_socket_in_the_temporary_folder() {
        let long = Path::new("/").join("x".repeat(120));
        let p = socket_path_for(&long, Path::new("/tmp"));
        assert!(p.starts_with("/tmp") && p.as_os_str().len() < 100);
        assert_eq!(
            p,
            socket_path_for(&long, Path::new("/tmp")),
            "the same home gives the same name"
        );
        let short = Path::new("/home/a/.cinevale-next");
        assert_eq!(socket_path_for(short, Path::new("/tmp")), short.join("instance.sock"));
    }
}
