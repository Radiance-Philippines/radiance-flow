//! The one way Flow talks to GitHub's REST API (issue #25), following GitHub's own best practices
//! (<https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api?apiVersion=2026-03-10>).
//! Every call Flow makes, App or token, goes through [`GhClient::send`]:
//!
//! * **One serial queue per credential.** Calls made with the same [`Cred`] go one at a time, in the order they ask;
//!   at least [`Pacing::write_gap`] (1 s) passes between two `POST`/`PATCH`/`PUT`/`DELETE` calls of a credential.
//! * **Rate limits.** `retry-after` is honoured; `x-ratelimit-remaining: 0` waits until `x-ratelimit-reset` (UTC epoch
//!   seconds); any other limit answer waits at least a minute. Repeated limit answers back off exponentially and then
//!   fail with [`Error::RateLimited`]. While a credential is limited nothing is sent for it.
//! * **Conditional requests.** A `GET` stores `etag` / `last-modified` per credential and URL (in memory, a bounded
//!   LRU) and sends `if-none-match` / `if-modified-since` next time; a 304 reuses the stored body. Never on unsafe
//!   methods. `x-poll-interval` is honoured: inside it a stored answer is served without a call.
//! * **Redirects** are followed by hand: a 301/308 is remembered (the next call goes straight to the new URL), a 302/307
//!   is one-off. The credential is only sent to the host it was meant for.
//! * **Pagination** only through `Link` headers ([`Resp::next_link`], [`GhClient::pages`]); URLs are never built from
//!   other URLs.
//! * **Failures are not retried blindly.** A 5xx is retried a few times with exponential backoff; a 4xx never. An
//!   identical `GET` that keeps failing is not sent again for a while; a repeated 404 is first logged once as a
//!   possible auth problem and then rechecked much later ([`Pacing::not_found_recheck`]).
//! * Every call sends `Accept: application/vnd.github+json`, `X-GitHub-Api-Version: 2026-03-10` and
//!   `User-Agent: radiance-flow`.
//! * The last `x-ratelimit-*` values of each credential are kept ([`GhClient::limits`]) for the admin to see.
//!
//! A credential's token never appears in a log line, an error or a debug print.
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use parking_lot::{Mutex, RwLock};
use reqwest::header::{ACCEPT, CONTENT_LENGTH, HeaderMap, HeaderValue, IF_MODIFIED_SINCE, IF_NONE_MATCH, LOCATION};
use reqwest::{Method, Url};
use serde::de::DeserializeOwned;

/// The REST API version every call asks for.
pub const API_VERSION: &str = "2026-03-10";
pub const USER_AGENT: &str = "radiance-flow";
pub const ACCEPT_JSON: &str = "application/vnd.github+json";
const MAX_HOPS: u32 = 5;
const DAY: Duration = Duration::from_secs(86_400);
const FAILURE_BODY: usize = 4096;

/// The waits and limits. [`Pacing::default`] is GitHub's advice; tests use [`Pacing::fast`].
#[derive(Debug, Clone)]
pub struct Pacing {
    /// Least time between two unsafe calls (`POST`, `PATCH`, `PUT`, `DELETE`) of one credential.
    pub write_gap: Duration,
    /// How long to wait after a limit answer that names no time (no `retry-after`, `x-ratelimit-remaining` not 0).
    pub limit_wait: Duration,
    /// Limit answers in a row before the call fails; each secondary-limit wait doubles.
    pub max_limit_hits: u32,
    /// The longest single wait Flow will sit out; a limit that asks for more fails at once.
    pub max_wait: Duration,
    /// Retries after a network failure or a 5xx (the waits start at `backoff` and double).
    pub server_retries: u32,
    pub backoff: Duration,
    /// A `GET` that failed twice in a row is not sent again for this long (doubling, up to ten times).
    pub failure_cooldown: Duration,
    /// A `GET` that answered 404 twice in a row is not sent again for this long.
    pub not_found_recheck: Duration,
    /// Answers kept for conditional requests, and the biggest body kept.
    pub cache_entries: usize,
    pub cache_body_max: usize,
    pub timeout: Duration,
}

impl Default for Pacing {
    fn default() -> Self {
        Self {
            write_gap: Duration::from_secs(1),
            limit_wait: Duration::from_secs(60),
            max_limit_hits: 4,
            max_wait: Duration::from_secs(3600),
            server_retries: 2,
            backoff: Duration::from_secs(1),
            failure_cooldown: Duration::from_secs(60),
            not_found_recheck: Duration::from_secs(900),
            cache_entries: 256,
            cache_body_max: 2 * 1024 * 1024,
            timeout: Duration::from_secs(30),
        }
    }
}

impl Pacing {
    /// Millisecond waits, for tests that must not sit through GitHub's real ones.
    #[must_use]
    pub fn fast() -> Self {
        Self {
            write_gap: Duration::from_millis(5),
            limit_wait: Duration::from_millis(60),
            max_limit_hits: 3,
            max_wait: Duration::from_secs(30),
            server_retries: 2,
            backoff: Duration::from_millis(5),
            failure_cooldown: Duration::from_millis(300),
            not_found_recheck: Duration::from_millis(600),
            cache_entries: 8,
            cache_body_max: 64 * 1024,
            timeout: Duration::from_secs(10),
        }
    }
}

/// A credential: a label (the queue and the rate limit belong to it) and the token. The label must not hold the token.
#[derive(Clone)]
pub struct Cred {
    pub label: String,
    token: String,
}

impl Cred {
    #[must_use]
    pub fn new(label: impl Into<String>, token: impl Into<String>) -> Self {
        Self { label: label.into(), token: token.into() }
    }

    /// A call that carries no token (the App manifest's code exchange).
    #[must_use]
    pub fn anonymous(label: impl Into<String>) -> Self {
        Self::new(label, String::new())
    }
}

impl std::fmt::Debug for Cred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cred").field("label", &self.label).finish_non_exhaustive()
    }
}

/// A request body.
#[derive(Clone, Default)]
pub enum Body {
    #[default]
    None,
    Json(serde_json::Value),
    /// Made again for every try or redirect (an upload).
    Stream(Arc<dyn Fn() -> reqwest::Body + Send + Sync>),
}

/// One call.
#[derive(Clone)]
pub struct Req {
    method: Method,
    url: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    accept: Option<String>,
    body: Body,
    timeout: Option<Duration>,
    fresh: bool,
}

impl Req {
    fn new(method: Method, url: impl Into<String>) -> Self {
        Self { method, url: url.into(), query: Vec::new(), headers: Vec::new(), accept: None, body: Body::None, timeout: None, fresh: false }
    }

    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self::new(Method::GET, url)
    }

    #[must_use]
    pub fn post(url: impl Into<String>) -> Self {
        Self::new(Method::POST, url)
    }

    #[must_use]
    pub fn patch(url: impl Into<String>) -> Self {
        Self::new(Method::PATCH, url)
    }

    #[must_use]
    pub fn put(url: impl Into<String>) -> Self {
        Self::new(Method::PUT, url)
    }

    #[must_use]
    pub fn delete(url: impl Into<String>) -> Self {
        Self::new(Method::DELETE, url)
    }

    #[must_use]
    pub fn json(mut self, v: serde_json::Value) -> Self {
        self.body = Body::Json(v);
        self
    }

    #[must_use]
    pub fn stream(mut self, f: Arc<dyn Fn() -> reqwest::Body + Send + Sync>) -> Self {
        self.body = Body::Stream(f);
        self
    }

    #[must_use]
    pub fn accept(mut self, accept: &str) -> Self {
        self.accept = Some(accept.to_owned());
        self
    }

    #[must_use]
    pub fn query(mut self, key: &str, value: &str) -> Self {
        self.query.push((key.to_owned(), value.to_owned()));
        self
    }

    /// An extra header (`Content-Type` of an upload). The ones this client owns (authorization, accept, API version,
    /// user agent) cannot be replaced this way.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    #[must_use]
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = Some(t);
        self
    }

    /// The admin asked for it now: skip the "failed before, not again yet" pause (rate limits still apply).
    #[must_use]
    pub fn fresh(mut self) -> Self {
        self.fresh = true;
        self
    }

    fn is_unsafe(&self) -> bool {
        !matches!(self.method, Method::GET | Method::HEAD)
    }

    fn full_url(&self) -> Result<Url, Error> {
        let mut u = Url::parse(&self.url).map_err(|_| Error::Invalid("not a URL".into()))?;
        if !self.query.is_empty() {
            u.query_pairs_mut().extend_pairs(self.query.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        }
        Ok(u)
    }
}

/// GitHub's answer (a stored one for a 304 or a pause).
#[derive(Clone, Debug)]
pub struct Resp {
    pub status: u16,
    headers: HeaderMap,
    pub body: Bytes,
    /// Served from the stored answer (a 304, or inside `x-poll-interval`): no data was sent.
    pub from_cache: bool,
    /// A repeat of a failing `GET`: GitHub was not asked this time.
    pub suppressed: bool,
}

impl Resp {
    #[must_use]
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub fn json<T: DeserializeOwned>(&self) -> Result<T, Error> {
        serde_json::from_slice(&self.body).map_err(|e| Error::Decode(e.to_string()))
    }

    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// GitHub's `message` of an error answer.
    #[must_use]
    pub fn message(&self) -> String {
        serde_json::from_slice::<serde_json::Value>(&self.body)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// The URL of the next page, from the `Link` header (the only way to page).
    #[must_use]
    pub fn next_link(&self) -> Option<String> {
        link_rel(self.header("link")?, "next")
    }

    /// How long GitHub asks a poller to wait (`x-poll-interval`).
    #[must_use]
    pub fn poll_interval(&self) -> Option<Duration> {
        self.header("x-poll-interval")?.trim().parse::<u64>().ok().map(Duration::from_secs)
    }
}

/// The URL of the `Link` header entry with `rel="<want>"`.
fn link_rel(header: &str, want: &str) -> Option<String> {
    let mut rest = header;
    while let Some(open) = rest.find('<') {
        let after = &rest[open + 1..];
        let close = after.find('>')?;
        let url = &after[..close];
        let tail = &after[close + 1..];
        let end = tail.find('<').unwrap_or(tail.len());
        let params = &tail[..end];
        if params.split(';').map(|p| p.trim().trim_end_matches(',').trim()).any(|p| {
            p.strip_prefix("rel=").is_some_and(|v| v.trim_matches('"').split_whitespace().any(|r| r == want))
        }) {
            return Some(url.to_owned());
        }
        rest = &tail[end..];
    }
    None
}

#[derive(Debug, Clone)]
pub enum Error {
    /// The network failed (after the retries).
    Network(String),
    /// GitHub is limiting this credential: nothing more is sent until `until` (UTC epoch seconds).
    RateLimited { until: i64, message: String },
    Decode(String),
    Invalid(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Network(m) => write!(f, "GitHub: {m}"),
            Error::RateLimited { until, message } => write!(f, "GitHub is limiting this credential until {until} (UTC epoch seconds): {message}"),
            Error::Decode(m) => write!(f, "GitHub: bad answer: {m}"),
            Error::Invalid(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for Error {}

/// The last rate limit a credential saw, for the admin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimit {
    pub label: String,
    /// -1 = not seen yet.
    pub limit: i64,
    pub remaining: i64,
    /// UTC epoch seconds, 0 = not seen yet.
    pub reset: i64,
    pub resource: String,
    /// When the numbers were read (epoch ms).
    pub updated_at_ms: i64,
    /// Flow is holding calls back until this time (epoch seconds), 0 = not limited now.
    pub blocked_until: i64,
}

/// A page-by-page read.
#[derive(Debug, Default)]
pub struct Pages {
    /// The answers in order; every one is a success except possibly the last.
    pub items: Vec<Resp>,
    /// The page limit was reached with more pages left.
    pub more: bool,
}

struct Inner {
    last_write: Option<Instant>,
    blocked_until: Option<Instant>,
    blocked_epoch: i64,
    limit_hits: u32,
}

struct CredState {
    queue: tokio::sync::Mutex<Inner>,
    info: Mutex<RateLimit>,
}

#[derive(Clone)]
struct Stored {
    etag: Option<String>,
    last_modified: Option<String>,
    headers: HeaderMap,
    body: Bytes,
    /// `x-poll-interval`: until then the stored answer is served without a call.
    fresh_until: Option<Instant>,
}

#[derive(Clone)]
struct Failure {
    count: u32,
    status: u16,
    body: Bytes,
    until: Instant,
}

struct Lru<K, V> {
    cap: usize,
    tick: u64,
    map: HashMap<K, (V, u64)>,
}

impl<K: Hash + Eq + Clone, V> Lru<K, V> {
    fn new(cap: usize) -> Self {
        Self { cap: cap.max(1), tick: 0, map: HashMap::new() }
    }

    fn get(&mut self, k: &K) -> Option<&V> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(k).map(|e| {
            e.1 = t;
            &e.0
        })
    }

    fn put(&mut self, k: K, v: V, cap: usize) {
        self.cap = cap.max(1);
        self.tick += 1;
        self.map.insert(k, (v, self.tick));
        while self.map.len() > self.cap {
            let Some(old) = self.map.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone()) else { break };
            self.map.remove(&old);
        }
    }

    fn remove(&mut self, k: &K) {
        self.map.remove(k);
    }
}

type Key = (String, String);
type FailKey = (String, String, String);

struct Shared {
    http: reqwest::Client,
    pacing: RwLock<Pacing>,
    creds: Mutex<HashMap<String, Arc<CredState>>>,
    cache: Mutex<Lru<Key, Stored>>,
    redirects: Mutex<Lru<Key, String>>,
    failures: Mutex<Lru<FailKey, Failure>>,
}

/// The client. Cheap to clone: clones share the queues, the rate-limit numbers and the stored answers.
#[derive(Clone)]
pub struct GhClient {
    s: Arc<Shared>,
}

impl Default for GhClient {
    fn default() -> Self {
        Self::new(Pacing::default())
    }
}

fn epoch_f64() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn epoch_ms() -> i64 {
    (epoch_f64() * 1000.0) as i64
}

fn num(r: &Resp, name: &str) -> Option<i64> {
    r.header(name)?.trim().parse().ok()
}

fn net(e: reqwest::Error) -> Error {
    let kind = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect"
    } else {
        "the request failed"
    };
    Error::Network(format!("{kind} ({})", e.without_url()))
}

struct Limited {
    wait: Duration,
    /// The primary limit: the wait is until `x-ratelimit-reset`, not a guess, so it does not double.
    primary: bool,
}

impl GhClient {
    #[must_use]
    pub fn new(pacing: Pacing) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self {
            s: Arc::new(Shared {
                http,
                cache: Mutex::new(Lru::new(pacing.cache_entries)),
                redirects: Mutex::new(Lru::new(256)),
                failures: Mutex::new(Lru::new(512)),
                pacing: RwLock::new(pacing),
                creds: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Replaces the waits (for every clone). Tests only.
    pub fn set_pacing(&self, p: Pacing) {
        *self.s.pacing.write() = p;
    }

    #[must_use]
    pub fn pacing(&self) -> Pacing {
        self.s.pacing.read().clone()
    }

    fn state(&self, label: &str) -> Arc<CredState> {
        let mut m = self.s.creds.lock();
        Arc::clone(m.entry(label.to_owned()).or_insert_with(|| {
            Arc::new(CredState {
                queue: tokio::sync::Mutex::new(Inner { last_write: None, blocked_until: None, blocked_epoch: 0, limit_hits: 0 }),
                info: Mutex::new(RateLimit {
                    label: label.to_owned(),
                    limit: -1,
                    remaining: -1,
                    reset: 0,
                    resource: String::new(),
                    updated_at_ms: 0,
                    blocked_until: 0,
                }),
            })
        }))
    }

    /// The rate limit each credential last saw (labels in order).
    #[must_use]
    pub fn limits(&self) -> Vec<RateLimit> {
        let mut v: Vec<RateLimit> = self.s.creds.lock().values().map(|c| c.info.lock().clone()).collect();
        v.sort_by(|a, b| a.label.cmp(&b.label));
        v
    }

    /// One call, through the credential's queue (see the crate docs for every rule it keeps).
    ///
    /// `Ok` carries any answer GitHub gave, an error status included (the caller decides what a 404 means);
    /// `Err` is a network failure that outlasted its retries, a rate limit that outlasted its patience, or a bad URL.
    pub async fn send(&self, cred: &Cred, req: Req) -> Result<Resp, Error> {
        let pacing = self.pacing();
        let st = self.state(&cred.label);
        let mut inner = st.queue.lock().await;
        let full = req.full_url()?.to_string();
        let start = self.s.redirects.lock().get(&(cred.label.clone(), full.clone())).cloned().unwrap_or_else(|| full.clone());
        let unsafe_m = req.is_unsafe();
        let cache_key: Key = (cred.label.clone(), start.clone());
        let fail_key: FailKey = (cred.label.clone(), req.method.to_string(), start.clone());
        if !unsafe_m {
            if let Some(s) = self.s.cache.lock().get(&cache_key).filter(|s| s.fresh_until.is_some_and(|t| Instant::now() < t)) {
                return Ok(Resp { status: 200, headers: s.headers.clone(), body: s.body.clone(), from_cache: true, suppressed: false });
            }
            if !req.fresh
                && let Some(f) = self.s.failures.lock().get(&fail_key).filter(|f| Instant::now() < f.until)
            {
                return Ok(Resp { status: f.status, headers: HeaderMap::new(), body: f.body.clone(), from_cache: false, suppressed: true });
            }
        }
        let mut tries = 0_u32;
        loop {
            self.wait_unblocked(&mut inner, &pacing).await?;
            if unsafe_m
                && let Some(last) = inner.last_write
            {
                let rest = pacing.write_gap.saturating_sub(last.elapsed());
                if !rest.is_zero() {
                    tokio::time::sleep(rest).await;
                }
            }
            let stored = if unsafe_m { None } else { self.s.cache.lock().get(&cache_key).cloned() };
            let sent = self.round_trip(cred, &req, &start, &full, stored.as_ref(), &pacing).await;
            if unsafe_m {
                inner.last_write = Some(Instant::now());
            }
            let resp = match sent {
                Ok(r) => r,
                Err(e) => {
                    if tries < pacing.server_retries {
                        tries += 1;
                        tokio::time::sleep(pacing.backoff * 2_u32.pow(tries - 1)).await;
                        continue;
                    }
                    return Err(e);
                }
            };
            self.note_limits(&st, &resp);
            if resp.ok() {
                inner.limit_hits = 0;
                self.s.failures.lock().remove(&fail_key);
                if !unsafe_m {
                    self.store(&cache_key, &resp, &pacing);
                }
                return Ok(resp);
            }
            if let Some(l) = limited(&resp, &pacing) {
                inner.limit_hits += 1;
                let wait = if l.primary { l.wait } else { l.wait.checked_mul(2_u32.saturating_pow(inner.limit_hits - 1)).unwrap_or(DAY) };
                let wait = wait.min(DAY);
                let epoch = (epoch_f64() + wait.as_secs_f64()).ceil() as i64;
                inner.blocked_until = Some(Instant::now() + wait);
                inner.blocked_epoch = epoch;
                st.info.lock().blocked_until = epoch;
                tracing::warn!(
                    "GitHub limits credential {} (answer {}, {} in a row): holding calls for {} s",
                    cred.label,
                    resp.status,
                    inner.limit_hits,
                    wait.as_secs()
                );
                if inner.limit_hits > pacing.max_limit_hits || wait > pacing.max_wait {
                    return Err(Error::RateLimited { until: epoch, message: resp.message() });
                }
                continue;
            }
            if (500..600).contains(&resp.status) && tries < pacing.server_retries {
                tries += 1;
                tokio::time::sleep(pacing.backoff * 2_u32.pow(tries - 1)).await;
                continue;
            }
            if !unsafe_m {
                self.record_failure(&fail_key, &resp, &pacing);
            }
            return Ok(resp);
        }
    }

    /// Reads a list page by page, following `Link: rel="next"` only. Stops at `max_pages`, or at the first answer
    /// that is not a success (it is the last item).
    pub async fn pages(&self, cred: &Cred, first: Req, max_pages: usize) -> Result<Pages, Error> {
        let mut out = Pages::default();
        let mut req = first;
        for _ in 0..max_pages.max(1) {
            let resp = self.send(cred, req.clone()).await?;
            let next = if resp.ok() { resp.next_link() } else { None };
            out.items.push(resp);
            match next {
                Some(url) => {
                    // the same call (headers, timeout) for the next page, at the URL GitHub gave
                    req.url = url;
                    req.query.clear();
                }
                None => return Ok(out),
            }
        }
        out.more = out.items.last().is_some_and(|r| r.next_link().is_some());
        Ok(out)
    }

    async fn wait_unblocked(&self, inner: &mut Inner, pacing: &Pacing) -> Result<(), Error> {
        if let Some(until) = inner.blocked_until {
            let wait = until.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                if wait > pacing.max_wait {
                    return Err(Error::RateLimited { until: inner.blocked_epoch, message: "still limited".into() });
                }
                tokio::time::sleep(wait).await;
            }
            inner.blocked_until = None;
        }
        Ok(())
    }

    fn note_limits(&self, st: &CredState, r: &Resp) {
        let (limit, remaining, reset) = (num(r, "x-ratelimit-limit"), num(r, "x-ratelimit-remaining"), num(r, "x-ratelimit-reset"));
        if limit.is_none() && remaining.is_none() && reset.is_none() {
            return;
        }
        let mut i = st.info.lock();
        if let Some(v) = limit {
            i.limit = v;
        }
        if let Some(v) = remaining {
            i.remaining = v;
        }
        if let Some(v) = reset {
            i.reset = v;
        }
        if let Some(v) = r.header("x-ratelimit-resource") {
            v.clone_into(&mut i.resource);
        }
        i.updated_at_ms = epoch_ms();
        if i.blocked_until != 0 && (epoch_f64() as i64) >= i.blocked_until && r.ok() {
            i.blocked_until = 0;
        }
    }

    fn store(&self, key: &Key, r: &Resp, pacing: &Pacing) {
        let etag = r.header("etag").map(str::to_owned);
        let last_modified = r.header("last-modified").map(str::to_owned);
        if r.from_cache {
            // a 304: the stored body stays, the poll window moves
            if let Some(p) = r.poll_interval() {
                let mut c = self.s.cache.lock();
                if let Some(s) = c.get(key).cloned() {
                    c.put(key.clone(), Stored { fresh_until: Some(Instant::now() + p), ..s }, pacing.cache_entries);
                }
            }
            return;
        }
        if (etag.is_none() && last_modified.is_none()) || r.body.len() > pacing.cache_body_max {
            self.s.cache.lock().remove(key);
            return;
        }
        let fresh_until = r.poll_interval().map(|p| Instant::now() + p);
        self.s.cache.lock().put(key.clone(), Stored { etag, last_modified, headers: r.headers.clone(), body: r.body.clone(), fresh_until }, pacing.cache_entries);
    }

    fn record_failure(&self, key: &FailKey, r: &Resp, pacing: &Pacing) {
        let mut f = self.s.failures.lock();
        let count = f.get(key).map_or(0, |x| x.count) + 1;
        let now = Instant::now();
        let hold = match r.status {
            404 => {
                if count == 1 {
                    // once: a 404 can be a wrong token as well as a missing thing
                    tracing::warn!("GitHub answered 404 for {} to credential {}: if the resource exists, the credential may lack access to it", key.2.split('?').next().unwrap_or(""), key.0);
                    Duration::ZERO
                } else {
                    pacing.not_found_recheck
                }
            }
            s if s >= 500 => {
                if count >= 2 { (pacing.failure_cooldown * 2_u32.pow((count - 2).min(3))).min(Duration::from_secs(600)) } else { Duration::ZERO }
            }
            _ => {
                if count >= 2 { pacing.failure_cooldown } else { Duration::ZERO }
            }
        };
        let body = r.body.slice(..r.body.len().min(FAILURE_BODY));
        f.put(key.clone(), Failure { count, status: r.status, body, until: now + hold }, 512);
    }

    /// One try: the request and its redirects (by hand), with the validators of a stored answer.
    async fn round_trip(&self, cred: &Cred, req: &Req, start: &str, full: &str, stored: Option<&Stored>, pacing: &Pacing) -> Result<Resp, Error> {
        let mut url = Url::parse(start).map_err(|_| Error::Invalid("not a URL".into()))?;
        let origin = (url.host_str().map(str::to_owned), url.port_or_known_default());
        let mut hops = 0;
        loop {
            let mut rb = self
                .s
                .http
                .request(req.method.clone(), url.clone())
                .header(ACCEPT, req.accept.as_deref().unwrap_or(ACCEPT_JSON))
                .header("x-github-api-version", API_VERSION)
                .timeout(req.timeout.unwrap_or(pacing.timeout));
            // the token only goes to the host it was meant for
            if !cred.token.is_empty() && (url.host_str().map(str::to_owned), url.port_or_known_default()) == origin {
                rb = rb.bearer_auth(&cred.token);
            }
            for (k, v) in &req.headers {
                if !matches!(k.to_ascii_lowercase().as_str(), "authorization" | "accept" | "x-github-api-version" | "user-agent") {
                    rb = rb.header(k.as_str(), v.as_str());
                }
            }
            match &req.body {
                Body::Json(v) => rb = rb.json(v),
                Body::Stream(f) => rb = rb.body(f()),
                Body::None => {
                    if req.is_unsafe() {
                        rb = rb.header(CONTENT_LENGTH, "0");
                    }
                }
            }
            if hops == 0
                && let Some(s) = stored
            {
                if let Some(v) = s.etag.as_deref().and_then(|v| HeaderValue::from_str(v).ok()) {
                    rb = rb.header(IF_NONE_MATCH, v);
                }
                if let Some(v) = s.last_modified.as_deref().and_then(|v| HeaderValue::from_str(v).ok()) {
                    rb = rb.header(IF_MODIFIED_SINCE, v);
                }
            }
            let res = rb.send().await.map_err(net)?;
            let status = res.status().as_u16();
            if matches!(status, 301 | 302 | 307 | 308)
                && hops < MAX_HOPS
                && let Some(next) = res.headers().get(LOCATION).and_then(|l| l.to_str().ok()).and_then(|l| url.join(l).ok())
            {
                if matches!(status, 301 | 308) {
                    // moved for good: the next call goes straight there
                    self.s.redirects.lock().put((cred.label.clone(), full.to_owned()), next.to_string(), 256);
                }
                url = next;
                hops += 1;
                continue;
            }
            let headers = res.headers().clone();
            let body = res.bytes().await.map_err(net)?;
            if status == 304
                && let Some(s) = stored
            {
                // the stored body, with the 304's own rate-limit and poll headers
                let mut h = s.headers.clone();
                for name in ["x-ratelimit-limit", "x-ratelimit-remaining", "x-ratelimit-reset", "x-ratelimit-resource", "x-poll-interval"] {
                    if let Some(v) = headers.get(name) {
                        h.insert(name, v.clone());
                    }
                }
                return Ok(Resp { status: 200, headers: h, body: s.body.clone(), from_cache: true, suppressed: false });
            }
            return Ok(Resp { status, headers, body, from_cache: false, suppressed: false });
        }
    }
}

/// Is this answer a rate limit, and how long to wait: `retry-after`, else until `x-ratelimit-reset` when
/// `x-ratelimit-remaining` is 0, else the default minute.
fn limited(r: &Resp, pacing: &Pacing) -> Option<Limited> {
    if r.status != 403 && r.status != 429 {
        return None;
    }
    let retry_after = num(r, "retry-after");
    let remaining = num(r, "x-ratelimit-remaining");
    let msg = r.message().to_ascii_lowercase();
    if !(r.status == 429 || retry_after.is_some() || remaining == Some(0) || msg.contains("rate limit") || msg.contains("abuse")) {
        return None;
    }
    if let Some(s) = retry_after {
        return Some(Limited { wait: Duration::from_secs(s.max(0) as u64), primary: false });
    }
    if remaining == Some(0)
        && let Some(reset) = num(r, "x-ratelimit-reset")
    {
        let until = reset as f64 - epoch_f64();
        // a reset that is already past still means "not yet": give it a second
        return Some(Limited { wait: Duration::from_secs_f64(until.max(1.0)), primary: true });
    }
    Some(Limited { wait: pacing.limit_wait, primary: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_headers_give_the_next_page_only_by_rel() {
        let h = "<https://api.github.com/x?per_page=100&page=2>; rel=\"next\", <https://api.github.com/x?per_page=100&page=9>; rel=\"last\"";
        assert_eq!(link_rel(h, "next").as_deref(), Some("https://api.github.com/x?per_page=100&page=2"));
        assert_eq!(link_rel(h, "last").as_deref(), Some("https://api.github.com/x?per_page=100&page=9"));
        assert_eq!(link_rel(h, "prev"), None);
        assert_eq!(link_rel("<https://a/b?c=1,2>; rel=\"prev\", <https://a/n>; rel=\"next\"", "next").as_deref(), Some("https://a/n"));
        assert_eq!(link_rel("", "next"), None);
    }

    #[test]
    fn a_credential_never_prints_its_token() {
        let c = Cred::new("app:7", "ghs_secret_token");
        assert!(!format!("{c:?}").contains("ghs_secret_token"));
    }

    #[test]
    fn lru_keeps_the_newest() {
        let mut l: Lru<u32, u32> = Lru::new(2);
        l.put(1, 1, 2);
        l.put(2, 2, 2);
        let _ = l.get(&1);
        l.put(3, 3, 2);
        assert!(l.get(&2).is_none() && l.get(&1).is_some() && l.get(&3).is_some());
    }
}
