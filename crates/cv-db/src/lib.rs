//! The database (`foundation/PLAN.md` §3.4): SQLite in `<home>/library.db`, owned by one thread.
//!
//! - Every statement runs on the database thread, in the order sent: [`Db::call`] queues a closure and returns a
//!   future for its result, so the UI never waits on the disk. The queue is bounded ([`QUEUE`]): when it's full,
//!   callers wait (backpressure), nothing is dropped.
//! - At open: WAL, `foreign_keys=ON`, `synchronous=NORMAL`, owner-only file, a quick integrity check (a damaged file
//!   is refused, never repaired or overwritten), then the features' [`Migration`]s: each missing one runs in its own
//!   transaction and is recorded in `_migrations` only when it commits. Migrations from a feature this build
//!   doesn't have are left alone; a migration is never changed once merged.
//! - Statements are always parameterised (AGENTS.md section 5).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cv_core::task::Tasks;
pub use rusqlite;
use rusqlite::{Connection, OpenFlags};

/// Closures waiting for the database thread, at most. More callers wait their turn.
pub const QUEUE: usize = 256;

/// How long closing waits for the database thread to finish what's queued.
const CLOSE_BOUND: Duration = Duration::from_secs(5);

/// A schema change a feature brings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    /// A unique id, `<feature>/<number>-<what>` ("local-files/0001-media-file"). Never changed once merged.
    pub id: &'static str,
    /// The SQL (one or more statements), run in one transaction.
    pub sql: &'static str,
}

/// What went wrong with the database.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// The file couldn't be opened or set up.
    #[error("The library database couldn't be opened ({0}). Check the data folder can be written to, then restart.")]
    Open(String),
    /// The file is damaged (or isn't a database): it's left as it is.
    #[error(
        "The library database is damaged ({0}). It's been left as it is; the library stays off until the file is restored from a backup or moved aside."
    )]
    Damaged(String),
    /// Two migrations share an id (a mistake in the build).
    #[error("Two database changes are called {0}: this build is broken.")]
    DuplicateMigration(&'static str),
    /// A migration failed: the database is as it was before it.
    #[error("The library database couldn't be updated ({id}: {reason}). It's as it was before.")]
    Migration {
        /// The migration.
        id: &'static str,
        /// Why.
        reason: String,
    },
    /// A statement failed.
    #[error("A database query failed: {0}")]
    Query(#[from] rusqlite::Error),
    /// The database was closed (the app is quitting).
    #[error("The library database is closed.")]
    Closed,
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

struct Inner {
    queue: Mutex<Option<async_channel::Sender<Job>>>,
    tasks: Mutex<Tasks>,
    calls: AtomicU64,
}

/// A handle to the database. Cheap to clone; every clone talks to the same thread.
#[derive(Clone)]
pub struct Db {
    inner: Arc<Inner>,
    path: PathBuf,
}

impl Db {
    /// Opens (creating if needed) the database at `path`, checks it, and applies the missing `migrations` in order.
    /// Blocking: call it at start, before the window.
    ///
    /// # Errors
    /// [`DbError`] when the file can't be opened, is damaged, a migration id repeats, or a migration fails (then
    /// the database is as it was before that migration).
    pub fn open(path: &Path, migrations: &[Migration]) -> Result<Self, DbError> {
        for (i, m) in migrations.iter().enumerate() {
            if migrations.iter().skip(i + 1).any(|other| other.id == m.id) {
                return Err(DbError::DuplicateMigration(m.id));
            }
        }
        let mut conn = connect(path)?;
        check(&conn)?;
        migrate(&mut conn, migrations)?;
        let (tx, rx) = async_channel::bounded::<Job>(QUEUE);
        let mut tasks = Tasks::new(CLOSE_BOUND);
        tasks
            .spawn("database", move |_stop| {
                // Runs until every handle is gone or closed: the queue closes, the loop ends, the connection closes.
                while let Ok(job) = rx.recv_blocking() {
                    job(&mut conn);
                }
            })
            .map_err(|e| DbError::Open(e.to_string()))?;
        Ok(Self {
            inner: Arc::new(Inner {
                queue: Mutex::new(Some(tx)),
                tasks: Mutex::new(tasks),
                calls: AtomicU64::new(0),
            }),
            path: path.to_path_buf(),
        })
    }

    /// Runs `f` on the database thread and gives back its result. Waits (asynchronously) while the queue is full.
    ///
    /// # Errors
    /// [`DbError::Closed`] after [`Db::close`]; otherwise what `f` returned.
    pub async fn call<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, rusqlite::Error> + Send + 'static,
    {
        let (done, result) = async_channel::bounded(1);
        let job: Job = Box::new(move |conn| {
            // The caller may have stopped waiting; then the result has nowhere to go.
            let _ = done.try_send(f(conn));
        });
        let queue = self.inner.queue.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let queue = queue.ok_or(DbError::Closed)?;
        self.inner.calls.fetch_add(1, Ordering::Relaxed);
        queue.send(job).await.map_err(|_| DbError::Closed)?;
        result
            .recv()
            .await
            .map_err(|_| DbError::Closed)?
            .map_err(DbError::Query)
    }

    /// [`Db::call`], waiting on this thread. For start-up and tests: never on the UI thread once the window is up.
    ///
    /// # Errors
    /// As [`Db::call`].
    pub fn call_blocking<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, rusqlite::Error> + Send + 'static,
    {
        let (done, result) = async_channel::bounded(1);
        let job: Job = Box::new(move |conn| {
            let _ = done.try_send(f(conn));
        });
        let queue = self.inner.queue.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let queue = queue.ok_or(DbError::Closed)?;
        self.inner.calls.fetch_add(1, Ordering::Relaxed);
        queue.send_blocking(job).map_err(|_| DbError::Closed)?;
        result
            .recv_blocking()
            .map_err(|_| DbError::Closed)?
            .map_err(DbError::Query)
    }

    /// How many calls have been made: tests use it to check a page doesn't query once per item.
    #[must_use]
    pub fn calls(&self) -> u64 {
        self.inner.calls.load(Ordering::Relaxed)
    }

    /// Where the file is.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stops taking calls, lets the thread finish what's queued, and closes the file. Later calls get
    /// [`DbError::Closed`]. Returns false if the thread didn't finish within the bound.
    pub fn close(&self) -> bool {
        drop(self.inner.queue.lock().unwrap_or_else(PoisonError::into_inner).take());
        self.inner
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shutdown()
            .is_empty()
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // The last handle is gone: close the queue first so the thread's loop ends, then join it (bounded).
        drop(self.queue.lock().unwrap_or_else(PoisonError::into_inner).take());
    }
}

/// Opens the file with the app's settings, owner-only.
fn connect(path: &Path) -> Result<Connection, DbError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).map_err(|e| DbError::Open(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| DbError::Open(e.to_string()))?;
    }
    // A file that isn't a database fails at the first statement that reads it: that's damage, not an open error.
    let damaged = |e: rusqlite::Error| DbError::Damaged(e.to_string());
    conn.pragma_update(None, "foreign_keys", "ON").map_err(damaged)?;
    let mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
        .map_err(damaged)?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(DbError::Open(format!(
            "the journal couldn't be set to WAL (it's {mode})"
        )));
    }
    conn.pragma_update(None, "synchronous", "NORMAL").map_err(damaged)?;
    // Another process holding a lock briefly (a backup tool) waits a little rather than failing at once.
    conn.busy_timeout(Duration::from_secs(5)).map_err(damaged)?;
    Ok(conn)
}

/// SQLite's quick integrity check.
fn check(conn: &Connection) -> Result<(), DbError> {
    let result: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(|e| DbError::Damaged(e.to_string()))?;
    if result == "ok" {
        Ok(())
    } else {
        Err(DbError::Damaged(result))
    }
}

/// Applies the migrations not yet recorded, in order, each in its own transaction.
fn migrate(conn: &mut Connection, migrations: &[Migration]) -> Result<(), DbError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS _migrations (id TEXT PRIMARY KEY, applied_at INTEGER NOT NULL) STRICT",
    )
    .map_err(|e| DbError::Migration {
        id: "_migrations",
        reason: e.to_string(),
    })?;
    for m in migrations {
        let done: bool = conn
            .query_row("SELECT EXISTS (SELECT 1 FROM _migrations WHERE id = ?1)", [m.id], |r| {
                r.get(0)
            })
            .map_err(|e| DbError::Migration {
                id: m.id,
                reason: e.to_string(),
            })?;
        if done {
            continue;
        }
        let fail = |e: rusqlite::Error| DbError::Migration {
            id: m.id,
            reason: e.to_string(),
        };
        // All or nothing: the schema change and its record commit together, or neither does.
        let tx = conn.transaction().map_err(fail)?;
        tx.execute_batch(m.sql).map_err(fail)?;
        tx.execute(
            "INSERT INTO _migrations (id, applied_at) VALUES (?1, unixepoch('subsec') * 1000)",
            [m.id],
        )
        .map_err(fail)?;
        tx.commit().map_err(fail)?;
        log::info!("database: applied {}", m.id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Migration = Migration {
        id: "t/0001-thing",
        sql: "CREATE TABLE thing (id INTEGER PRIMARY KEY, name TEXT NOT NULL) STRICT",
    };
    const TWO: Migration = Migration {
        id: "t/0002-other",
        sql: "CREATE TABLE other (x INTEGER NOT NULL) STRICT",
    };

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        (dir, path)
    }

    fn applied(db: &Db) -> Vec<String> {
        db.call_blocking(|c| {
            let mut s = c.prepare("SELECT id FROM _migrations ORDER BY rowid")?;
            s.query_map([], |r| r.get(0))?.collect()
        })
        .unwrap()
    }

    #[test]
    fn a_new_database_is_set_up_and_migrated() {
        let (_dir, path) = scratch();
        let db = Db::open(&path, &[ONE, TWO]).unwrap();
        assert_eq!(applied(&db), ["t/0001-thing", "t/0002-other"]);
        let (fk, mode): (i64, String) = db
            .call_blocking(|c| {
                Ok((
                    c.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?,
                    c.query_row("PRAGMA journal_mode", [], |r| r.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!((fk, mode.as_str()), (1, "wal"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn migrations_run_once_and_new_ones_later() {
        let (_dir, path) = scratch();
        let db = Db::open(&path, &[ONE]).unwrap();
        db.call_blocking(|c| c.execute("INSERT INTO thing (name) VALUES (?1)", ["kept"]))
            .unwrap();
        assert!(db.close());
        // The next start brings a second feature's migration: only that one runs, and the data stays.
        let db = Db::open(&path, &[ONE, TWO]).unwrap();
        assert_eq!(applied(&db), ["t/0001-thing", "t/0002-other"]);
        let name: String = db
            .call_blocking(|c| c.query_row("SELECT name FROM thing", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(name, "kept");
    }

    #[test]
    fn a_failing_migration_leaves_the_database_as_it_was() {
        let (_dir, path) = scratch();
        // Two statements: the first would succeed, the second fails, so neither may stay.
        let bad = Migration {
            id: "t/0002-bad",
            sql: "CREATE TABLE half (x INTEGER) STRICT; CREATE TABLE broken (",
        };
        let err = Db::open(&path, &[ONE, bad]).err().expect("the bad migration fails");
        assert!(matches!(err, DbError::Migration { id: "t/0002-bad", .. }), "{err}");
        let db = Db::open(&path, &[ONE]).unwrap();
        assert_eq!(applied(&db), ["t/0001-thing"]);
        let half: i64 = db
            .call_blocking(|c| {
                c.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'half'", [], |r| {
                    r.get(0)
                })
            })
            .unwrap();
        assert_eq!(half, 0, "the first statement of the failed migration was rolled back");
    }

    #[test]
    fn a_migration_of_a_feature_not_in_this_build_is_left_alone() {
        let (_dir, path) = scratch();
        assert!(Db::open(&path, &[ONE, TWO]).unwrap().close());
        // A build without the second feature: its table and record stay, nothing complains.
        let db = Db::open(&path, &[ONE]).unwrap();
        assert_eq!(applied(&db), ["t/0001-thing", "t/0002-other"]);
    }

    #[test]
    fn a_feature_added_to_the_build_later_gets_its_migrations_then() {
        let (_dir, path) = scratch();
        assert!(Db::open(&path, &[ONE]).unwrap().close());
        // The next build has the second feature: only its migration runs, and its table is there.
        let db = Db::open(&path, &[ONE, TWO]).unwrap();
        assert_eq!(applied(&db), ["t/0001-thing", "t/0002-other"]);
        let tables: i64 = db
            .call_blocking(|c| {
                c.query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name IN ('thing', 'other')",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(tables, 2);
    }

    #[test]
    fn duplicate_migration_ids_are_refused() {
        let (_dir, path) = scratch();
        let again = Migration {
            id: ONE.id,
            sql: "SELECT 1",
        };
        assert!(matches!(
            Db::open(&path, &[ONE, again]),
            Err(DbError::DuplicateMigration("t/0001-thing"))
        ));
    }

    #[test]
    fn a_damaged_file_is_refused_and_left_as_it_is() {
        let (_dir, path) = scratch();
        let junk = vec![0x5a_u8; 8192];
        std::fs::write(&path, &junk).unwrap();
        let err = Db::open(&path, &[ONE]).err().expect("not a database");
        assert!(matches!(err, DbError::Damaged(_)), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), junk);
    }

    #[test]
    fn a_database_damaged_inside_is_found_by_the_check_and_left_as_it_is() {
        let (_dir, path) = scratch();
        let db = Db::open(&path, &[ONE]).unwrap();
        db.call_blocking(|c| {
            for i in 0..2000 {
                c.execute(
                    "INSERT INTO thing (name) VALUES (?1)",
                    [format!("{i:04}-{}", "x".repeat(200))],
                )?;
            }
            // Everything into the main file, so the damage below hits real pages.
            c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        })
        .unwrap();
        assert!(db.close());
        // The header (page 1) stays valid; a page in the middle of the table is overwritten.
        let mut bytes = std::fs::read(&path).unwrap();
        let page = 4096 * 20;
        assert!(bytes.len() > page + 4096, "the table spans enough pages");
        bytes[page..page + 4096].fill(0xa5);
        std::fs::write(&path, &bytes).unwrap();
        let err = Db::open(&path, &[ONE]).err().expect("the damage is found");
        assert!(matches!(err, DbError::Damaged(_)), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "left as it was");
    }

    #[test]
    fn calls_run_in_order_and_from_many_threads() {
        let (_dir, path) = scratch();
        let db = Db::open(&path, &[ONE]).unwrap();
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let db = db.clone();
                std::thread::spawn(move || {
                    for i in 0..100 {
                        db.call_blocking(move |c| {
                            c.execute("INSERT INTO thing (name) VALUES (?1)", [format!("{t}-{i}")])
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        for th in threads {
            th.join().unwrap();
        }
        let n: i64 = db
            .call_blocking(|c| c.query_row("SELECT count(*) FROM thing", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(n, 800);
        assert!(db.calls() >= 801);
    }

    #[test]
    fn the_async_call_returns_the_result_and_errors() {
        let (_dir, path) = scratch();
        let db = Db::open(&path, &[ONE]).unwrap();
        let n: i64 =
            futures_lite::future::block_on(db.call(|c| c.query_row("SELECT 41 + 1", [], |r| r.get(0)))).unwrap();
        assert_eq!(n, 42);
        let bad = futures_lite::future::block_on(db.call(|c| c.execute("INSERT INTO nowhere VALUES (1)", [])));
        assert!(matches!(bad, Err(DbError::Query(_))));
    }

    #[test]
    fn after_close_calls_say_so() {
        let (_dir, path) = scratch();
        let db = Db::open(&path, &[ONE]).unwrap();
        let other = db.clone();
        assert!(db.close());
        assert!(matches!(
            other.call_blocking(|c| c.execute("SELECT 1", [])),
            Err(DbError::Closed)
        ));
    }

    /// A migration slow enough to be caught mid-way: millions of rows in one transaction.
    const SLOW: Migration = Migration {
        id: "t/0002-slow",
        sql: "CREATE TABLE big (x INTEGER NOT NULL) STRICT; \
              WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 200000000) \
              INSERT INTO big SELECT x FROM c;",
    };

    /// The child half of the next test: opens the database with the slow migration, and gets killed.
    #[test]
    #[ignore = "run by a_crash_mid_migration_leaves_nothing_half_done as its child process"]
    fn child_runs_a_slow_migration() {
        if let Some(path) = std::env::var_os("CV_DB_CHILD") {
            let _ = Db::open(Path::new(&path), &[ONE, SLOW]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_crash_mid_migration_leaves_nothing_half_done() {
        let (_dir, path) = scratch();
        assert!(Db::open(&path, &[ONE]).unwrap().close());
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "tests::child_runs_a_slow_migration",
                "--nocapture",
            ])
            .env("CV_DB_CHILD", &path)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Wait (on state, bounded) until the migration is writing: its write-ahead log passes 4 MiB.
        let wal = path.with_extension("db-wal");
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while std::fs::metadata(&wal).map_or(0, |m| m.len()) < 4 << 20 {
            assert!(
                std::time::Instant::now() < deadline,
                "the slow migration never started writing"
            );
            assert!(
                child.try_wait().unwrap().is_none(),
                "the child ended before it could be killed"
            );
            std::thread::yield_now();
        }
        // kill -9: no unwinding, no cleanup, exactly like a crash or a power cut for this process.
        child.kill().unwrap();
        child.wait().unwrap();
        let db = Db::open(&path, &[ONE]).unwrap();
        assert_eq!(applied(&db), ["t/0001-thing"], "the killed migration isn't recorded");
        let big: i64 = db
            .call_blocking(|c| {
                c.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'big'", [], |r| {
                    r.get(0)
                })
            })
            .unwrap();
        assert_eq!(big, 0, "nothing of the killed migration stayed");
    }

    #[test]
    fn values_are_parameters_never_sql() {
        let (_dir, path) = scratch();
        let db = Db::open(&path, &[ONE]).unwrap();
        let hostile = "x'); DROP TABLE thing; --".to_owned();
        let h = hostile.clone();
        db.call_blocking(move |c| c.execute("INSERT INTO thing (name) VALUES (?1)", [&h]))
            .unwrap();
        let back: String = db
            .call_blocking(|c| c.query_row("SELECT name FROM thing", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(back, hostile);
    }
}
