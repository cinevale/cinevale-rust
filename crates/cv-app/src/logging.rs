//! The app's log: `<home>/logs/cinevale.log`, one line per message (the app's own at the chosen level, other
//! libraries' warnings and errors only), every line scrubbed (secrets and URL query values hidden, AGENTS.md
//! section 5), rotated at [`MAX_LOG_BYTES`] keeping one previous file.
//!
//! Messages go to a writer thread through a bounded queue, so logging never makes the UI thread wait on the disk.
//! When the queue is full the newest messages are dropped and counted (a flood mustn't slow the app); the count is
//! written once there's room.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::{SystemTime, UNIX_EPOCH};

use cv_core::error::scrub;
use cv_core::time::{Date, UnixMillis};

/// The log file rotates when it passes this size.
pub const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;

/// Messages waiting for the writer thread at most.
const QUEUE: usize = 1024;

/// A log file that rotates: `name` and `name.1`.
pub struct LogFile {
    path: PathBuf,
    file: File,
    size: u64,
    max: u64,
}

impl LogFile {
    /// Opens (appending, owner-only) the log at `path`.
    ///
    /// # Errors
    /// When the file can't be opened.
    pub fn open(path: PathBuf, max: u64) -> io::Result<Self> {
        let file = open_append(&path)?;
        let size = file.metadata()?.len();
        Ok(Self { path, file, size, max })
    }

    /// Appends one line, rotating first if it would pass the limit.
    ///
    /// # Errors
    /// When writing or rotating fails.
    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        let len = line.len() as u64 + 1;
        if self.size > 0 && self.size + len > self.max {
            self.rotate()?;
        }
        self.file.write_all(line.as_bytes())?;
        self.file.write_all(b"\n")?;
        self.size += len;
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        let mut old = self.path.clone().into_os_string();
        old.push(".1");
        // The log and its previous file are ours: created here, in the app's home.
        std::fs::rename(&self.path, PathBuf::from(old))?;
        self.file = open_append(&self.path)?;
        self.size = 0;
        Ok(())
    }

    /// Flushes to disk.
    ///
    /// # Errors
    /// When syncing fails.
    pub fn sync(&mut self) -> io::Result<()> {
        self.file.flush()?;
        self.file.sync_data()
    }
}

/// The logs folder, owner-only like everything in the home.
#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    // A folder made before (or by hand) with looser rights is tightened.
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(unix)]
fn open_append(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new().create(true).append(true).mode(0o600).open(path)
}

#[cfg(not(unix))]
fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// Whether a message is logged: the app's own code at the chosen level, other libraries only warnings and errors
/// (they're chatty: zbus logs every handshake at info).
#[must_use]
pub fn allowed(target: &str, level: log::Level, max: log::LevelFilter) -> bool {
    let ours = target == "cinevale" || target.starts_with("cinevale::") || target.starts_with("cv_");
    level <= max && (ours || level <= log::Level::Warn)
}

/// One log line: `2026-12-31T07:00:00.123Z INFO target: message`, scrubbed, on one line.
#[must_use]
pub fn format_line(at: UnixMillis, level: log::Level, target: &str, message: &str) -> String {
    let date = Date::from_unix_utc(at).map_or_else(|| "????-??-??".to_owned(), |d| d.to_string());
    let ms = at.0.rem_euclid(86_400_000);
    let (h, m, s, frac) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    let one_line = message.replace(['\n', '\r'], " ");
    format!(
        "{date}T{h:02}:{m:02}:{s:02}.{frac:03}Z {level} {target}: {}",
        scrub(&one_line, &[])
    )
}

enum Msg {
    Line(String),
    Flush(SyncSender<()>),
}

struct Logger {
    queue: SyncSender<Msg>,
    dropped: std::sync::atomic::AtomicU64,
    level: log::LevelFilter,
}

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        allowed(metadata.target(), metadata.level(), self.level)
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
        let line = format_line(
            UnixMillis(now),
            record.level(),
            record.target(),
            &record.args().to_string(),
        );
        cv_core::recent_log::push(&line);
        if let Err(TrySendError::Full(_)) = self.queue.try_send(Msg::Line(line)) {
            self.dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn flush(&self) {
        let (tx, rx) = sync_channel(1);
        if self.queue.send(Msg::Flush(tx)).is_ok() {
            // The writer may have stopped; then there's nothing to wait for.
            let _ = rx.recv();
        }
    }
}

static LOGGER: std::sync::OnceLock<Logger> = std::sync::OnceLock::new();

fn writer(mut file: LogFile, rx: Receiver<Msg>) {
    for msg in rx {
        // A write that fails can't be logged; stderr is the last place to say so.
        match msg {
            Msg::Line(line) => {
                if let Some(n) = LOGGER
                    .get()
                    .map(|l| l.dropped.swap(0, std::sync::atomic::Ordering::Relaxed))
                    && n > 0
                    && let Err(e) = file.write_line(&format!("({n} log lines dropped: too many at once)"))
                {
                    eprintln!("log: {e}");
                }
                if let Err(e) = file.write_line(&line) {
                    eprintln!("log: {e}");
                }
            }
            Msg::Flush(done) => {
                if let Err(e) = file.sync() {
                    eprintln!("log: {e}");
                }
                let _ = done.send(());
            }
        }
    }
    let _ = file.sync();
}

/// Starts logging to `<logs>/cinevale.log`. `CINEVALE_LOG=debug` logs more. Logging works once: later calls fail.
///
/// # Errors
/// When the folder or file can't be made, or a logger is already set.
pub fn init(logs: &Path) -> io::Result<()> {
    create_private_dir(logs)?;
    let file = LogFile::open(logs.join("cinevale.log"), MAX_LOG_BYTES)?;
    let (queue, rx) = sync_channel(QUEUE);
    let level = match std::env::var("CINEVALE_LOG").as_deref() {
        Ok("debug") => log::LevelFilter::Debug,
        Ok("trace") => log::LevelFilter::Trace,
        _ => log::LevelFilter::Info,
    };
    let logger = LOGGER.get_or_init(|| Logger {
        queue,
        dropped: 0.into(),
        level,
    });
    log::set_logger(logger).map_err(|_| io::Error::other("a logger is already set"))?;
    log::set_max_level(level);
    // The writer waits on the queue for the whole run; `shutdown` flushes what's queued at quit.
    std::thread::Builder::new()
        .name("log writer".to_owned())
        .spawn(move || writer(file, rx))?;
    Ok(())
}

/// Flushes the log at quit. The writer thread ends with the process: the logger is a static that keeps its queue.
pub fn shutdown() {
    log::logger().flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_carry_utc_time_level_and_target_on_one_line() {
        let line = format_line(
            UnixMillis(1_798_699_654_123),
            log::Level::Warn,
            "cv_app",
            "first\nsecond",
        );
        assert_eq!(line, "2026-12-31T06:47:34.123Z WARN cv_app: first second");
    }

    #[test]
    fn other_libraries_log_only_warnings_and_errors() {
        use log::{Level, LevelFilter};
        assert!(allowed("cinevale::features", Level::Info, LevelFilter::Info));
        assert!(allowed("cv_core::settings", Level::Info, LevelFilter::Info));
        assert!(!allowed(
            "zbus::connection::handshake::common",
            Level::Info,
            LevelFilter::Info
        ));
        assert!(allowed("zbus::connection", Level::Warn, LevelFilter::Info));
        assert!(allowed("gpui", Level::Error, LevelFilter::Info));
        // Asking for more (CINEVALE_LOG=debug) shows more of ours, not the libraries' chatter.
        assert!(allowed("cinevale", Level::Debug, LevelFilter::Debug));
        assert!(!allowed("zbus", Level::Debug, LevelFilter::Debug));
        // Nothing passes the chosen level.
        assert!(!allowed("cinevale", Level::Debug, LevelFilter::Info));
        // A name that only starts like ours isn't ours.
        assert!(!allowed("cinevalex", Level::Info, LevelFilter::Info));
    }

    #[test]
    fn lines_are_scrubbed() {
        let line = format_line(
            UnixMillis(0),
            log::Level::Info,
            "net",
            "GET https://x.example/api?apikey=abc123 failed",
        );
        assert!(!line.contains("abc123"), "{line}");
    }

    #[test]
    fn the_file_rotates_keeping_one_previous() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cinevale.log");
        let mut log = LogFile::open(path.clone(), 30).unwrap();
        log.write_line("0123456789").unwrap();
        log.write_line("abcdefghij").unwrap();
        log.write_line("next file").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("cinevale.log.1")).unwrap(),
            "0123456789\nabcdefghij\n"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "next file\n");
        log.write_line("klmnopqrstuvwxyz0123").unwrap();
        // Rotating again replaces the previous file: one is kept.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("cinevale.log.1")).unwrap(),
            "next file\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_logs_folder_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o755)).unwrap();
        create_private_dir(&logs).unwrap();
        assert_eq!(std::fs::metadata(&logs).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn reopening_appends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cinevale.log");
        LogFile::open(path.clone(), 1000).unwrap().write_line("one").unwrap();
        LogFile::open(path.clone(), 1000).unwrap().write_line("two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
    }
}
