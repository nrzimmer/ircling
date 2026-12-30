//! The login of the page: a password becomes the session of a browser, in a cookie that scripts can't read.

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{to_bytes, Body};
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use tokio::time::timeout;

use crate::access::is_password;
use crate::report::say;
use crate::server::{now, origin_of, Peer, Shared};

const MAX_BODY: usize = 8 * 1024;
const BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// The daemon ends the session much before, if it is not used. This is the most that browsers accept, and it starts
/// again in each connection.
const COOKIE_LIFE: Duration = Duration::from_secs(400 * 24 * 60 * 60);

/// Wrong passwords that an address can give before it has to wait.
const FREE_FAILURES: u32 = 5;
const MIN_WAIT: Duration = Duration::from_secs(60);
const MAX_WAIT: Duration = Duration::from_secs(60 * 60);
/// Failures are forgotten after this long.
const MEMORY: Duration = Duration::from_secs(60 * 60);
/// Wrong passwords from all the addresses together, in `MEMORY`. After them, only addresses that someone entered from
/// can try. It also limits how many of the others are remembered.
const MAX_FAILURES: u32 = 100;

/// The wrong passwords of the last hour.
#[derive(Default)]
pub struct Attempts {
    addresses: HashMap<IpAddr, Failures>,
    /// Since when, and how many
    all: Option<(Instant, u32)>,
}

struct Failures {
    count: u32,
    last: Instant,
}

impl Attempts {
    /// How long this address has to wait before trying. The failures of others don't matter to one that `is_known`.
    fn wait(&mut self, address: IpAddr, is_known: bool, now: Instant) -> Option<Duration> {
        self.addresses.retain(|_, failures| now - failures.last < MEMORY);
        self.all = self.all.filter(|(since, _)| now - *since < MEMORY);
        let for_all = self
            .all
            .filter(|(_, count)| !is_known && *count >= MAX_FAILURES)
            .map(|(since, _)| MEMORY - (now - since));
        let for_one = self
            .addresses
            .get(&group(address))
            .filter(|failures| failures.count >= FREE_FAILURES)
            .and_then(|failures| {
                let wait = MIN_WAIT.saturating_mul(1 << (failures.count - FREE_FAILURES).min(16)).min(MAX_WAIT);
                wait.checked_sub(now - failures.last)
            });
        for_all.max(for_one).filter(|wait| !wait.is_zero())
    }

    fn failed(&mut self, address: IpAddr, now: Instant) {
        self.all.get_or_insert((now, 0)).1 += 1;
        let failures = self.addresses.entry(group(address)).or_insert(Failures { count: 0, last: now });
        failures.count += 1;
        failures.last = now;
    }

    fn succeeded(&mut self, address: IpAddr) {
        self.addresses.remove(&group(address));
    }
}

/// Who has an IPv6 address usually has all the ones that start with the same 64 bits.
pub fn group(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(address) => Ipv6Addr::from_bits(address.to_bits() >> 64 << 64).into(),
        address => address,
    }
}

#[derive(Deserialize)]
struct Login {
    password: String,
    /// End the sessions of all the other browsers, and the one that this browser had
    #[serde(default)]
    only: bool,
}

/// Why a password was not accepted.
pub enum Refusal {
    /// Too many wrong ones. Has how many seconds to wait.
    Wait(u64),
    NoPassword,
    Wrong,
    Failed(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Refusal::Wait(seconds) => write!(f, "Too many wrong passwords. Try again in {} min", seconds.div_ceil(60)),
            Refusal::NoPassword => write!(f, "There is no password yet. Create it with: irclingd access password"),
            Refusal::Wrong => write!(f, "Wrong password"),
            Refusal::Failed(e) => write!(f, "Failed to check the password: {e}"),
        }
    }
}

/// Checks the password of the page, limiting who guesses. Returns its hash.
pub async fn check_password(shared: &Shared, peer: &Peer, password: String) -> Result<String, Refusal> {
    // One at a time: each one uses a good amount of memory, and the limit has to see the one before
    let mut attempts = shared.attempts.lock().await;
    let is_known = shared.access.is_known(peer.address, now()).unwrap_or(false);
    if let Some(wait) = attempts.wait(peer.address, is_known, Instant::now()) {
        return Err(Refusal::Wait(wait.as_secs() + 1));
    }
    let hash = shared.access.password().map_err(Refusal::Failed)?.ok_or(Refusal::NoPassword)?;
    let expected = hash.clone();
    let is_right = tokio::task::spawn_blocking(move || is_password(&password, &expected)).await.unwrap_or(false);
    if !is_right {
        attempts.failed(peer.address, Instant::now());
        say(format!("Refused a wrong password from {peer}"));
        return Err(Refusal::Wrong);
    }
    attempts.succeeded(peer.address);
    Ok(hash)
}

pub async fn log_in(State(shared): State<Arc<Shared>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Body) -> Response {
    let peer = Peer::new(peer, &headers);
    // Always sent by browsers, so another page can't do this
    let Some(origin) = origin_of(&headers).filter(|origin| shared.allows(origin)) else {
        return answer(StatusCode::FORBIDDEN, "This page is not in the allowed_origins of the daemon");
    };
    // Also limits how many wait for their turn below
    let Some(_place) = shared.strangers.enter(peer.address) else {
        return answer(StatusCode::SERVICE_UNAVAILABLE, "Too many connections. Try again later");
    };
    let body = timeout(BODY_TIMEOUT, to_bytes(body, MAX_BODY)).await;
    let Some(Login { password, only }) = body.ok().and_then(Result::ok).and_then(|body| serde_json::from_slice(&body).ok()) else {
        return answer(StatusCode::BAD_REQUEST, "Invalid login");
    };

    let hash = match check_password(&shared, &peer, password).await {
        Ok(hash) => hash,
        Err(refusal) => {
            let status = match refusal {
                Refusal::Wait(_) => StatusCode::TOO_MANY_REQUESTS,
                Refusal::NoPassword => StatusCode::CONFLICT,
                Refusal::Wrong => StatusCode::UNAUTHORIZED,
                Refusal::Failed(e) => return failure(&e),
            };
            let mut response = answer(status, &refusal.to_string());
            if let Refusal::Wait(seconds) = refusal {
                response.headers_mut().insert(header::RETRY_AFTER, seconds.into());
            }
            return response;
        }
    };

    let agent = headers.get(header::USER_AGENT).and_then(|value| value.to_str().ok()).unwrap_or_default();
    let browser = browser(agent);
    let opened = match only {
        true => {
            let old = session(&headers, origin).unwrap_or_default();
            shared.access.open_only_session(&hash, &browser, peer.address, now(), old)
        }
        false => shared.access.open_session(&hash, &browser, peer.address, now()),
    };
    match opened {
        Ok(Some((name, secret))) => {
            let others = if only { ", ending all the other ones of browsers" } else { "" };
            say(format!("New session {name} from {peer}{others}"));
            with_cookie(origin, &secret, COOKIE_LIFE)
        }
        Ok(None) => answer(StatusCode::UNAUTHORIZED, "Wrong password"),
        Err(e) => failure(&e),
    }
}

pub async fn log_out(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let Some(origin) = origin_of(&headers).filter(|origin| shared.allows(origin)) else {
        return answer(StatusCode::FORBIDDEN, "This page is not in the allowed_origins of the daemon");
    };
    if let Some(secret) = session(&headers, origin) {
        match shared.access.close_session(secret) {
            Ok(Some(name)) => say(format!("{name} logged out")),
            Ok(None) => {}
            Err(e) => return failure(&e),
        }
    }
    with_cookie(origin, "", Duration::ZERO)
}

fn answer(status: StatusCode, message: &str) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], message.to_string()).into_response()
}

fn failure(error: &str) -> Response {
    say(format!("Failed to use the list of who may enter: {error}"));
    answer(StatusCode::INTERNAL_SERVER_ERROR, "Something failed in the daemon")
}

/// The name of the cookie, and what protects it. Without HTTPS the page is in the same computer, and some browsers
/// refuse a `Secure` one. With `__Host-` the browser refuses one made by another site of the same domain.
fn cookie_for(origin: &str) -> (&'static str, &'static str) {
    match origin.starts_with("https://") {
        true => ("__Host-ircling", "; Secure"),
        false => ("ircling", ""),
    }
}

fn with_cookie(origin: &str, secret: &str, life: Duration) -> Response {
    let mut response = answer(StatusCode::NO_CONTENT, "");
    response.headers_mut().insert(header::SET_COOKIE, cookie(origin, secret, life));
    response
}

fn cookie(origin: &str, secret: &str, life: Duration) -> HeaderValue {
    let (name, secure) = cookie_for(origin);
    let cookie = format!("{name}={secret}; Path=/; Max-Age={}; HttpOnly; SameSite=Strict{secure}", life.as_secs());
    HeaderValue::from_str(&cookie).expect("the secret is hexadecimal")
}

/// The same cookie of a valid session, but starting its life again, so that who uses the page never has to log in.
pub fn renewed_cookie(origin: &str, secret: &str) -> HeaderValue {
    cookie(origin, secret, COOKIE_LIFE)
}

/// The secret in the cookie of a page.
pub fn session<'a>(headers: &'a HeaderMap, origin: &str) -> Option<&'a str> {
    let (name, _) = cookie_for(origin);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .find_map(|cookie| cookie.trim().strip_prefix(name)?.strip_prefix('='))
}

/// A short description, to know which is which in the list. Has nothing of the original text, that can be anything.
fn browser(agent: &str) -> String {
    let find = |names: &[(&str, &'static str)]| names.iter().find(|(text, _)| agent.contains(text)).map(|(_, name)| *name);
    // Most of them also say that they are the ones that come later
    let name = find(&[
        ("Edg", "Edge"),
        ("OPR/", "Opera"),
        ("SamsungBrowser", "Samsung Internet"),
        ("Firefox/", "Firefox"),
        ("FxiOS/", "Firefox"),
        ("Chrome/", "Chrome"),
        ("CriOS/", "Chrome"),
        ("Safari/", "Safari"),
    ]);
    let system = find(&[
        ("Android", "Android"),
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Windows", "Windows"),
        ("Macintosh", "Mac"),
        ("CrOS", "ChromeOS"),
        ("Linux", "Linux"),
    ]);
    let name = name.unwrap_or("Unknown browser");
    system.map_or(name.to_string(), |system| format!("{name} in {system}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_who_guesses_wait() {
        let mut attempts = Attempts::default();
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let (one, other) = (ip("2001:db8::1"), ip("192.0.2.1"));
        for _ in 0..FREE_FAILURES {
            assert_eq!(attempts.wait(one, false, start), None);
            attempts.failed(one, start);
        }
        assert_eq!(attempts.wait(one, false, start), Some(MIN_WAIT));
        assert_eq!(attempts.wait(ip("2001:db8::ffff"), false, start), Some(MIN_WAIT));
        assert_eq!((attempts.wait(other, false, start), attempts.wait(one, false, after(60))), (None, None));
        attempts.failed(one, after(60));
        assert_eq!(attempts.wait(one, false, after(61)), Some(Duration::from_secs(119)));
        attempts.succeeded(one);
        assert_eq!(attempts.wait(one, false, after(61)), None);

        // Many addresses together
        for i in 0..MAX_FAILURES {
            attempts.failed(IpAddr::from([10, 0, 0, i as u8]), after(62));
        }
        assert!(attempts.wait(other, false, after(63)).is_some());
        // Except for one that is known, which still has its own limit
        assert_eq!(attempts.wait(other, true, after(63)), None);
        for _ in 0..FREE_FAILURES {
            attempts.failed(other, after(63));
        }
        assert_eq!(attempts.wait(other, true, after(63)), Some(MIN_WAIT));
        assert_eq!(attempts.wait(other, false, after(63 + 3600)), None);
        assert!(attempts.addresses.is_empty());
    }

    #[test]
    fn reads_the_cookie() {
        let mut headers = HeaderMap::new();
        headers.append(header::COOKIE, HeaderValue::from_static("irclingx=0; a=b"));
        headers.append(header::COOKIE, HeaderValue::from_static("x=ircling=9; ircling=1; __Host-ircling=2"));
        assert_eq!(session(&headers, "http://localhost:8080"), Some("1"));
        assert_eq!(session(&headers, "https://irc.example.org"), Some("2"));
        headers.clear();
        assert_eq!(session(&headers, "https://irc.example.org"), None);
    }

    #[test]
    fn describes_browsers() {
        let firefox = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
        let edge = "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36 Edg/140.0";
        let safari = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605 (KHTML, like Gecko) Version/18.0 Mobile Safari/604.1";
        assert_eq!(
            [firefox, edge, safari, "\x1b"].map(browser),
            ["Firefox in Linux", "Edge in Windows", "Safari in iPhone", "Unknown browser"]
        );
    }
}
