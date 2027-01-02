//! The app end to end through its test hooks: the real binary, a scratch home, driven as a user would.
//! Needs a display (on Linux, `DISPLAY` or `WAYLAND_DISPLAY`, e.g. under Xvfb). Without one it says so and skips,
//! unless `CI` or `CV_REQUIRE_DISPLAY` is set (as `scripts/check.sh` does): then it fails, so it can't pass unrun.

#![cfg(all(unix, feature = "test-hooks"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "tests")]

use std::cell::RefCell;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use cv_test_hooks::client::Client;
use serde_json::Value;

/// The first start on macOS compiles the GPU shaders.
const START: Duration = Duration::from_secs(60);

/// The screen, shared by the apps the tests run side by side. A full-screen window has the screen to itself: on
/// macOS it moves to its own Space, and the windows left behind stop drawing.
static SCREEN: RwLock<()> = RwLock::new(());

thread_local! {
    /// This test's shared hold, while any of its apps runs: a test that starts the app again before the first
    /// `App` drops (a restart after a crash) reuses it, since asking twice would wait behind a queued full-screen
    /// test that waits for this one.
    static SHARED: RefCell<Weak<RwLockReadGuard<'static, ()>>> = const { RefCell::new(Weak::new()) };
}

/// A hold on the screen, shared or alone.
enum Screen {
    Shared(#[allow(dead_code, reason = "held, not read")] Rc<RwLockReadGuard<'static, ()>>),
    Alone(#[allow(dead_code, reason = "held, not read")] RwLockWriteGuard<'static, ()>),
}

impl Screen {
    fn shared() -> Self {
        Self::Shared(SHARED.with_borrow_mut(|held| {
            held.upgrade().unwrap_or_else(|| {
                let guard = Rc::new(SCREEN.read().unwrap_or_else(PoisonError::into_inner));
                *held = Rc::downgrade(&guard);
                guard
            })
        }))
    }
}

/// The app, killed if a test fails before it quits. Its hold on the screen goes after it.
struct App(Option<Child>, #[allow(dead_code, reason = "held, not read")] Screen);

impl App {
    fn start(home: &Path) -> Self {
        Self::launch(home, Screen::shared())
    }

    /// Starts the app with no other test's app on the screen (for full screen).
    fn start_alone(home: &Path) -> Self {
        Self::launch(
            home,
            Screen::Alone(SCREEN.write().unwrap_or_else(PoisonError::into_inner)),
        )
    }

    /// Starts the app with the demo feature standing in for a room (`control` or `watch`).
    #[cfg(feature = "demo")]
    fn start_in_demo_room(home: &Path, mode: &str) -> Self {
        Self::launch_with(home, Screen::shared(), &[("CINEVALE_DEMO_SYNC", mode)])
    }

    /// Starts the app with the menu bar drawn in its window, as on Linux and Windows.
    fn start_with_menu_bar(home: &Path) -> Self {
        Self::launch_with(home, Screen::shared(), &[("CINEVALE_MENU_BAR", "1")])
    }

    fn launch(home: &Path, screen: Screen) -> Self {
        Self::launch_with(home, screen, &[])
    }

    fn launch_with(home: &Path, screen: Screen, env: &[(&str, &str)]) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_cinevale"))
            .env("CINEVALE_HOME", home)
            .envs(env.iter().copied())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self(Some(child), screen)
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

/// The test clips in `tests/media`.
fn media(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/media")
        .join(name)
        .display()
        .to_string()
}

/// `features.player`, now.
fn player(client: &mut Client) -> Value {
    client.ok("state", &[]).unwrap()["features"]["player"].clone()
}

/// Waits until `check` holds for the player's state, asking as it goes, up to `limit`.
/// Waits until `check` holds for the whole app's state, asking as it goes, up to `limit`.
fn state_until(client: &mut Client, limit: Duration, check: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + limit;
    loop {
        let state = client.ok("state", &[]).unwrap();
        if check(&state) {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "the app didn't get there in {limit:?}: {state}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn player_until(client: &mut Client, limit: Duration, check: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + limit;
    loop {
        let p = player(client);
        if check(&p) {
            return p;
        }
        assert!(
            Instant::now() < deadline,
            "the player didn't get there in {limit:?}: {p}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn ms(p: &Value, key: &str) -> u64 {
    p[key].as_u64().unwrap_or(0)
}

/// Regression: play and a seek asked for while a file was still opening (before the window had said how to decode)
/// were dropped: the file opened paused at the start, the bar showing it playing.
#[test]
fn play_and_seek_asked_while_opening_are_kept() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let _app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    client.ok("player.seek", &["1"]).unwrap();
    client.ok("player.play", &[]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && ms(p, "position_ms") >= 2000
    });
    assert_eq!(p["paused"], false, "{p}");
}

/// Regression: Settings opened from the menu (not its header button) while the empty player's Open dialog had the
/// keyboard left it with the player's link field, hidden then, so Esc went nowhere and Settings stayed. The shell now
/// takes the keyboard when another page shows.
#[test]
fn esc_leaves_settings_however_it_was_opened() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let _app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"] == "open");
    let settings = if cfg!(target_os = "macos") {
        "Cinevale/Settings…"
    } else {
        "File/Settings…"
    };
    menu_when_ready(&mut client, settings, Duration::from_secs(5));
    client.ok("wait", &["page==settings", "5s"]).unwrap();
    client.ok("key", &["escape"]).unwrap();
    client.ok("wait", &["page==home", "5s"]).unwrap();
}

/// A stream with more than one quality shows the quality button (`PlayerView.qml` qualityButton) with the quality
/// playing; its list has Auto, then each quality, best first. One chosen plays from then on; Auto chooses again.
#[test]
fn a_streams_quality_can_be_chosen_and_set_back_to_auto() {
    if !has_display() {
        return;
    }
    let server = MediaServer::start();
    let home = tempfile::tempdir().unwrap();
    let _app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.open", &[&server.url("hls-two.m3u8")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["qualities"] == serde_json::json!(["180p", "90p"]) && p["quality_playing"].is_string()
    });
    client.ok("hover", &["player"]).unwrap();
    client.ok("click", &["player-quality-button"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["list"] == "quality");
    let s = client.ok("state", &[]).unwrap();
    for row in ["player-quality-0", "player-quality-1", "player-quality-2"] {
        assert!(s["elements"].as_array().unwrap().iter().any(|e| e == row), "{row}: {s}");
    }
    assert_eq!(s["features"]["player"]["quality"], Value::Null, "Auto to start");
    // 90p: the third row (after Auto and 180p).
    client.ok("click", &["player-quality-2"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(10), |p| {
        p["quality"] == 1 && p["quality_playing"] == "90p"
    });
    assert!(p["list"].is_null(), "choosing closes the list: {p}");
    client.ok("hover", &["player"]).unwrap();
    client.ok("click", &["player-quality-button"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["list"] == "quality");
    client.ok("click", &["player-quality-0"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["quality"].is_null());
}

/// Where element `id` is drawn: (left, top, right, bottom).
fn edges(client: &mut Client, id: &str) -> (f64, f64, f64, f64) {
    let b = client.ok("bounds", &[id]).unwrap();
    let n = |k: &str| b[k].as_f64().unwrap_or(f64::NAN);
    (n("x"), n("y"), n("x") + n("width"), n("y") + n("height"))
}

/// Whether `inner` lies within `outer` (to half a pixel).
fn inside(inner: (f64, f64, f64, f64), outer: (f64, f64, f64, f64)) -> bool {
    inner.0 >= outer.0 - 0.5 && inner.1 >= outer.1 - 0.5 && inner.2 <= outer.2 + 0.5 && inner.3 <= outer.3 + 0.5
}

/// Regression: a long notice (a subtitle file that isn't there) ran out of its box, the rest of the sentence and its
/// × hanging over the seek bar. It now wraps inside the box.
#[test]
fn a_long_notice_stays_inside_its_box() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let _app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| p["opening"] == false);
    client.ok("player.subfile", &[&media("no-such-file.srt")]).unwrap();
    state_until(&mut client, Duration::from_secs(5), |s| s["toast"].is_string());
    let (toast, message, close) = (
        edges(&mut client, "toast"),
        edges(&mut client, "toast-message"),
        edges(&mut client, "toast-close"),
    );
    assert!(
        inside(message, toast),
        "the message {message:?} spills out of the notice {toast:?}"
    );
    assert!(
        inside(close, toast),
        "the × {close:?} spills out of the notice {toast:?}"
    );
    assert!(
        message.2 <= close.0,
        "the message {message:?} runs under the × {close:?}"
    );
}

#[test]
fn a_file_opens_paused_plays_seeks_and_stops() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    assert_eq!(player(&mut client)["open"], Value::Null);

    let opened = client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    assert_eq!(opened["open"], 1);
    let p = player_until(&mut client, Duration::from_secs(20), |p| p["opening"] == false);
    assert_eq!(p["error"], Value::Null, "{p}");
    assert_eq!(p["paused"], true, "opens paused, as from the Open dialog");
    assert_eq!(p["mode"], "full");
    assert_eq!(p["video_size"], "320x180");
    assert_eq!(p["title"], "testsrc-4s.mp4");
    assert!((3900..=4100).contains(&ms(&p, "duration_ms")), "{p}");
    assert!(p["decode_path"].is_string(), "{p}");
    // Read from the file by gpui-video's probe thread, just after the open: shown within a moment, even paused.
    let p = player_until(&mut client, Duration::from_secs(5), |p| {
        p["audio_tracks"].as_array().is_some_and(|a| !a.is_empty())
    });
    // lumina gives the language as "en" and doesn't read an MP4 track's title.
    assert_eq!(p["audio_tracks"], serde_json::json!(["en"]));

    client.ok("player.play", &[]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(10), |p| ms(p, "position_ms") >= 1000);
    assert_eq!(p["paused"], false);

    client.ok("player.pause", &[]).unwrap();
    client.ok("player.seek", &["0.5"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(10), |p| ms(p, "position_ms") < 1000);
    assert_eq!(p["paused"], true);
    // A seek past the end lands at the end.
    client.ok("player.seek", &["99"]).unwrap();
    assert!(ms(&player(&mut client), "position_ms") <= 4100);

    client.ok("player.stop", &[]).unwrap();
    let p = player(&mut client);
    assert_eq!((p["open"].clone(), p["title"].clone()), (Value::Null, Value::Null));

    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn what_isnt_a_video_says_so_and_a_missing_file_is_refused() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();

    client.ok("player.file", &[&media("not-a-video.mp4")]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(20), |p| p["error"].is_string());
    let error = p["error"].as_str().unwrap();
    assert!(error.starts_with("Couldn't play not-a-video.mp4: "), "{error}");
    assert_eq!(p["opening"], false);

    let err = client
        .call("player.file", &[&media("missing.mp4")])
        .unwrap()
        .unwrap_err();
    assert!(err.contains("missing.mp4"), "{err}");
    let err = client.call("player.file", &["relative.mp4"]).unwrap().unwrap_err();
    assert!(err.contains("absolute"), "{err}");

    // A good file after a bad one plays: the error is gone.
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(20), |p| p["opening"] == false);
    assert_eq!(p["error"], Value::Null, "{p}");

    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// A 1080p reference clip (gpui-video's `scripts/fetch-media.sh`, in `$CINEVALE_MEDIA`) decodes in hardware and
/// plays. Without `$CINEVALE_MEDIA` it says so and skips, unless `CV_REQUIRE_MEDIA` is set.
#[test]
fn a_reference_clip_plays_with_hardware_decoding() {
    if !has_display() {
        return;
    }
    let Some(dir) = std::env::var_os("CINEVALE_MEDIA") else {
        assert!(
            std::env::var_os("CV_REQUIRE_MEDIA").is_none(),
            "CV_REQUIRE_MEDIA is set but CINEVALE_MEDIA isn't"
        );
        eprintln!("skipped: set CINEVALE_MEDIA to gpui-video's reference media to run it");
        return;
    };
    let clip = Path::new(&dir).join("bbb-1080p-h264-30s.mp4");
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();

    client.ok("player.file", &[clip.to_str().unwrap()]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(30), |p| p["opening"] == false);
    assert_eq!(p["video_size"], "1920x1080", "{p}");
    client.ok("player.play", &[]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(15), |p| ms(p, "position_ms") >= 2000);
    let path = p["decode_path"].as_str().unwrap_or_default().to_owned();
    assert!(path.starts_with("hardware"), "decoded by {path}");
    eprintln!("decoded by {path}");

    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// The app's resident memory, in KiB.
fn resident_kib(pid: u32) -> u64 {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

/// The app's threads and open files, as the system counts them.
fn threads_and_files(pid: u32) -> (usize, usize) {
    if cfg!(target_os = "linux") {
        let count = |what: &str| std::fs::read_dir(format!("/proc/{pid}/{what}")).unwrap().count();
        return (count("task"), count("fd"));
    }
    let lines = |cmd: &str, args: &[&str]| {
        let out = Command::new(cmd).args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().count()
    };
    // `ps -M` prints a header, then a line per thread; `lsof` a header, then a line per open file.
    let pid = pid.to_string();
    (lines("ps", &["-M", "-p", &pid]) - 1, lines("lsof", &["-p", &pid]) - 1)
}

/// Opens and stops a clip `CV_CYCLES` times (1,000 by default), each open played to its first frame: the app's
/// threads and open files end where they started, and its memory doesn't grow with the count. Slow: run it on its own,
/// `cargo test -p cv-app --features test-hooks --test hooks -- --ignored opens_and_stops`.
#[test]
#[ignore = "about two minutes: run on purpose"]
fn many_opens_and_stops_leave_no_threads_or_files_behind() {
    if !has_display() {
        return;
    }
    let cycles: usize = std::env::var("CV_CYCLES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1000);
    let clip = media("testsrc-4s.mp4");
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let pid = app.0.as_ref().unwrap().id();
    let mut client = Client::connect(home.path(), START).unwrap();
    let cycle = |client: &mut Client| {
        client.ok("player.file", &[&clip]).unwrap();
        player_until(client, Duration::from_secs(20), |p| {
            p["opening"] == false && p["error"].is_null()
        });
        client.ok("player.stop", &[]).unwrap();
    };
    // Warm: the first open starts what stays for the app's life (the decoder's setup, the audio output).
    cycle(&mut client);
    let (threads, files) = threads_and_files(pid);
    let rss = resident_kib(pid);
    let started = Instant::now();
    for _ in 0..cycles {
        cycle(&mut client);
    }
    let took = started.elapsed();
    // Threads of a stopped player end a moment after its drop; wait for them, bounded.
    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut threads_after, mut files_after) = threads_and_files(pid);
    while (threads_after > threads || files_after > files) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        (threads_after, files_after) = threads_and_files(pid);
    }
    let rss_after = resident_kib(pid);
    eprintln!(
        "{cycles} opens in {took:.1?} ({:.0?} each): threads {threads} -> {threads_after}, files {files} -> \
         {files_after}, memory {rss} -> {rss_after} KiB",
        took / u32::try_from(cycles).unwrap()
    );
    // Allocators keep some of what was freed; a leak of a frame or a decoder per open would be far more.
    assert!(rss_after < rss + 64 * 1024, "memory {rss} -> {rss_after} KiB");
    assert!(threads_after <= threads, "threads {threads} -> {threads_after}");
    assert!(files_after <= files, "open files {files} -> {files_after}");

    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Opens the 4 s test clip and waits until it's open.
fn open_clip(client: &mut Client) -> Value {
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["error"].is_null()
    })
}

#[test]
fn the_bar_and_the_keys_drive_the_player() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    let p = open_clip(&mut client);
    assert_eq!(p["controls"], true, "the bar shows on open");

    // Play and pause, by the button and by Space (the player has the keyboard once something opens).
    client.ok("click", &["player-play"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["paused"] == false);
    client.ok("click", &["player-play"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["paused"] == true);
    client.ok("key", &["space"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["paused"] == false);
    client.ok("key", &["k"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["paused"] == true);

    // The seek bar: a click in its middle goes to the middle (sought on release).
    client.ok("click", &["player-seekbar"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| {
        (1500..=2500).contains(&ms(p, "position_ms"))
    });
    assert!((1500..=2500).contains(&ms(&p, "position_ms")), "{p}");
    // Back 10 s stops at the start; forward 10 s stops at the end.
    client.ok("click", &["player-back"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") < 300);
    client.ok("key", &["right"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") >= 3500);
    client.ok("key", &["left"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") < 300);

    // Volume: ↑ and ↓ by 5, M mutes, the bar's middle is 50, the speaker unmutes.
    client.ok("player.volume", &["50"]).unwrap();
    client.ok("key", &["up"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["volume"] == 55);
    client.ok("key", &["down"]).unwrap();
    client.ok("key", &["down"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["volume"] == 45);
    client.ok("key", &["m"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["muted"] == true);
    client.ok("click", &["player-mute"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["muted"] == false);
    client.ok("player.volume", &["100"]).unwrap();
    // The middle of the slider is half of 125 % (VLC's slider goes above full).
    client.ok("click", &["player-volume"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        (58..=68).contains(&p["volume"].as_u64().unwrap_or(0))
    });
    // Above full: the keys go to 125 % and no further.
    client.ok("player.volume", &["120"]).unwrap();
    client.ok("key", &["up"]).unwrap();
    client.ok("key", &["up"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["volume"] == 125);
    assert!(
        client.call("player.volume", &["126"]).unwrap().is_err(),
        "past 125 % is refused"
    );

    // The time shows the remaining time after a click.
    client.ok("click", &["player-time"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["remaining"] == true);

    // Speed and skips from the hooks, and their limits.
    client.ok("player.rate", &["1.5"]).unwrap();
    assert_eq!(player(&mut client)["speed"], 1.5);
    assert!(client.call("player.rate", &["9"]).unwrap().is_err());
    assert!(client.call("player.volume", &["126"]).unwrap().is_err());

    // Stop (the Playback menu's, later; the bar has none): nothing open, no bar.
    client.ok("player.stop", &[]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| p["open"].is_null());
    assert!(
        !client.ok("state", &[]).unwrap()["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "player-play"),
        "{p}"
    );

    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn the_controls_hide_while_playing_and_come_back_on_a_move() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    open_clip(&mut client);
    // Paused: they stay.
    std::thread::sleep(cv_player_rules_hide() + Duration::from_millis(500));
    assert_eq!(player(&mut client)["controls"], true, "paused, the controls stay");
    // A quarter speed makes the 4 s clip last 16 s: it mustn't end (and pause, showing the controls) before they
    // hide, on a loaded machine too.
    client.ok("player.rate", &["0.25"]).unwrap();
    client.ok("player.play", &[]).unwrap();
    // The pointer to the middle of the picture, off the bar (the controls stay while it's on the bar; on a desktop
    // the real pointer may be resting there).
    client.ok("hover", &["player"]).unwrap();
    // Playing, untouched: gone after 2.5 s, and the pointer with them (`PlayerView.qml:175-179`).
    let p = player_until(&mut client, Duration::from_secs(10), |p| p["controls"] == false);
    assert_eq!(p["pointer_visible"], false, "the pointer hides with the controls: {p}");
    client.ok("hover", &["player"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["controls"] == true);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// How long the controls wait before hiding (`cv_player_rules::limits::CONTROLS_HIDE`).
fn cv_player_rules_hide() -> Duration {
    Duration::from_millis(2500)
}

/// Full screen by F and back by the panel's button; the header hides in full screen. macOS only: under Xvfb there's
/// no window manager to make a window full screen.
#[cfg(target_os = "macos")]
#[test]
fn f_makes_the_player_full_screen_with_the_floating_panel() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start_alone(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    open_clip(&mut client);
    client.ok("key", &["f"]).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| p["fullscreen"] == true);
    let elements = client.ok("state", &[]).unwrap()["elements"].clone();
    assert!(
        !elements.as_array().unwrap().iter().any(|e| e == "header-settings"),
        "the header hides: {elements}"
    );
    client.ok("click", &["player-fullscreen"]).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| p["fullscreen"] == false);
    // Esc leaves full screen first, and nothing else: the player stays open.
    press_until_fullscreen(&mut client, "f", true);
    let p = press_until_fullscreen(&mut client, "escape", false);
    assert!(p["open"].is_number(), "{p}");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// The toast showing, waiting up to `limit` for one that contains `part`.
/// Runs the menu item at `path` once it can act: the menus are rebuilt a draw after the state they show changes.
fn menu_when_ready(client: &mut Client, path: &str, limit: Duration) {
    let deadline = Instant::now() + limit;
    while client.call("menu", &[path]).unwrap().is_err() {
        assert!(Instant::now() < deadline, "{path} didn't become available in {limit:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn toast_until(client: &mut Client, part: &str, limit: Duration) -> String {
    let deadline = Instant::now() + limit;
    loop {
        let state = client.ok("state", &[]).unwrap();
        if let Some(toast) = state["toast"].as_str()
            && toast.contains(part)
        {
            return toast.to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "no toast with {part:?} in {limit:?}: {}",
            state["toast"]
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_track_lists_choose_audio_and_subtitles_and_load_a_file() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    // The tracks arrive from gpui-video's probe after the open.
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false
            && p["audio_tracks"].as_array().is_some_and(|a| a.len() == 2)
            && p["subtitle_tracks"].as_array().is_some_and(|s| s.len() == 1)
    });
    let tracks = client.ok("player.tracks", &[]).unwrap();
    assert_eq!(
        tracks["audio"][0]["selected"], true,
        "the first audio track plays: {tracks}"
    );
    assert!(
        tracks["subtitles"][0]["selected"] == false,
        "subtitles start off: {tracks}"
    );

    // Subtitles: the button opens the list, a row chooses, the list closes before it runs.
    client.ok("hover", &["player"]).unwrap();
    client.ok("click", &["player-subtitles-button"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| p["list"] == "subtitles");
    assert!(p["controls"] == true, "a list keeps the controls up");
    for row in ["player-subtitles-0", "player-subtitles-1", "player-subtitles-2"] {
        assert!(on_screen(&mut client, row), "{row} is in the list");
    }
    client.ok("click", &["player-subtitles-1"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| p["subtitle"].is_string());
    assert!(p["list"].is_null(), "choosing closes the list");
    assert!(p["subtitle"].as_str().unwrap().contains("Embedded"), "{p}");

    // Audio: the second track, through its list.
    client.ok("click", &["player-audio-button"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["list"] == "audio");
    client.ok("click", &["player-audio-1"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| {
        p["audio"].as_str().is_some_and(|a| a.contains("High tone"))
    });
    assert!(p["list"].is_null(), "{p}");

    // Esc closes a list and nothing else: the player stays open.
    client.ok("click", &["player-speed-button"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["list"] == "speed");
    client.ok("key", &["escape"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| p["list"].is_null());
    assert!(p["open"].is_number(), "Esc only closed the list: {p}");

    // Speed from its list.
    client.ok("click", &["player-speed-button"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["list"] == "speed");
    client.ok("click", &["player-speed-5"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["speed"] == 1.5);

    // Off turns subtitles off.
    client.ok("player.list", &["subtitles"]).unwrap();
    client.ok("click", &["player-subtitles-0"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["subtitle"].is_null());

    // A subtitle file: shown at once, as a new track.
    client.ok("player.subfile", &[&media("a-line.srt")]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| {
        p["subtitle_tracks"].as_array().is_some_and(|s| s.len() == 2) && p["subtitle"].is_string()
    });
    assert!(p["subtitle"].as_str().unwrap().contains("a-line"), "{p}");

    // A file that isn't there, and one that isn't subtitles: each says so, without internals.
    client.ok("player.subfile", &[&media("no-such-file.srt")]).unwrap();
    let toast = toast_until(&mut client, "no-such-file.srt", Duration::from_secs(5));
    assert!(!toast.contains("os error"), "no internals: {toast}");
    client.ok("player.subfile", &[&media("not-subtitles.srt")]).unwrap();
    let toast = toast_until(&mut client, "Couldn't read these subtitles", Duration::from_secs(10));
    assert!(toast.contains("turn subtitles off"), "says what to do: {toast}");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn the_caret_sets_the_aspect_ratio_and_crop() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    open_clip(&mut client);
    client.ok("hover", &["player"]).unwrap();
    // The caret opens its row above the bar (`PlayerView.qml` moreRow): Record, the aspect ratio, the crop, Open.
    let row = [
        "player-record-button",
        "player-aspect-button",
        "player-crop-button",
        "player-open-button",
    ];
    client.ok("click", &["player-more-button"]).unwrap();
    let s = state_until(&mut client, Duration::from_secs(5), |s| {
        s["features"]["player"]["more"] == true
    });
    for id in row {
        assert!(
            s["elements"].as_array().unwrap().iter().any(|e| e == id),
            "{id} in the row: {s}"
        );
    }
    // Each list opens above its own button.
    client.ok("click", &["player-aspect-button"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["list"] == "aspect");
    client.ok("click", &["player-aspect-2"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| p["aspect"] == "1.33:1");
    assert!(p["list"].is_null(), "choosing closes the list: {p}");
    assert_eq!(p["more"], true, "the row stays open");
    client.ok("click", &["player-crop-button"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["list"] == "crop");
    client.ok("click", &["player-crop-7"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["crop"] == "2.39:1");
    // The caret closes the row again.
    client.ok("click", &["player-more-button"]).unwrap();
    let s = state_until(&mut client, Duration::from_secs(5), |s| {
        s["features"]["player"]["more"] == false
    });
    assert!(
        !s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "player-aspect-button"),
        "the row's gone: {s}"
    );
    // Default undoes each.
    client.ok("player.list", &["aspect"]).unwrap();
    client.ok("click", &["player-aspect-0"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["aspect"].is_null());
    // A shape that isn't one is refused, and changes nothing.
    for bad in ["0:1", "16-9", "1e40:1", "NaN:1", "16:9:1"] {
        let reply = client.call("player.crop", &[bad]).unwrap();
        assert!(reply.is_err(), "{bad:?} refused: {reply:?}");
    }
    assert_eq!(player(&mut client)["crop"], "2.39:1");
    // A new video starts in its own shape.
    open_clip(&mut client);
    let p = player(&mut client);
    assert!(p["crop"].is_null() && p["aspect"].is_null(), "{p}");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// A local HTTP server for the test media (GET with `Range`, as `FFmpeg` reads an MP4), 404 for anything else. Stops
/// when dropped.
struct MediaServer {
    port: u16,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MediaServer {
    fn start() -> Self {
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                // One thread per link: FFmpeg keeps one open while it opens another to seek.
                std::thread::spawn(move || serve(stream));
            }
        });
        Self {
            port,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}", self.port)
    }
}

impl Drop for MediaServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        // Wakes the accept to see the flag.
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(stream: std::net::TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut out = stream;
    loop {
        let mut request = String::new();
        if reader.read_line(&mut request).unwrap_or(0) == 0 {
            return;
        }
        let mut range_from = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                range_from = v.split('-').next().and_then(|n| n.trim().parse::<usize>().ok());
            }
        }
        let name = request
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .trim_start_matches('/')
            .to_owned();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(&name);
        let body = if name.contains('/') || name.contains("..") {
            None
        } else {
            std::fs::read(&path).ok()
        };
        let result = match body {
            None => out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"),
            Some(body) => {
                let from = range_from.unwrap_or(0).min(body.len());
                let head = if range_from.is_some() {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\n\
                         Content-Range: bytes {from}-{}/{}\r\nContent-Length: {}\r\n\r\n",
                        body.len().saturating_sub(1),
                        body.len(),
                        body.len() - from
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    )
                };
                out.write_all(head.as_bytes())
                    .and_then(|()| out.write_all(&body[from..]))
            }
        };
        if result.is_err() {
            return;
        }
    }
}

#[test]
fn the_open_dialog_plays_links_and_failures_open_the_error_dialog() {
    if !has_display() {
        return;
    }
    let server = MediaServer::start();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    // The empty player offers the Open dialog by itself, with the keyboard in the link field.
    player_until(&mut client, Duration::from_secs(10), |p| p["dialog"] == "open");

    // What isn't an http(s) link is refused in the dialog, which stays.
    client.ok("player.open", &["ftp://example.org/film.mp4"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| p["dialog_error"].is_string());
    assert_eq!(p["dialog_error"], "Only http and https links can be played.");
    assert_eq!(p["dialog"], "open");
    assert!(p["open"].is_null(), "nothing opened: {p}");

    // A link typed into the field plays once open; the dialog closes.
    client.ok("dismiss", &[]).ok();
    client.ok("player.opendialog", &[]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"] == "open");
    client.ok("player.open", &[""]).unwrap();
    let url = server.url("testsrc-4s.mp4");
    client.ok("type", &[&url]).ok();
    let p = player(&mut client);
    assert_eq!(p["link"], url, "typed into the link field");
    client.ok("click", &["open-video-play"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_number() && p["paused"] == false
    });
    assert!(p["dialog"].is_null(), "{p}");
    assert_eq!(p["title"], "127.0.0.1 · testsrc-4s.mp4");

    // Typing in the link field isn't a key for the player: m, f and space type.
    client.ok("player.pause", &[]).unwrap();
    client.ok("player.opendialog", &[]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"] == "open");
    client.ok("type", &["m f k"]).unwrap();
    let p = player(&mut client);
    assert_eq!(p["link"], "m f k");
    assert!(
        p["muted"] == false && p["paused"] == true && p["fullscreen"] == false,
        "{p}"
    );
    client.ok("key", &["escape"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"].is_null());

    // A link that fails opens the error dialog; Close leaves the empty player with its button.
    client.ok("player.open", &[&server.url("missing.mp4")]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(20), |p| p["dialog"] == "error");
    assert!(
        p["error"].as_str().is_some_and(|e| e.starts_with("Couldn't play")),
        "{p}"
    );
    assert!(on_screen(&mut client, "error-another") && !on_screen(&mut client, "error-site"));
    client.ok("click", &["error-close"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"].is_null());
    assert!(on_screen(&mut client, "open-a-video"), "the empty player's button");

    // "Open another video" gives way to the Open dialog.
    client.ok("player.open", &[&server.url("missing.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| p["dialog"] == "error");
    client.ok("click", &["error-another"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"] == "open");

    // A file, then Stop: the empty player offers the dialog again.
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["dialog"].is_null()
    });
    client.ok("player.stop", &[]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"] == "open");

    // The empty player belongs to the start page: Settings shows without it.
    client.ok("key", &["escape"]).unwrap();
    client.ok("click", &["header-settings"]).unwrap();
    assert_eq!(page(&mut client), "settings");
    assert!(
        !on_screen(&mut client, "open-a-video"),
        "the player isn't over Settings"
    );
    client.ok("key", &["escape"]).unwrap();
    assert_eq!(page(&mut client), "home");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// The recordings folder's files, sorted.
fn recordings(home: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(home.join("recordings")).map_or_else(
        |_| Vec::new(),
        |d| {
            d.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        },
    );
    names.sort();
    names
}

/// Waits until the recordings folder holds `n` saved recordings (each a `.mkv` with its `.json` note).
fn saved_until(home: &Path, n: usize, limit: Duration) -> Vec<String> {
    let deadline = Instant::now() + limit;
    loop {
        let files = recordings(home);
        let has = |ext: &str| {
            files
                .iter()
                .filter(|f| Path::new(f).extension().is_some_and(|x| x == ext))
                .count()
        };
        let (mkv, notes) = (has("mkv"), has("json"));
        if mkv == n && notes == n {
            return files;
        }
        assert!(Instant::now() < deadline, "{n} recordings in {limit:?}: {files:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn recording_saves_a_file_and_its_note_and_ends_with_what_plays() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    // What a crash left, and the user's own file.
    let dir = home.path().join("recordings");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("old 2026-01-01 10.00.00.mkv.part"), b"half").unwrap();
    std::fs::write(dir.join("mine.txt"), b"mine").unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    // At start the unfinished recording goes; nothing else is touched.
    let deadline = Instant::now() + Duration::from_secs(10);
    while recordings(home.path()) != ["mine.txt"] {
        assert!(Instant::now() < deadline, "{:?}", recordings(home.path()));
        std::thread::sleep(Duration::from_millis(50));
    }

    // Nothing playing: refused, saying so.
    let refused = client.call("player.record", &["on"]).unwrap();
    assert_eq!(refused, Err("Nothing is playing.".to_owned()));

    // R records; the badge shows; a click on it stops; the file and its note are saved.
    open_clip(&mut client);
    client.ok("player.rate", &["0.25"]).unwrap();
    client.ok("player.play", &[]).unwrap();
    client.ok("hover", &["player"]).unwrap();
    client.ok("key", &["r"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(10), |p| p["recording"] == true);
    assert!(on_screen(&mut client, "player-rec"), "the REC badge");
    // Past a keyframe (one a second in this clip): recordings start at the first after the press.
    past_a_keyframe(&mut client, &p);
    client.ok("click", &["player-rec"]).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| {
        p["recording"] == false && p["finishing"] == 0
    });
    toast_until(&mut client, "Recording saved", Duration::from_secs(10));
    // Its button shows the file in the folder (not clicked here: it would open the file manager).
    assert!(
        on_screen(&mut client, "toast-action"),
        "the toast's Show in folder button"
    );
    let files = saved_until(home.path(), 1, Duration::from_secs(10));
    assert!(
        files
            .iter()
            .any(|f| Path::new(f).extension().is_some_and(|x| x == "jpg")),
        "the recording's picture: {files:?}"
    );
    let note_name = files
        .iter()
        .find(|f| Path::new(f).extension().is_some_and(|x| x == "json"))
        .unwrap();
    assert!(
        note_name.starts_with("testsrc-4s.mp4 "),
        "named by the title and the time: {files:?}"
    );
    let note: Value = serde_json::from_slice(&std::fs::read(dir.join(note_name)).unwrap()).unwrap();
    assert_eq!(note["version"], 1);
    assert_eq!(note["title"], "testsrc-4s.mp4");
    assert_eq!(note["source"], "file");
    assert!(note["duration"].as_f64().is_some_and(|d| d >= 0.0), "{note}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode & 0o077, 0, "the folder is the user's alone: {mode:o}");
    }

    // A recording ends with a new open.
    client.ok("player.seek", &["0"]).unwrap();
    client.ok("player.play", &[]).unwrap();
    client.ok("player.record", &["on"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(10), |p| p["recording"] == true);
    past_a_keyframe(&mut client, &p);
    open_clip(&mut client);
    player_until(&mut client, Duration::from_secs(10), |p| p["recording"] == false);
    saved_until(home.path(), 2, Duration::from_secs(10));

    // ... and at the end of the file.
    client.ok("player.rate", &["4"]).unwrap();
    client.ok("player.play", &[]).unwrap();
    client.ok("player.record", &["on"]).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| p["recording"] == true);
    player_until(&mut client, Duration::from_secs(20), |p| p["recording"] == false);
    saved_until(home.path(), 3, Duration::from_secs(10));
    assert!(recordings(home.path()).contains(&"mine.txt".to_owned()));
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Waits until playback has moved 1.2 s past `p` (the test clip has a keyframe a second).
fn past_a_keyframe(client: &mut Client, p: &Value) {
    let at = ms(p, "position_ms");
    player_until(client, Duration::from_secs(20), |p| ms(p, "position_ms") > at + 1200);
}

#[test]
fn a_recording_stopped_at_once_says_nothing_was_recorded() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    open_clip(&mut client);
    client.ok("player.seek", &["0.5"]).unwrap();
    // Paused: no keyframe after the press is ever reached.
    client.ok("player.record", &["on"]).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| p["recording"] == true);
    client.ok("player.record", &["off"]).unwrap();
    toast_until(&mut client, "Nothing could be recorded", Duration::from_secs(10));
    player_until(&mut client, Duration::from_secs(10), |p| p["finishing"] == 0);
    assert!(recordings(home.path()).is_empty(), "{:?}", recordings(home.path()));
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn a_recording_killed_mid_way_is_cleaned_up_at_the_next_start() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    open_clip(&mut client);
    client.ok("player.rate", &["0.25"]).unwrap();
    client.ok("player.play", &[]).unwrap();
    client.ok("player.record", &["on"]).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| p["recording"] == true);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !recordings(home.path())
        .iter()
        .any(|f| Path::new(f).extension().is_some_and(|x| x == "part"))
    {
        assert!(
            Instant::now() < deadline,
            "a .part while recording: {:?}",
            recordings(home.path())
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(client);
    app.kill();
    let left = recordings(home.path());
    assert!(
        left.iter()
            .all(|f| Path::new(f).extension().is_some_and(|x| x == "part")),
        "nothing looks finished: {left:?}"
    );

    let mut app = App::start(home.path());
    let client = Client::connect(home.path(), START).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !recordings(home.path()).is_empty() {
        assert!(
            Instant::now() < deadline,
            "the .part goes: {:?}",
            recordings(home.path())
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(client);
    app.kill();
}

#[test]
fn a_live_link_shows_live_falls_behind_while_paused_and_goes_back() {
    if !has_display() {
        return;
    }
    let server = MediaServer::start();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    // A .ts link plays as live (`PlayerControl.cpp:138-143`).
    client.ok("player.open", &[&server.url("testsrc-4s.ts")]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["live"].is_object()
    });
    assert_eq!(p["live"]["at_live"], true, "{p}");
    client.ok("player.pause", &[]).unwrap();
    client.ok("hover", &["player"]).unwrap();
    assert!(on_screen(&mut client, "player-live"), "LIVE in place of the seek bar");
    assert!(!on_screen(&mut client, "player-seekbar") && !on_screen(&mut client, "player-time"));
    assert!(!on_screen(&mut client, "player-speed-button"), "no speed on live");
    // At live, nothing is cached behind yet, and forward has nowhere to go.
    let at = ms(&player(&mut client), "position_ms");
    client.ok("key", &["right"]).unwrap();
    assert_eq!(ms(&player(&mut client), "position_ms"), at);
    // What played stays cached: with a second and more behind, the minute bar shows and ← goes back within it.
    client.ok("player.play", &[]).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| {
        ms(&p["live"], "back_ms") >= 1500
    });
    client.ok("player.pause", &[]).unwrap();
    client.ok("hover", &["player"]).unwrap();
    assert!(on_screen(&mut client, "player-live-bar"), "the minute bar");
    let before = player(&mut client);
    let (at, behind) = (ms(&before, "position_ms"), ms(&before["live"], "behind_ms"));
    client.ok("key", &["left"]).unwrap();
    // Back within what's cached (under 3 s here, so it may still count as live: `AT_LIVE`).
    let p = player_until(&mut client, Duration::from_secs(5), |p| {
        ms(p, "position_ms") + 1000 <= at
    });
    assert!(
        ms(&p["live"], "behind_ms") >= behind + 1000,
        "further from the edge: {p}"
    );
    // Paused, it falls behind; LIVE says how far, and a click goes back.
    let p = player_until(&mut client, Duration::from_secs(10), |p| p["live"]["at_live"] == false);
    assert!(ms(&p["live"], "behind_ms") >= 3000, "{p}");
    client.ok("hover", &["player"]).unwrap();
    client.ok("click", &["player-live"]).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| p["live"]["at_live"] == true);
    // A file isn't live.
    open_clip(&mut client);
    assert!(player(&mut client)["live"].is_null());
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Where `id`'s middle is, by hovering it.
fn middle_of(client: &mut Client, id: &str) -> (f64, f64) {
    let at = client.ok("hover", &[id]).unwrap();
    (at["x"].as_f64().unwrap(), at["y"].as_f64().unwrap())
}

#[test]
fn the_mini_player_plays_over_other_pages_and_a_hidden_player_still_plays() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    open_clip(&mut client);
    client.ok("player.rate", &["0.25"]).unwrap();
    client.ok("player.play", &[]).unwrap();
    assert_eq!(player(&mut client)["mode"], "full");

    // Another page while something plays: the mini player over it, still playing; the page still works.
    client.ok("hover", &["player"]).unwrap();
    client.ok("click", &["header-settings"]).unwrap();
    assert_eq!(page(&mut client), "settings");
    let p = player_until(&mut client, Duration::from_secs(5), |p| p["mode"] == "mini");
    assert!(on_screen(&mut client, "player-mini") && on_screen(&mut client, "settings-back"));
    let at = ms(&p, "position_ms");
    player_until(&mut client, Duration::from_secs(10), |p| {
        ms(p, "position_ms") > at + 300
    });

    // It can be dragged; a click (no drag) opens the full player.
    let before = middle_of(&mut client, "player-mini");
    client.ok("drag", &["player-mini", "-300", "-150"]).unwrap();
    let after = middle_of(&mut client, "player-mini");
    assert!(
        (before.0 - after.0 - 300.0).abs() < 2.0 && (before.1 - after.1 - 150.0).abs() < 2.0,
        "{before:?} → {after:?}"
    );
    assert_eq!(page(&mut client), "settings", "a drag isn't a click");
    client.ok("click", &["player-mini"]).unwrap();
    assert_eq!(page(&mut client), "home");
    player_until(&mut client, Duration::from_secs(5), |p| p["mode"] == "full");

    // The page's own Back works under the mini player; × on the mini player stops playback.
    client.ok("click", &["header-settings"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["mode"] == "mini");
    client.ok("hover", &["player-mini"]).unwrap();
    client.ok("click", &["player-mini-close"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| p["open"].is_null());
    assert_eq!(p["mode"], "hidden", "nothing plays: no mini player");
    assert!(!on_screen(&mut client, "player-mini"));
    client.ok("click", &["settings-back"]).unwrap();
    assert_eq!(page(&mut client), "home");

    // A new open from another page brings the full player.
    client.ok("click", &["header-settings"]).unwrap();
    open_clip(&mut client);
    assert_eq!(page(&mut client), "home");

    // Hidden by a feature, it still plays: polled, it reaches the end.
    client.ok("player.shown", &["off"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["mode"] == "hidden");
    client.ok("player.rate", &["4"]).unwrap();
    client.ok("player.play", &[]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(15), |p| {
        p["paused"] == true && ms(p, "position_ms") > 3000
    });
    assert_eq!(p["mode"], "hidden", "{p}");
    client.ok("player.shown", &["on"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["mode"] == "full");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Presses `key` until the window is (or isn't) full screen, waiting on the state between tries: macOS ignores a
/// full-screen change while the window still animates into or out of full screen, which the hooks can't see.
fn press_until_fullscreen(client: &mut Client, key: &str, fullscreen: bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        client.ok("key", &[key]).unwrap();
        let tried = Instant::now();
        loop {
            let p = player(client);
            if p["fullscreen"] == fullscreen {
                return p;
            }
            if tried.elapsed() > Duration::from_secs(1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(Instant::now() < deadline, "{key} never made full screen {fullscreen}");
    }
}

/// A local HTTPS server for the test media with a self-signed certificate (made by `openssl`), or `None` without
/// openssl. Runs until the test process ends.
fn https_media_server(dir: &Path) -> Option<u16> {
    use rustls::pki_types::pem::PemObject as _;
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    let made = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=127.0.0.1",
        ])
        // An extension makes it X.509 version 3 (LibreSSL writes version 1 otherwise, which rustls refuses).
        .args(["-addext", "subjectAltName=IP:127.0.0.1", "-keyout"])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    if !made.success() {
        return None;
    }
    let certs = rustls::pki_types::CertificateDer::pem_file_iter(&cert)
        .ok()?
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let key = rustls::pki_types::PrivateKeyDer::from_pem_file(&key).ok()?;
    #[allow(deprecated, reason = "a local test server")]
    let provider = rustls::crypto::ring::default_provider();
    let config = std::sync::Arc::new(
        rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(provider))
            .with_safe_default_protocol_versions()
            .ok()?
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .ok()?,
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    std::thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            let config = std::sync::Arc::clone(&config);
            std::thread::spawn(move || {
                let Ok(connection) = rustls::ServerConnection::new(config) else {
                    return;
                };
                serve_on(rustls::StreamOwned::new(connection, socket));
            });
        }
    });
    Some(port)
}

/// Answers requests on one link (over TLS): the test media by name, with `Range`.
fn serve_on(mut link: impl std::io::Read + std::io::Write) {
    loop {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            // A handshake the player refused (the certificate) ends here.
            if link.read(&mut byte).unwrap_or(0) == 0 {
                return;
            }
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let name = head
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .trim_start_matches('/')
            .to_owned();
        let from = head
            .lines()
            .find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(str::to_owned))
            .and_then(|r| r.split('-').next().and_then(|n| n.trim().parse::<usize>().ok()));
        let body = (!name.contains('/') && !name.contains(".."))
            .then(|| std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(&name)).ok())
            .flatten();
        let written = match body {
            None => link.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"),
            Some(body) => {
                let start = from.unwrap_or(0).min(body.len());
                let head = format!(
                    "HTTP/1.1 {}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\n\r\n",
                    if from.is_some() {
                        "206 Partial Content"
                    } else {
                        "200 OK"
                    },
                    body.len().saturating_sub(1),
                    body.len(),
                    body.len() - start
                );
                link.write_all(head.as_bytes())
                    .and_then(|()| link.write_all(&body[start..]))
            }
        };
        if written.and_then(|()| link.flush()).is_err() {
            return;
        }
    }
}

#[test]
fn a_certificate_that_doesnt_check_out_says_so_and_opens_anyway_when_asked() {
    if !has_display() {
        return;
    }
    let certs = tempfile::tempdir().unwrap();
    let Some(port) = https_media_server(certs.path()) else {
        eprintln!("SKIPPED: no openssl for the test certificate");
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    let url = format!("https://127.0.0.1:{port}/testsrc-4s.ts");
    client.ok("player.open", &[&url]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(30), |p| p["dialog"] == "error");
    let error = p["error"].as_str().unwrap_or_default();
    assert!(error.contains("certificate didn't check out"), "{p}");
    assert!(p["error_next"].as_str().is_some_and(|n| n.contains("trust")), "{p}");
    assert!(on_screen(&mut client, "error-anyway"), "Open anyway is offered");
    client.ok("click", &["error-anyway"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(30), |p| {
        p["opening"] == false && p["error"].is_null() && p["dialog"].is_null() && p["video_size"].is_string()
    });
    assert_eq!(p["video_size"], "320x180");
    // The next open of it is checked again: never remembered.
    client.ok("player.open", &[&url]).unwrap();
    player_until(&mut client, Duration::from_secs(30), |p| p["dialog"] == "error");
    // A failure that isn't a certificate one offers no Open anyway.
    let server = MediaServer::start();
    client.ok("player.open", &[&server.url("missing.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(30), |p| {
        p["dialog"] == "error" && !p["error"].as_str().unwrap_or_default().contains("certificate")
    });
    assert!(!on_screen(&mut client, "error-anyway"));
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn the_playback_tab_saves_the_live_cushion_and_keeps_it() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("click", &["header-settings"]).unwrap();
    assert_eq!(page(&mut client), "settings");
    // Profile comes first in builds with rooms, as in the Qt app; Playback next. Its switches show.
    if cfg!(feature = "watch-party") {
        client.ok("click", &["settings-tab-1"]).unwrap();
    }
    assert!(on_screen(&mut client, "settings-live-cushion") && on_screen(&mut client, "settings-hardware-decoding"));
    client.ok("click", &["settings-live-cushion"]).unwrap();
    let settings = home.path().join("settings.toml");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&settings).is_ok_and(|s| s.contains("live_cushion = true")) {
        assert!(
            Instant::now() < deadline,
            "saved: {:?}",
            std::fs::read_to_string(&settings)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    // Kept after a restart: the file says so, and the switch is on (a second click turns it off).
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("click", &["header-settings"]).unwrap();
    if cfg!(feature = "watch-party") {
        client.ok("click", &["settings-tab-1"]).unwrap();
    }
    client.ok("click", &["settings-live-cushion"]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&settings).is_ok_and(|s| s.contains("live_cushion = false")) {
        assert!(
            Instant::now() < deadline,
            "turned off: {:?}",
            std::fs::read_to_string(&settings)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn the_menu_bar_drives_the_player_and_shows_its_state() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    // Nothing open: only opening acts; Close is greyed.
    assert!(
        client.call("menu", &["File/Close"]).unwrap().is_err(),
        "greyed with nothing open"
    );
    menu_when_ready(&mut client, "File/Open Link…", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"] == "open");
    client.ok("key", &["escape"]).unwrap();
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["audio_tracks"].as_array().is_some_and(|a| a.len() == 2)
    });
    menu_when_ready(&mut client, "Playback/Play", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["paused"] == false);
    menu_when_ready(&mut client, "Playback/Pause", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["paused"] == true);
    menu_when_ready(&mut client, "Playback/Playback Speed/1.5×", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["speed"] == 1.5);
    menu_when_ready(&mut client, "Playback/Playback Speed/Faster", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["speed"] == 2.0);
    menu_when_ready(&mut client, "Audio/Mute", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["muted"] == true);
    menu_when_ready(&mut client, "Audio/Audio Track/fr · High tone", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["audio"].as_str().is_some_and(|a| a.contains("High tone"))
    });
    menu_when_ready(&mut client, "Video/Aspect Ratio/4:3", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["aspect"] == "1.33:1");
    menu_when_ready(
        &mut client,
        "Subtitles/Subtitle Track/eng · Embedded",
        Duration::from_secs(5),
    );
    player_until(&mut client, Duration::from_secs(5), |p| p["subtitle"].is_string());
    menu_when_ready(&mut client, "File/Close", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["open"].is_null());
    // The app's own: Settings and About.
    menu_when_ready(&mut client, "Help/About Cinevale", Duration::from_secs(5));
    assert_eq!(page(&mut client), "settings");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn a_folder_plays_as_a_playlist_and_moves_on_by_itself() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    // A person's order ("2" before "10"); what isn't a video is left out.
    std::fs::copy(media("testsrc-4s.mp4"), folder.path().join("Part 10.mp4")).unwrap();
    std::fs::copy(media("tracks-4s.mkv"), folder.path().join("Part 2.mkv")).unwrap();
    std::fs::write(folder.path().join("notes.txt"), "not a video").unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client
        .ok("player.folder", &[&folder.path().display().to_string()])
        .unwrap();
    let p = player_until(&mut client, Duration::from_secs(20), |p| {
        p["playlist"]["current"] == 0 && p["opening"] == false && p["title"] == "Part 2.mkv"
    });
    assert_eq!(p["playlist"]["items"], serde_json::json!(["Part 2.mkv", "Part 10.mp4"]));
    menu_when_ready(&mut client, "Playback/Next", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["playlist"]["current"] == 1 && p["title"] == "Part 10.mp4"
    });
    // At its end, Repeat All goes round to the first.
    menu_when_ready(&mut client, "Playback/Repeat All", Duration::from_secs(5));
    menu_when_ready(&mut client, "Playback/Playback Speed/2×", Duration::from_secs(5));
    menu_when_ready(&mut client, "Playback/Play", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["playlist"]["current"] == 0 && p["playlist"]["repeat"] == "all"
    });
    // The playlist shows from View, in a window of its own (not over the picture), and hides from View again.
    menu_when_ready(&mut client, "View/Show Playlist", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["playlist"]["shown"] == true);
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "player-playlist-1")
    });
    let window = client.ok("bounds", &["player-playlist-window"]).unwrap();
    assert_eq!(
        window["main_window"], false,
        "the playlist is over the picture: {window}"
    );
    // A click in it plays that item.
    client.ok("click", &["player-playlist-1"]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| p["playlist"]["current"] == 1);
    menu_when_ready(&mut client, "View/Show Playlist", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["playlist"]["shown"] == false);
    state_until(&mut client, Duration::from_secs(5), |s| {
        !s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "player-playlist-window")
    });
    // Opened again, Esc in its window closes it.
    menu_when_ready(&mut client, "View/Show Playlist", Duration::from_secs(5));
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "player-playlist-window")
    });
    client.ok("key", &["escape", "player-playlist-window"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["playlist"]["shown"] == false);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Previous Frame (Shift+E and Playback ▸ Previous Frame): paused, one frame back each time, on the frames ffprobe
/// lists for the clip (25 fps: `ffprobe -show_entries frame=pts_time testsrc-4s.mp4` gives …, 1.920, 1.960, 2.000);
/// at the first frame it says so.
#[test]
fn previous_frame_steps_back_one_frame_paused_and_says_so_at_the_start() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    client.ok("player.pause", &[]).unwrap();
    client.ok("player.seek", &["2"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 2_000);
    client.ok("hover", &["player"]).unwrap();
    client.ok("key", &["shift-e"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        ms(p, "position_ms") == 1_960 && p["paused"] == true
    });
    menu_when_ready(&mut client, "Playback/Previous Frame", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| {
        ms(p, "position_ms") == 1_920 && p["paused"] == true
    });
    // At the first frame: nothing earlier, and the toast says so.
    client.ok("player.seek", &["0"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 0);
    client.ok("key", &["shift-e"]).unwrap();
    toast_until(&mut client, "This is the first frame.", Duration::from_secs(5));
    assert_eq!(ms(&player(&mut client), "position_ms"), 0);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// In a room Previous Frame is refused as Next Frame is: it would put this viewer out of step.
#[cfg(feature = "demo")]
#[test]
fn previous_frame_is_refused_in_a_room() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start_in_demo_room(home.path(), "control");
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    client.ok("player.seek", &["2"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 2_000);
    client.ok("hover", &["player"]).unwrap();
    client.ok("key", &["shift-e"]).unwrap();
    toast_until(&mut client, "out of step", Duration::from_secs(5));
    assert_eq!(ms(&player(&mut client), "position_ms"), 2_000);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn chapters_jump_to_time_a_b_loop_and_next_frame_from_the_playback_menu() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("chapters-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["chapters"] == serde_json::json!([0, 2000])
    });
    client.ok("player.pause", &[]).unwrap();
    // Chapters: Next goes to the second's start; Chapter ▸ First back to 0.
    menu_when_ready(&mut client, "Playback/Next Chapter", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 2000);
    menu_when_ready(&mut client, "Playback/Chapter/First", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 0);
    // Jump to Time: the dialog, a time it can't read, then one it can.
    menu_when_ready(&mut client, "Playback/Jump to Time…", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"] == "jump");
    client.ok("type", &["soon"]).unwrap();
    client.ok("key", &["enter"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog_error"].is_string());
    client.ok("key", &["cmd-a"]).unwrap();
    client.ok("type", &["0:03"]).unwrap();
    client.ok("key", &["enter"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["dialog"].is_null() && ms(p, "position_ms") == 3000
    });
    // Next Frame (E): paused, one frame on (25 fps: 40 ms).
    client.ok("key", &["e"]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") > 3000);
    assert!(ms(&p, "position_ms") <= 3080 && p["paused"] == true, "{p}");
    // A→B: A at 1 s, B at 2 s; playing past B goes back to A.
    client.ok("player.seek", &["1"]).unwrap();
    menu_when_ready(&mut client, "Playback/A→B Loop: Set A", Duration::from_secs(5));
    client.ok("player.seek", &["2"]).unwrap();
    menu_when_ready(&mut client, "Playback/A→B Loop: Set B", Duration::from_secs(5));
    assert_eq!(player(&mut client)["ab"], serde_json::json!([1000, 2000]));
    client.ok("player.seek", &["1.5"]).unwrap();
    client.ok("player.play", &[]).unwrap();
    // Reaching B, it goes back: under 1.9 s again after having been past 1.5 s.
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") >= 1700);
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") < 1500);
    menu_when_ready(&mut client, "Playback/A→B Loop: Clear", Duration::from_secs(5));
    assert_eq!(player(&mut client)["ab"], serde_json::json!([null, null]));
    // Bookmarks: added where playback is (to the second), listed in time order, one to go to, then cleared.
    client.ok("player.pause", &[]).unwrap();
    client.ok("player.seek", &["3"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 3000);
    menu_when_ready(&mut client, "Playback/Bookmarks/Add Bookmark", Duration::from_secs(5));
    toast_until(&mut client, "Bookmark 1 at 0:03", Duration::from_secs(5));
    client.ok("player.seek", &["1"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 1000);
    menu_when_ready(&mut client, "Playback/Bookmarks/Add Bookmark", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["bookmarks"] == serde_json::json!([1000, 3000])
    });
    menu_when_ready(&mut client, "Playback/Bookmarks/Add Bookmark", Duration::from_secs(5));
    toast_until(&mut client, "There's a bookmark here already.", Duration::from_secs(5));
    menu_when_ready(
        &mut client,
        "Playback/Bookmarks/Bookmark 2  0:03",
        Duration::from_secs(5),
    );
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 3000);
    menu_when_ready(
        &mut client,
        "Playback/Bookmarks/Clear Bookmarks",
        Duration::from_secs(5),
    );
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["bookmarks"] == serde_json::json!([])
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn a_snapshot_is_saved_as_a_picture_and_the_window_takes_the_videos_size() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    // Nothing showing: no picture to save, so Snapshot is greyed.
    assert!(client.call("menu", &["Video/Snapshot"]).unwrap().is_err());
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| p["video_size"] == "320x180");
    client.ok("player.pause", &[]).unwrap();
    menu_when_ready(&mut client, "Video/Snapshot", Duration::from_secs(5));
    toast_until(&mut client, "Snapshot saved.", Duration::from_secs(10));
    let shots: Vec<_> = std::fs::read_dir(home.path().join("snapshots"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(shots.len(), 1, "{shots:?}");
    let png = std::fs::read(&shots[0]).unwrap();
    assert!(png.starts_with(b"\x89PNG"), "a PNG");
    assert!(shots[0].to_string_lossy().ends_with(".png"));
    // Double Size: the window is the video's pixels twice over (in points: divided by the screen's scale).
    menu_when_ready(&mut client, "Video/Double Size", Duration::from_secs(5));
    let state = state_until(&mut client, Duration::from_secs(5), |s| {
        let (w, h) = (
            s["window"]["width"].as_f64().unwrap(),
            s["window"]["height"].as_f64().unwrap(),
        );
        (w / h - 16.0 / 9.0).abs() < 0.02 && w < 700.0
    });
    let width = state["window"]["width"].as_f64().unwrap();
    assert!([640.0, 320.0, 213.0].iter().any(|w| (width - w).abs() < 2.0), "{width}");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn the_menu_bar_in_the_window_opens_menus_and_runs_their_items() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start_with_menu_bar(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    assert!(on_screen(&mut client, "menu-bar-Playback"), "the bar shows");
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    // A click opens Playback; its submenu opens beside its row on hover; an item runs and closes the menu.
    client.ok("click", &["menu-bar-Playback"]).unwrap();
    assert!(on_screen(&mut client, "menu-Playback"));
    client.ok("hover", &["menu-Playback/Playback Speed"]).unwrap();
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "menu-Playback/Playback Speed/1.5×")
    });
    client.ok("click", &["menu-Playback/Playback Speed/1.5×"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["speed"] == 1.5);
    assert!(!on_screen(&mut client, "menu-Playback"), "closed after running");
    // Moving along the bar with one open opens the next; Esc closes.
    client.ok("click", &["menu-bar-Playback"]).unwrap();
    client.ok("hover", &["menu-bar-Audio"]).unwrap();
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["elements"].as_array().unwrap().iter().any(|e| e == "menu-Audio")
    });
    client.ok("key", &["escape"]).unwrap();
    state_until(&mut client, Duration::from_secs(5), |s| {
        !s["elements"].as_array().unwrap().iter().any(|e| e == "menu-Audio")
    });
    // The player has the keyboard again: space plays.
    client.ok("key", &["space"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["paused"] == false);
    // By keyboard: F10 opens the first menu; → along the bar to Playback; ↓ to Playback Speed; → into it; ↓ to 2×;
    // Enter runs it and closes the bar.
    let bar = |client: &mut Client| client.ok("state", &[]).unwrap()["menu_bar"].clone();
    let press_until = |client: &mut Client, key: &str, field: &str, want: &str| {
        for _ in 0..30 {
            if bar(client)[field] == want {
                return;
            }
            client.ok("key", &[key]).unwrap();
        }
        panic!("{key} never reached {field} {want}: {}", bar(client));
    };
    client.ok("key", &["f10"]).unwrap();
    assert!(
        bar(&mut client)["open"].is_string(),
        "F10 opens a menu: {}",
        bar(&mut client)
    );
    press_until(&mut client, "right", "open", "Playback");
    press_until(&mut client, "down", "lit", "Playback Speed");
    client.ok("key", &["right"]).unwrap();
    assert!(bar(&mut client)["sub_lit"].is_string(), "→ goes into the submenu");
    press_until(&mut client, "down", "sub_lit", "2×");
    client.ok("key", &["enter"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["speed"] == 2.0);
    assert!(bar(&mut client)["open"].is_null(), "closed after running");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn choosing_an_audio_device_reopens_where_it_was_and_is_kept() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["audio_devices"].as_array().is_some_and(|d| !d.is_empty())
    });
    let name = p["audio_devices"][0].as_str().unwrap().to_owned();
    menu_when_ready(&mut client, "Audio/Mute", Duration::from_secs(5));
    client.ok("player.pause", &[]).unwrap();
    client.ok("player.seek", &["2"]).unwrap();
    // The delays are this open's: the same video opening again on the new device keeps them.
    menu_when_ready(&mut client, "Audio/Audio Delay/Later", Duration::from_secs(5));
    menu_when_ready(&mut client, "Audio/Audio Delay/Later", Duration::from_secs(5));
    toast_until(&mut client, "Sound 100 ms later", Duration::from_secs(5));
    menu_when_ready(
        &mut client,
        "Subtitles/Subtitle Delay/Later (H)",
        Duration::from_secs(5),
    );
    let before = player_until(&mut client, Duration::from_secs(5), |p| {
        ms(p, "position_ms") == 2000 && p["audio_delay_ms"] == 100 && p["subtitle_delay_ms"] == 50
    });
    menu_when_ready(
        &mut client,
        &format!("Audio/Audio Device/{name}"),
        Duration::from_secs(5),
    );
    // Opened again, at the same place, still paused and muted.
    let after = player_until(&mut client, Duration::from_secs(20), |p| {
        p["open"] != before["open"] && p["opening"] == false && p["audio_device"].is_string()
    });
    assert!(ms(&after, "position_ms").abs_diff(2000) <= 100, "{after}");
    assert_eq!(
        (after["audio_delay_ms"].clone(), after["subtitle_delay_ms"].clone()),
        (100.into(), 50.into()),
        "{after}"
    );
    assert_eq!(
        (after["paused"].clone(), after["muted"].clone()),
        (true.into(), true.into())
    );
    let saved = std::fs::read_to_string(home.path().join("settings.toml")).unwrap();
    assert!(saved.contains("audio_device"), "{saved}");
    // System Default: the key goes.
    menu_when_ready(&mut client, "Audio/Audio Device/System Default", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["audio_device"].is_null() && p["opening"] == false
    });
    let saved = state_until(&mut client, Duration::from_secs(5), |_| {
        !std::fs::read_to_string(home.path().join("settings.toml"))
            .unwrap()
            .contains("audio_device")
    });
    drop(saved);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Regression (reported): at 4x, choosing another audio device opened the video again at 1x while the player still
/// said 4x, with the sound out of step. The speed must reach the reopened player, not only the app's state.
#[test]
fn the_speed_survives_a_new_audio_device() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["audio_devices"].as_array().is_some_and(|d| !d.is_empty())
    });
    let name = p["audio_devices"][0].as_str().unwrap().to_owned();
    client.ok("player.pause", &[]).unwrap();
    menu_when_ready(&mut client, "Playback/Playback Speed/4×", Duration::from_secs(5));
    let before = player_until(&mut client, Duration::from_secs(5), |p| p["speed"] == 4.0);
    menu_when_ready(
        &mut client,
        &format!("Audio/Audio Device/{name}"),
        Duration::from_secs(5),
    );
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["open"] != before["open"] && p["opening"] == false && p["audio_device"].is_string()
    });
    client.ok("player.play", &[]).unwrap();
    let started = Instant::now();
    let p = player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") >= 2000);
    let wall = started.elapsed();
    // 2 s of video at 4x is half a second; at 1x (the bug) two.
    assert!(
        wall < Duration::from_millis(1200),
        "2 s played in {wall:?}: not at 4x ({p})"
    );
    assert_eq!(p["speed"], 4.0);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn media_information_and_keyboard_shortcuts_show_and_close() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    assert!(
        client.call("menu", &["Window/Media Information…"]).unwrap().is_err(),
        "nothing open"
    );
    menu_when_ready(&mut client, "Help/Keyboard Shortcuts", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"] == "shortcuts");
    client.ok("key", &["escape"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"] != "shortcuts");
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    menu_when_ready(&mut client, "Window/Media Information…", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"] == "media-info");
    assert!(on_screen(&mut client, "player-info-close"));
    client.ok("click", &["player-info-close"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["dialog"].is_null());
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn g_and_h_move_the_subtitles_and_a_new_open_puts_them_back() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    client.ok("hover", &["player"]).unwrap();
    for _ in 0..3 {
        client.ok("key", &["h"]).unwrap();
    }
    player_until(&mut client, Duration::from_secs(5), |p| p["subtitle_delay_ms"] == 150);
    toast_until(&mut client, "Subtitles 150 ms later", Duration::from_secs(5));
    client.ok("key", &["g"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["subtitle_delay_ms"] == 100);
    menu_when_ready(&mut client, "Subtitles/Subtitle Delay/Reset", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["subtitle_delay_ms"] == 0);
    client.ok("key", &["h"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["subtitle_delay_ms"] == 50);
    menu_when_ready(&mut client, "Audio/Audio Delay/Earlier", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["audio_delay_ms"] == -50);
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false
            && p["title"] == "testsrc-4s.mp4"
            && p["subtitle_delay_ms"] == 0
            && p["audio_delay_ms"] == 0
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

// The card comes from the demo feature (`media-library` will give it).
#[cfg(feature = "demo")]
#[test]
fn the_pause_screen_shows_after_its_delay_untouched_and_a_touch_takes_it_away() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    // The shortest delay, so the test waits 5 s, not 7.
    std::fs::write(home.path().join("settings.toml"), "[player]\npause_screen_delay = 5\n").unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    client.ok("player.pause", &[]).unwrap();
    let paused = Instant::now();
    player_until(&mut client, Duration::from_secs(10), |p| p["pause_screen"] == true);
    assert!(
        paused.elapsed() >= Duration::from_millis(4500),
        "not before its delay: {:?}",
        paused.elapsed()
    );
    assert!(on_screen(&mut client, "player-pause-screen"));
    // A touch takes it away; playing keeps it away.
    client.ok("hover", &["player"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["pause_screen"] == false);
    client.ok("player.play", &[]).unwrap();
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[cfg(feature = "demo")]
#[test]
fn in_a_room_the_users_playback_goes_to_the_room_or_is_refused() {
    if !has_display() {
        return;
    }
    // Controlling: Space, the seek bar's skips and the speed go to the room, which applies them back.
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start_in_demo_room(home.path(), "control");
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    client.ok("hover", &["player"]).unwrap();
    client.ok("key", &["space"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["paused"] == false);
    client.ok("key", &["space"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["paused"] == true);
    menu_when_ready(&mut client, "Playback/Playback Speed/1.5×", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["speed"] == 1.5);
    let calls = client.ok("state", &[]).unwrap()["features"]["demo"]["room_calls"].clone();
    assert_eq!(calls, serde_json::json!(["play", "pause", "rate 1.5"]));
    // Next Frame would put this viewer out of step: refused, saying so.
    client.ok("key", &["e"]).unwrap();
    toast_until(&mut client, "out of step", Duration::from_secs(5));
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    // Watching: play and pause still go to the room (it lets this viewer pause alone); a seek is refused with the
    // room's notice and never reaches it.
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start_in_demo_room(home.path(), "watch");
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    client.ok("hover", &["player"]).unwrap();
    client.ok("key", &["right"]).unwrap();
    toast_until(
        &mut client,
        "Only the host controls playback here.",
        Duration::from_secs(5),
    );
    client.ok("key", &["space"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["paused"] == false);
    let calls = client.ok("state", &[]).unwrap()["features"]["demo"]["room_calls"].clone();
    assert_eq!(calls, serde_json::json!(["play"]));
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn an_equalizer_preset_applies_is_kept_and_off_removes_it() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let settings = home.path().join("settings.toml");
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    menu_when_ready(&mut client, "Audio/Equalizer/Rock", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["equalizer"] == "Rock");
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(&settings).is_ok_and(|s| s.contains("equalizer = \"Rock\""))
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    // The next start has it, and Off takes it out of the file.
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| p["equalizer"] == "Rock");
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    menu_when_ready(&mut client, "Audio/Equalizer/Off", Duration::from_secs(5));
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(&settings).is_ok_and(|s| !s.contains("equalizer"))
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn the_equalizer_panel_steps_drags_is_kept_and_esc_closes_it() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let settings = home.path().join("settings.toml");
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    menu_when_ready(&mut client, "Audio/Equalizer/Equalizer…", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["tuners"] == serde_json::json!(["equalizer"])
    });
    // Drawn at the next frame.
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "player-equalizer")
    });
    // Off shows Flat: preamp 12 dB, bands 0. Two steps up on 60 Hz make it Custom.
    assert_eq!(player(&mut client)["equalizer_values"][0], 12.0);
    client.ok("click", &["player-tuner-60-up"]).unwrap();
    client.ok("click", &["player-tuner-60-up"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["equalizer"] == "Custom" && p["equalizer_values"][1] == 1.0
    });
    // Dragged far right, 16 kHz goes to the top; the drag's end saves.
    client.ok("drag", &["player-tuner-16k", "600", "0"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["equalizer_values"][10] == 20.0
    });
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(&settings).is_ok_and(|s| {
            s.contains("equalizer = \"Custom\"")
                && s.contains("equalizer_custom = [12.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 20.0]")
        })
    });
    client.ok("key", &["escape", "player-equalizer"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["tuners"] == serde_json::json!([])
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    // The next start has the same values.
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    menu_when_ready(&mut client, "Audio/Equalizer/Equalizer…", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["equalizer"] == "Custom" && p["equalizer_values"][10] == 20.0 && p["equalizer_values"][1] == 1.0
    });
    // Reset (with a video open: the empty player's Open dialog is over the panel): Flat, still Custom.
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    client.ok("click", &["player-equalizer-reset"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["equalizer_values"][10] == 0.0
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Whether the player's picture adjustment is `want` (its values are `f32`s: to a thousandth).
fn adjust_is(p: &Value, want: [f64; 6]) -> bool {
    p["adjust"].as_array().is_some_and(|got| {
        got.len() == 6
            && got
                .iter()
                .zip(want)
                .all(|(g, w)| g.as_f64().is_some_and(|g| (g - w).abs() < 1e-3))
    })
}

#[test]
fn adjust_image_changes_the_picture_for_the_session_and_reset_puts_it_back() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    menu_when_ready(&mut client, "Video/Adjust Image…", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["tuners"] == serde_json::json!(["picture"])
    });
    // In a window of its own, not over the picture.
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "player-tuner-saturation")
    });
    let panel = client.ok("bounds", &["player-picture"]).unwrap();
    assert_eq!(panel["main_window"], false, "the panel is over the picture: {panel}");
    // The Equalizer opens beside it, in another window: both at once.
    menu_when_ready(&mut client, "Audio/Equalizer/Equalizer…", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["tuners"] == serde_json::json!(["equalizer", "picture"])
    });
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "player-equalizer")
    });
    let equalizer = client.ok("bounds", &["player-equalizer"]).unwrap();
    assert_eq!(equalizer["main_window"], false, "{equalizer}");
    client.ok("click", &["player-equalizer-close"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["tuners"] == serde_json::json!(["picture"])
    });
    client.ok("drag", &["player-tuner-saturation", "-600", "0"]).unwrap();
    client.ok("click", &["player-tuner-brightness-up"]).unwrap();
    client.ok("click", &["player-tuner-sharpen-up"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        adjust_is(p, [1.05, 1.0, 0.0, 0.0, 1.0, 0.05])
    });
    // VLC's Transform, from the Video menu: the picture turned a quarter.
    menu_when_ready(
        &mut client,
        "Video/Transform/Rotate 90° Clockwise",
        Duration::from_secs(5),
    );
    player_until(&mut client, Duration::from_secs(5), |p| p["transform"] == "Rotate90");
    // A new open keeps it (VLC's adjustments last the session).
    client.ok("player.file", &[&media("chapters-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["title"] == "chapters-4s.mkv" && p["adjust"][2] == 0.0
    });
    client.ok("click", &["player-picture-reset"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        adjust_is(p, [1.0, 1.0, 1.0, 0.0, 1.0, 0.0])
    });
    // The panel's Reset leaves the menu's turn; Off in the menu takes it away.
    assert_eq!(player(&mut client)["transform"], "Rotate90");
    menu_when_ready(&mut client, "Video/Transform/Off", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["transform"] == "None");
    client.ok("click", &["player-picture-close"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["tuners"] == serde_json::json!([])
    });
    state_until(&mut client, Duration::from_secs(5), |s| {
        !s["elements"].as_array().unwrap().iter().any(|e| e == "player-picture")
    });
    // Opened again, Esc in its own window closes it too.
    menu_when_ready(&mut client, "Video/Adjust Image…", Duration::from_secs(5));
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["elements"].as_array().unwrap().iter().any(|e| e == "player-picture")
    });
    client.ok("key", &["escape", "player-picture"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["tuners"] == serde_json::json!([])
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Playback ▸ Program: a recording of two channels plays the second chosen, its picture and its sound.
#[test]
fn a_program_of_a_recording_is_chosen_from_the_menu() {
    if !has_display() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ts = dir.path().join("two.ts");
    let built = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=320x240:r=25:d=6",
        ])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=160x120:r=25:d=6",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=6",
        ])
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=f=880:d=6",
            "-map",
            "0:v",
            "-map",
            "1:v",
            "-map",
            "2:a",
            "-map",
            "3:a",
        ])
        .args(["-c:v", "libx264", "-c:a", "aac", "-program", "title=One:st=0:st=2"])
        .args(["-program", "title=Two:st=1:st=3", "-f", "mpegts"])
        .arg(&ts)
        .status()
        .is_ok_and(|s| s.success());
    if !built {
        eprintln!("SKIPPED: ffmpeg can't make the recording");
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[ts.to_str().unwrap()]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| p["video_size"] == "320x240");
    menu_when_ready(&mut client, "Playback/Program/Program 2", Duration::from_secs(10));
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["video_size"] == "160x120" && p["audio_tracks"].as_array().is_some_and(|a| a.len() == 1)
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Window ▸ Messages (VLC's Tools ▸ Messages): a window of the app's recent log lines; Copy copies them; Esc closes it.
#[test]
fn the_messages_window_shows_the_log_and_copies_it() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    let has = |s: &Value, id: &str| s["elements"].as_array().unwrap().iter().any(|e| e == id);
    menu_when_ready(&mut client, "Window/Messages…", Duration::from_secs(5));
    state_until(&mut client, Duration::from_secs(5), |s| has(s, "player-messages"));
    client.ok("click", &["player-messages-copy"]).unwrap();
    toast_until(&mut client, "Copied", Duration::from_secs(5));
    client.ok("key", &["escape", "player-messages"]).unwrap();
    state_until(&mut client, Duration::from_secs(5), |s| !has(s, "player-messages"));
    // Closed, it opens again.
    menu_when_ready(&mut client, "Window/Messages…", Duration::from_secs(5));
    state_until(&mut client, Duration::from_secs(5), |s| has(s, "player-messages"));
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn a_video_track_is_chosen_where_playback_was_and_a_new_open_plays_the_best() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("two-video-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["video_tracks"] == serde_json::json!([0, 1]) && p["video_size"] == "320x180"
    });
    client.ok("player.pause", &[]).unwrap();
    client.ok("player.seek", &["2"]).unwrap();
    let before = player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 2000);
    menu_when_ready(
        &mut client,
        "Video/Video Track/Track 2 · 160 × 90 · h264",
        Duration::from_secs(5),
    );
    let after = player_until(&mut client, Duration::from_secs(20), |p| {
        p["open"] != before["open"] && p["opening"] == false && p["video_size"] == "160x90" && p["video_track"] == 1
    });
    assert!(ms(&after, "position_ms").abs_diff(2000) <= 100, "{after}");
    assert_eq!(after["paused"], true);
    // Another video opens on its best stream.
    client.ok("player.file", &[&media("two-video-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["video_track"] == 0 && p["video_size"] == "320x180"
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn deinterlace_is_kept_and_reaches_the_decoder() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    // Automatic by default: a progressive video keeps hardware decoding; an interlaced one is deinterlaced in
    // software.
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["deinterlace"] == "auto" && p["decode_path"].is_string()
    });
    assert_eq!(player(&mut client)["decode_software"], false);
    client.ok("player.file", &[&media("interlaced-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["title"] == "interlaced-4s.mkv" && p["decode_software"] == true
    });
    // On: every frame, so the progressive video decodes in software too; reopened where it was, and kept.
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    let before = player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["title"] == "testsrc-4s.mp4" && p["decode_software"] == false
    });
    menu_when_ready(&mut client, "Video/Deinterlace/On", Duration::from_secs(5));
    let p = player_until(&mut client, Duration::from_secs(20), |p| {
        p["open"] != before["open"] && p["opening"] == false && p["decode_software"] == true
    });
    // Media Information says why (lumina's reason, `media_decoder.rs` "deinterlacing decodes in software").
    assert_eq!(p["decode_path"], "software: deinterlacing", "{p}");
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(home.path().join("settings.toml")).is_ok_and(|s| s.contains("deinterlace = \"on\""))
    });
    menu_when_ready(&mut client, "Video/Deinterlace/Off", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["deinterlace"] == "off" && p["opening"] == false && p["decode_software"] == false
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// macOS only for now: the platform that can keep a window on top.
#[cfg(target_os = "macos")]
#[test]
fn float_on_top_keeps_the_window_above_others_and_is_kept() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    assert_eq!(client.ok("state", &[]).unwrap()["window"]["on_top"], false);
    menu_when_ready(&mut client, "Video/Float on Top", Duration::from_secs(5));
    // Read back from the window itself (its level), not from the app's own flag.
    state_until(&mut client, Duration::from_secs(5), |s| s["window"]["on_top"] == true);
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(home.path().join("settings.toml")).is_ok_and(|s| s.contains("float_on_top = true"))
    });
    menu_when_ready(&mut client, "Video/Float on Top", Duration::from_secs(5));
    state_until(&mut client, Duration::from_secs(5), |s| s["window"]["on_top"] == false);
    menu_when_ready(&mut client, "Video/Float on Top", Duration::from_secs(5));
    state_until(&mut client, Duration::from_secs(5), |s| s["window"]["on_top"] == true);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    // The next start floats from the first draw.
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    state_until(&mut client, Duration::from_secs(5), |s| s["window"]["on_top"] == true);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[cfg(feature = "demo")]
#[test]
fn in_free_play_the_bar_says_so_and_sync_to_host_asks_the_room() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start_in_demo_room(home.path(), "free");
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    client.ok("hover", &["player"]).unwrap();
    assert!(on_screen(&mut client, "player-room-notice"), "the room's status line");
    client.ok("click", &["player-sync-host"]).unwrap();
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["features"]["demo"]["room_calls"] == serde_json::json!(["sync"])
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Scrubbing: while the seek bar is dragged the picture follows (keyframe seeks); before, nothing moved until the
/// release.
#[test]
fn dragging_the_seek_bar_moves_the_picture_before_the_release() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("chapters-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64() && p["duration_ms"].as_u64().is_some_and(|d| d > 3_000)
    });
    client.ok("player.pause", &[]).unwrap();
    client.ok("player.seek", &["0"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["position_ms"].as_u64().is_some_and(|ms| ms < 500)
    });
    let bar = client.ok("bounds", &["player-seekbar"]).unwrap();
    let width = bar["width"].as_f64().expect("the seek bar's width");
    // From the middle to three quarters, the button held.
    client
        .ok("drag", &["player-seekbar", &format!("{}", width / 4.0), "0", "hold"])
        .unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["position_ms"].as_u64().is_some_and(|ms| ms > 2_000)
    });
    client
        .ok("release", &["player-seekbar", &format!("{}", width / 4.0)])
        .unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| {
        p["position_ms"].as_u64().is_some_and(|ms| ms > 2_000)
    });
    eprintln!("after the release: {}", p["position_ms"]);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn audio_effects_turn_on_and_off_and_are_kept_for_the_next_start() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    for item in [
        "Audio/Effects/Normalize Volume",
        "Audio/Effects/Compressor",
        "Audio/Effects/Stereo Widening",
    ] {
        menu_when_ready(&mut client, item, Duration::from_secs(5));
    }
    menu_when_ready(&mut client, "Audio/Effects/Stereo Widening", Duration::from_secs(5));
    let chosen = |p: &Value| p["audio_effects"] == serde_json::json!(["compressor", "normalize"]);
    player_until(&mut client, Duration::from_secs(5), chosen);
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(home.path().join("settings.toml"))
            .is_ok_and(|s| s.contains("audio_effects = [\"compressor\", \"normalize\"]"))
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    player_until(&mut client, Duration::from_secs(10), chosen);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn the_subtitle_look_applies_and_is_kept_for_the_next_start() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    for item in [
        "Subtitles/Font/Serif",
        "Subtitles/Colour/Yellow",
        "Subtitles/Background/Box",
        "Subtitles/Position/Higher",
    ] {
        menu_when_ready(&mut client, item, Duration::from_secs(5));
    }
    let chosen = |p: &Value| {
        p["subtitle_font"] == "serif"
            && p["subtitle_colour"] == "yellow"
            && p["subtitle_box"] == true
            && p["subtitle_position"] == 25
    };
    player_until(&mut client, Duration::from_secs(5), chosen);
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(home.path().join("settings.toml"))
            .is_ok_and(|s| s.contains("subtitle_colour = \"yellow\"") && s.contains("subtitle_background = \"box\""))
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    player_until(&mut client, Duration::from_secs(10), chosen);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Subtitles ▸ Secondary Subtitle Track shows a second track with the primary; the primary's own track is greyed
/// there; its delay is its own (with a notice); choosing it as the primary turns the secondary off.
#[test]
fn the_secondary_subtitle_menu_picks_a_second_track_with_its_own_delay() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["subtitle_tracks"].as_array().is_some_and(|t| t.len() == 1)
    });
    client.ok("player.pause", &[]).unwrap();
    client.ok("player.subfile", &[&media("a-line.srt")]).unwrap();
    let p = player_until(&mut client, Duration::from_secs(5), |p| {
        p["subtitle"].as_str().is_some_and(|s| s.contains("a-line"))
    });
    assert!(p["secondary_subtitle"].is_null(), "none at first: {p}");
    assert_eq!(p["secondary_subtitle_position"], "above");
    let primary = p["subtitle"].as_str().unwrap().to_owned();
    // The primary's own track can't be the secondary: greyed, so the menu command finds nothing to press.
    assert!(
        client
            .call("menu", &[&format!("Subtitles/Secondary Subtitle Track/{primary}")])
            .unwrap()
            .is_err(),
        "the primary's row is greyed"
    );
    menu_when_ready(
        &mut client,
        "Subtitles/Secondary Subtitle Track/eng · Embedded",
        Duration::from_secs(5),
    );
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["secondary_subtitle"] == "eng · Embedded" && p["subtitle"] == primary.as_str()
    });
    client.ok("player.seek", &["1"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 1000);
    client.ok("hover", &["player"]).unwrap();
    let shot = home.path().join("secondary.png");
    client.ok("screenshot", &[&shot.display().to_string()]).unwrap();
    for _ in 0..2 {
        menu_when_ready(
            &mut client,
            "Subtitles/Secondary Subtitle Delay/Later",
            Duration::from_secs(5),
        );
    }
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["secondary_subtitle_delay_ms"] == 100 && p["subtitle_delay_ms"] == 0
    });
    toast_until(&mut client, "Secondary subtitles 100 ms later", Duration::from_secs(5));
    menu_when_ready(
        &mut client,
        "Subtitles/Secondary Subtitle Delay/Reset",
        Duration::from_secs(5),
    );
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["secondary_subtitle_delay_ms"] == 0
    });
    // The newest choice wins: the secondary's track as the primary turns the secondary off.
    menu_when_ready(
        &mut client,
        "Subtitles/Subtitle Track/eng · Embedded",
        Duration::from_secs(5),
    );
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["subtitle"] == "eng · Embedded" && p["secondary_subtitle"].is_null()
    });
    // And by hook, refused for the primary's own track with a plain message.
    let refused = client.call("player.sub2", &["1"]).unwrap();
    assert!(
        refused.as_ref().is_err_and(|e| e.contains("already showing")),
        "{refused:?}"
    );
    assert!(shot.metadata().is_ok_and(|m| m.len() > 0), "a screenshot");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Audio ▸ Stereo Mode: at once (the same open, no reopen), kept in `settings.toml` for the next start.
#[test]
fn the_stereo_mode_menu_is_instant_and_kept() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    let opened = player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64() && p["stereo_mode"] == "stereo"
    });
    for (item, want) in [("Left", "left"), ("Reverse", "reverse"), ("Mono", "mono")] {
        menu_when_ready(
            &mut client,
            &format!("Audio/Stereo Mode/{item}"),
            Duration::from_secs(5),
        );
        let p = player_until(&mut client, Duration::from_secs(5), |p| p["stereo_mode"] == want);
        assert_eq!(p["open"], opened["open"], "no reopen for {item}");
    }
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(home.path().join("settings.toml")).is_ok_and(|s| s.contains("stereo_mode = \"mono\""))
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| p["stereo_mode"] == "mono");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Opening again here (a mix change, as for another device or video track) keeps the audio track chosen.
#[test]
fn opening_again_keeps_the_audio_track() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["audio_tracks"].as_array().is_some_and(|a| a.len() == 2)
    });
    menu_when_ready(&mut client, "Audio/Audio Track/fr · High tone", Duration::from_secs(5));
    let before = player_until(&mut client, Duration::from_secs(5), |p| {
        p["audio"].as_str().is_some_and(|a| a.contains("High tone"))
    });
    menu_when_ready(
        &mut client,
        "Audio/Mix Mode/Binaural (Headphones)",
        Duration::from_secs(5),
    );
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["open"] != before["open"]
            && p["opening"] == false
            && p["audio"].as_str().is_some_and(|a| a.contains("High tone"))
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Audio ▸ Mix Mode: Binaural on a 5.1 clip opens it again where it was, with all six channels decoded and folded to
/// the two this machine's device takes; kept in `settings.toml`; the menu offers only what the device can use.
#[test]
fn binaural_mix_reopens_where_it_was_and_decodes_all_channels() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let clip = home.path().join("front-left-5.1.mkv");
    let made = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=4",
            "-f",
            "lavfi",
        ])
        .args([
            "-i",
            "aevalsrc=0.3*sin(440*2*PI*t)|0|0|0|0|0:c=5.1:s=48000:d=4",
            "-c:v",
            "libx264",
        ])
        .args(["-pix_fmt", "yuv420p", "-c:a", "flac"])
        .arg(&clip)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("skipped: no ffmpeg to make the 5.1 clip");
        return;
    }
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&clip.display().to_string()]).unwrap();
    let before = player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["audio_channels_decoded"] == 2 && p["mix_mode"] == "stereo"
    });
    let modes = before["mix_modes"].as_array().unwrap().clone();
    assert_eq!(
        &modes[..3],
        ["Original", "Stereo", "Binaural"].map(Value::from),
        "{modes:?}"
    );
    client.ok("player.pause", &[]).unwrap();
    client.ok("player.seek", &["2"]).unwrap();
    player_until(&mut client, Duration::from_secs(5), |p| ms(p, "position_ms") == 2000);
    menu_when_ready(
        &mut client,
        "Audio/Mix Mode/Binaural (Headphones)",
        Duration::from_secs(5),
    );
    let after = player_until(&mut client, Duration::from_secs(20), |p| {
        p["open"] != before["open"] && p["opening"] == false && p["audio_channels_decoded"].is_u64()
    });
    assert!(ms(&after, "position_ms").abs_diff(2000) <= 200, "where it was: {after}");
    assert_eq!(after["mix_mode"], "binaural");
    if modes.len() == 3 {
        // A stereo device: six decoded, two out.
        assert_eq!(
            (
                after["audio_channels_decoded"].clone(),
                after["audio_channels_out"].clone()
            ),
            (6.into(), 2.into())
        );
        // Stereo modes still apply: two channels reach the device.
        menu_when_ready(&mut client, "Audio/Stereo Mode/Reverse", Duration::from_secs(5));
        player_until(&mut client, Duration::from_secs(5), |p| p["stereo_mode"] == "reverse");
    }
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(home.path().join("settings.toml")).is_ok_and(|s| s.contains("mix_mode = \"binaural\""))
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Subtitles ▸ Subtitle Duration: applies at once, kept in `settings.toml` for the next start; a value not offered,
/// written there by hand, goes back to Normal (and is logged).
#[test]
fn the_subtitle_duration_menu_saves_and_applies() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64() && p["subtitle_duration"] == "normal"
    });
    menu_when_ready(
        &mut client,
        "Subtitles/Subtitle Duration/Longer ×2",
        Duration::from_secs(5),
    );
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["subtitle_duration"] == "times:2"
    });
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(home.path().join("settings.toml"))
            .is_ok_and(|s| s.contains("subtitle_duration = \"times:2\""))
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| {
        p["subtitle_duration"] == "times:2"
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    // A value written by hand that isn't offered.
    let path = home.path().join("settings.toml");
    let written = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        written.replace("subtitle_duration = \"times:2\"", "subtitle_duration = \"times:99\""),
    )
    .unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| {
        p["subtitle_duration"] == "normal"
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Subtitles ▸ Secondary Position: above the primary by default; Top is kept in `settings.toml` for the next start.
#[test]
fn the_secondary_position_is_kept_for_the_next_start() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["secondary_subtitle_position"] == "above"
    });
    menu_when_ready(&mut client, "Subtitles/Secondary Position/Top", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| {
        p["secondary_subtitle_position"] == "top"
    });
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(home.path().join("settings.toml"))
            .is_ok_and(|s| s.contains("secondary_subtitle_position = \"top\""))
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| {
        p["secondary_subtitle_position"] == "top"
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

#[test]
fn the_subtitle_text_size_applies_and_is_kept_for_the_next_start() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("tracks-4s.mkv")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    menu_when_ready(&mut client, "Subtitles/Text Size/Large", Duration::from_secs(5));
    player_until(&mut client, Duration::from_secs(5), |p| p["subtitle_size"] == 125);
    state_until(&mut client, Duration::from_secs(5), |_| {
        std::fs::read_to_string(home.path().join("settings.toml")).is_ok_and(|s| s.contains("subtitle_size = 125"))
    });
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    player_until(&mut client, Duration::from_secs(10), |p| p["subtitle_size"] == 125);
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// A tool window opens where the settings keep it (its last place), and a place off every screen is ignored.
#[test]
fn a_tool_window_opens_where_it_was_left() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("settings.toml"),
        "[player]\nplaylist_window = [180.0, 160.0, 420.0, 520.0]\nequalizer_window = [-90000.0, 0.0, 420.0, 840.0]\n",
    )
    .unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    menu_when_ready(&mut client, "View/Show Playlist", Duration::from_secs(5));
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "player-playlist-window")
    });
    let frame = client.ok("bounds", &["player-playlist-window"]).unwrap()["window"].clone();
    let kept = [180.0, 160.0, 420.0, 520.0];
    assert!(
        frame
            .as_array()
            .unwrap()
            .iter()
            .zip(kept)
            .all(|(got, want)| (got.as_f64().unwrap() - want).abs() <= 2.0),
        "opened at {frame}, kept at {kept:?}"
    );
    // Kept off every screen (one unplugged since): it opens where it can be seen.
    menu_when_ready(&mut client, "Audio/Equalizer/Equalizer…", Duration::from_secs(5));
    state_until(&mut client, Duration::from_secs(5), |s| {
        s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "player-equalizer")
    });
    let frame = client.ok("bounds", &["player-equalizer"]).unwrap()["window"].clone();
    assert!(frame[0].as_f64().unwrap() > -1000.0, "opened off screen: {frame}");
    let _ = client.call("quit", &[]);
    assert!(app.wait_exit(Duration::from_secs(20)).success());
}

/// Closing the player's window quits, its tool windows with it: the app ran on with only the Equalizer and Adjust
/// Image windows open (and the player with them), as it quit only when the last window closed.
#[test]
fn closing_the_player_window_quits_with_tool_windows_open() {
    if !has_display() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let mut app = App::start(home.path());
    let mut client = Client::connect(home.path(), START).unwrap();
    client.ok("player.file", &[&media("testsrc-4s.mp4")]).unwrap();
    player_until(&mut client, Duration::from_secs(20), |p| {
        p["opening"] == false && p["open"].is_u64()
    });
    menu_when_ready(&mut client, "Audio/Equalizer/Equalizer…", Duration::from_secs(5));
    menu_when_ready(&mut client, "Video/Adjust Image…", Duration::from_secs(5));
    state_until(&mut client, Duration::from_secs(5), |s| {
        let has = |id: &str| s["elements"].as_array().unwrap().iter().any(|e| e == id);
        has("player-equalizer") && has("player-picture")
    });
    let _ = client.call("closewindow", &[]);
    assert!(
        app.wait_exit(Duration::from_secs(20)).success(),
        "the app ran on with its tool windows after the player's window closed"
    );
}

/// Rooms end to end (watch-party PLAN.md 7.2): two app instances on a DHT on 127.0.0.1, driven through the hooks.
#[cfg(feature = "watch-party")]
mod rooms {
    use super::*;

    /// Keeps the test's DHT node and its runtime going; stops the runtime without waiting on it.
    struct Keep(
        Option<tokio::runtime::Runtime>,
        #[allow(dead_code, reason = "held for its lifetime")]
        (peeroxide_dht::hyperdht::HyperDhtHandle, libudx::UdxRuntime),
    );

    impl Drop for Keep {
        fn drop(&mut self) {
            if let Some(rt) = self.0.take() {
                rt.shutdown_background();
            }
        }
    }

    /// A DHT node on 127.0.0.1: its address (for `CINEVALE_ROOM_DHT`), and what keeps it running.
    fn local_dht() -> (String, impl Drop) {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (at, node, udx) = rt.block_on(async {
            let udx = libudx::UdxRuntime::new().unwrap();
            let mut config = peeroxide_dht::hyperdht::HyperDhtConfig::default();
            config.dht.bootstrap = vec![];
            config.dht.port = 0;
            "127.0.0.1".clone_into(&mut config.dht.host);
            config.dht.firewalled = false;
            config.dht.ephemeral = Some(false);
            let (_, node, _) = peeroxide_dht::hyperdht::spawn(&udx, config).await.unwrap();
            let port = node.local_port().await.unwrap();
            (format!("127.0.0.1:{port}"), node, udx)
        });
        (at, Keep(Some(rt), (node, udx)))
    }

    /// The dock driven as a user does: ⌘B opens it, Create, the code typed and Enter, Allow clicked, chat typed,
    /// the menu's Close invitations; the room's state follows each.
    #[test]
    fn the_rooms_panel_creates_joins_allows_and_chats() {
        if !has_display() {
            return;
        }
        let (at, _dht) = local_dht();
        let env = [("CINEVALE_ROOM_DHT", at.as_str())];
        let (host_home, guest_home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut host = App::launch_with(host_home.path(), Screen::shared(), &env);
        let mut guest = App::launch_with(guest_home.path(), Screen::shared(), &env);
        let mut h = Client::connect(host_home.path(), START).unwrap();
        let mut g = Client::connect(guest_home.path(), START).unwrap();
        let dock = |c: &mut Client| c.ok("state", &[]).unwrap()["dock"]["open"].clone();

        h.ok("activate", &[]).unwrap();
        h.ok("key", &["secondary-b"]).unwrap();
        assert_eq!(dock(&mut h), true, "⌘B opens the dock");
        h.ok("click", &["room-create"]).unwrap();
        let p = party_until(&mut h, Duration::from_secs(60), |p| p["code"].is_string());
        let code = p["code"].as_str().unwrap().to_owned();

        g.ok("activate", &[]).unwrap();
        g.ok("key", &["secondary-b"]).unwrap();
        // The dock gives the code field the keys.
        g.ok("type", &[&code]).unwrap();
        g.ok("key", &["enter"]).unwrap();
        party_until(&mut g, Duration::from_secs(10), |p| p["phase"] == "Joining");

        h.ok("activate", &[]).unwrap();
        party_until(&mut h, Duration::from_secs(60), |p| {
            p["requests"].as_array().is_some_and(|r| !r.is_empty())
        });
        let waiting = h.ok("state", &[]).unwrap();
        assert!(
            waiting["elements"]
                .as_array()
                .is_some_and(|e| e.iter().any(|x| x == "room-allow-0")),
            "the request's Allow shows in the panel"
        );
        h.ok("click", &["room-allow-0"]).unwrap();
        party_until(&mut g, Duration::from_secs(60), |p| {
            p["phase"] == "InRoom" && p["people"].as_array().is_some_and(|x| !x.is_empty())
        });

        // In the room, the chat field has the keys.
        g.ok("activate", &[]).unwrap();
        g.ok("type", &["hello from the panel"]).unwrap();
        g.ok("key", &["enter"]).unwrap();
        party_until(&mut h, Duration::from_secs(10), |p| {
            p["chat"]
                .as_array()
                .is_some_and(|c| c.iter().any(|t| t == "hello from the panel"))
        });

        h.ok("activate", &[]).unwrap();
        h.ok("click", &["room-menu-button"]).unwrap();
        h.ok("click", &["room-close-invites"]).unwrap();
        party_until(&mut h, Duration::from_secs(10), |p| {
            p["invites_open"] == false && p["code"].is_null()
        });
        // Esc closes the side dock once the stage is home.
        h.ok("key", &["escape"]).unwrap();
        assert_eq!(dock(&mut h), false);

        for c in [&mut h, &mut g] {
            let _ = c.call("quit", &[]);
        }
        assert!(host.wait_exit(Duration::from_secs(20)).success());
        assert!(guest.wait_exit(Duration::from_secs(20)).success());
    }

    /// Waits until the guest plays within a second of the host (a jump lands, then the nudge closes the rest).
    fn in_step(h: &mut Client, g: &mut Client) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let (hp, gp) = (ms(&player(h), "position_ms"), ms(&player(g), "position_ms"));
            if hp.abs_diff(gp) < 1_000 {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "not in step: host at {hp} ms, guest at {gp} ms"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// `features.watch-party`, once `check` holds for it.
    fn party_until(client: &mut Client, limit: Duration, check: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + limit;
        loop {
            let p = client.ok("state", &[]).unwrap()["features"]["watch-party"].clone();
            if check(&p) {
                return p;
            }
            assert!(Instant::now() < deadline, "the room didn't get there in {limit:?}: {p}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A guest joins with the code the host shows, once the host allows it; chat reaches it; when the host plays the
    /// reference clip and the guest opens its own copy, the guest's player follows the host's (within a second).
    #[test]
    fn a_guest_joins_chats_and_follows_the_hosts_playback() {
        if !has_display() {
            return;
        }
        let Some(dir) = std::env::var_os("CINEVALE_MEDIA") else {
            assert!(
                std::env::var_os("CV_REQUIRE_MEDIA").is_none(),
                "CV_REQUIRE_MEDIA is set but CINEVALE_MEDIA isn't"
            );
            eprintln!("skipped: set CINEVALE_MEDIA to gpui-video's reference media to run it");
            return;
        };
        let clip = Path::new(&dir).join("bbb-1080p-h264-30s.mp4").display().to_string();
        let (at, _dht) = local_dht();
        let env = [("CINEVALE_ROOM_DHT", at.as_str())];
        let (host_home, guest_home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut host = App::launch_with(host_home.path(), Screen::shared(), &env);
        let mut guest = App::launch_with(guest_home.path(), Screen::shared(), &env);
        let mut h = Client::connect(host_home.path(), START).unwrap();
        let mut g = Client::connect(guest_home.path(), START).unwrap();

        h.ok("watch-party.create", &["Hana"]).unwrap();
        let p = party_until(&mut h, Duration::from_secs(60), |p| p["code"].is_string());
        let code = p["code"].as_str().unwrap().to_owned();
        assert_eq!(p["host"], true);
        g.ok("watch-party.join", &["Guest", &code]).unwrap();
        let p = party_until(&mut h, Duration::from_secs(60), |p| {
            p["requests"].as_array().is_some_and(|r| !r.is_empty())
        });
        assert_eq!(p["requests"][0]["name"], "Guest");
        let guest_key = p["requests"][0]["key"].as_str().unwrap().to_owned();
        h.ok("watch-party.approve", &[&guest_key]).unwrap();
        party_until(&mut g, Duration::from_secs(60), |p| {
            p["in_room"] == true && p["code"].is_string() && p["peers"].as_array().is_some_and(|x| !x.is_empty())
        });
        h.ok("watch-party.chat", &["hello room"]).unwrap();
        party_until(&mut g, Duration::from_secs(10), |p| {
            p["chat"]
                .as_array()
                .is_some_and(|c| c.iter().any(|t| t == "hello room"))
        });

        // The host opens the clip and plays it (space over the player: the room's Play).
        h.ok("player.file", &[&clip]).unwrap();
        player_until(&mut h, Duration::from_secs(20), |p| {
            p["opening"] == false && p["open"].is_u64()
        });
        h.ok("hover", &["player"]).unwrap();
        h.ok("key", &["space"]).unwrap();
        player_until(&mut h, Duration::from_secs(10), |p| {
            p["paused"] == false && ms(p, "position_ms") > 2_000
        });
        // The guest opens its own copy: it jumps to where the room is and plays.
        g.ok("player.file", &[&clip]).unwrap();
        player_until(&mut g, Duration::from_secs(20), |p| {
            p["opening"] == false && p["paused"] == false && ms(p, "position_ms") > 2_000
        });
        // Settled (a jump lands, then the nudge closes the rest): within a second of the host.
        in_step(&mut h, &mut g);
        // Without control the guest pauses just for itself: the host plays on, and play catches the guest up.
        g.ok("hover", &["player"]).unwrap();
        g.ok("key", &["space"]).unwrap();
        player_until(&mut g, Duration::from_secs(10), |p| p["paused"] == true);
        assert_eq!(
            player(&mut h)["paused"],
            false,
            "the guest's own pause reached the host"
        );
        g.ok("key", &["space"]).unwrap();
        player_until(&mut g, Duration::from_secs(10), |p| p["paused"] == false);
        in_step(&mut h, &mut g);
        // The host offers a title: the guest's chat shows its card.
        h.ok(
            "watch-party.share",
            &[
                "movie",
                "603",
                "-",
                "-",
                &"ab".repeat(32),
                &"cd".repeat(20),
                "1000",
                "Film.1999.mkv",
                "Film",
            ],
        )
        .unwrap();
        party_until(&mut g, Duration::from_secs(10), |p| {
            p["offers"].as_array().is_some_and(|o| o.iter().any(|t| t == "Film"))
        });
        // The host pauses: the guest pauses too.
        h.ok("hover", &["player"]).unwrap();
        h.ok("key", &["space"]).unwrap();
        player_until(&mut g, Duration::from_secs(10), |p| p["paused"] == true);

        for c in [&mut h, &mut g] {
            let _ = c.call("quit", &[]);
        }
        assert!(host.wait_exit(Duration::from_secs(20)).success());
        assert!(guest.wait_exit(Duration::from_secs(20)).success());
    }

    /// The reference clip, or `None` (skipped, as the other media tests) when `CINEVALE_MEDIA` isn't set.
    fn reference_clip() -> Option<String> {
        let Some(dir) = std::env::var_os("CINEVALE_MEDIA") else {
            assert!(
                std::env::var_os("CV_REQUIRE_MEDIA").is_none(),
                "CV_REQUIRE_MEDIA is set but CINEVALE_MEDIA isn't"
            );
            eprintln!("skipped: set CINEVALE_MEDIA to gpui-video's reference media to run it");
            return None;
        };
        Some(Path::new(&dir).join("bbb-1080p-h264-30s.mp4").display().to_string())
    }

    /// A host that created a room (`media`: host, anyone or free) and a guest it let in, each app with its client.
    struct Pair {
        host: App,
        guest: App,
        h: Client,
        g: Client,
        // Held for the apps' lives; read by the demo tests (restarting the guest in its home).
        #[cfg_attr(not(feature = "demo"), allow(dead_code, reason = "read only by the demo tests"))]
        homes: (tempfile::TempDir, tempfile::TempDir),
    }

    fn pair(at: &str, media: &str) -> Pair {
        pair_env(at, media, &[], &[])
    }

    /// As [`pair`], with extra environment for the host and for the guest.
    fn pair_env(at: &str, media: &str, host_env: &[(&str, &str)], guest_env: &[(&str, &str)]) -> Pair {
        let with = |extra: &[(&str, &str)]| {
            let mut env = vec![("CINEVALE_ROOM_DHT".to_owned(), at.to_owned())];
            env.extend(extra.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
            env
        };
        let (he, ge) = (with(host_env), with(guest_env));
        let as_refs = |e: &[(String, String)]| e.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>();
        let homes = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let he = as_refs(&he);
        let ge = as_refs(&ge);
        let he: Vec<(&str, &str)> = he.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let ge: Vec<(&str, &str)> = ge.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let host = App::launch_with(homes.0.path(), Screen::shared(), &he);
        let guest = App::launch_with(homes.1.path(), Screen::shared(), &ge);
        let mut h = Client::connect(homes.0.path(), START).unwrap();
        let mut g = Client::connect(homes.1.path(), START).unwrap();
        h.ok("watch-party.create", &["Hana", media]).unwrap();
        let p = party_until(&mut h, Duration::from_secs(60), |p| p["code"].is_string());
        let code = p["code"].as_str().unwrap().to_owned();
        g.ok("watch-party.join", &["Guest", &code]).unwrap();
        let p = party_until(&mut h, Duration::from_secs(60), |p| {
            p["requests"].as_array().is_some_and(|r| !r.is_empty())
        });
        let key = p["requests"][0]["key"].as_str().unwrap().to_owned();
        h.ok("watch-party.approve", &[&key]).unwrap();
        party_until(&mut g, Duration::from_secs(60), |p| {
            p["in_room"] == true && p["peers"].as_array().is_some_and(|x| !x.is_empty())
        });
        Pair {
            host,
            guest,
            h,
            g,
            homes,
        }
    }

    impl Pair {
        /// Both open the clip; the host plays it (Space over the player: the room's Play).
        fn both_play(&mut self, clip: &str) {
            self.h.ok("player.file", &[clip]).unwrap();
            player_until(&mut self.h, Duration::from_secs(20), |p| {
                p["opening"] == false && p["open"].is_u64()
            });
            self.h.ok("hover", &["player"]).unwrap();
            self.h.ok("key", &["space"]).unwrap();
            player_until(&mut self.h, Duration::from_secs(10), |p| p["paused"] == false);
            self.g.ok("player.file", &[clip]).unwrap();
            player_until(&mut self.g, Duration::from_secs(20), |p| {
                p["opening"] == false && p["open"].is_u64()
            });
        }

        fn quit(mut self) {
            for c in [&mut self.h, &mut self.g] {
                let _ = c.call("quit", &[]);
            }
            assert!(self.host.wait_exit(Duration::from_secs(20)).success());
            assert!(self.guest.wait_exit(Duration::from_secs(20)).success());
        }
    }

    /// `watch_party.sh host`: the host's seek and speed reach the guest (the room's own seek and rate, through the keys
    /// and the menu as a user does).
    #[test]
    fn the_hosts_seek_and_speed_reach_the_guest() {
        if !has_display() {
            return;
        }
        let Some(clip) = reference_clip() else { return };
        let (at, _dht) = local_dht();
        let mut r = pair(&at, "host");
        r.both_play(&clip);
        player_until(&mut r.g, Duration::from_secs(20), |p| p["paused"] == false);
        in_step(&mut r.h, &mut r.g);
        // → is a 10 s seek, the user's.
        let before = ms(&player(&mut r.h), "position_ms");
        r.h.ok("hover", &["player"]).unwrap();
        r.h.ok("key", &["right"]).unwrap();
        player_until(&mut r.h, Duration::from_secs(10), |p| {
            ms(p, "position_ms") >= before + 8_000
        });
        player_until(&mut r.g, Duration::from_secs(10), |p| {
            ms(p, "position_ms") >= before + 8_000
        });
        in_step(&mut r.h, &mut r.g);
        r.h.ok("menu", &["Playback/Playback Speed/1.5×"]).unwrap();
        player_until(&mut r.g, Duration::from_secs(10), |p| {
            (p["speed"].as_f64().unwrap_or(0.0) - 1.5).abs() < 0.01
        });
        r.h.ok("menu", &["Playback/Playback Speed/Normal"]).unwrap();
        player_until(&mut r.g, Duration::from_secs(10), |p| {
            (p["speed"].as_f64().unwrap_or(0.0) - 1.0).abs() < 0.01
        });
        in_step(&mut r.h, &mut r.g);
        // The guest's drift decision is visible in the room's state.
        party_until(&mut r.g, Duration::from_secs(10), |p| p["followed"].is_object());
        r.quit();
    }

    /// `watch_party.sh free`: in free play the guest plays and seeks alone, syncs once on request, and plays on while
    /// the host pauses.
    #[test]
    fn in_free_play_the_guest_goes_alone_and_syncs_once() {
        if !has_display() {
            return;
        }
        let Some(clip) = reference_clip() else { return };
        let (at, _dht) = local_dht();
        let mut r = pair(&at, "free");
        r.both_play(&clip);
        // Opening plays at first; the room settles the guest paused (the host wasn't playing when it joined). Space
        // before that would read as Pause.
        player_until(&mut r.g, Duration::from_secs(10), |p| p["paused"] == true);
        r.g.ok("hover", &["player"]).unwrap();
        r.g.ok("key", &["space"]).unwrap();
        player_until(&mut r.g, Duration::from_secs(10), |p| p["paused"] == false);
        // Seeking alone: the guest goes 10 s on, the host doesn't follow.
        let host_at = ms(&player(&mut r.h), "position_ms");
        r.g.ok("key", &["right"]).unwrap();
        r.g.ok("key", &["right"]).unwrap();
        player_until(&mut r.g, Duration::from_secs(10), |p| {
            ms(p, "position_ms") >= host_at + 15_000
        });
        assert!(
            ms(&player(&mut r.h), "position_ms") < host_at + 10_000,
            "the host followed the guest"
        );
        // Sync to host, once: it follows the host for the catch-up window, then goes its own way again.
        r.g.ok("watch-party.sync-to-host", &[]).unwrap();
        in_step(&mut r.h, &mut r.g);
        party_until(&mut r.g, Duration::from_secs(15), |p| p["catching_up"] == false);
        // The host pauses; the guest plays on.
        r.h.ok("hover", &["player"]).unwrap();
        r.h.ok("key", &["space"]).unwrap();
        player_until(&mut r.h, Duration::from_secs(10), |p| p["paused"] == true);
        let g_at = ms(&player(&mut r.g), "position_ms");
        player_until(&mut r.g, Duration::from_secs(10), |p| {
            p["paused"] == false && ms(p, "position_ms") >= g_at + 1_500
        });
        r.quit();
    }

    /// Leaving says goodbye: the room runs to its own end (its `Bye` sent and flushed) instead of being cut off when
    /// the service lets go of it, so the host sees the guest go at once, not by a timeout.
    #[test]
    fn leaving_a_room_says_goodbye_and_the_host_sees_it_at_once() {
        if !has_display() {
            return;
        }
        let (at, _dht) = local_dht();
        let mut r = pair(&at, "host");
        r.g.ok("watch-party.leave", &[]).unwrap();
        party_until(&mut r.g, Duration::from_secs(5), |p| p["left_cleanly"] == true);
        party_until(&mut r.h, Duration::from_secs(5), |p| {
            p["people"].as_array().is_some_and(Vec::is_empty)
        });
        r.quit();
    }

    /// `room_quit`: a guest that quits while asking to join, and a host that quits while a guest follows: every app
    /// exits in time with success, and the guest left behind stays up.
    #[test]
    fn quitting_mid_join_and_as_host_exits_cleanly() {
        if !has_display() {
            return;
        }
        let (at, _dht) = local_dht();
        let env = [("CINEVALE_ROOM_DHT", at.as_str())];
        // A guest quits while asking.
        let (host_home, asker_home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut host = App::launch_with(host_home.path(), Screen::shared(), &env);
        let mut asker = App::launch_with(asker_home.path(), Screen::shared(), &env);
        let mut h = Client::connect(host_home.path(), START).unwrap();
        let mut a = Client::connect(asker_home.path(), START).unwrap();
        h.ok("watch-party.create", &["Hana"]).unwrap();
        let p = party_until(&mut h, Duration::from_secs(60), |p| p["code"].is_string());
        let code = p["code"].as_str().unwrap().to_owned();
        a.ok("watch-party.join", &["Asker", &code]).unwrap();
        party_until(&mut h, Duration::from_secs(60), |p| {
            p["requests"].as_array().is_some_and(|r| !r.is_empty())
        });
        let _ = a.call("quit", &[]);
        assert!(
            asker.wait_exit(Duration::from_secs(20)).success(),
            "a guest quitting mid-join"
        );
        // Its request goes from the host's list; the host stays in its room.
        party_until(&mut h, Duration::from_secs(30), |p| {
            p["requests"].as_array().is_some_and(Vec::is_empty) && p["in_room"] == true
        });
        let _ = h.call("quit", &[]);
        assert!(host.wait_exit(Duration::from_secs(20)).success());

        // A host quits while a guest follows: the host exits in time; the guest stays up and can still answer.
        let mut r = pair(&at, "host");
        let _ = r.h.call("quit", &[]);
        assert!(r.host.wait_exit(Duration::from_secs(20)).success(), "the host quitting");
        party_until(&mut r.g, Duration::from_secs(60), |p| {
            p["peers"].as_array().is_some_and(Vec::is_empty)
        });
        assert_eq!(r.g.ok("ping", &[]).unwrap(), "pong");
        let _ = r.g.call("quit", &[]);
        assert!(
            r.guest.wait_exit(Duration::from_secs(20)).success(),
            "the guest left behind"
        );
    }

    /// The demo feature's stand-in state (`features.demo.media`).
    #[cfg(feature = "demo")]
    fn demo_media(c: &mut Client) -> Value {
        c.ok("state", &[]).unwrap()["features"]["demo"]["media"].clone()
    }

    #[cfg(feature = "demo")]
    fn demo_until(c: &mut Client, limit: Duration, check: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + limit;
        loop {
            let m = demo_media(c);
            if check(&m) {
                return m;
            }
            assert!(
                Instant::now() < deadline,
                "the stand-ins didn't get there in {limit:?}: {m}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// `watch_party.sh video` / `channel` / `linked`, through the demo feature's stand-ins: a member opens the host's
    /// web video and channel through its own providers (never a link from the host), and its own copy of a linked title.
    #[cfg(feature = "demo")]
    #[test]
    fn members_follow_the_hosts_web_video_channel_and_linked_title() {
        if !has_display() {
            return;
        }
        let Some(clip) = reference_clip() else { return };
        let (at, _dht) = local_dht();
        let media = [("CINEVALE_DEMO_MEDIA", clip.as_str())];
        let mut r = pair_env(&at, "host", &media, &media);
        r.h.ok("demo.webvideo", &["testclip_01"]).unwrap();
        demo_until(&mut r.g, Duration::from_secs(20), |m| {
            m["opened"]
                .as_array()
                .is_some_and(|o| o.iter().any(|x| x == "video:testclip_01"))
        });
        r.h.ok("demo.channel", &["test.channel"]).unwrap();
        demo_until(&mut r.g, Duration::from_secs(20), |m| {
            m["opened"]
                .as_array()
                .is_some_and(|o| o.iter().any(|x| x == "channel:test.channel:0"))
        });
        // The linked title: the guest has its own copy (the same clip, found by title and size) and opens that.
        r.g.ok("player.stop", &[]).unwrap();
        r.h.ok("demo.title", &[]).unwrap();
        player_until(&mut r.g, Duration::from_secs(20), |p| {
            p["open"].is_u64() && p["opening"] == false
        });
        let opened = demo_media(&mut r.g)["opened"].clone();
        assert!(
            opened.as_array().is_some_and(|o| !o.iter().any(|x| x == "title")),
            "the guest opened its own file, not through the host's: {opened}"
        );
        r.quit();
    }

    /// `party_share`: the host offers a title; the guest (without it) presses Add, the download starts, and after a
    /// restart with the download finished the file is linked to the title and the offer forgotten.
    #[cfg(feature = "demo")]
    #[test]
    fn an_offer_taken_is_added_and_linked_after_a_restart() {
        if !has_display() {
            return;
        }
        let Some(clip) = reference_clip() else { return };
        let size = std::fs::metadata(&clip).unwrap().len().to_string();
        let (at, _dht) = local_dht();
        let media = [("CINEVALE_DEMO_MEDIA", clip.as_str())];
        let guest_env = [("CINEVALE_DEMO_MEDIA", clip.as_str()), ("CINEVALE_DEMO_NO_TITLE", "1")];
        let mut r = pair_env(&at, "host", &media, &guest_env);
        let hash = "cd".repeat(20);
        r.h.ok(
            "watch-party.share",
            &[
                "movie",
                "603",
                "-",
                "-",
                &"07".repeat(32),
                &hash,
                &size,
                "Film.1999.mkv",
                "Film",
            ],
        )
        .unwrap();
        party_until(&mut r.g, Duration::from_secs(10), |p| {
            p["offers"].as_array().is_some_and(|o| o.iter().any(|t| t == "Film"))
        });
        // Add, in the panel, as a user.
        r.g.ok("activate", &[]).unwrap();
        r.g.ok("key", &["secondary-b"]).unwrap();
        r.g.ok("click", &[&format!("room-take-{}", &hash[..12])]).unwrap();
        demo_until(&mut r.g, Duration::from_secs(10), |m| {
            m["added"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == hash.as_str()))
        });
        assert_eq!(
            demo_media(&mut r.g)["linked"],
            0,
            "not linked before the download finished"
        );
        // Restart the guest alone, its download finished: the offer is linked to the title and forgotten.
        let guest_home = r.homes.1.path().to_owned();
        let _ = r.g.call("quit", &[]);
        assert!(r.guest.wait_exit(Duration::from_secs(20)).success());
        let env = [
            ("CINEVALE_ROOM_DHT", at.as_str()),
            ("CINEVALE_DEMO_MEDIA", clip.as_str()),
            ("CINEVALE_DEMO_NO_TITLE", "1"),
            ("CINEVALE_DEMO_FINISHED", "1"),
        ];
        let mut again = App::launch_with(&guest_home, Screen::shared(), &env);
        let mut g2 = Client::connect(&guest_home, START).unwrap();
        // The first check runs 5 s after start.
        demo_until(&mut g2, Duration::from_secs(30), |m| m["linked"] == 1);
        toast_until(&mut g2, "Film is in your collection now", Duration::from_secs(10));
        let _ = g2.call("quit", &[]);
        assert!(again.wait_exit(Duration::from_secs(20)).success());
        // Started once more: nothing left to link (the offer was forgotten after the link).
        let mut third = App::launch_with(&guest_home, Screen::shared(), &env);
        let mut g3 = Client::connect(&guest_home, START).unwrap();
        // Nothing must happen here, so this watches a window instead of waiting on a state: the first check runs 5 s
        // after start, and 8 s covers it.
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            assert_eq!(demo_media(&mut g3)["linked"], 0, "linked twice");
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = g3.call("quit", &[]);
        assert!(third.wait_exit(Duration::from_secs(20)).success());
        let _ = r.h.call("quit", &[]);
        assert!(r.host.wait_exit(Duration::from_secs(20)).success());
    }
}
