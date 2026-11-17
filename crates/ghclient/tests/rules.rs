//! GitHub's REST best practices (#25), each rule against a local mock server. No call here reaches GitHub.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines, clippy::needless_raw_string_hashes, clippy::unnecessary_get_then_check)]
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::IntoResponse;
use parking_lot::Mutex;
use radiance_flow_ghclient::{Cred, Error, GhClient, Pacing, Req};

#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

fn reply(status: u16, headers: &[(&str, &str)], body: &str) -> Reply {
    Reply { status, headers: headers.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(), body: body.to_owned() }
}

#[derive(Clone, Debug)]
struct Rec {
    method: String,
    uri: String,
    headers: HashMap<String, String>,
    body: String,
    at: Instant,
}

type Route = Arc<dyn Fn(usize, &Rec) -> Reply + Send + Sync>;

#[derive(Clone)]
struct Mock {
    port: u16,
    log: Arc<Mutex<Vec<Rec>>>,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    inflight: Arc<AtomicUsize>,
    max_inflight: Arc<AtomicUsize>,
    delay_ms: Arc<AtomicUsize>,
}

async fn handler(State(m): State<Mock>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> axum::response::Response {
    let rec = Rec {
        method: method.to_string(),
        uri: uri.to_string(),
        headers: headers.iter().map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned())).collect(),
        body: String::from_utf8_lossy(&body).into_owned(),
        at: Instant::now(),
    };
    let now = m.inflight.fetch_add(1, Ordering::SeqCst) + 1;
    m.max_inflight.fetch_max(now, Ordering::SeqCst);
    let key = format!("{} {}", rec.method, uri.path());
    let nth = m.log.lock().iter().filter(|r| format!("{} {}", r.method, r.uri.split('?').next().unwrap_or("")) == key).count();
    m.log.lock().push(rec.clone());
    let delay = m.delay_ms.load(Ordering::SeqCst);
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay as u64)).await;
    }
    let route = m.routes.lock().get(&key).cloned();
    m.inflight.fetch_sub(1, Ordering::SeqCst);
    let r = route.map_or_else(|| reply(404, &[], r#"{"message":"no route"}"#), |f| f(nth, &rec));
    let mut res = (StatusCode::from_u16(r.status).unwrap(), r.body).into_response();
    for (k, v) in r.headers {
        res.headers_mut().insert(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
    }
    res
}

async fn mock() -> Mock {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let m = Mock {
        port: l.local_addr().unwrap().port(),
        log: Arc::default(),
        routes: Arc::default(),
        inflight: Arc::default(),
        max_inflight: Arc::default(),
        delay_ms: Arc::default(),
    };
    let app = Router::new().fallback(handler).with_state(m.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    m
}

impl Mock {
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn route(&self, method: &str, path: &str, f: impl Fn(usize, &Rec) -> Reply + Send + Sync + 'static) {
        self.routes.lock().insert(format!("{method} {path}"), Arc::new(f));
    }

    fn calls(&self, method: &str, path: &str) -> Vec<Rec> {
        self.log.lock().iter().filter(|r| r.method == method && r.uri.split('?').next() == Some(path)).cloned().collect()
    }
}

fn epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn cred() -> Cred {
    Cred::new("test", "tok_secret_1")
}

fn client(p: Pacing) -> GhClient {
    GhClient::new(p)
}

#[tokio::test]
async fn every_call_carries_the_headers_github_asks_for() {
    let m = mock().await;
    m.route("GET", "/x", |_, _| reply(200, &[], "{}"));
    m.route("POST", "/y", |_, _| reply(201, &[], "{}"));
    let c = client(Pacing::fast());
    c.send(&cred(), Req::get(m.url("/x"))).await.unwrap();
    c.send(&cred(), Req::post(m.url("/y")).json(serde_json::json!({"a": 1}))).await.unwrap();
    for r in m.log.lock().iter() {
        assert_eq!(r.headers["accept"], "application/vnd.github+json", "{r:?}");
        assert_eq!(r.headers["x-github-api-version"], "2026-03-10");
        assert_eq!(r.headers["user-agent"], "radiance-flow");
        assert_eq!(r.headers["authorization"], "Bearer tok_secret_1");
    }
    // a caller may ask for another media type (raw file contents) and keeps the rest
    m.route("GET", "/raw", |_, _| reply(200, &[], "text"));
    c.send(&cred(), Req::get(m.url("/raw")).accept("application/vnd.github.raw+json")).await.unwrap();
    assert_eq!(m.calls("GET", "/raw")[0].headers["accept"], "application/vnd.github.raw+json");
    assert_eq!(m.calls("GET", "/raw")[0].headers["x-github-api-version"], "2026-03-10");
}

#[tokio::test]
async fn calls_of_one_credential_go_one_at_a_time_and_other_credentials_do_not_wait() {
    let m = mock().await;
    m.delay_ms.store(40, Ordering::SeqCst);
    m.route("GET", "/s", |_, _| reply(200, &[], "{}"));
    let c = client(Pacing::fast());
    let calls: Vec<_> = (0..6)
        .map(|_| {
            let (c, url) = (c.clone(), m.url("/s"));
            tokio::spawn(async move { c.send(&Cred::new("one", "t"), Req::get(url).fresh()).await.unwrap() })
        })
        .collect();
    for h in calls {
        h.await.unwrap();
    }
    assert_eq!(m.max_inflight.load(Ordering::SeqCst), 1, "never two at once for one credential");
    assert_eq!(m.calls("GET", "/s").len(), 6);
    m.max_inflight.store(0, Ordering::SeqCst);
    let calls: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(|l| {
            let (c, url) = (c.clone(), m.url("/s"));
            tokio::spawn(async move { c.send(&Cred::new(l, "t"), Req::get(url).fresh()).await.unwrap() })
        })
        .collect();
    for h in calls {
        h.await.unwrap();
    }
    assert!(m.max_inflight.load(Ordering::SeqCst) >= 2, "each credential has its own queue");
}

#[tokio::test]
async fn writes_of_a_credential_are_at_least_a_second_apart_and_reads_are_not_slowed() {
    assert_eq!(Pacing::default().write_gap, Duration::from_secs(1));
    let m = mock().await;
    m.route("POST", "/w", |_, _| reply(201, &[], "{}"));
    m.route("PATCH", "/w", |_, _| reply(200, &[], "{}"));
    m.route("GET", "/r", |_, _| reply(200, &[], "{}"));
    let c = client(Pacing::default());
    let t0 = Instant::now();
    c.send(&cred(), Req::post(m.url("/w")).json(serde_json::json!({}))).await.unwrap();
    c.send(&cred(), Req::get(m.url("/r")).fresh()).await.unwrap();
    c.send(&cred(), Req::get(m.url("/r")).fresh()).await.unwrap();
    assert!(t0.elapsed() < Duration::from_millis(900), "reads wait for nothing");
    c.send(&cred(), Req::patch(m.url("/w")).json(serde_json::json!({}))).await.unwrap();
    let (a, b) = (m.calls("POST", "/w")[0].at, m.calls("PATCH", "/w")[0].at);
    assert!(b.duration_since(a) >= Duration::from_millis(990), "{:?}", b.duration_since(a));
}

#[tokio::test]
async fn retry_after_is_honoured() {
    let m = mock().await;
    m.route("GET", "/ra", |n, _| if n == 0 { reply(429, &[("retry-after", "1")], r#"{"message":"slow down"}"#) } else { reply(200, &[], "{}") });
    let c = client(Pacing::fast());
    let r = c.send(&cred(), Req::get(m.url("/ra"))).await.unwrap();
    assert!(r.ok());
    let calls = m.calls("GET", "/ra");
    assert_eq!(calls.len(), 2);
    assert!(calls[1].at.duration_since(calls[0].at) >= Duration::from_millis(990), "waited for retry-after");
}

#[tokio::test]
async fn an_empty_primary_limit_waits_until_the_reset_time() {
    let m = mock().await;
    let reset = epoch() + 2;
    m.route("GET", "/p", move |n, _| {
        if n == 0 {
            reply(403, &[("x-ratelimit-remaining", "0"), ("x-ratelimit-limit", "5000"), ("x-ratelimit-reset", &reset.to_string()), ("x-ratelimit-resource", "core")], r#"{"message":"API rate limit exceeded"}"#)
        } else {
            reply(200, &[("x-ratelimit-remaining", "4999"), ("x-ratelimit-limit", "5000"), ("x-ratelimit-reset", &(reset + 3600).to_string())], "{}")
        }
    });
    let c = client(Pacing::fast());
    let t0 = SystemTime::now();
    c.send(&cred(), Req::get(m.url("/p"))).await.unwrap();
    let after = t0.elapsed().unwrap();
    assert_eq!(m.calls("GET", "/p").len(), 2, "one call while limited, one after the reset");
    assert!(epoch() + 1 >= reset, "not before the reset");
    assert!(after >= Duration::from_millis(900), "{after:?}");
    // the numbers of the last answer are kept per credential
    let l = c.limits();
    assert_eq!((l[0].label.as_str(), l[0].remaining, l[0].limit), ("test", 4999, 5000));
    assert_eq!(l[0].reset, (reset + 3600) as i64);
}

#[tokio::test]
async fn another_limit_answer_waits_and_repeats_back_off_then_fail_and_nothing_is_sent_while_limited() {
    let m = mock().await;
    let open = Arc::new(AtomicUsize::new(0));
    let flag = Arc::clone(&open);
    m.route("POST", "/sec", move |_, _| {
        if flag.load(Ordering::SeqCst) == 1 { reply(201, &[], "{}") } else { reply(403, &[], r#"{"message":"You have exceeded a secondary rate limit."}"#) }
    });
    let mut p = Pacing::fast();
    p.limit_wait = Duration::from_millis(150);
    p.write_gap = Duration::from_millis(1);
    p.max_limit_hits = 3;
    let c = client(p);
    let err = c.send(&cred(), Req::post(m.url("/sec")).json(serde_json::json!({}))).await.unwrap_err();
    assert!(matches!(err, Error::RateLimited { .. }), "{err}");
    let calls = m.calls("POST", "/sec");
    assert_eq!(calls.len(), 4, "the first and three more, then it gives up");
    let gaps: Vec<_> = calls.windows(2).map(|w| w[1].at.duration_since(w[0].at)).collect();
    assert!(gaps[0] >= Duration::from_millis(145), "{gaps:?}");
    assert!(gaps[1] >= Duration::from_millis(295), "doubles: {gaps:?}");
    assert!(gaps[2] >= Duration::from_millis(595), "doubles again: {gaps:?}");
    // the credential is still limited (the last answer asked for 1200 ms): the next call holds back
    open.store(1, Ordering::SeqCst);
    let r = c.send(&cred(), Req::post(m.url("/sec")).json(serde_json::json!({}))).await.unwrap();
    assert!(r.ok());
    let calls = m.calls("POST", "/sec");
    assert_eq!(calls.len(), 5);
    assert!(calls[4].at.duration_since(calls[3].at) >= Duration::from_millis(1100), "not while limited");
}

#[tokio::test]
async fn a_limit_longer_than_the_patience_fails_at_once() {
    let m = mock().await;
    m.route("GET", "/long", |_, _| reply(429, &[("retry-after", "7200")], r#"{"message":"limited"}"#));
    let c = client(Pacing::fast());
    let t0 = Instant::now();
    let err = c.send(&cred(), Req::get(m.url("/long"))).await.unwrap_err();
    assert!(matches!(err, Error::RateLimited { .. }));
    assert!(t0.elapsed() < Duration::from_secs(1));
    // and a later call does not call GitHub while the credential is limited
    let err = c.send(&cred(), Req::get(m.url("/long")).fresh()).await.unwrap_err();
    assert!(matches!(err, Error::RateLimited { .. }));
    assert_eq!(m.calls("GET", "/long").len(), 1);
    assert!(c.limits()[0].blocked_until > epoch() as i64);
}

#[tokio::test]
async fn a_plain_403_is_a_permission_problem_not_a_limit() {
    let m = mock().await;
    m.route("GET", "/deny", |_, _| reply(403, &[("x-ratelimit-remaining", "4000")], r#"{"message":"Resource not accessible by integration"}"#));
    let c = client(Pacing::fast());
    let r = c.send(&cred(), Req::get(m.url("/deny"))).await.unwrap();
    assert_eq!(r.status, 403);
    assert_eq!(m.calls("GET", "/deny").len(), 1, "not retried");
}

#[tokio::test]
async fn conditional_gets_send_validators_and_a_304_reuses_the_body_and_never_on_writes() {
    let m = mock().await;
    m.route("GET", "/c", |n, rec| match n {
        0 => reply(200, &[("etag", "\"v1\""), ("last-modified", "Wed, 21 Oct 2026 07:28:00 GMT"), ("x-ratelimit-remaining", "10")], r#"{"n":1}"#),
        1 => {
            assert_eq!(rec.headers["if-none-match"], "\"v1\"");
            assert_eq!(rec.headers["if-modified-since"], "Wed, 21 Oct 2026 07:28:00 GMT");
            reply(304, &[("x-ratelimit-remaining", "10")], "")
        }
        _ => reply(200, &[("etag", "\"v2\"")], r#"{"n":2}"#),
    });
    m.route("POST", "/c", |_, _| reply(201, &[("etag", "\"p\"")], "{}"));
    let c = client(Pacing::fast());
    let a = c.send(&cred(), Req::get(m.url("/c"))).await.unwrap();
    assert!(!a.from_cache);
    assert!(m.calls("GET", "/c")[0].headers.get("if-none-match").is_none(), "nothing stored yet");
    let b = c.send(&cred(), Req::get(m.url("/c"))).await.unwrap();
    assert!(b.from_cache && b.ok() && b.text() == r#"{"n":1}"#, "a 304 gives the stored body");
    let d = c.send(&cred(), Req::get(m.url("/c"))).await.unwrap();
    assert_eq!(d.text(), r#"{"n":2}"#, "a changed answer replaces it");
    // an unsafe method never sends validators (and never stores one)
    c.send(&cred(), Req::post(m.url("/c")).json(serde_json::json!({}))).await.unwrap();
    c.send(&cred(), Req::post(m.url("/c")).json(serde_json::json!({}))).await.unwrap();
    for r in m.calls("POST", "/c") {
        assert!(r.headers.get("if-none-match").is_none() && r.headers.get("if-modified-since").is_none());
    }
    // another credential has its own stored answers (what one may see another may not)
    c.send(&Cred::new("other", "t2"), Req::get(m.url("/c"))).await.unwrap();
    assert!(m.calls("GET", "/c").last().unwrap().headers.get("if-none-match").is_none());
}

#[tokio::test]
async fn the_stored_answers_are_a_bounded_lru() {
    let m = mock().await;
    m.route("GET", "/lru/0", |n, _| if n == 0 { reply(200, &[("etag", "\"a\"")], "a") } else { reply(304, &[], "") });
    for i in 1..=12 {
        m.route("GET", &format!("/lru/{i}"), |_, _| reply(200, &[("etag", "\"x\"")], "x"));
    }
    let c = client(Pacing::fast()); // keeps 8
    c.send(&cred(), Req::get(m.url("/lru/0"))).await.unwrap();
    for i in 1..=12 {
        c.send(&cred(), Req::get(m.url(&format!("/lru/{i}")))).await.unwrap();
    }
    c.send(&cred(), Req::get(m.url("/lru/0"))).await.unwrap();
    assert!(m.calls("GET", "/lru/0")[1].headers.get("if-none-match").is_none(), "the oldest was pushed out");
}

#[tokio::test]
async fn x_poll_interval_is_honoured() {
    let m = mock().await;
    m.route("GET", "/poll", |_, _| reply(200, &[("etag", "\"e\""), ("x-poll-interval", "1")], r#"{"events":[]}"#));
    let c = client(Pacing::fast());
    c.send(&cred(), Req::get(m.url("/poll"))).await.unwrap();
    let again = c.send(&cred(), Req::get(m.url("/poll"))).await.unwrap();
    assert!(again.from_cache);
    assert_eq!(m.calls("GET", "/poll").len(), 1, "inside the interval GitHub is not asked");
    tokio::time::sleep(Duration::from_millis(1050)).await;
    c.send(&cred(), Req::get(m.url("/poll"))).await.unwrap();
    assert_eq!(m.calls("GET", "/poll").len(), 2);
}

#[tokio::test]
async fn a_301_is_remembered_and_a_302_or_307_is_one_off() {
    let m = mock().await;
    let port = m.port;
    m.route("GET", "/moved", move |_, _| reply(301, &[("location", &format!("http://127.0.0.1:{port}/new"))], ""));
    m.route("GET", "/new", |_, _| reply(200, &[], r#"{"ok":true}"#));
    m.route("GET", "/tmp", |_, _| reply(302, &[("location", "/new")], ""));
    m.route("POST", "/old-post", |_, _| reply(307, &[("location", "/new-post")], ""));
    m.route("POST", "/new-post", |_, _| reply(201, &[], "{}"));
    let c = client(Pacing::fast());
    for _ in 0..3 {
        assert!(c.send(&cred(), Req::get(m.url("/moved")).fresh()).await.unwrap().ok());
    }
    assert_eq!(m.calls("GET", "/moved").len(), 1, "after a 301 the new URL is used straight away");
    assert_eq!(m.calls("GET", "/new").len(), 3);
    for _ in 0..2 {
        assert!(c.send(&cred(), Req::get(m.url("/tmp")).fresh()).await.unwrap().ok());
    }
    assert_eq!(m.calls("GET", "/tmp").len(), 2, "a 302 is asked again every time");
    // a 307 keeps the method and the body
    c.send(&cred(), Req::post(m.url("/old-post")).json(serde_json::json!({"k": "v"}))).await.unwrap();
    assert_eq!(m.calls("POST", "/new-post")[0].body, r#"{"k":"v"}"#);
}

#[tokio::test]
async fn the_token_is_not_sent_to_another_host_on_a_redirect() {
    let a = mock().await;
    let b = mock().await;
    let to = b.url("/file");
    a.route("GET", "/dl", move |_, _| reply(302, &[("location", &to)], ""));
    b.route("GET", "/file", |_, _| reply(200, &[], "bytes"));
    let c = client(Pacing::fast());
    let r = c.send(&cred(), Req::get(a.url("/dl"))).await.unwrap();
    assert_eq!(r.text(), "bytes");
    assert!(a.calls("GET", "/dl")[0].headers.contains_key("authorization"));
    assert!(!b.calls("GET", "/file")[0].headers.contains_key("authorization"));
}

#[tokio::test]
async fn pages_follow_the_link_header_only() {
    let m = mock().await;
    let port = m.port;
    m.route("GET", "/list", move |_, rec| {
        // GitHub may use any cursor: Flow never builds page=N itself
        assert!(!rec.uri.contains("&page=") && !rec.uri.contains("?page="), "{}", rec.uri);
        reply(200, &[("link", &format!("<http://127.0.0.1:{port}/list2?cursor=abc>; rel=\"next\", <http://127.0.0.1:{port}/list3>; rel=\"last\""))], r#"[1]"#)
    });
    m.route("GET", "/list2", move |_, rec| {
        assert_eq!(rec.uri, "/list2?cursor=abc");
        assert_eq!(rec.headers["accept"], "application/vnd.github.raw+json", "the next page keeps the caller's headers");
        reply(200, &[("link", &format!("<http://127.0.0.1:{port}/list3?cursor=def>; rel=\"next\""))], r#"[2]"#)
    });
    m.route("GET", "/list3", |_, rec| {
        assert_eq!(rec.uri, "/list3?cursor=def");
        reply(200, &[], r#"[3]"#)
    });
    let c = client(Pacing::fast());
    let p = c.pages(&cred(), Req::get(m.url("/list")).query("per_page", "100").accept("application/vnd.github.raw+json"), 10).await.unwrap();
    assert_eq!(p.items.iter().map(radiance_flow_ghclient::Resp::text).collect::<Vec<_>>(), ["[1]", "[2]", "[3]"]);
    assert!(!p.more);
    let first = &m.calls("GET", "/list")[0];
    assert_eq!(first.uri, "/list?per_page=100", "stable parameters");
    let capped = c.pages(&cred(), Req::get(m.url("/list")).accept("application/vnd.github.raw+json").fresh(), 2).await.unwrap();
    assert_eq!(capped.items.len(), 2);
    assert!(capped.more, "the page limit was hit with pages left");
}

#[tokio::test]
async fn a_5xx_is_retried_with_backoff_a_4xx_never() {
    let m = mock().await;
    m.route("GET", "/flaky", |n, _| if n < 2 { reply(503, &[], r#"{"message":"unavailable"}"#) } else { reply(200, &[], "{}") });
    m.route("GET", "/down", |_, _| reply(502, &[], "{}"));
    m.route("POST", "/bad", |_, _| reply(422, &[], r#"{"message":"Validation Failed"}"#));
    let c = client(Pacing::fast());
    assert!(c.send(&cred(), Req::get(m.url("/flaky"))).await.unwrap().ok());
    let calls = m.calls("GET", "/flaky");
    assert_eq!(calls.len(), 3);
    assert!(calls[1].at.duration_since(calls[0].at) >= Duration::from_millis(4));
    assert!(calls[2].at.duration_since(calls[1].at) >= Duration::from_millis(9), "the wait doubles");
    // a server that stays down: the retries are bounded, the answer is returned
    let r = c.send(&cred(), Req::get(m.url("/down"))).await.unwrap();
    assert_eq!(r.status, 502);
    assert_eq!(m.calls("GET", "/down").len(), 3);
    // a refusal is final: one try
    let r = c.send(&cred(), Req::post(m.url("/bad")).json(serde_json::json!({}))).await.unwrap();
    assert_eq!(r.status, 422);
    assert_eq!(m.calls("POST", "/bad").len(), 1);
}

#[tokio::test]
async fn a_get_that_keeps_failing_is_not_sent_again_for_a_while() {
    let m = mock().await;
    m.route("GET", "/e422", |_, _| reply(422, &[], r#"{"message":"nope"}"#));
    m.route("GET", "/e500", |_, _| reply(500, &[], "{}"));
    let c = client(Pacing::fast()); // cooldown 300 ms
    for path in ["/e422", "/e500"] {
        let tries = if path == "/e500" { 3 } else { 1 };
        let a = c.send(&cred(), Req::get(m.url(path))).await.unwrap();
        let b = c.send(&cred(), Req::get(m.url(path))).await.unwrap();
        assert!(!a.suppressed && !b.suppressed, "the first repeat is still tried");
        let n = m.calls("GET", path).len();
        assert_eq!(n, tries * 2);
        let third = c.send(&cred(), Req::get(m.url(path))).await.unwrap();
        assert!(third.suppressed, "{path}");
        assert_eq!(third.status, a.status);
        assert_eq!(m.calls("GET", path).len(), n, "{path}: not asked");
        // the admin asking for it now bypasses the pause
        let forced = c.send(&cred(), Req::get(m.url(path)).fresh()).await.unwrap();
        assert!(!forced.suppressed);
        assert!(m.calls("GET", path).len() > n);
    }
    tokio::time::sleep(Duration::from_millis(1300)).await;
    let before = m.calls("GET", "/e422").len();
    let after = c.send(&cred(), Req::get(m.url("/e422"))).await.unwrap();
    assert!(!after.suppressed && m.calls("GET", "/e422").len() == before + 1, "rechecked later");
}

#[tokio::test]
async fn a_repeated_404_is_rechecked_much_later() {
    let m = mock().await;
    m.route("GET", "/gone", |_, _| reply(404, &[], r#"{"message":"Not Found"}"#));
    let c = client(Pacing::fast()); // recheck after 600 ms
    let first = c.send(&cred(), Req::get(m.url("/gone"))).await.unwrap();
    assert_eq!(first.status, 404);
    let second = c.send(&cred(), Req::get(m.url("/gone"))).await.unwrap();
    assert!(!second.suppressed, "the first repeat is still asked: it may have been the token");
    assert_eq!(m.calls("GET", "/gone").len(), 2);
    for _ in 0..3 {
        let r = c.send(&cred(), Req::get(m.url("/gone"))).await.unwrap();
        assert!(r.suppressed && r.status == 404 && r.message() == "Not Found");
    }
    assert_eq!(m.calls("GET", "/gone").len(), 2, "then it is left alone");
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert!(!c.send(&cred(), Req::get(m.url("/gone"))).await.unwrap().suppressed);
    assert_eq!(m.calls("GET", "/gone").len(), 3);
    // a success clears it
    m.route("GET", "/gone", |_, _| reply(200, &[], "{}"));
    c.send(&cred(), Req::get(m.url("/gone")).fresh()).await.unwrap();
    let r = c.send(&cred(), Req::get(m.url("/gone")).fresh()).await.unwrap();
    assert!(r.ok());
}

#[tokio::test]
async fn the_network_failing_is_retried_a_few_times_then_reported_without_the_token() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let c = client(Pacing::fast());
    let err = c.send(&cred(), Req::get(format!("http://127.0.0.1:{port}/x"))).await.unwrap_err();
    assert!(matches!(err, Error::Network(_)), "{err}");
    assert!(!err.to_string().contains("tok_secret_1") && !err.to_string().contains(&port.to_string()), "{err}");
}

#[tokio::test]
async fn the_rate_limit_of_each_credential_is_kept_for_the_admin() {
    let m = mock().await;
    m.route("GET", "/rl", |_, rec| {
        let left = if rec.headers["authorization"].ends_with('1') { "10" } else { "20" };
        reply(200, &[("x-ratelimit-limit", "60"), ("x-ratelimit-remaining", left), ("x-ratelimit-reset", "1900000000"), ("x-ratelimit-resource", "core")], "{}")
    });
    let c = client(Pacing::fast());
    c.send(&Cred::new("b", "tok1"), Req::get(m.url("/rl")).fresh()).await.unwrap();
    c.send(&Cred::new("a", "tok2"), Req::get(m.url("/rl")).fresh()).await.unwrap();
    let l = c.limits();
    assert_eq!(l.iter().map(|x| (x.label.as_str(), x.remaining, x.limit, x.reset, x.resource.as_str())).collect::<Vec<_>>(), [("a", 20, 60, 1_900_000_000, "core"), ("b", 10, 60, 1_900_000_000, "core")]);
    assert!(l[0].updated_at_ms > 0);
}
