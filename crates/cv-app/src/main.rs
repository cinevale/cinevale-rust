//! Cinevale: a video player whose other parts (the library, rooms, torrents...) are build features.
//!
//! The app binary. Start-up runs in a fixed order (`foundation/PLAN.md` §3.7): the home folder → one copy per home →
//! the log → settings → the window. Quitting runs it backwards: the single-copy listener stops and removes its
//! socket, then the log is flushed.

mod instance;
mod logging;
mod settings_page;
mod shell;

use std::process::ExitCode;

use cv_core::home::AppHome;
use cv_core::settings::Settings;
use gpui::{
    App, Bounds, Focusable, Global, SharedString, Subscription, Task, WindowBounds, WindowOptions, prelude::*, px, size,
};

use crate::instance::{Claim, Request};
use crate::settings_page::SettingsPage;
use crate::shell::{Quit, Shell};

/// What the app owns for its whole run, taken out and dropped first at quit.
struct AppState {
    /// Opening the window, then bringing it forward when a later start asks.
    _startup: Task<()>,
    /// Quit when the last window closes; run the quit order.
    _subscriptions: Vec<Subscription>,
    /// The single-copy listener: dropping it stops its thread and removes the socket.
    _instance: Option<instance::Listener>,
}

impl Global for AppState {}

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
    let mut problems: Vec<SharedString> = Vec::new();
    if let Some(why) = settings.read_only() {
        log::warn!("settings: {why}");
        problems.push(why.to_string().into());
    }
    let home_text: SharedString = home.root().display().to_string().into();
    // Opens Settings at start (for screenshots, until the test hooks can open it).
    let start_in_settings = std::env::args().any(|a| a == "--settings");

    gpui_platform::application()
        .with_assets(cv_ui::Assets)
        .run(move |cx: &mut App| {
            if let Err(e) = cv_ui::init(cx) {
                // The app still works in the system font.
                log::warn!("the UI font couldn't be loaded: {e:#}");
            }
            shell::bind_keys(cx);
            cx.on_action(|_: &Quit, cx| cx.quit());

            let bounds = Bounds::centered(None, size(px(1024.0), px(640.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Maximized(bounds)),
                // GPUI caps unfocused windows at ~30 fps; video must keep the display's rate.
                inactive_frame_interval: None,
                ..WindowOptions::default()
            };
            let settings_page = cx.new(|_| SettingsPage::new(home_text, problems));
            let opening = cx.open_window(options, move |window, cx| {
                let shell = cx.new(|cx| {
                    let mut shell = Shell::new(settings_page, cx);
                    if start_in_settings {
                        shell.show(shell::Page::Settings, cx);
                    }
                    shell
                });
                let focus = shell.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                shell
            });

            let requests = listener.as_ref().map(instance::Listener::requests);
            let startup = cx.spawn(async move |cx| {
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
                // A later start asked to see this copy: bring its window to the front.
                let Some(requests) = requests else { return };
                while let Ok(Request::Show) = requests.recv().await {
                    if window.update(cx, |_, window, _| window.activate_window()).is_err() {
                        break;
                    }
                    cx.update(|cx| cx.activate(true));
                }
            });

            let subscriptions = vec![
                // Closing the last window quits (until a feature, like the tray, keeps the app running).
                cx.on_window_closed(|cx, _| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                }),
                cx.on_app_quit(|cx| {
                    // The quit order: the app's tasks and the single-copy listener first, then the log.
                    if cx.has_global::<AppState>() {
                        drop(cx.remove_global::<AppState>());
                    }
                    log::info!("Cinevale quitting");
                    logging::shutdown();
                    async {}
                }),
            ];
            cx.set_global(AppState {
                _startup: startup,
                _subscriptions: subscriptions,
                _instance: listener,
            });
            cx.activate(true);
        });
    ExitCode::SUCCESS
}
