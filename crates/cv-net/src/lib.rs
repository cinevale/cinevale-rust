//! Cinevale's HTTP (`foundation/PLAN.md` §3.5): every request states how big its answer may be and how long it may
//! take; answers are cut off as they arrive past the limit; redirects are followed by hand, each hop checked;
//! requests nobody clicked on reach only public hosts ([`public`]); errors never carry a secret.
//!
//! TLS is always verified, against the system's trust store, with rustls (aws-lc crypto). Requests run on the app's
//! tokio runtime; [`Net::fetch`] can be awaited from any executor (GPUI's included).

pub mod public;

use std::time::Duration;

use cv_core::error::{Secret, scrub};
use cv_core::names;
pub use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, LOCATION};
use reqwest::{Client, redirect};

/// How long connecting may take, whatever the request's own timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Who a request may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Only public hosts (every request the user didn't aim at a server of their own: TMDB, logos, streams).
    PublicOnly,
    /// A service the user set up themselves (their Prowlarr, qBittorrent...), which may well be on their own
    /// network or computer.
    UserConfigured,
}

/// What to do with a redirect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redirects {
    /// Don't follow: the redirect comes back as the response, with its `Location` (the caller decides).
    None,
    /// Follow up to this many hops, each checked like the first request.
    Follow(u8),
}

/// What went wrong, in words for the user (scrubbed of secrets and URL query values).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetError {
    /// The address can't be used.
    #[error("That address can't be used ({0}).")]
    BadUrl(String),
    /// The host isn't public, and the request may only reach public hosts.
    #[error("{0} isn't a public address, so Cinevale won't contact it.")]
    NotPublic(String),
    /// The answer passed its limit and was stopped.
    #[error("The answer was too big (over {0} bytes), so it was stopped.")]
    TooBig(u64),
    /// No answer in time.
    #[error("The server didn't answer in time. Try again later.")]
    Timeout,
    /// Too many redirects.
    #[error("The server redirected too many times.")]
    TooManyRedirects,
    /// A redirect Cinevale won't follow.
    #[error("The server redirected somewhere Cinevale won't follow ({0}).")]
    BadRedirect(String),
    /// The server couldn't be reached or the connection failed.
    #[error("Couldn't reach the server ({0}). Check the connection, then try again.")]
    Connect(String),
}

/// One request: what it may reach, how big its answer may be, how long it may take.
#[derive(Debug, Clone)]
pub struct Request {
    url: Url,
    max_bytes: u64,
    timeout: Duration,
    reach: Reach,
    redirects: Redirects,
    headers: HeaderMap,
    secrets: Vec<Secret>,
}

impl Request {
    /// A GET of `url`, its answer at most `max_bytes`, done within `timeout`, reaching only what `reach` allows.
    /// No redirects are followed unless asked ([`Request::redirects`]).
    ///
    /// # Errors
    /// [`NetError::BadUrl`] when `url` isn't an `http` or `https` address with a host.
    pub fn get(url: &str, max_bytes: u64, timeout: Duration, reach: Reach) -> Result<Self, NetError> {
        let url = Url::parse(url).map_err(|e| NetError::BadUrl(e.to_string()))?;
        check_scheme(&url)?;
        Ok(Self {
            url,
            max_bytes,
            timeout,
            reach,
            redirects: Redirects::None,
            headers: HeaderMap::new(),
            secrets: Vec::new(),
        })
    }

    /// Follows redirects as `redirects` says.
    #[must_use]
    pub fn redirects(mut self, redirects: Redirects) -> Self {
        self.redirects = redirects;
        self
    }

    /// Adds a header. Values with line breaks or other control characters are refused (they could add headers).
    ///
    /// # Errors
    /// [`NetError::BadUrl`] when the name or value isn't allowed.
    pub fn header(mut self, name: &'static str, value: &str) -> Result<Self, NetError> {
        let value = HeaderValue::from_str(value)
            .map_err(|_| NetError::BadUrl(format!("the {name} header has characters that aren't allowed")))?;
        self.headers.insert(HeaderName::from_static(name), value);
        Ok(self)
    }

    /// Adds a header carrying a secret (an API key): it's hidden from every error and log, and the request won't
    /// follow a redirect to another server (scheme, host or port) with it.
    ///
    /// # Errors
    /// As [`Request::header`].
    pub fn secret_header(mut self, name: &'static str, secret: &Secret) -> Result<Self, NetError> {
        let mut value = HeaderValue::from_str(secret.expose())
            .map_err(|_| NetError::BadUrl(format!("the {name} header has characters that aren't allowed")))?;
        value.set_sensitive(true);
        self.headers.insert(HeaderName::from_static(name), value);
        self.secrets.push(secret.clone());
        Ok(self)
    }

    /// Marks a secret the URL carries (a key in its query): hidden from errors, and no redirect to another server.
    #[must_use]
    pub fn secret(mut self, secret: Secret) -> Self {
        self.secrets.push(secret);
        self
    }

    fn scrub(&self, text: &str) -> String {
        let refs: Vec<&Secret> = self.secrets.iter().collect();
        scrub(text, &refs)
    }
}

/// An answer.
#[derive(Debug, Clone)]
pub struct Response {
    /// The HTTP status.
    pub status: u16,
    /// Where a redirect points (only with [`Redirects::None`]).
    pub location: Option<Url>,
    /// The `Content-Type` header, if any.
    pub content_type: Option<String>,
    /// The body, at most the request's `max_bytes`.
    pub body: Vec<u8>,
    /// The address that answered (after redirects).
    pub url: Url,
}

/// The app's HTTP client. Cheap to clone.
#[derive(Clone)]
pub struct Net {
    public: Client,
    user: Client,
    runtime: tokio::runtime::Handle,
}

impl Net {
    /// A client running its requests on `runtime`.
    ///
    /// # Errors
    /// [`NetError::Connect`] when the TLS setup fails (no usable trust store).
    pub fn new(runtime: tokio::runtime::Handle) -> Result<Self, NetError> {
        let builder = || {
            Client::builder()
                .user_agent(names::USER_AGENT)
                .redirect(redirect::Policy::none())
                .connect_timeout(CONNECT_TIMEOUT)
                // No system proxy: a proxy would resolve names itself, beyond the public-host check.
                .no_proxy()
        };
        let build = |b: reqwest::ClientBuilder| b.build().map_err(|e| NetError::Connect(e.to_string()));
        Ok(Self {
            public: build(builder().dns_resolver(public::PublicResolver))?,
            user: build(builder())?,
            runtime,
        })
    }

    /// Sends `request` and reads its answer, within its limits.
    ///
    /// # Errors
    /// [`NetError`], in words for the user and scrubbed of the request's secrets.
    pub async fn fetch(&self, request: Request) -> Result<Response, NetError> {
        let client = match request.reach {
            Reach::PublicOnly => self.public.clone(),
            Reach::UserConfigured => self.user.clone(),
        };
        let scrubber = request.clone();
        let result = match self.runtime.spawn(run(client, request)).await {
            Ok(result) => result,
            Err(_) => Err(NetError::Connect(
                "the network stopped (the app is quitting)".to_owned(),
            )),
        };
        result.map_err(|e| scrub_error(e, &scrubber))
    }
}

fn scrub_error(e: NetError, request: &Request) -> NetError {
    match e {
        NetError::BadUrl(s) => NetError::BadUrl(request.scrub(&s)),
        NetError::NotPublic(s) => NetError::NotPublic(request.scrub(&s)),
        NetError::BadRedirect(s) => NetError::BadRedirect(request.scrub(&s)),
        NetError::Connect(s) => NetError::Connect(request.scrub(&s)),
        other => other,
    }
}

fn check_scheme(url: &Url) -> Result<(), NetError> {
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(NetError::BadUrl(format!(
            "only http and https addresses with a host, not {}",
            url.scheme()
        )));
    }
    Ok(())
}

/// Checks an address before it's contacted: a web address with a host, and, for public-only requests, a public one
/// (an address written as numbers is judged here; a name is judged again by the resolver).
///
/// # Errors
/// [`NetError::BadUrl`] or [`NetError::NotPublic`].
pub fn check_target(url: &Url, reach: Reach) -> Result<(), NetError> {
    check_scheme(url)?;
    if reach == Reach::UserConfigured {
        return Ok(());
    }
    let public = match url.host() {
        Some(url::Host::Ipv4(ip)) => public::is_public_ip(ip.into()),
        Some(url::Host::Ipv6(ip)) => public::is_public_ip(ip.into()),
        Some(url::Host::Domain(name)) => public::is_public_name(name),
        None => false,
    };
    if public {
        Ok(())
    } else {
        Err(NetError::NotPublic(url.host_str().unwrap_or_default().to_owned()))
    }
}

/// The next hop of a redirect, if it may be followed.
fn next_hop(current: &Url, location: Option<&HeaderValue>, request: &Request) -> Result<Url, NetError> {
    let location = location
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| NetError::BadRedirect("the redirect has no address".to_owned()))?;
    let next = current
        .join(location)
        .map_err(|e| NetError::BadRedirect(e.to_string()))?;
    check_scheme(&next).map_err(|_| NetError::BadRedirect(format!("a {} address", next.scheme())))?;
    // A secret only goes back to the server it was meant for: same scheme (never https to http), host and port.
    if !request.secrets.is_empty() && next.origin() != request.url.origin() {
        return Err(NetError::BadRedirect(format!(
            "another server ({})",
            next.host_str().unwrap_or_default()
        )));
    }
    check_target(&next, request.reach)?;
    Ok(next)
}

/// The redirect check for the fuzz targets (`fuzz/`), which drive it with any start address and `Location` bytes.
/// Only in builds made with `--cfg fuzzing`.
///
/// # Errors
/// As a redirect that may not be followed.
#[cfg(fuzzing)]
pub fn next_hop_for_fuzzing(location: &[u8], request: &Request) -> Result<Url, NetError> {
    let location = HeaderValue::from_bytes(location).ok();
    next_hop(&request.url, location.as_ref(), request)
}

async fn run(client: Client, request: Request) -> Result<Response, NetError> {
    let mut url = request.url.clone();
    let mut hops: u8 = 0;
    loop {
        check_target(&url, request.reach)?;
        let mut response = client
            .get(url.clone())
            .headers(request.headers.clone())
            .timeout(request.timeout)
            .send()
            .await
            .map_err(classify)?;
        let status = response.status();
        if status.is_redirection() {
            match request.redirects {
                Redirects::None => {
                    let location = response
                        .headers()
                        .get(LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|l| url.join(l).ok());
                    return Ok(Response {
                        status: status.as_u16(),
                        location,
                        content_type: None,
                        body: Vec::new(),
                        url,
                    });
                }
                Redirects::Follow(max) => {
                    hops += 1;
                    if hops > max {
                        return Err(NetError::TooManyRedirects);
                    }
                    url = next_hop(&url, response.headers().get(LOCATION), &request)?;
                    continue;
                }
            }
        }
        // A declared size over the limit stops before reading anything.
        if response.content_length().is_some_and(|n| n > request.max_bytes) {
            return Err(NetError::TooBig(request.max_bytes));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let mut body = Vec::new();
        // Read as it arrives, stopping the moment it passes the limit (never read whole, then checked).
        while let Some(chunk) = response.chunk().await.map_err(classify)? {
            if body.len() as u64 + chunk.len() as u64 > request.max_bytes {
                return Err(NetError::TooBig(request.max_bytes));
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(Response {
            status: status.as_u16(),
            location: None,
            content_type,
            body,
            url,
        });
    }
}

/// Turns reqwest's error into ours, finding a refusal by the public-host resolver among its causes.
fn classify(e: reqwest::Error) -> NetError {
    if e.is_timeout() {
        return NetError::Timeout;
    }
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&e);
    while let Some(s) = source {
        if let Some(np) = s.downcast_ref::<public::NotPublic>() {
            return NetError::NotPublic(np.0.clone());
        }
        source = s.source();
    }
    // reqwest's message includes the URL; the caller scrubs it.
    NetError::Connect(e.without_url().to_string())
}

#[cfg(test)]
mod tests;
