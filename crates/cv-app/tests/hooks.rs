//! The app end to end through its test hooks: the real binary, a scratch home, driven as a user would.
//! Needs a display (on Linux, `DISPLAY` or `WAYLAND_DISPLAY`, e.g. under Xvfb). Without one it says so and skips,
//! unless `CI` or `CV_REQUIRE_DISPLAY` is set (as `scripts/check.sh` does): then it fails, so it can't pass unrun.

#![cfg(all(unix, feature = "test-hooks"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "tests")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use cv_test_hooks::client::Client;
use serde_json::Value;

/// The first start on macOS compiles the GPU shaders.
const START: Duration = Duration::from_secs(60);

/// The app, killed if a test fails before it quits.
struct App(Option<Child>);

impl App {
    fn start(home: &Path) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_cinevale"))
            .env("CINEVALE_HOME", home)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self(Some(child))
    }

    /// Waits for the app to exit, up to `limit`.
    fn wait_exit(&mut self, limit: Duration) -> std::process::ExitStatus {
        let started = Instant::now();
        let child = self.0.as_mut().unwrap();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                self.0 = None;
                return status;
            }
            assert!(started.elapsed() < limit, "the app didn't exit within {limit:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn kill(&mut self) {
        let mut child = self.0.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn has_display() -> bool {
    if cfg!(target_os = "linux")
        && std::env::var_os("DISPLAY").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_none()
    {
        assert!(
            std::env::var_os("CI").is_none() && std::env::var_os("CV_REQUIRE_DISPLAY").is_none(),
            "no display, and CI or CV_REQUIRE_DISPLAY is set: run under xvfb-run -a (or set DISPLAY)"
        );
        eprintln!("skipped: no display (set DISPLAY, e.g. under Xvfb, to run it)");
        return false;
    }
    true
}

/// Whether element `id` is on screen now.
fn on_screen(client: &mut Client, id: &str) -> bool {
    let state = client.ok("state", &[]).unwrap();
    state["elements"].as_array().unwrap().iter().any(|e| e == id)
}

/// Rests the pointer on element `target` until element `shows` comes on screen (a tooltip, after its delay), up to
/// `limit`. The hover is repeated as it waits: on a desktop, a real mouse move sends the app the real pointer, which
/// cancels the hover. (Repeating it doesn't restart the delay while the pointer stays put.)
fn hover_until_shown(client: &mut Client, target: &str, shows: &str, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        client.ok("hover", &[target]).unwrap();
        if on_screen(client, shows) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn page(client: &mut Client) -> String {
    client.ok("state", &[]).unwrap()["page"].as_str().unwrap().to_owned()
}

#[test]
fn the_hooks_drive_the_app_like_a_user() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    assert_eq!(page(&mut client), "home");

    // Click by element id, then wait on the state (no sleeps).
    client.ok("click", &["header-settings"]).unwrap();
    // Straight after the click, with no wait: `state` describes the screen as drawn after it.
    let state = client.ok("state", &[]).unwrap();
    assert_eq!(state["page"], "settings");
    let elements: Vec<&str> = state["elements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(elements.contains(&"settings-tab-0"), "{elements:?}");
    client.ok("wait", &["page==settings", "5s"]).unwrap();

    // A screenshot of Settings is a PNG of the window's size.
    let shot = home.path().join("shot.png");
    let info = client.ok("screenshot", &[shot.to_str().unwrap()]).unwrap();
    let bytes = std::fs::read(&shot).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let (w, h) = (
        u32::from_be_bytes(bytes[16..20].try_into().unwrap()),
        u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
    );
    assert_eq!(
        (Value::from(w), Value::from(h)),
        (info["width"].clone(), info["height"].clone())
    );
    assert!(w > 100 && h > 100);

    client.ok("key", &["escape"]).unwrap();
    client.ok("wait", &["page==home", "5s"]).unwrap();
    // Settings' Back button leaves it too.
    client.ok("click", &["header-settings"]).unwrap();
    client.ok("click", &["settings-back"]).unwrap();
    client.ok("wait", &["page==home", "5s"]).unwrap();

    // An icon button names itself in a tooltip when the pointer rests on it.
    assert!(!on_screen(&mut client, "tooltip"));
    assert!(
        hover_until_shown(&mut client, "header-settings", "tooltip", Duration::from_secs(10)),
        "no tooltip"
    );
    let hovered = home.path().join("tooltip.png");
    client.ok("screenshot", &[hovered.to_str().unwrap()]).unwrap();
    if let Some(keep) = std::env::var_os("CV_KEEP_SCREENSHOTS") {
        std::fs::copy(&hovered, Path::new(&keep).join("tooltip.png")).unwrap();
        std::fs::copy(&shot, Path::new(&keep).join("settings.png")).unwrap();
    }

    // An element that isn't on screen is an error, not a click somewhere else.
    let err = client.call("click", &["settings-tab-0"]).unwrap().unwrap_err();
    assert!(err.contains("not") || err.contains("no element"), "{err}");
    // A wait that isn't met says what the state was.
    let err = client.call("wait", &["page==settings", "200ms"]).unwrap().unwrap_err();
    assert!(err.contains("\"page\":\"home\""), "{err}");

    #[cfg(feature = "demo")]
    {
        assert_eq!(client.ok("demo.echo", &["a"]).unwrap(), serde_json::json!(["a"]));
        assert_eq!(
            client.ok("state", &[]).unwrap()["features"]["demo"]["database"],
            Value::Bool(true)
        );
        client.ok("click", &["header-demo"]).unwrap();
        client.ok("wait", &["page==demo", "5s"]).unwrap();
    }

    // Someone without the token gets nothing.
    let socket = client.file.socket.clone();
    let mut stranger = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    stranger.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    writeln!(stranger, "{}", "0".repeat(64)).unwrap();
    writeln!(stranger, r#"{{"cmd":"quit"}}"#).unwrap();
    let mut line = String::new();
    BufReader::new(&stranger).read_line(&mut line).unwrap();
    assert!(line.contains("wrong token"), "{line}");
    assert_eq!(
        page(&mut client),
        if cfg!(feature = "demo") { "demo" } else { "home" },
        "still running"
    );

    // Quit: the app exits cleanly and removes its hooks files.
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    assert!(!home.path().join("hooks.json").exists());
    assert!(!socket.exists());
}

#[test]
fn after_a_crash_the_next_start_replaces_the_hooks_files() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let first = Client::connect(home.path(), START).unwrap().file;
    app.kill();
    // Left behind by the crash.
    assert!(home.path().join("hooks.json").exists());

    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    assert_ne!(client.file.pid, first.pid);
    assert_ne!(client.file.token, first.token, "a new token each start");
    assert_eq!(page(&mut client), "home");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Sends `signal` (`TERM`, `INT`) to the app and checks it quit in order: a clean exit, the quit logged, the hooks
/// files removed and the database closed (its write-ahead log folded back in).
fn quits_in_order_on(signal: &str) {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let socket = Client::connect(home.path(), START).unwrap().file.socket;
    let pid = app.0.as_ref().unwrap().id().to_string();
    assert!(
        Command::new("kill")
            .args([&format!("-{signal}"), &pid])
            .status()
            .unwrap()
            .success()
    );
    let status = app.wait_exit(Duration::from_secs(20));
    let log = std::fs::read_to_string(home.path().join("logs").join("cinevale.log")).unwrap();
    assert!(status.success(), "{status:?}\n{log}");
    assert!(
        log.contains(&format!("SIG{signal}: quitting")) && log.contains("Cinevale quitting"),
        "{log}"
    );
    assert!(!home.path().join("hooks.json").exists());
    assert!(!socket.exists());
    assert!(
        !home.path().join("library.db-wal").exists(),
        "the database wasn't closed"
    );
}

#[test]
fn sigterm_runs_the_quit_order() {
    quits_in_order_on("TERM");
}

#[test]
fn sigint_runs_the_quit_order() {
    quits_in_order_on("INT");
}

/// Starts the app, makes a request to a server that never answers and holds the database thread for `busy_ms`, then
/// quits. Returns how long the quit took, the exit status, the log and whether the database's write-ahead log is
/// left. (`foundation/PLAN.md` §7: quit while each kind of task runs.)
#[cfg(feature = "demo")]
fn quit_while_busy(busy_ms: u64) -> Option<(Duration, std::process::ExitStatus, String, bool)> {
    if !has_display() {
        return None;
    }
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", silent.local_addr().unwrap());
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();

    client.ok("demo.hang_net", &[&url]).unwrap();
    // The request reached the server, which never answers. (Kept open until the test ends.)
    silent.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let _held = loop {
        match silent.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("the request never arrived: {e}"),
        }
    };
    client.ok("demo.busy_db", &[&busy_ms.to_string()]).unwrap();
    client.ok("wait", &["features.demo.database_busy==true", "5s"]).unwrap();

    let started = Instant::now();
    let _ = client.call("quit", &[]);
    let status = app.wait_exit(Duration::from_secs(30));
    let took = started.elapsed();
    let log = std::fs::read_to_string(home.path().join("logs").join("cinevale.log")).unwrap();
    Some((took, status, log, home.path().join("library.db-wal").exists()))
}

#[cfg(feature = "demo")]
#[test]
fn quitting_waits_for_a_short_database_call_and_drops_a_hanging_request() {
    let Some((took, status, log, wal_left)) = quit_while_busy(1500) else {
        return;
    };
    assert!(status.success(), "{status:?}\n{log}");
    assert!(
        log.contains("stopped demo") && log.contains("Cinevale quitting"),
        "{log}"
    );
    assert!(!log.contains("didn't close in time"), "{log}");
    assert!(!wal_left, "the database wasn't closed");
    // The call's 1.5 s, plus a little: the hanging request doesn't hold the quit up.
    assert!(took < Duration::from_secs(6), "{took:?}\n{log}");
}

#[cfg(feature = "demo")]
#[test]
fn a_stuck_database_call_cant_hold_up_quitting() {
    let Some((took, status, log, _)) = quit_while_busy(60_000) else {
        return;
    };
    assert!(status.success(), "{status:?}\n{log}");
    assert!(log.contains("the database didn't close in time"), "{log}");
    assert!(log.contains("Cinevale quitting"), "{log}");
    // The database's close bound (5 s) and the runtime's (2 s), plus a little.
    assert!(took < Duration::from_secs(12), "{took:?}\n{log}");
}
