//! cv-net against a pretend server on this computer (offline). Requests to it use `Reach::UserConfigured`, as a
//! user's own service would; the public-only rule is tested by what it refuses before connecting.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;

/// A tiny HTTP/1.1 server: each path answers as below; it counts connections and keeps silent ones open.
struct Pretend {
    base: String,
    connections: Arc<AtomicUsize>,
}

fn answer(path: &str, port: u16) -> Option<Vec<u8>> {
    let head = |status: &str, extra: &str, body: &[u8]| {
        let mut r = format!("HTTP/1.1 {status}\r\nConnection: close\r\n{extra}\r\n").into_bytes();
        r.extend_from_slice(body);
        r
    };
    Some(match path {
        "/ok" => head("200 OK", "Content-Length: 5\r\nContent-Type: text/plain\r\n", b"hello"),
        // Exactly 1000 bytes, no declared length: only the reading can tell its size.
        "/thousand" => head("200 OK", "", &[b'x'; 1000]),
        "/declared-huge" => head("200 OK", "Content-Length: 999999999\r\n", b"x"),
        "/redirect-ok" => head("302 Found", "Location: /ok\r\nContent-Length: 0\r\n", b""),
        "/redirect-loop" => head("302 Found", "Location: /redirect-loop\r\nContent-Length: 0\r\n", b""),
        "/redirect-file" => head(
            "302 Found",
            "Location: file:///etc/passwd\r\nContent-Length: 0\r\n",
            b"",
        ),
        "/redirect-other-host" => head(
            "302 Found",
            &format!("Location: http://localhost:{port}/ok\r\nContent-Length: 0\r\n"),
            b"",
        ),
        "/silent" | "/drip" => return None,
        _ => head("404 Not Found", "Content-Length: 0\r\n", b""),
    })
}

fn serve(stream: TcpStream, port: u16, held: &Mutex<Vec<TcpStream>>) {
    let mut stream = stream;
    let mut buf = [0u8; 4096];
    let mut got = Vec::new();
    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => got.extend_from_slice(&buf[..n]),
        }
    }
    let line = String::from_utf8_lossy(&got);
    let path = line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .to_owned();
    if path == "/drip" {
        // A reply that never ends: one byte every 50 ms, for as long as the client listens.
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\n");
        while stream.write_all(b"x").is_ok() {
            std::thread::sleep(Duration::from_millis(50));
        }
        return;
    }
    match answer(&path, port) {
        Some(reply) => {
            let _ = stream.write_all(&reply);
        }
        // Held open, saying nothing, until the test ends.
        None => held.lock().unwrap().push(stream),
    }
}

impl Pretend {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = connections.clone();
        let held = Arc::new(Mutex::new(Vec::new()));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                counter.fetch_add(1, Ordering::SeqCst);
                let held = held.clone();
                std::thread::spawn(move || serve(stream, port, &held));
            }
        });
        Self {
            base: format!("http://127.0.0.1:{port}"),
            connections,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn fetch(rt: &tokio::runtime::Runtime, request: Request) -> Result<Response, NetError> {
    let net = Net::new(rt.handle().clone()).unwrap();
    rt.block_on(net.fetch(request))
}

fn local(url: &str, max: u64) -> Request {
    Request::get(url, max, Duration::from_secs(5), Reach::UserConfigured).unwrap()
}

#[test]
fn an_answer_within_its_limit_comes_back_whole() {
    let (rt, s) = (runtime(), Pretend::start());
    let r = fetch(&rt, local(&s.url("/ok"), 100)).unwrap();
    assert_eq!(
        (r.status, r.body.as_slice(), r.content_type.as_deref()),
        (200, &b"hello"[..], Some("text/plain"))
    );
}

#[test]
fn an_answer_is_stopped_the_moment_it_passes_its_limit() {
    let (rt, s) = (runtime(), Pretend::start());
    assert_eq!(
        fetch(&rt, local(&s.url("/thousand"), 1000)).unwrap().body.len(),
        1000,
        "exactly at the limit"
    );
    assert_eq!(
        fetch(&rt, local(&s.url("/thousand"), 999)).err(),
        Some(NetError::TooBig(999)),
        "one byte over"
    );
    assert_eq!(
        fetch(&rt, local(&s.url("/declared-huge"), 1000)).err(),
        Some(NetError::TooBig(1000))
    );
}

#[test]
fn a_silent_server_times_out() {
    let (rt, s) = (runtime(), Pretend::start());
    let request = Request::get(
        &s.url("/silent"),
        100,
        Duration::from_millis(300),
        Reach::UserConfigured,
    )
    .unwrap();
    assert_eq!(fetch(&rt, request).err(), Some(NetError::Timeout));
}

#[test]
fn a_reply_that_drips_forever_times_out() {
    let (rt, s) = (runtime(), Pretend::start());
    let request = Request::get(
        &s.url("/drip"),
        1_000_000,
        Duration::from_millis(300),
        Reach::UserConfigured,
    )
    .unwrap();
    let started = std::time::Instant::now();
    assert_eq!(fetch(&rt, request).err(), Some(NetError::Timeout));
    // The limit is on the whole request, not each read: bytes still arriving don't keep it alive.
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}

#[test]
fn redirects_are_followed_only_when_asked_and_each_hop_is_checked() {
    let (rt, s) = (runtime(), Pretend::start());
    let r = fetch(&rt, local(&s.url("/redirect-ok"), 100)).unwrap();
    assert_eq!(r.status, 302, "not followed unless asked");
    assert_eq!(r.location.map(|u| u.path().to_owned()).as_deref(), Some("/ok"));

    let follow = |path: &str| local(&s.url(path), 100).redirects(Redirects::Follow(3));
    assert_eq!(fetch(&rt, follow("/redirect-ok")).unwrap().body, b"hello");
    assert_eq!(
        fetch(&rt, follow("/redirect-loop")).err(),
        Some(NetError::TooManyRedirects)
    );
    assert!(matches!(
        fetch(&rt, follow("/redirect-file")).err(),
        Some(NetError::BadRedirect(_))
    ));
}

#[test]
fn a_secret_isnt_carried_to_another_host() {
    let (rt, s) = (runtime(), Pretend::start());
    let key = Secret::new("abcdef0123456789");
    let request = local(&s.url("/redirect-other-host"), 100)
        .redirects(Redirects::Follow(3))
        .secret_header("x-api-key", &key)
        .unwrap();
    assert!(matches!(fetch(&rt, request).err(), Some(NetError::BadRedirect(_))));
    // Without a secret, the same hop (to localhost, a user-configured request) is fine.
    let plain = local(&s.url("/redirect-other-host"), 100).redirects(Redirects::Follow(3));
    assert_eq!(fetch(&rt, plain).unwrap().body, b"hello");
}

#[test]
fn public_only_requests_never_connect_to_local_addresses() {
    let (rt, s) = (runtime(), Pretend::start());
    let port = s.base.rsplit(':').next().unwrap();
    for url in [
        s.url("/ok"),
        format!("http://localhost:{port}/ok"),
        format!("http://[::1]:{port}/ok"),
        "http://10.0.0.1/".to_owned(),
        "http://169.254.169.254/latest/meta-data/".to_owned(),
        "http://router.lan/".to_owned(),
    ] {
        let request = Request::get(&url, 100, Duration::from_secs(5), Reach::PublicOnly).unwrap();
        assert!(
            matches!(fetch(&rt, request).err(), Some(NetError::NotPublic(_))),
            "{url}"
        );
    }
    assert_eq!(s.connections.load(Ordering::SeqCst), 0, "refused before connecting");
}

#[test]
fn a_public_only_redirect_to_a_local_address_is_refused() {
    let request = Request::get("https://example.com/", 100, Duration::from_secs(5), Reach::PublicOnly).unwrap();
    let current = Url::parse("https://example.com/a").unwrap();
    for target in [
        "http://192.168.1.1/admin",
        "http://127.0.0.1:8080/",
        "http://nas.local/",
        "file:///etc/passwd",
    ] {
        let value = HeaderValue::from_str(target).unwrap();
        assert!(next_hop(&current, Some(&value), &request).is_err(), "{target}");
    }
    let fine = HeaderValue::from_static("https://cdn.example.org/x");
    assert!(next_hop(&current, Some(&fine), &request).is_ok());
}

#[test]
fn errors_never_carry_a_secret() {
    let rt = runtime();
    // A closed port: the connection fails, and the error must not repeat the key in the URL.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let key = "s3cr3tKEYvalue123456";
    let request = local(&format!("http://127.0.0.1:{port}/api?apikey={key}"), 100).secret(Secret::new(key));
    let err = fetch(&rt, request).expect_err("nothing listens there");
    assert!(matches!(err, NetError::Connect(_)), "{err}");
    assert!(!err.to_string().contains(key), "{err}");
}

#[test]
fn header_values_cant_add_headers() {
    let r = Request::get("https://example.com/", 1, Duration::from_secs(1), Reach::PublicOnly).unwrap();
    assert!(r.clone().header("user-agent", "ok/1.0").is_ok());
    assert!(r.clone().header("referer", "https://a.example/\r\nX-Evil: 1").is_err());
    assert!(r.header("referer", "a\nb").is_err());
}

#[test]
fn only_web_addresses_are_accepted() {
    for bad in [
        "file:///etc/passwd",
        "ftp://example.com/x",
        "javascript:alert(1)",
        "not a url",
        "http://",
    ] {
        assert!(
            Request::get(bad, 1, Duration::from_secs(1), Reach::UserConfigured).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn a_secret_goes_back_only_to_the_same_scheme_host_and_port() {
    let request = Request::get(
        "https://example.com/api",
        100,
        Duration::from_secs(5),
        Reach::PublicOnly,
    )
    .unwrap()
    .secret(Secret::new("abcdef0123456789"));
    let current = Url::parse("https://example.com/api").unwrap();
    // https to http would send the key in clear text; another port is another server.
    for target in [
        "http://example.com/api",
        "https://example.com:8443/api",
        "https://other.example/api",
    ] {
        let value = HeaderValue::from_str(target).unwrap();
        assert!(
            matches!(
                next_hop(&current, Some(&value), &request),
                Err(NetError::BadRedirect(_))
            ),
            "{target}"
        );
    }
    for target in ["https://example.com/v2/api", "https://example.com:443/x", "/relative"] {
        let value = HeaderValue::from_str(target).unwrap();
        assert!(next_hop(&current, Some(&value), &request).is_ok(), "{target}");
    }
}
