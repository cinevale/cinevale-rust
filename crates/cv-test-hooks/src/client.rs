//! A Rust client for integration tests: waits for the app's `hooks.json`, connects, sends the token, then sends
//! commands and reads their answers. Blocking (tests run it on their own thread).

use std::io::{self, BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::{Answer, Command, HOOKS_FILE, HooksFile, MAX_WAIT};

/// A connection to a running app's hooks.
#[derive(Debug)]
pub struct Client {
    #[cfg(unix)]
    writer: std::os::unix::net::UnixStream,
    #[cfg(unix)]
    reader: BufReader<std::os::unix::net::UnixStream>,
    /// What `hooks.json` said.
    pub file: HooksFile,
}

impl Client {
    /// Connects to the app using the home `home`, waiting up to `wait` for it to be ready (its `hooks.json` there
    /// and its socket answering).
    ///
    /// # Errors
    /// When it isn't ready in time, or the token is refused.
    #[cfg(unix)]
    pub fn connect(home: &Path, wait: Duration) -> io::Result<Self> {
        let deadline = Instant::now() + wait;
        loop {
            match Self::try_connect(home) {
                Ok(client) => return Ok(client),
                Err(e) if Instant::now() >= deadline => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("the app's hooks aren't ready: {e}"),
                    ));
                }
                // Not there yet (or a file left by a crash): try again shortly.
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }

    #[cfg(unix)]
    fn try_connect(home: &Path) -> io::Result<Self> {
        let text = std::fs::read_to_string(home.join(HOOKS_FILE))?;
        let file: HooksFile = serde_json::from_str(&text).map_err(io::Error::other)?;
        let mut writer = std::os::unix::net::UnixStream::connect(&file.socket)?;
        // Longer than the longest wait, so a wait's answer always arrives.
        writer.set_read_timeout(Some(MAX_WAIT + Duration::from_secs(30)))?;
        writeln!(writer, "{}", file.token)?;
        let reader = BufReader::new(writer.try_clone()?);
        let mut client = Self { writer, reader, file };
        // A round trip proves the token was taken.
        client.call("ping", &[])?.map_err(io::Error::other)?;
        Ok(client)
    }

    /// Sends a command and reads its answer.
    ///
    /// # Errors
    /// The outer error: the connection failed. The inner one: the app answered with an error.
    #[cfg(unix)]
    pub fn call(&mut self, cmd: &str, args: &[&str]) -> io::Result<Result<Value, String>> {
        let command = Command {
            cmd: cmd.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
        };
        let mut line = serde_json::to_vec(&command).map_err(io::Error::other)?;
        line.push(b'\n');
        self.writer.write_all(&line)?;
        let mut answer = String::new();
        if self.reader.read_line(&mut answer)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the app closed the connection",
            ));
        }
        let answer: Answer = serde_json::from_str(&answer).map_err(io::Error::other)?;
        Ok(answer.into_result())
    }

    /// Like [`Client::call`], with an app error as an `io::Error` too (for tests: `client.ok("state", &[])?`).
    ///
    /// # Errors
    /// Either kind.
    #[cfg(unix)]
    pub fn ok(&mut self, cmd: &str, args: &[&str]) -> io::Result<Value> {
        self.call(cmd, args)?
            .map_err(|e| io::Error::other(format!("{cmd}: {e}")))
    }
}
