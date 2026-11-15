//! An axum router that behaves like the Node live hub (`radiance-pos/live-hub/server.mjs`, `LIVE_SOURCE=push`).
//!
//! Serve it with `into_make_service_with_connect_info::<SocketAddr>()` so the per-address cap sees the client's
//! address; without it every client counts as one address (0.0.0.0).

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::response::Response;
use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream::{self, Stream};
use http::{HeaderName, HeaderValue, Method, StatusCode};
use parking_lot::Mutex;
use tokio::time::Instant;

use crate::hub::{KeyStats, Line, LiveEvent, LiveHub, Refusal, Resume, Subscribe, now_ms};
use crate::js::{self, JsObject, JsValue};
use crate::sysinfo;
use crate::ticket;

const MAX_PUSH_BYTES: usize = 2 * 1024 * 1024;
const HEARTBEAT: Duration = Duration::from_secs(15);
const HEARTBEAT_CHECK: Duration = Duration::from_secs(5);
const LOOP_RES_MS: u64 = 20;
/// Offsets above this cannot be told apart as JS numbers; such pushed ids are dropped.
const MAX_SAFE_ID: f64 = 9_007_199_254_740_991.0;

#[derive(Clone, Debug)]
pub struct CompatConfig {
    /// The shared secret (tickets, pushes, /status).
    pub secret: String,
    /// Origins allowed on /stream.
    pub origins: Vec<String>,
    /// The hub topic the compat routes use ("pos.live").
    pub topic: String,
    /// What /status shows as `node`.
    pub version: String,
}

impl CompatConfig {
    pub fn new(secret: impl Into<String>) -> Self {
        Self {
            secret: secret.into(),
            origins: vec!["https://posv3.radianceph.com".to_owned()],
            topic: "pos.live".to_owned(),
            version: format!("flow-events-{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

#[derive(Default)]
struct Counters {
    opened: AtomicU64,
    refused_full: AtomicU64,
    refused_person: AtomicU64,
    refused_ticket: AtomicU64,
    pushes: AtomicU64,
    bad_pushes: AtomicU64,
    taken: AtomicU64,
    last_push_at: AtomicI64,
}

struct Minute {
    at_ms: i64,
    cpu_ms: f64,
    cpu_pct: Option<f64>,
    loop_ms: Option<[f64; 3]>,
}

struct Shared {
    hub: Arc<LiveHub>,
    cfg: CompatConfig,
    started_ms: i64,
    counters: Counters,
    minute: Mutex<Minute>,
    /// Event loop lateness samples (ms) of the current minute.
    samples: Mutex<Vec<f64>>,
}

/// The compat routes over `hub`. Starts a small background ticker (event loop delay, CPU per minute) when called
/// inside a tokio runtime.
pub fn router(hub: Arc<LiveHub>, cfg: CompatConfig) -> Router {
    let now = now_ms();
    let shared = Arc::new(Shared {
        hub,
        cfg,
        started_ms: now,
        counters: Counters::default(),
        minute: Mutex::new(Minute { at_ms: now, cpu_ms: sysinfo::cpu_ms(), cpu_pct: None, loop_ms: None }),
        samples: Mutex::new(Vec::new()),
    });
    spawn_ticker(&shared);
    Router::new().fallback(handle).with_state(shared)
}

fn spawn_ticker(shared: &Arc<Shared>) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
    let weak = Arc::downgrade(shared);
    rt.spawn(async move {
        let mut last = Instant::now();
        let mut minute_at = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(LOOP_RES_MS)).await;
            let Some(st) = weak.upgrade() else { break };
            let late = last.elapsed().saturating_sub(Duration::from_millis(LOOP_RES_MS));
            last = Instant::now();
            st.samples.lock().push(round2(late.as_secs_f64() * 1000.0));
            if minute_at.elapsed() >= Duration::from_secs(60) {
                minute_at = Instant::now();
                st.roll_minute();
            }
        }
    });
}

fn round2(x: f64) -> f64 {
    crate::js_round(x * 100.0) / 100.0
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil().max(1.0) as usize;
    sorted[rank.min(sorted.len()) - 1]
}

impl Shared {
    fn loop_stats(&self, reset: bool) -> [f64; 3] {
        let mut s = self.samples.lock();
        let mut v = s.clone();
        if reset {
            s.clear();
        }
        v.sort_by(f64::total_cmp);
        [percentile(&v, 50.0), percentile(&v, 99.0), v.last().copied().unwrap_or(0.0)]
    }

    fn roll_minute(&self) {
        let now = now_ms();
        let cpu = sysinfo::cpu_ms();
        let loop_ms = self.loop_stats(true);
        let mut m = self.minute.lock();
        let used = cpu - m.cpu_ms;
        let elapsed = (now - m.at_ms).max(1) as f64;
        *m = Minute { at_ms: now, cpu_ms: cpu, cpu_pct: Some(crate::js_round(used / elapsed * 1000.0) / 10.0), loop_ms: Some(loop_ms) };
    }

    fn status(&self) -> String {
        let now = now_ms();
        self.hub.sweep();
        let keys = self.hub.topic_keys(&self.cfg.topic);
        let (lines, _) = self.hub.topic_counts(&self.cfg.topic);
        let mut shops = JsObject::new();
        for k in &keys {
            shops.insert(k.key.encode_utf16().collect(), shop_json(k));
        }
        let c = &self.counters;
        let last_push = c.last_push_at.load(Ordering::Relaxed);
        let (rss, heap_used, heap_total) = sysinfo::memory();
        let m = self.minute.lock();
        let loop_ms = m.loop_ms.unwrap_or_else(|| self.loop_stats(false));
        let cpu_pct = m.cpu_pct.map_or(JsValue::Null, JsValue::Number);
        drop(m);
        let load = sysinfo::loadavg().iter().map(|x| JsValue::Number(crate::js_round(x * 100.0) / 100.0)).collect();
        let (total, free) = sysinfo::meminfo();
        let cap = self.hub.config();
        let n = |x: u64| JsValue::Number(x as f64);
        let v = JsValue::Object(
            JsObject::new()
                .with("ok", JsValue::Bool(true))
                .with("source", JsValue::str("push"))
                .with("at", JsValue::str(&iso(now)))
                .with("started", JsValue::str(&iso(self.started_ms)))
                .with("up", JsValue::Number(crate::js_round((now - self.started_ms) as f64 / 1000.0)))
                .with("node", JsValue::str(&self.cfg.version))
                .with("lines", JsValue::Number(lines as f64))
                .with(
                    "caps",
                    JsValue::Object(
                        JsObject::new()
                            .with("lines", JsValue::Number(cap.max_lines as f64))
                            .with("perPerson", JsValue::Number(cap.max_per_audience as f64))
                            .with("perAddress", JsValue::Number(cap.max_per_ip as f64))
                            .with("keepEvents", JsValue::Number(cap.keep_events as f64))
                            .with("keepMinutes", JsValue::Number(cap.keep_ms as f64 / 60_000.0)),
                    ),
                )
                .with("shops", JsValue::Object(shops))
                .with(
                    "counts",
                    JsValue::Object(
                        JsObject::new()
                            .with("opened", n(c.opened.load(Ordering::Relaxed)))
                            .with("refusedFull", n(c.refused_full.load(Ordering::Relaxed)))
                            .with("refusedPerson", n(c.refused_person.load(Ordering::Relaxed)))
                            .with("refusedTicket", n(c.refused_ticket.load(Ordering::Relaxed)))
                            .with("pushes", n(c.pushes.load(Ordering::Relaxed)))
                            .with("badPushes", n(c.bad_pushes.load(Ordering::Relaxed)))
                            .with("taken", n(c.taken.load(Ordering::Relaxed)))
                            .with("lastPushAt", if last_push == 0 { JsValue::Null } else { JsValue::str(&iso(last_push)) }),
                    ),
                )
                .with(
                    "memory",
                    JsValue::Object(
                        JsObject::new()
                            .with("rss", JsValue::Number(rss))
                            .with("heapUsed", JsValue::Number(heap_used))
                            .with("heapTotal", JsValue::Number(heap_total)),
                    ),
                )
                .with("cpuPct", cpu_pct)
                .with(
                    "loop",
                    JsValue::Object(
                        JsObject::new()
                            .with("p50", JsValue::Number(loop_ms[0]))
                            .with("p99", JsValue::Number(loop_ms[1]))
                            .with("max", JsValue::Number(loop_ms[2])),
                    ),
                )
                .with("service", sysinfo::cgroup())
                .with(
                    "machine",
                    JsValue::Object(
                        JsObject::new()
                            .with("load", JsValue::Array(load))
                            .with("cpus", JsValue::Number(sysinfo::cpu_count() as f64))
                            .with("memory", JsValue::Number(total))
                            .with("free", JsValue::Number(free)),
                    ),
                ),
        );
        js::stringify(&v)
    }
}

fn shop_json(k: &KeyStats) -> JsValue {
    JsValue::Object(
        JsObject::new()
            .with("lines", JsValue::Number(k.lines as f64))
            .with("people", JsValue::Number(k.audiences as f64))
            .with("buffered", JsValue::Number(k.buffered as f64))
            .with("lastEvent", JsValue::Number(k.last_offset as f64))
            .with("lastAt", if k.last_at_ms == 0 { JsValue::Null } else { JsValue::str(&iso(k.last_at_ms)) }),
    )
}

/// `new Date(ms).toISOString()`
fn iso(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3_600_000, rem / 60_000 % 60, rem / 1000 % 60, rem % 1000)
}

fn secs() -> f64 {
    now_ms() as f64 / 1000.0
}

/// A header's value the way Node shows it: several lines joined by ", ", bytes as Latin-1.
fn header(req: &Request, name: &str) -> Option<String> {
    let mut out: Option<String> = None;
    for v in req.headers().get_all(name) {
        let s: String = v.as_bytes().iter().map(|&b| char::from(b)).collect();
        match &mut out {
            Some(o) => {
                o.push_str(", ");
                o.push_str(&s);
            }
            None => out = Some(s),
        }
    }
    out
}

/// The path as `new URL(target, base).pathname` leaves it: backslashes as slashes, dot segments resolved.
fn normalize_path(path: &str) -> String {
    if !path.starts_with('/') {
        return path.to_owned();
    }
    let p = path.replace('\\', "/");
    let segs: Vec<&str> = p.split('/').skip(1).collect();
    let mut out: Vec<&str> = Vec::new();
    for (i, seg) in segs.iter().enumerate() {
        let last = i + 1 == segs.len();
        let lower = seg.to_ascii_lowercase();
        if matches!(lower.as_str(), ".." | ".%2e" | "%2e." | "%2e%2e") {
            out.pop();
            if last {
                out.push("");
            }
        } else if matches!(lower.as_str(), "." | "%2e") {
            if last {
                out.push("");
            }
        } else {
            out.push(seg);
        }
    }
    format!("/{}", out.join("/"))
}

/// `URLSearchParams`: `&` pairs, `+` as space, percent-decoding with UTF-8 (bad bytes become U+FFFD).
fn query_param(query: Option<&str>, name: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(k) == name {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let spaced = s.replace('+', " ");
    let b = spaced.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
            let h = |c: u8| char::from(c).to_digit(16).unwrap_or(0) as u8;
            out.push(h(b[i + 1]) * 16 + h(b[i + 2]));
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn plain(status: u16, headers: &[(&'static str, &'static str)], extra: &[(HeaderName, HeaderValue)]) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (k, v) in headers {
        r.headers_mut().insert(HeaderName::from_static(k), HeaderValue::from_static(v));
    }
    for (k, v) in extra {
        r.headers_mut().insert(k.clone(), v.clone());
    }
    r
}

fn json(body: String, headers: &[(&'static str, &'static str)]) -> Response {
    let mut r = Response::new(Body::from(body));
    r.headers_mut().insert(HeaderName::from_static("content-type"), HeaderValue::from_static("application/json"));
    for (k, v) in headers {
        r.headers_mut().insert(HeaderName::from_static(k), HeaderValue::from_static(v));
    }
    r
}

async fn handle(State(st): State<Arc<Shared>>, req: Request) -> Response {
    let path = normalize_path(req.uri().path());
    let get = req.method() == Method::GET;
    let mut resp = match path.as_str() {
        "/health" => health(&st),
        "/status" if get => status(&st, &req),
        "/stream" if get => stream(&st, &req),
        "/push" if req.method() == Method::POST => push(&st, req).await,
        _ => plain(404, &[], &[]),
    };
    resp.headers_mut().insert(HeaderName::from_static("x-content-type-options"), HeaderValue::from_static("nosniff"));
    resp
}

fn health(st: &Shared) -> Response {
    let (clients, shops) = st.hub.topic_counts(&st.cfg.topic);
    let up = crate::js_round((now_ms() - st.started_ms) as f64 / 1000.0);
    json(format!("{{\"ok\":true,\"source\":\"push\",\"clients\":{clients},\"shops\":{shops},\"up\":{up}}}"), &[("cache-control", "no-store")])
}

fn signed(st: &Shared, req: &Request, body: &[u8]) -> bool {
    match (header(req, "x-live-time"), header(req, "x-live-signature")) {
        (Some(t), Some(s)) => ticket::verify_push(&t, &s, body, &st.cfg.secret, secs()),
        _ => false,
    }
}

fn status(st: &Shared, req: &Request) -> Response {
    if !signed(st, req, b"status") {
        return plain(401, &[], &[]);
    }
    json(st.status(), &[("cache-control", "no-store")])
}

fn client_ip(req: &Request) -> IpAddr {
    req.extensions().get::<ConnectInfo<SocketAddr>>().map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |c| c.0.ip())
}

/// `Number(x) || 0`
fn num_or_zero(s: Option<&str>) -> f64 {
    let n = s.map_or(f64::NAN, js::string_to_number);
    if n.is_nan() { 0.0 } else { n }
}

fn stream(st: &Shared, req: &Request) -> Response {
    let mut extra: Vec<(HeaderName, HeaderValue)> = Vec::new();
    if let Some(origin) = header(req, "origin").filter(|o| !o.is_empty()) {
        if !st.cfg.origins.contains(&origin) {
            return plain(403, &[], &[]);
        }
        if let Ok(v) = HeaderValue::from_str(&origin) {
            extra.push((HeaderName::from_static("access-control-allow-origin"), v));
            extra.push((HeaderName::from_static("vary"), HeaderValue::from_static("Origin")));
        }
    }
    let query = req.uri().query();
    let who = query_param(query, "t").and_then(|t| ticket::verify_pos_ticket(&t, &st.cfg.secret, secs()));
    let Some((shop, person)) = who else {
        st.counters.refused_ticket.fetch_add(1, Ordering::Relaxed);
        return plain(401, &[("cache-control", "no-store")], &extra);
    };
    let last = num_or_zero(header(req, "last-event-id").as_deref()).max(num_or_zero(query_param(query, "after").as_deref()).max(0.0));
    let resume = if last <= 0.0 { Resume::New } else { Resume::After(last.floor() as u64) };
    let sub = Subscribe { topic: st.cfg.topic.clone(), key: shop, audience: Some(person), after: 0, ip: client_ip(req) };
    let line = match st.hub.subscribe_from(sub, resume) {
        Ok(l) => l,
        Err(Refusal::Full) => {
            st.counters.refused_full.fetch_add(1, Ordering::Relaxed);
            return plain(503, &[("retry-after", "15")], &extra);
        }
        Err(Refusal::PerAudience) => {
            st.counters.refused_person.fetch_add(1, Ordering::Relaxed);
            return plain(429, &[("retry-after", "15")], &extra);
        }
    };
    st.counters.opened.fetch_add(1, Ordering::Relaxed);
    let mut r = Response::new(Body::from_stream(sse(line)));
    for (k, v) in [
        ("content-type", "text/event-stream; charset=utf-8"),
        ("cache-control", "no-cache, no-store, no-transform"),
        ("x-accel-buffering", "no"),
        ("connection", "keep-alive"),
    ] {
        r.headers_mut().insert(HeaderName::from_static(k), HeaderValue::from_static(v));
    }
    for (k, v) in extra {
        r.headers_mut().insert(k, v);
    }
    r
}

/// `id: <offset>\nevent: <type without [^a-z_]>\ndata: <payload>\n\n`
fn frame(ev: &LiveEvent) -> Bytes {
    let kind: String = ev.kind.chars().filter(|c| matches!(c, 'a'..='z' | '_')).collect();
    let mut out = Vec::with_capacity(ev.payload.len() + kind.len() + 32);
    out.extend_from_slice(format!("id: {}\nevent: {kind}\ndata: ", ev.offset).as_bytes());
    out.extend_from_slice(&ev.payload);
    out.extend_from_slice(b"\n\n");
    Bytes::from(out)
}

struct SseState {
    line: Line,
    beat: tokio::time::Interval,
    wrote: Instant,
    sent_retry: bool,
}

fn sse(line: Line) -> impl Stream<Item = Result<Bytes, Infallible>> {
    let mut beat = tokio::time::interval_at(Instant::now() + HEARTBEAT_CHECK, HEARTBEAT_CHECK);
    beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let state = SseState { line, beat, wrote: Instant::now(), sent_retry: false };
    stream::unfold(state, |mut s| async move {
        if !s.sent_retry {
            s.sent_retry = true;
            return Some((Ok(Bytes::from_static(b"retry: 3000\n\n")), s));
        }
        loop {
            tokio::select! {
                ev = s.line.recv() => {
                    let ev = ev?;
                    s.wrote = Instant::now();
                    return Some((Ok(frame(&ev)), s));
                }
                _ = s.beat.tick() => {
                    if s.wrote.elapsed() >= HEARTBEAT {
                        s.wrote = Instant::now();
                        return Some((Ok(Bytes::from_static(b": hb\n\n")), s));
                    }
                }
            }
        }
    })
}

async fn push(st: &Shared, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let req = Request::from_parts(parts, Body::empty());
    let mut data = body.into_data_stream();
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = data.next().await {
        let Ok(chunk) = chunk else { return plain(400, &[], &[]) };
        if buf.len() + chunk.len() > MAX_PUSH_BYTES {
            return plain(413, &[], &[]);
        }
        buf.extend_from_slice(&chunk);
    }
    if !signed(st, &req, &buf) {
        st.counters.bad_pushes.fetch_add(1, Ordering::Relaxed);
        return plain(401, &[], &[]);
    }
    let Ok(parsed) = js::parse_bytes(&buf) else { return plain(400, &[], &[]) };
    let taken = accept(st, &parsed);
    st.counters.pushes.fetch_add(1, Ordering::Relaxed);
    st.counters.taken.fetch_add(taken as u64, Ordering::Relaxed);
    st.counters.last_push_at.store(now_ms(), Ordering::Relaxed);
    json(format!("{{\"ok\":true,\"taken\":{taken}}}"), &[])
}

/// `JSON.stringify(typeof p === 'string' ? JSON.parse(p) : p)`; a broken one is `{}`.
fn frame_payload(p: &JsValue) -> String {
    let parsed = match p {
        JsValue::String(units) => js::parse_units(units).ok(),
        other => Some(other.clone()),
    };
    parsed.map_or_else(|| "{}".to_owned(), |v| js::stringify(&v))
}

/// Node's `accept(data && data.shops)`.
fn accept(st: &Shared, data: &JsValue) -> usize {
    let Some(pushed) = data.get("shops").filter(|v| v.is_truthy()) else { return 0 };
    let entries: Vec<(Vec<u16>, &JsValue)> = match pushed {
        JsValue::Object(o) => o.ordered().into_iter().map(|(k, v)| (k.clone(), v)).collect(),
        JsValue::Array(a) => a.iter().enumerate().map(|(i, v)| (i.to_string().encode_utf16().collect(), v)).collect(),
        _ => return 0,
    };
    let now = now_ms();
    let mut taken = 0;
    for (slug, rows) in entries {
        let JsValue::Array(rows) = rows else { continue };
        if !ticket::valid_slug(&slug) {
            continue;
        }
        let mut events = Vec::new();
        for r in rows {
            // a null row crashes the Node hub; it is skipped here. Every other non-object has no id and is skipped.
            let JsValue::Object(obj) = r else { continue };
            let num = |k: &str| obj.get_str(k).map_or(f64::NAN, js::to_number);
            let (id, person) = (num("id"), num("person"));
            if !js::is_integer(id) || !js::is_integer(person) || !(1.0..=MAX_SAFE_ID).contains(&id) {
                continue;
            }
            let kind = match obj.get_str("type") {
                Some(t) if t.is_truthy() => js::to_js_string(t),
                _ => String::new(),
            };
            let payload = match obj.get_str("payload") {
                None | Some(JsValue::Null) => "{}".to_owned(),
                Some(p) => frame_payload(p),
            };
            events.push(LiveEvent { offset: id as u64, audience: js::number_to_string(person), kind, payload: Bytes::from(payload), at_ms: now });
        }
        taken += st.hub.publish(&st.cfg.topic, &String::from_utf16_lossy(&slug), events);
    }
    taken
}
