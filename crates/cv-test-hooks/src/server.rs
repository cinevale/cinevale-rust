//! The socket: accepts only this user, wants the token first (within [`AUTH_TIMEOUT`]), caps every line, and hands
//! each command to the app's UI thread through a bounded queue ([`Call`]), one at a time per connection.
//!
//! Owner: the app's `hooks` state holds the [`Server`]; dropping it stops the listener and every connection (they
//! are tasks of the listener's `JoinSet`). Runs on the app's tokio runtime.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::task::{JoinHandle, JoinSet};

use crate::{Answer, Command, token_matches};

/// How long a connection may take to send the token.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest line read (a command, or the token).
pub const MAX_LINE: usize = 64 * 1024;
/// How many connections at once.
pub const MAX_LINKS: usize = 4;

/// A command for the UI thread, and where its answer goes.
#[derive(Debug)]
pub struct Call {
    /// The command.
    pub command: Command,
    /// The answer (the connection waits for it).
    pub reply: async_channel::Sender<Answer>,
}

/// The running listener; dropping it stops it and its connections.
#[derive(Debug)]
pub struct Server {
    accept: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// Serves `listener` (bound by the app, owner-only) on `runtime`, sending each command to `calls`.
///
/// # Errors
/// When the listener can't be handed to tokio.
pub fn serve(
    listener: std::os::unix::net::UnixListener,
    token: String,
    runtime: &tokio::runtime::Handle,
    calls: async_channel::Sender<Call>,
) -> io::Result<Server> {
    listener.set_nonblocking(true)?;
    let listener = {
        let _in_runtime = runtime.enter();
        tokio::net::UnixListener::from_std(listener)?
    };
    let token: Arc<str> = token.into();
    let accept = runtime.spawn(async move {
        // Dropped with this task, which aborts every connection.
        let mut links = JoinSet::new();
        loop {
            // shortcut: an accept error (out of file descriptors) is retried at once; fine for a test socket.
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            while links.try_join_next().is_some() {}
            if links.len() >= MAX_LINKS || !same_user(&stream) {
                continue;
            }
            links.spawn(link(stream, token.clone(), calls.clone()));
        }
    });
    Ok(Server { accept })
}

/// Whether the other end runs as this user (the socket is owner-only too; this is the check of who connected).
fn same_user(stream: &UnixStream) -> bool {
    stream
        .peer_cred()
        .is_ok_and(|c| c.uid() == rustix::process::geteuid().as_raw())
}

/// Why a line couldn't be read.
enum LineError {
    TooLong,
    Io,
}

/// Reads one line of at most [`MAX_LINE`] bytes; `None` at the end.
async fn read_line(reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>) -> Result<Option<String>, LineError> {
    let mut buf = Vec::new();
    let limit = u64::try_from(MAX_LINE + 1).unwrap_or(u64::MAX);
    let n = reader
        .take(limit)
        .read_until(b'\n', &mut buf)
        .await
        .map_err(|_| LineError::Io)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    } else if buf.len() > MAX_LINE {
        return Err(LineError::TooLong);
    }
    String::from_utf8(buf).map(Some).map_err(|_| LineError::Io)
}

async fn write_answer(writer: &mut tokio::net::unix::OwnedWriteHalf, answer: &Answer) -> io::Result<()> {
    let mut line = serde_json::to_vec(answer).map_err(io::Error::other)?;
    line.push(b'\n');
    writer.write_all(&line).await
}

async fn link(stream: UnixStream, token: Arc<str>, calls: async_channel::Sender<Call>) {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let first = tokio::time::timeout(AUTH_TIMEOUT, read_line(&mut reader)).await;
    let Ok(Ok(Some(first))) = first else { return };
    if !token_matches(first.trim_end_matches('\r'), &token) {
        let _ = write_answer(&mut writer, &Answer::error("wrong token")).await;
        return;
    }
    loop {
        let answer = match read_line(&mut reader).await {
            Ok(None) | Err(LineError::Io) => return,
            Err(LineError::TooLong) => {
                let _ = write_answer(
                    &mut writer,
                    &Answer::error(format!("a line is at most {MAX_LINE} bytes")),
                )
                .await;
                return;
            }
            Ok(Some(line)) => match serde_json::from_str::<Command>(&line) {
                Err(e) => Answer::error(format!("not a command ({e}): send {{\"cmd\":...,\"args\":[...]}}")),
                Ok(command) => {
                    let (reply, answer) = async_channel::bounded(1);
                    // Waits while the UI thread is busy with other commands (the queue is bounded).
                    if calls.send(Call { command, reply }).await.is_err() {
                        return;
                    }
                    answer.recv().await.unwrap_or_else(|_| Answer::error("the app stopped"))
                }
            },
        };
        if write_answer(&mut writer, &answer).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader as StdBufReader, Write as _};
    use std::os::unix::net::UnixStream as StdStream;

    use serde_json::json;

    use super::*;

    /// A server whose "UI thread" answers `echo` with its args and anything else with an error.
    struct Running {
        _rt: tokio::runtime::Runtime,
        _server: Server,
        path: std::path::PathBuf,
        _dir: tempfile::TempDir,
        token: String,
        commands: Arc<std::sync::atomic::AtomicUsize>,
    }

    fn start() -> Running {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let token = crate::new_token().unwrap();
        let (tx, rx) = async_channel::bounded::<Call>(4);
        let commands = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = commands.clone();
        rt.spawn(async move {
            while let Ok(call) = rx.recv().await {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let answer = match call.command.cmd.as_str() {
                    "echo" => Answer::Ok(json!(call.command.args)),
                    other => Answer::error(format!("unknown {other}")),
                };
                let _ = call.reply.send(answer).await;
            }
        });
        let server = serve(listener, token.clone(), rt.handle(), tx).unwrap();
        Running {
            _rt: rt,
            _server: server,
            path,
            _dir: dir,
            token,
            commands,
        }
    }

    fn connect(r: &Running) -> (StdStream, StdBufReader<StdStream>) {
        let s = StdStream::connect(&r.path).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let reader = StdBufReader::new(s.try_clone().unwrap());
        (s, reader)
    }

    fn answer(reader: &mut StdBufReader<StdStream>) -> Option<Answer> {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&line).unwrap()),
        }
    }

    #[test]
    fn commands_after_the_token_are_answered_in_order() {
        let r = start();
        let (mut s, mut reader) = connect(&r);
        writeln!(s, "{}", r.token).unwrap();
        writeln!(s, r#"{{"cmd":"echo","args":["a","b"]}}"#).unwrap();
        writeln!(s, r#"{{"cmd":"nope"}}"#).unwrap();
        writeln!(s, "not json").unwrap();
        assert_eq!(answer(&mut reader), Some(Answer::Ok(json!(["a", "b"]))));
        assert_eq!(answer(&mut reader), Some(Answer::error("unknown nope")));
        assert!(matches!(answer(&mut reader), Some(Answer::Error(e)) if e.starts_with("not a command")));
    }

    #[test]
    fn a_wrong_token_runs_nothing_and_closes() {
        let r = start();
        let (mut s, mut reader) = connect(&r);
        writeln!(s, "{}", "0".repeat(64)).unwrap();
        writeln!(s, r#"{{"cmd":"echo"}}"#).unwrap();
        assert_eq!(answer(&mut reader), Some(Answer::error("wrong token")));
        assert_eq!(answer(&mut reader), None, "closed");
        // A command sent in place of the token is a wrong token too.
        let (mut s, mut reader) = connect(&r);
        writeln!(s, r#"{{"cmd":"echo"}}"#).unwrap();
        assert_eq!(answer(&mut reader), Some(Answer::error("wrong token")));
        assert_eq!(r.commands.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn an_oversized_line_is_refused_and_closes() {
        let r = start();
        let (mut s, mut reader) = connect(&r);
        writeln!(s, "{}", r.token).unwrap();
        let huge = format!(r#"{{"cmd":"echo","args":["{}"]}}"#, "x".repeat(MAX_LINE));
        // The server may close before reading it all; that's fine.
        let _ = writeln!(s, "{huge}");
        assert!(matches!(answer(&mut reader), Some(Answer::Error(e)) if e.contains("at most")));
        assert_eq!(r.commands.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn a_silent_connection_is_dropped() {
        let r = start();
        let (_s, mut reader) = connect(&r);
        let started = std::time::Instant::now();
        // Says nothing: the server closes it after AUTH_TIMEOUT.
        assert_eq!(answer(&mut reader), None);
        assert!(started.elapsed() + Duration::from_millis(100) >= AUTH_TIMEOUT);
    }

    #[test]
    fn connections_are_capped() {
        let r = start();
        let held: Vec<_> = (0..MAX_LINKS)
            .map(|_| {
                let (mut s, reader) = connect(&r);
                writeln!(s, "{}", r.token).unwrap();
                (s, reader)
            })
            .collect();
        // Make sure each is registered: they all answer.
        let mut held = held;
        for (s, reader) in &mut held {
            writeln!(s, r#"{{"cmd":"echo"}}"#).unwrap();
            assert!(answer(reader).is_some());
        }
        let (mut extra, mut reader) = connect(&r);
        let _ = writeln!(extra, "{}", r.token);
        let _ = writeln!(extra, r#"{{"cmd":"echo"}}"#);
        assert_eq!(answer(&mut reader), None, "one too many is closed unanswered");
        // Once one goes, a new one gets in.
        drop(held.pop());
        let mut got_in = false;
        for _ in 0..100 {
            let (mut s, mut reader) = connect(&r);
            let _ = writeln!(s, "{}", r.token);
            let _ = writeln!(s, r#"{{"cmd":"echo"}}"#);
            if answer(&mut reader).is_some() {
                got_in = true;
                break;
            }
        }
        assert!(got_in);
    }
}
