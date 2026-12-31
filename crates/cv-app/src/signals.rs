//! Quitting when the system asks (SIGTERM at logout or shutdown, SIGINT from Ctrl+C in a terminal, SIGHUP when the
//! terminal closes): the same ordered quit as Cmd/Ctrl+Q, so features stop and files close properly.
//!
//! Owner: `AppState` holds [`Signals`]; the listener runs on the app's tokio runtime (stopped with it at quit) and the
//! UI side is a GPUI task. If the quit doesn't finish, a second signal or [`GRACE`] ends the process anyway: a stuck
//! UI thread must never make the app impossible to stop.

use std::time::Duration;

use gpui::{App, Task};

/// How long the ordered quit may take after a signal before the process ends anyway.
pub const GRACE: Duration = Duration::from_secs(10);

/// The running signal handling.
pub struct Signals {
    listener: tokio::task::JoinHandle<()>,
    _quit: Task<()>,
}

impl Drop for Signals {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

/// Starts listening. Signals that arrive before this keep their default (the process ends).
///
/// # Errors
/// When the handlers can't be installed (the app then runs without them, and says so in its log).
pub fn listen(runtime: &tokio::runtime::Handle, cx: &mut App) -> std::io::Result<Signals> {
    use tokio::signal::unix::{SignalKind, signal};
    let _in_runtime = runtime.enter();
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut hup = signal(SignalKind::hangup())?;
    // One request is all it takes; more while quitting change nothing.
    let (tx, rx) = async_channel::bounded::<&'static str>(1);
    let listener = runtime.spawn(async move {
        let name = tokio::select! {
            _ = term.recv() => "SIGTERM",
            _ = int.recv() => "SIGINT",
            _ = hup.recv() => "SIGHUP",
        };
        let _ = tx.try_send(name);
        // The backstop: a second signal, or the quit taking too long, ends the process.
        let again = tokio::select! {
            _ = term.recv() => true,
            _ = int.recv() => true,
            _ = hup.recv() => true,
            () = tokio::time::sleep(GRACE) => false,
        };
        log::error!(
            "{}; ending now",
            if again {
                "a second signal arrived while quitting"
            } else {
                "quitting took too long after a signal"
            }
        );
        crate::logging::shutdown();
        std::process::exit(1);
    });
    let quit = cx.spawn(async move |cx| {
        if let Ok(name) = rx.recv().await {
            log::info!("{name}: quitting");
            cx.update(|cx| cx.quit());
        }
    });
    Ok(Signals { listener, _quit: quit })
}
