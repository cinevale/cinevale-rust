//! The test hooks (Cargo feature `test-hooks`, never in a build for users; `foundation/PLAN.md` §3.8): the commands,
//! run on the UI thread against the window, as a user would. The socket and protocol are in `cv-test-hooks`.
//!
//! Owner: `AppState` holds [`Hooks`]; at quit it's dropped (the socket's listener and connections stop, the command
//! task is cancelled) and its two files removed, before the runtime stops. After a crash both files are replaced at
//! the next start.

use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use cv_app_api::Feature;
use cv_core::home::AppHome;
use cv_test_hooks::server::{Call, Server};
use cv_test_hooks::{Answer, Command, Condition, HOOKS_FILE, HooksFile, SOCKET_NAME, VERSION};
use gpui::{
    App, AppContext as _, AsyncApp, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PlatformInput, Point, Task, WindowHandle,
};
use serde_json::{Value, json};

use crate::shell::Shell;

/// How many commands may wait for the UI thread (connections wait beyond that).
const QUEUE: usize = 16;
/// How long a command waits for the window to draw.
const FRAME_WAIT: Duration = Duration::from_secs(5);

/// The running hooks.
pub struct Hooks {
    // Field order is drop order: the listener stops before the task that answers it.
    _server: Server,
    _commands: Task<()>,
    socket: PathBuf,
    file: PathBuf,
}

impl Hooks {
    /// Opens the socket and writes `hooks.json`; commands then act on `window`.
    ///
    /// # Errors
    /// When the socket or the file can't be made (the app then runs without hooks, and says so in its log).
    pub fn start(
        home: &AppHome,
        runtime: &tokio::runtime::Handle,
        window: WindowHandle<Shell>,
        cx: &mut App,
    ) -> io::Result<Self> {
        let socket = crate::instance::socket_path(home, SOCKET_NAME)
            .ok_or_else(|| io::Error::other("the data folder's path is too long for the hooks' socket"))?;
        let listener = crate::instance::bind_fresh(&socket)?;
        let token = cv_test_hooks::new_token().map_err(|e| io::Error::other(e.to_string()))?;
        let (tx, calls) = async_channel::bounded::<Call>(QUEUE);
        let server = cv_test_hooks::server::serve(listener, token.clone(), runtime, tx)?;
        let file = home.root().join(HOOKS_FILE);
        let info = HooksFile {
            socket: socket.clone(),
            token,
            pid: std::process::id(),
            version: VERSION,
        };
        let bytes = serde_json::to_vec_pretty(&info).map_err(io::Error::other)?;
        cv_core::fs::write_atomic(&file, &bytes).map_err(|e| io::Error::other(e.to_string()))?;
        let commands = cx.spawn(async move |cx| {
            while let Ok(call) = calls.recv().await {
                let quit = call.command.cmd == "quit";
                let answer = run(&call.command, window, cx).await;
                // The connection may have gone; the command ran anyway.
                let _ = call.reply.send(answer).await;
                if quit {
                    cx.update(|cx| cx.quit());
                }
            }
        });
        log::info!("test hooks listening at {}", socket.display());
        Ok(Self {
            _server: server,
            _commands: commands,
            socket,
            file,
        })
    }

    /// Removes the socket and `hooks.json` (at quit, after the hooks stop).
    pub fn remove_files(&self) {
        for path in [&self.file, &self.socket] {
            if let Err(e) = std::fs::remove_file(path)
                && e.kind() != io::ErrorKind::NotFound
            {
                log::warn!("test hooks: couldn't remove {}: {e}", path.display());
            }
        }
    }
}

/// Starts the hooks on `window` and keeps them in the app's state (says so in the log when they can't start).
pub fn start_for(home: &AppHome, runtime: &tokio::runtime::Handle, window: WindowHandle<Shell>, cx: &mut App) {
    match Hooks::start(home, runtime, window, cx) {
        Ok(hooks) if cx.has_global::<crate::AppState>() => cx.global_mut::<crate::AppState>().hooks = Some(hooks),
        Ok(_) => {}
        Err(e) => log::error!("test hooks couldn't start: {e}"),
    }
}

fn arg<'a>(command: &'a Command, i: usize, what: &str) -> Result<&'a str, String> {
    command
        .args
        .get(i)
        .map(String::as_str)
        .ok_or_else(|| format!("{} needs {what}", command.cmd))
}

async fn run(command: &Command, window: WindowHandle<Shell>, cx: &mut AsyncApp) -> Answer {
    match run_inner(command, window, cx).await {
        Ok(v) => Answer::Ok(v),
        Err(e) => Answer::Error(e),
    }
}

async fn run_inner(command: &Command, window: WindowHandle<Shell>, cx: &mut AsyncApp) -> Result<Value, String> {
    match command.cmd.as_str() {
        "ping" => Ok(json!("pong")),
        "state" => {
            fresh_frame(window, cx).await?;
            current_state(window, cx)
        }
        "key" => {
            let name = arg(command, 0, "a key, like escape, cmd-q or secondary-q")?.to_owned();
            let target = target_window(command, 1, window, cx)?;
            let handled = on_any(target, cx, |window, cx| -> Result<bool, String> {
                let keystroke =
                    Keystroke::parse_with_os(&name, cx.platform_info().os).map_err(|e| format!("not a key: {e}"))?;
                Ok(window.dispatch_keystroke(keystroke, cx))
            })??;
            Ok(json!({ "handled": handled }))
        }
        "type" => {
            let text = arg(command, 0, "the text to type")?.to_owned();
            on_window(window, cx, |window, cx| {
                for ch in text.chars() {
                    let key = ch.to_string();
                    let keystroke = Keystroke {
                        modifiers: Modifiers::default(),
                        key: key.clone(),
                        key_char: Some(key),
                    };
                    window.dispatch_keystroke(keystroke, cx);
                }
            })?;
            Ok(json!({ "typed": text.chars().count() }))
        }
        "click" => {
            let id = arg(command, 0, "an element id")?.to_owned();
            // Positions from a frame drawn after everything before this command: never where the element was.
            fresh_frame(window, cx).await?;
            let (handle, bounds) = locate(&id, cx)?;
            let at = bounds.center();
            on_any(handle, cx, |window, cx| click(window, at, cx))?;
            Ok(json!({ "x": f32::from(at.x), "y": f32::from(at.y) }))
        }
        // Where an element is drawn, in its window: to check layouts (nothing spilling out of its box).
        "bounds" => bounds_command(command, window, cx).await,
        // Presses on an element's middle, moves by dx, dy with the button held (in steps, as a hand would), releases.
        "drag" => drag_command(command, window, cx).await,
        "release" => release_command(command, window, cx).await,
        // Runs a menu bar item by its path ("Playback/Playback Speed/1.5×"), as a click on it would.
        "menu" => menu_command(command, window, cx),

        "activate" => activate_command(window, cx).await,
        "window" => window_command(command, window, cx).await,
        // Closes the window holding an element (or the main window), as its title bar's button would.
        "closewindow" => {
            let target = target_window(command, 0, window, cx)?;
            on_any(target, cx, |window, _| window.remove_window())?;
            Ok(Value::Null)
        }
        "hover" => {
            let id = arg(command, 0, "an element id")?.to_owned();
            fresh_frame(window, cx).await?;
            let (handle, bounds) = locate(&id, cx)?;
            let at = bounds.center();
            on_any(handle, cx, |window, cx| move_to(window, at, cx))?;
            Ok(json!({ "x": f32::from(at.x), "y": f32::from(at.y) }))
        }
        "screenshot" => {
            let path = PathBuf::from(arg(command, 0, "an absolute path for the PNG")?);
            if !path.is_absolute() {
                return Err("the screenshot's path must be absolute".to_owned());
            }
            fresh_frame(window, cx).await?;
            let target = target_window(command, 1, window, cx)?;
            let image = on_any(target, cx, |window, _| window.render_to_image())?;
            let image = image.map_err(|e| format!("couldn't capture the window: {e:#}"))?;
            let (w, h) = (image.size().width.0, image.size().height.0);
            write_png(&path, image.as_bytes(), w, h)?;
            Ok(json!({ "path": path, "width": w, "height": h }))
        }
        "wait" => {
            let condition = Condition::parse(arg(command, 0, "a condition, like page==settings")?)?;
            let limit = cv_test_hooks::parse_duration(arg(command, 1, "a time limit, like 5s")?)?;
            let started = Instant::now();
            loop {
                // One look per drawn frame: the state, including what's on screen, as of that frame.
                fresh_frame(window, cx).await?;
                let state = current_state(window, cx)?;
                if condition.holds(&state) {
                    let waited = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    return Ok(json!({ "waited_ms": waited }));
                }
                if started.elapsed() >= limit {
                    return Err(format!(
                        "{} wasn't met within {limit:?}; the state: {state}",
                        command.args[0]
                    ));
                }
            }
        }
        "quit" => Ok(json!("quitting")),
        name => match name.split_once('.') {
            Some((feature, cmd)) => feature_command(feature, cmd, &command.args, cx),
            None => Err(format!(
                "unknown command {name:?}: ping, state, key, type, click, hover, drag, release, menu, bounds, screenshot, wait, quit, or <feature>.<command>"
            )),
        },
    }
}

fn feature_command(feature: &str, cmd: &str, args: &[String], cx: &mut AsyncApp) -> Result<Value, String> {
    cx.update(|cx| {
        let found: Option<Rc<dyn Feature>> = crate::started_features(cx).into_iter().find(|f| f.id() == feature);
        let f = found.ok_or_else(|| format!("no feature {feature:?} in this build"))?;
        f.hook_command(cmd, args, cx)
            .unwrap_or_else(|| Err(format!("{feature} has no command {cmd:?}")))
    })
}

/// Runs `f` on the window, without leasing its root view (so input dispatched in `f` can reach the shell's own
/// handlers).
fn on_window<R>(
    window: WindowHandle<Shell>,
    cx: &mut AsyncApp,
    f: impl FnOnce(&mut gpui::Window, &mut App) -> R,
) -> Result<R, String> {
    cx.update_window(window.into(), |_, w, cx| f(w, cx))
        .map_err(|_| "the window is gone".to_owned())
}

/// `bounds <id>`: where the element is drawn, in its window (to check layouts: nothing spilling out of its box).
async fn bounds_command(command: &Command, window: WindowHandle<Shell>, cx: &mut AsyncApp) -> Result<Value, String> {
    let id = arg(command, 0, "an element id")?.to_owned();
    fresh_frame(window, cx).await?;
    let (handle, b) = locate(&id, cx)?;
    let main = handle.window_id() == gpui::AnyWindowHandle::from(window).window_id();
    // The window holding it, on the screen: where a tool window opened.
    let frame = on_any(handle, cx, |window, _| window.window_bounds().get_bounds())?;
    Ok(json!({
        "x": f32::from(b.origin.x),
        "y": f32::from(b.origin.y),
        "width": f32::from(b.size.width),
        "height": f32::from(b.size.height),
        "main_window": main,
        "window": [
            f32::from(frame.origin.x),
            f32::from(frame.origin.y),
            f32::from(frame.size.width),
            f32::from(frame.size.height),
        ],
    }))
}

/// The window a command acts in: the one holding the element named by argument `i` if given (a panel's own window),
/// else the main window.
fn target_window(
    command: &Command,
    i: usize,
    window: WindowHandle<Shell>,
    cx: &mut AsyncApp,
) -> Result<gpui::AnyWindowHandle, String> {
    match command.args.get(i) {
        Some(id) => Ok(locate(id, cx)?.0),
        None => Ok(window.into()),
    }
}

/// Where the element `id` was last drawn, and the window it's in.
fn locate(id: &str, cx: &mut AsyncApp) -> Result<(gpui::AnyWindowHandle, gpui::Bounds<gpui::Pixels>), String> {
    cx.update(|cx| {
        let (window_id, bounds) = cv_ui::test_ids::find(cx, id)
            .ok_or_else(|| format!("no element {id:?} on screen (see \"elements\" in state)"))?;
        let handle = cx
            .windows()
            .into_iter()
            .find(|w| w.window_id() == window_id)
            .ok_or_else(|| format!("the window {id:?} was in is gone"))?;
        Ok((handle, bounds))
    })
}

/// Runs `f` in the window `handle`.
fn on_any<R>(
    handle: gpui::AnyWindowHandle,
    cx: &mut AsyncApp,
    f: impl FnOnce(&mut gpui::Window, &mut App) -> R,
) -> Result<R, String> {
    cx.update_window(handle, |_, w, cx| f(w, cx))
        .map_err(|_| "the window is gone".to_owned())
}

/// The app's state as the hooks see it (callers wait for a fresh frame first, so `elements` is what's on screen).
fn current_state(handle: WindowHandle<Shell>, cx: &mut AsyncApp) -> Result<Value, String> {
    // Fetched first: while `on_window` runs, the window is out of the app and can't be looked up.
    let shell = cx
        .update(|cx| handle.entity(cx))
        .map_err(|_| "the window is gone".to_owned())?;
    on_window(handle, cx, |window, cx| {
        let size = window.viewport_size();
        let shell = shell.read(cx);
        let features: serde_json::Map<String, Value> = crate::started_features(cx)
            .iter()
            .map(|f| (f.id().to_owned(), f.hook_state(cx).unwrap_or(Value::Null)))
            .collect();
        Ok(json!({
            "page": shell.page_name(),
            "window": {
                "width": f32::from(size.width),
                "height": f32::from(size.height),
                "on_top": window.is_always_on_top(),
            },
            "toast": shell.toast(cx),
            "menu_bar": shell.menu_bar_state(cx),
            "dock": shell.dock_state(window, cx),
            "elements": cv_ui::test_ids::on_screen(cx),
            "features": features,
        }))
    })?
}

/// Brings the window forward (two app instances side by side: the one behind doesn't draw), then waits for a frame
/// from it.
async fn activate_command(window: WindowHandle<Shell>, cx: &mut AsyncApp) -> Result<Value, String> {
    on_window(window, cx, |window, _| window.activate_window())?;
    fresh_frame(window, cx).await?;
    Ok(Value::Null)
}

/// `window <x> <y> <width> <height>` (points): moves and sizes the main window, to lay two apps side by side for one
/// screen capture (the sync measurement), then waits for a frame from it.
async fn window_command(command: &Command, window: WindowHandle<Shell>, cx: &mut AsyncApp) -> Result<Value, String> {
    let mut n = [0.0_f32; 4];
    for (i, v) in n.iter_mut().enumerate() {
        *v = arg(command, i, "x y width height")?
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && (0.0..=20_000.0).contains(v))
            .ok_or_else(|| "expected four numbers: x y width height".to_owned())?;
    }
    let bounds = gpui::Bounds::new(
        gpui::point(gpui::px(n[0]), gpui::px(n[1])),
        gpui::size(gpui::px(n[2]), gpui::px(n[3])),
    );
    on_window(window, cx, |window, _| window.set_bounds(bounds, None))?;
    fresh_frame(window, cx).await?;
    Ok(Value::Null)
}

/// Waits until the window has drawn a frame that started after this call.
async fn fresh_frame(window: WindowHandle<Shell>, cx: &mut AsyncApp) -> Result<(), String> {
    let (tx, rx) = async_channel::bounded::<()>(1);
    on_window(window, cx, |window, _| {
        window.refresh();
        // A next-frame callback runs before that frame draws, so the second one runs after it has.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |_, _| {
                let _ = tx.try_send(());
            });
        });
    })
    .map_err(|_| "the window is gone".to_owned())?;
    let timer = cx.background_executor().timer(FRAME_WAIT);
    let drawn = futures_lite::future::or(async { rx.recv().await.is_ok() }, async {
        timer.await;
        false
    })
    .await;
    if drawn {
        Ok(())
    } else {
        Err(format!("the window didn't draw within {FRAME_WAIT:?} (is it hidden?)"))
    }
}

/// Moves the pointer to `at`, presses and releases the left button there.
/// Moves the pointer to `at`, as the mouse would (what's under it shows its hover state and, after a moment, its
/// tooltip).
/// `drag <id> <dx> <dy>`.
async fn drag_command(command: &Command, window: WindowHandle<Shell>, cx: &mut AsyncApp) -> Result<Value, String> {
    let id = arg(command, 0, "an element id")?.to_owned();
    let by = |i: usize, what: &str| -> Result<f32, String> {
        arg(command, i, what)?
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("drag takes {what} in pixels"))
    };
    let (dx, dy) = (by(1, "dx")?, by(2, "dy")?);
    // `hold`: the button stays down at the end (a drag in progress), until `release`.
    let hold = command.args.get(3).is_some_and(|a| a == "hold");
    fresh_frame(window, cx).await?;
    let (handle, bounds) = locate(&id, cx)?;
    let from = bounds.center();
    let to = Point::new(from.x + gpui::px(dx), from.y + gpui::px(dy));
    on_any(handle, cx, |window, cx| drag(window, from, to, hold, cx))?;
    Ok(json!({ "x": f32::from(to.x), "y": f32::from(to.y) }))
}

/// `release <id> [dx]`: the button comes up over the element (its centre, moved by `dx`), ending a held drag.
async fn release_command(command: &Command, window: WindowHandle<Shell>, cx: &mut AsyncApp) -> Result<Value, String> {
    let id = arg(command, 0, "an element id")?.to_owned();
    let dx = command
        .args
        .get(1)
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    fresh_frame(window, cx).await?;
    let (handle, bounds) = locate(&id, cx)?;
    let at = Point::new(bounds.center().x + gpui::px(dx), bounds.center().y);
    on_any(handle, cx, |window, cx| {
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
    })?;
    Ok(Value::Null)
}

/// `menu <path>`.
fn menu_command(command: &Command, window: WindowHandle<Shell>, cx: &mut AsyncApp) -> Result<Value, String> {
    let path = arg(command, 0, "a menu path, like Playback/Stop")?.to_owned();
    on_window(window, cx, |window, cx| -> Result<Value, String> {
        let menus = cx.get_menus().ok_or("no menu bar")?;
        let action =
            find_menu_action(&menus, &path).ok_or_else(|| format!("no menu item {path:?} (or it's greyed)"))?;
        window.dispatch_action(action, cx);
        Ok(json!({ "ran": path }))
    })?
}

/// The action of the menu bar item at `path` (menu, submenus, item, by name), unless it's greyed.
fn find_menu_action(menus: &[gpui::Menu], path: &str) -> Option<Box<dyn gpui::Action>> {
    let mut parts = path.split('/');
    let first = parts.next()?;
    let mut items = &menus.iter().find(|m| m.name == first)?.items;
    let mut part = parts.next()?;
    loop {
        let item = items.iter().find(|i| match i {
            gpui::MenuItem::Action { name, .. } => name == part,
            gpui::MenuItem::Submenu(m) => m.name == part,
            _ => false,
        })?;
        match item {
            gpui::MenuItem::Action { action, disabled, .. } => return (!disabled).then(|| action.boxed_clone()),
            gpui::MenuItem::Submenu(m) => {
                items = &m.items;
                part = parts.next()?;
            }
            _ => return None,
        }
    }
}

fn move_to(window: &mut gpui::Window, at: Point<gpui::Pixels>, cx: &mut App) {
    window.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position: at,
            pressed_button: None,
            modifiers: Modifiers::default(),
        }),
        cx,
    );
}

fn drag(window: &mut gpui::Window, from: Point<gpui::Pixels>, to: Point<gpui::Pixels>, hold: bool, cx: &mut App) {
    const STEPS: u8 = 10;
    let modifiers = Modifiers::default();
    move_to(window, from, cx);
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: from,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    for step in 1..=STEPS {
        let share = f32::from(step) / f32::from(STEPS);
        let at = Point::new(from.x + (to.x - from.x) * share, from.y + (to.y - from.y) * share);
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: at,
                pressed_button: Some(MouseButton::Left),
                modifiers,
            }),
            cx,
        );
    }
    if hold {
        return;
    }
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: to,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
}

fn click(window: &mut gpui::Window, at: Point<gpui::Pixels>, cx: &mut App) {
    let modifiers = Modifiers::default();
    move_to(window, at, cx);
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
}

/// Writes BGRA pixels as a PNG, atomically.
fn write_png(path: &Path, bgra: &[u8], width: i32, height: i32) -> Result<(), String> {
    let (w, h) = (
        u32::try_from(width).map_err(|_| "bad width".to_owned())?,
        u32::try_from(height).map_err(|_| "bad height".to_owned())?,
    );
    let (pixels, _) = bgra.as_chunks::<4>();
    let rgba: Vec<u8> = pixels.iter().flat_map(|&[b, g, r, a]| [r, g, b, a]).collect();
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&rgba).map_err(|e| e.to_string())?;
    }
    cv_core::fs::write_atomic(path, &bytes).map_err(|e| e.to_string())
}
