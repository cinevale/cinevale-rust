//! Cinevale: a video player whose other parts (the library, rooms, torrents...) are build features.
//!
//! The app binary. Start-up runs in a fixed order (`foundation/PLAN.md` §3.7): the home folder → one copy per home →
//! the log → settings → the window. Quitting runs it backwards: the single-copy listener stops and removes its
//! socket, then the log is flushed.

#[cfg(feature = "demo")]
mod demo;
#[cfg(all(feature = "demo", feature = "test-hooks"))]
mod demo_media;
mod features;
#[cfg(feature = "test-hooks")]
mod hooks;
mod instance;
mod logging;
mod menu_bar;
mod settings_page;
mod shell;
#[cfg(unix)]
mod signals;

use std::process::ExitCode;
use std::rc::Rc;

use cv_app_api::{Db, Feature, Net, Services};
use cv_core::home::AppHome;
use cv_core::settings::{Secrets, Settings};
use gpui::{
    App, Bounds, Focusable, Global, SharedString, Subscription, Task, WindowBounds, WindowHandle, WindowOptions,
    prelude::*, px, size,
};

use crate::instance::{Claim, Request};
use crate::settings_page::SettingsPage;
use crate::shell::{Quit, Shell};

/// What the app owns for its whole run, taken out and dropped first at quit.
struct AppState {
    /// Quitting when the system asks (SIGTERM, SIGINT, SIGHUP); stopped first at quit.
    #[cfg(unix)]
    _signals: Option<signals::Signals>,
    /// Opening the window, then bringing it forward when a later start asks.
    _startup: Task<()>,
    /// Quit when the last window closes; run the quit order.
    _subscriptions: Vec<Subscription>,
    /// The single-copy listener: dropping it stops its thread and removes the socket.
    _instance: Option<instance::Listener>,
    /// The features that started, stopped in reverse order at quit.
    features: Vec<Rc<dyn Feature>>,
    /// Their services, alive for the whole run.
    _services: Services,
    /// The async runtime: shut down (bounded) after the features stop, before the database closes.
    runtime: Option<tokio::runtime::Runtime>,
    /// The HTTP client, on that runtime.
    _net: Option<Net>,
    /// The database, closed after the features and the runtime stop.
    db: Option<Db>,
    /// The test hooks, once the window is open; stopped first at quit.
    #[cfg(feature = "test-hooks")]
    hooks: Option<hooks::Hooks>,
}

/// The features that started (for the test hooks).
#[cfg(feature = "test-hooks")]
fn started_features(cx: &App) -> Vec<Rc<dyn Feature>> {
    cx.try_global::<AppState>()
        .map_or_else(Vec::new, |s| s.features.clone())
}

impl Global for AppState {}

/// What `main` sets up before GPUI starts, handed to [`run_app`].
struct Boot {
    home: AppHome,
    settings: Settings,
    secrets: Secrets,
    /// The features built in.
    built: Vec<Rc<dyn Feature>>,
    /// The database, if it opened.
    db: Option<Db>,
    /// The async runtime (network, and later torrents and rooms).
    runtime: tokio::runtime::Runtime,
    listener: Option<instance::Listener>,
    problems: Vec<SharedString>,
    /// `--settings`: open Settings at start (for screenshots, until the test hooks can).
    start_in_settings: bool,
    /// `--page <id>`: open a feature's page at start (likewise).
    start_page: Option<String>,
}

fn main() -> ExitCode {
    let home = match AppHome::open() {
        Ok(home) => home,
        Err(e) => {
            eprintln!("Cinevale can't start: {e}.");
            return ExitCode::FAILURE;
        }
    };
    let listener = match instance::claim(&home) {
        Ok(Claim::Second) => return ExitCode::SUCCESS,
        Ok(Claim::First(listener)) => Some(listener),
        Err(e) => {
            // Two copies on one home is risky, not dangerous: every file is written whole.
            eprintln!("Cinevale couldn't check for another running copy ({e}); starting anyway.");
            None
        }
    };
    if let Err(e) = logging::init(&home.root().join("logs")) {
        eprintln!("Cinevale can't write its log ({e}); carrying on without it.");
    }
    log::info!("Cinevale {} starting", env!("CARGO_PKG_VERSION"));

    let settings = Settings::load(&home);
    let secrets = Secrets::load(&home);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .thread_name("cinevale-async")
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("Cinevale can't start: no async runtime ({e}).");
            return ExitCode::FAILURE;
        }
    };
    let mut problems: Vec<SharedString> = Vec::new();
    if let Some(why) = settings.read_only() {
        log::warn!("settings: {why}");
        problems.push(why.to_string().into());
    }
    // The database, with every built feature's migrations: before the window, since opening may migrate.
    let built = features::built();
    let db = match Db::open(&home.root().join("library.db"), &features::migrations(&built)) {
        Ok(db) => Some(db),
        Err(e) => {
            log::warn!("{e}");
            problems.push(e.to_string().into());
            None
        }
    };
    let args: Vec<String> = std::env::args().collect();
    let boot = Boot {
        start_in_settings: args.iter().any(|a| a == "--settings"),
        start_page: args
            .iter()
            .position(|a| a == "--page")
            .and_then(|i| args.get(i + 1))
            .cloned(),
        home,
        settings,
        secrets,
        built,
        runtime,
        db,
        listener,
        problems,
    };
    gpui_platform::application()
        .with_assets(cv_ui::Assets)
        .run(move |cx: &mut App| run_app(boot, cx));
    ExitCode::SUCCESS
}

/// Everything inside GPUI: the look, the features, the window, and the quit order.
fn run_app(boot: Boot, cx: &mut App) {
    let Boot {
        home,
        mut settings,
        mut secrets,
        built,
        runtime,
        db,
        listener,
        mut problems,
        start_in_settings,
        start_page,
    } = boot;
    if let Err(e) = cv_ui::init(cx) {
        // The app still works in the system font.
        log::warn!("the UI font couldn't be loaded: {e:#}");
    }
    shell::bind_keys(cx);
    cx.on_action(|_: &Quit, cx| cx.quit());

    let net = match Net::new(runtime.handle().clone()) {
        Ok(net) => Some(net),
        Err(e) => {
            log::warn!("{e}");
            problems.push(e.to_string().into());
            None
        }
    };
    let started = features::start(
        &built,
        &home,
        &mut settings,
        &mut secrets,
        db.as_ref(),
        net.as_ref(),
        runtime.handle(),
        cx,
    );
    problems.extend(started.problems);
    // Features read and save their own sections from here on (their Settings tabs).
    cx.set_global(cv_app_api::AppSettings::new(settings));
    let ui = started.ui;
    let home_text: SharedString = home.root().display().to_string().into();
    let settings_page = cx.new(|_| SettingsPage::new(home_text, ui.settings_tabs, problems));
    let (pages, buttons, overlays, menus, dock) = (ui.pages, ui.header_buttons, ui.overlays, ui.menus, ui.dock);

    let bounds = Bounds::centered(None, size(px(1024.0), px(640.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Maximized(bounds)),
        // The app's name in the title bar, as the C++ app's window (`Main.qml` title).
        titlebar: Some(gpui::TitlebarOptions {
            title: Some("Cinevale".into()),
            ..Default::default()
        }),
        // GPUI caps unfocused windows at ~30 fps; video must keep the display's rate.
        inactive_frame_interval: None,
        ..WindowOptions::default()
    };
    let opening = cx.open_window(options, move |window, cx| {
        let shell = cx.new(|cx| {
            let ids: Vec<&'static str> = pages.iter().map(|p| p.id).collect();
            let mut shell = Shell::new(settings_page, pages, buttons, overlays, menus, dock, cx);
            shell.install_menus(cx);
            if start_in_settings {
                shell.show(shell::Page::Settings, cx);
            }
            if let Some(id) = start_page
                .as_deref()
                .and_then(|want| ids.into_iter().find(|id| *id == want))
            {
                shell.show(shell::Page::Feature(id), cx);
            }
            shell
        });
        let focus = shell.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        shell
    });

    let requests = listener.as_ref().map(instance::Listener::requests);
    let startup = after_window_opens(
        opening,
        requests,
        #[cfg(feature = "test-hooks")]
        (home.clone(), runtime.handle().clone()),
        cx,
    );

    let subscriptions = quit_hooks(cx);
    #[cfg(unix)]
    let signals = signals::listen(runtime.handle(), cx)
        .inspect_err(|e| log::warn!("quitting on signals isn't set up ({e}); kill ends the app without its quit order"))
        .ok();
    cx.set_global(AppState {
        #[cfg(unix)]
        _signals: signals,
        _startup: startup,
        _subscriptions: subscriptions,
        _instance: listener,
        features: started.features,
        _services: started.services,
        runtime: Some(runtime),
        _net: net,
        db,
        #[cfg(feature = "test-hooks")]
        hooks: None,
    });
    cx.activate(true);
}

/// Quitting: when the player's window closes, and the quit order (the features in reverse start order, the runtime, the
/// database, then the app's tasks, the single-copy listener and the log).
fn quit_hooks(cx: &mut App) -> Vec<Subscription> {
    vec![
        // Closing the main window quits (until a feature, like the tray, keeps the app running); the windows it
        // opened (Equalizer, Adjust Image, Playlist, Messages) go with it rather than keep the app, and the player,
        // running unseen.
        cx.on_window_closed(|cx, _| {
            if !cx.windows().iter().any(|w| w.downcast::<Shell>().is_some()) {
                cx.quit();
            }
        }),
        cx.on_app_quit(|cx| {
            // The quit order: the features in reverse start order, the runtime, the database, then the app's
            // tasks and the single-copy listener, then the log.
            if cx.has_global::<AppState>() {
                let state = cx.remove_global::<AppState>();
                features::shut_down(&state.features, cx);
                let mut state = state;
                #[cfg(feature = "test-hooks")]
                if let Some(hooks) = state.hooks.take() {
                    hooks.remove_files();
                }
                if let Some(rt) = state.runtime.take() {
                    // Network requests in flight are abandoned; nothing waits on them any more.
                    rt.shutdown_timeout(std::time::Duration::from_secs(2));
                }
                if let Some(db) = &state.db
                    && !db.close()
                {
                    log::warn!("the database didn't close in time");
                }
                drop(state);
            }
            log::info!("Cinevale quitting");
            logging::shutdown();
            async {}
        }),
    ]
}

/// Waits for the window, then (in `test-hooks` builds) starts the hooks on it, then brings it forward whenever a
/// later start asks.
fn after_window_opens(
    opening: Task<gpui::Result<WindowHandle<Shell>>>,
    requests: Option<async_channel::Receiver<Request>>,
    #[cfg(feature = "test-hooks")] hooks: (AppHome, tokio::runtime::Handle),
    cx: &mut App,
) -> Task<()> {
    cx.spawn(async move |cx| {
        let window = match opening.await {
            Ok(window) => window,
            Err(e) => {
                // No window means nothing to show: say why and leave rather than run on invisible.
                log::error!("the window couldn't open: {e:#}");
                eprintln!("Cinevale couldn't open its window: {e:#}");
                cx.update(|cx| cx.quit());
                return;
            }
        };
        #[cfg(feature = "test-hooks")]
        cx.update(|cx| hooks::start_for(&hooks.0, &hooks.1, window, cx));
        // A later start asked to see this copy: bring its window to the front.
        let Some(requests) = requests else { return };
        while let Ok(Request::Show) = requests.recv().await {
            if window.update(cx, |_, window, _| window.activate_window()).is_err() {
                break;
            }
            cx.update(|cx| cx.activate(true));
        }
    })
}
