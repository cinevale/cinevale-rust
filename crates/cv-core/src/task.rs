//! Owned background work (AGENTS.md section 6): every thread has an owner that stops and joins it, so nothing runs
//! on after the owner is gone.
//!
//! This is for blocking work on its own thread (file walks, hashing, copies). Async work is owned the same way by the
//! crates that run the async runtime.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// A shared "please stop" flag. Long work checks it between steps (each chunk of a copy, each folder of a walk).
#[derive(Debug, Clone, Default)]
pub struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    /// A flag that isn't set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks the work to stop. Idempotent.
    pub fn stop(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Whether stopping was asked for.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// A thread that couldn't be started.
#[derive(Debug, thiserror::Error)]
#[error("couldn't start the thread {name}: {source}")]
pub struct SpawnError {
    name: String,
    source: std::io::Error,
}

struct Owned {
    name: String,
    stop: StopFlag,
    handle: JoinHandle<()>,
    done: mpsc::Receiver<()>,
}

/// The threads one owner runs. Dropping it (or calling [`Tasks::shutdown`]) asks every thread to stop and joins
/// those that finish within the bound.
pub struct Tasks {
    threads: Vec<Owned>,
    bound: Duration,
}

impl Tasks {
    /// No threads yet; on shutdown, threads get `bound` in total to finish.
    #[must_use]
    pub fn new(bound: Duration) -> Self {
        Self {
            threads: Vec::new(),
            bound,
        }
    }

    /// Starts `work` on a named thread, with its own stop flag. Finished threads are joined first, so a long-lived
    /// owner doesn't collect handles.
    ///
    /// # Errors
    /// [`SpawnError`] when the system can't start a thread.
    pub fn spawn(&mut self, name: &str, work: impl FnOnce(StopFlag) + Send + 'static) -> Result<StopFlag, SpawnError> {
        self.reap();
        let stop = StopFlag::new();
        let (tx, done) = mpsc::sync_channel(1);
        let flag = stop.clone();
        let handle = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                work(flag);
                // The owner may already be gone; then nobody waits for this.
                let _ = tx.try_send(());
            })
            .map_err(|source| SpawnError {
                name: name.to_owned(),
                source,
            })?;
        self.threads.push(Owned {
            name: name.to_owned(),
            stop: stop.clone(),
            handle,
            done,
        });
        Ok(stop)
    }

    /// How many threads are still running.
    #[must_use]
    pub fn running(&self) -> usize {
        self.threads.iter().filter(|t| !t.handle.is_finished()).count()
    }

    /// Joins the threads that have finished.
    fn reap(&mut self) {
        let (finished, running): (Vec<_>, Vec<_>) = std::mem::take(&mut self.threads)
            .into_iter()
            .partition(|t| t.handle.is_finished());
        self.threads = running;
        for t in finished {
            join(t);
        }
    }

    /// Asks every thread to stop, then waits up to the bound for them, joining each that finishes. Returns the names
    /// of threads still running at the bound (they can't be killed; the caller reports them).
    pub fn shutdown(&mut self) -> Vec<String> {
        for t in &self.threads {
            t.stop.stop();
        }
        let deadline = Instant::now() + self.bound;
        let mut stragglers = Vec::new();
        for t in std::mem::take(&mut self.threads) {
            let left = deadline.saturating_duration_since(Instant::now());
            // A thread that panicked drops its sender without sending: that counts as finished too.
            let finished = !matches!(t.done.recv_timeout(left), Err(mpsc::RecvTimeoutError::Timeout));
            if finished {
                join(t);
            } else {
                stragglers.push(t.name);
            }
        }
        stragglers
    }
}

fn join(t: Owned) {
    // A panic in a worker has already been reported by the panic hook; joining only collects the thread.
    let _ = t.handle.join();
}

impl Drop for Tasks {
    fn drop(&mut self) {
        let stragglers = self.shutdown();
        if !stragglers.is_empty() {
            eprintln!("threads still running at shutdown: {}", stragglers.join(", "));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn dropping_the_owner_stops_and_joins_its_threads() {
        let (tx, rx) = channel();
        {
            let mut tasks = Tasks::new(Duration::from_secs(5));
            tasks
                .spawn("worker", move |stop| {
                    while !stop.is_stopped() {
                        thread::park_timeout(Duration::from_millis(5));
                    }
                    tx.send("stopped").unwrap();
                })
                .unwrap();
            assert_eq!(tasks.running(), 1);
        }
        // The drop above returned only after the thread finished, so its message is already there.
        assert_eq!(rx.try_recv(), Ok("stopped"));
    }

    #[test]
    fn a_thread_that_ignores_stop_is_reported_at_the_bound() {
        let release = StopFlag::new();
        let r = release.clone();
        let mut tasks = Tasks::new(Duration::from_millis(50));
        tasks
            .spawn("stubborn", move |_stop| {
                while !r.is_stopped() {
                    thread::park_timeout(Duration::from_millis(5));
                }
            })
            .unwrap();
        assert_eq!(tasks.shutdown(), vec!["stubborn".to_owned()]);
        release.stop();
    }

    #[test]
    fn a_panicking_thread_counts_as_finished() {
        let mut tasks = Tasks::new(Duration::from_secs(5));
        tasks.spawn("panics", |_stop| panic!("test panic")).unwrap();
        assert_eq!(tasks.shutdown(), Vec::<String>::new());
    }

    #[test]
    fn finished_threads_are_joined_when_new_ones_start() {
        let mut tasks = Tasks::new(Duration::from_secs(5));
        let (tx, rx) = channel();
        tasks.spawn("first", move |_| tx.send(()).unwrap()).unwrap();
        rx.recv().unwrap();
        while tasks.running() != 0 {
            thread::yield_now();
        }
        tasks.spawn("second", |_| {}).unwrap();
        assert!(tasks.threads.len() <= 2);
        assert!(tasks.threads.iter().all(|t| t.name != "first"));
    }
}
