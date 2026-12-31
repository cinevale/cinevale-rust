//! Cinevale: a video player whose other parts (the library, rooms, torrents...) are build features.
//!
//! This is the app binary. It opens the main window; the shared crates and the features are wired in here as they
//! land (see `communications/plans/app/foundation/PLAN.md`).

use gpui::{
    App, Bounds, Context, Global, IntoElement, Render, Task, Window, WindowBounds, WindowOptions, div, prelude::*, px,
    size,
};

/// The main window's root view. Empty until the shell (header, stage, Settings) lands.
struct MainWindow;

impl Render for MainWindow {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // The page: deep indigo at the top fading into a dark blue-grey, until cv-ui's theme holds these colours.
        div().size_full().bg(gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(gpui::rgb(0x1e_1b4b), 0.),
            gpui::linear_color_stop(gpui::rgb(0x11_1827), 0.6),
        ))
    }
}

/// Owns the task that waits for the main window to open, so it isn't detached (AGENTS.md section 6): it lives as
/// long as the app and is dropped with it.
struct Startup(#[allow(dead_code, reason = "held only to own the task")] Task<()>);

impl Global for Startup {}

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1024.0), px(640.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Maximized(bounds)),
            // GPUI caps unfocused windows at ~30 fps; video must keep the display's rate.
            inactive_frame_interval: None,
            ..WindowOptions::default()
        };
        let opening = cx.open_window(options, |_window, cx| cx.new(|_cx| MainWindow));
        let startup = cx.spawn(async move |cx| {
            if let Err(error) = opening.await {
                // No window means nothing to show: say why and leave rather than run on invisible.
                eprintln!("Cinevale couldn't open its window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        });
        cx.set_global(Startup(startup));
        cx.activate(true);
    });
}
