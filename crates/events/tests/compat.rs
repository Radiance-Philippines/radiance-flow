#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_arguments, clippy::needless_pass_by_value, clippy::many_single_char_names, clippy::float_cmp, clippy::assigning_clones, clippy::items_after_statements, clippy::format_collect)]
//! The compat router, driven in-process with `tower::ServiceExt::oneshot`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use radiance_flow_events::compat::{CompatConfig, router};
use radiance_flow_events::hub::{LiveConfig, LiveHub};
use radiance_flow_events::js::{self, JsValue};
use radiance_flow_events::ticket::{sign_push, sign_ticket};
use tower::ServiceExt;

const SECRET: &str = "0123456789abcdef0123456789abcdef";
const ORIGIN: &str = "https://posv3.example";

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64()
}

fn app_with(cfg: LiveConfig) -> (Router, Arc<LiveHub>) {
    let hub = LiveHub::new(cfg);
    let mut c = CompatConfig::new(SECRET);
    c.origins = vec![ORIGIN.to_owned(), "https://other.example".to_owned()];
    c.version = "v-test".to_owned();
    (router(Arc::clone(&hub), c), hub)
}

fn app() -> (Router, Arc<LiveHub>) {
    app_with(LiveConfig::default())
}

fn ticket(shop: &str, person: u32) -> String {
    sign_ticket(&format!(r#"{{"s":"{shop}","p":{person},"e":{}}}"#, now() + 600.0), SECRET)
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn stream_req(shop: &str, person: u32, extra: &str) -> Request<Body> {
    get(&format!("/stream?t={}{extra}", ticket(shop, person)))
}

fn push_req(body: impl Into<Vec<u8>>) -> Request<Body> {
    let body: Vec<u8> = body.into();
    let t = format!("{}", now());
    let sig = sign_push(&t, &body, SECRET);
    Request::builder().method("POST").uri("/push").header("x-live-time", t).header("x-live-signature", sig).body(Body::from(body)).unwrap()
}

async fn call(app: &Router, req: Request<Body>) -> Response<Body> {
    app.clone().oneshot(req).await.unwrap()
}

async fn text(resp: Response<Body>) -> String {
    String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

fn header(resp: &Response<Body>, name: &str) -> Option<String> {
    resp.headers().get(name).map(|v| v.to_str().unwrap().to_owned())
}

async fn push_ok(app: &Router, body: &str) -> String {
    let r = call(app, push_req(body)).await;
    assert_eq!(r.status(), 200, "{body}");
    text(r).await
}

/// The next chunk of an open line, or None if nothing arrives within a moment.
async fn chunk(body: &mut Body) -> Option<String> {
    match tokio::time::timeout(Duration::from_millis(300), body.frame()).await {
        Ok(Some(Ok(f))) => Some(String::from_utf8(f.into_data().unwrap().to_vec()).unwrap()),
        Ok(Some(Err(e))) => panic!("{e}"),
        Ok(None) => Some(String::new()),
        Err(_) => None,
    }
}

/// Everything an open line sends until it is quiet (or ends).
async fn drain(body: &mut Body) -> String {
    let mut s = String::new();
    while let Some(c) = chunk(body).await {
        if c.is_empty() {
            break;
        }
        s.push_str(&c);
    }
    s
}

async fn open(app: &Router, req: Request<Body>) -> Body {
    let r = call(app, req).await;
    assert_eq!(r.status(), 200);
    let mut body = r.into_body();
    assert_eq!(chunk(&mut body).await.as_deref(), Some("retry: 3000\n\n"));
    body
}

#[tokio::test]
async fn health_404_and_nosniff() {
    let (app, _) = app();
    for method in ["GET", "POST", "HEAD", "DELETE"] {
        let r = call(&app, Request::builder().method(method).uri("/health").body(Body::empty()).unwrap()).await;
        assert_eq!(r.status(), 200);
        assert_eq!(header(&r, "x-content-type-options").as_deref(), Some("nosniff"));
        assert_eq!(header(&r, "cache-control").as_deref(), Some("no-store"));
        assert_eq!(header(&r, "content-type").as_deref(), Some("application/json"));
        if method != "HEAD" {
            let t = text(r).await;
            assert!(t.starts_with(r#"{"ok":true,"source":"push","clients":0,"shops":0,"up":"#), "{t}");
            assert!(t.ends_with('}'));
        }
    }
    for (method, uri) in [("GET", "/"), ("GET", "/nope"), ("POST", "/stream"), ("GET", "/push"), ("POST", "/status"), ("GET", "/health/"), ("GET", "/Health")] {
        let r = call(&app, Request::builder().method(method).uri(uri).body(Body::empty()).unwrap()).await;
        assert_eq!(r.status(), 404, "{method} {uri}");
        assert_eq!(header(&r, "x-content-type-options").as_deref(), Some("nosniff"));
        assert_eq!(text(r).await, "");
    }
    // dot segments resolve the way new URL() does
    assert_eq!(call(&app, get("/a/../health")).await.status(), 200);
}

#[tokio::test]
async fn status_is_signed_and_shaped_like_node() {
    let (app, _) = app();
    assert_eq!(call(&app, get("/status")).await.status(), 401);
    let t = format!("{}", now());
    let signed = |body: &str, time: &str| {
        Request::builder().uri("/status").header("x-live-time", time).header("x-live-signature", sign_push(time, body.as_bytes(), SECRET)).body(Body::empty()).unwrap()
    };
    assert_eq!(call(&app, signed("other", &t)).await.status(), 401);
    assert_eq!(call(&app, signed("status", &format!("{}", now() - 500.0))).await.status(), 401);
    push_ok(&app, r#"{"shops":{"b2":[{"id":3,"person":1,"type":"x"}],"a1":[],"10":[],"2":[]}}"#).await;
    let _line = open(&app, stream_req("b2", 1, "")).await;
    let r = call(&app, signed("status", &t)).await;
    assert_eq!(r.status(), 200);
    assert_eq!(header(&r, "cache-control").as_deref(), Some("no-store"));
    assert_eq!(header(&r, "content-type").as_deref(), Some("application/json"));
    let v = js::parse(&text(r).await).unwrap();
    let JsValue::Object(o) = &v else { panic!() };
    let keys: Vec<String> = o.ordered().iter().map(|(k, _)| String::from_utf16_lossy(k)).collect();
    assert_eq!(keys, ["ok", "source", "at", "started", "up", "node", "lines", "caps", "shops", "counts", "memory", "cpuPct", "loop", "service", "machine"]);
    assert_eq!(js::stringify(v.get("caps").unwrap()), r#"{"lines":1500,"perPerson":8,"perAddress":60,"keepEvents":2000,"keepMinutes":15}"#);
    assert_eq!(js::to_js_string(v.get("node").unwrap()), "v-test");
    assert_eq!(js::to_js_string(v.get("source").unwrap()), "push");
    assert_eq!(js::to_number(v.get("lines").unwrap()), 1.0);
    let at = js::to_js_string(v.get("at").unwrap());
    assert!(at.len() == 24 && at.ends_with('Z') && at.as_bytes()[10] == b'T', "{at}");
    // shops: index-like slugs first (JS object order), then the others as made
    let shops = js::stringify(v.get("shops").unwrap());
    assert!(shops.starts_with(r#"{"2":{"lines":0,"people":0,"buffered":0,"lastEvent":0,"lastAt":null},"10":"#), "{shops}");
    assert!(shops.contains(r#""b2":{"lines":1,"people":1,"buffered":1,"lastEvent":3,"lastAt":"20"#), "{shops}");
    let counts = js::stringify(v.get("counts").unwrap());
    assert!(counts.starts_with(r#"{"opened":1,"refusedFull":0,"refusedPerson":0,"refusedTicket":0,"pushes":1,"badPushes":0,"taken":1,"lastPushAt":"20"#), "{counts}");
    assert_eq!(js::stringify(v.get("memory").unwrap()).matches(':').count(), 3);
    let JsValue::Object(mem) = v.get("machine").unwrap() else { panic!() };
    assert_eq!(mem.ordered().len(), 4);
    assert!(matches!(v.get("cpuPct"), Some(JsValue::Null)));
    let l = js::stringify(v.get("loop").unwrap());
    assert!(l.starts_with(r#"{"p50":"#) && l.contains(r#""p99":"#) && l.contains(r#""max":"#), "{l}");
}

#[tokio::test]
async fn stream_checks_in_order() {
    let (app, _) = app();
    // cors first: a foreign origin is refused before the ticket is looked at
    let mut r = get("/stream");
    r.headers_mut().insert("origin", "https://evil.example".parse().unwrap());
    let r = call(&app, r).await;
    assert_eq!(r.status(), 403);
    assert!(r.headers().get("access-control-allow-origin").is_none());
    // then the ticket, with the allowed origin's headers
    let mut r = get("/stream?t=nope");
    r.headers_mut().insert("origin", ORIGIN.parse().unwrap());
    let r = call(&app, r).await;
    assert_eq!(r.status(), 401);
    assert_eq!(header(&r, "cache-control").as_deref(), Some("no-store"));
    assert_eq!(header(&r, "access-control-allow-origin").as_deref(), Some(ORIGIN));
    assert_eq!(header(&r, "vary").as_deref(), Some("Origin"));
    assert_eq!(call(&app, get("/stream")).await.status(), 401);
    let expired = sign_ticket(&format!(r#"{{"s":"a","p":1,"e":{}}}"#, now() - 5.0), SECRET);
    assert_eq!(call(&app, get(&format!("/stream?t={expired}"))).await.status(), 401);
    // the first t wins
    assert_eq!(call(&app, get(&format!("/stream?t=bad&t={}", ticket("a", 1)))).await.status(), 401);
    // no origin: fine; the 200 headers
    let r = call(&app, stream_req("a", 1, "")).await;
    assert_eq!(r.status(), 200);
    assert_eq!(header(&r, "content-type").as_deref(), Some("text/event-stream; charset=utf-8"));
    assert_eq!(header(&r, "cache-control").as_deref(), Some("no-cache, no-store, no-transform"));
    assert_eq!(header(&r, "x-accel-buffering").as_deref(), Some("no"));
    assert_eq!(header(&r, "connection").as_deref(), Some("keep-alive"));
    assert_eq!(header(&r, "x-content-type-options").as_deref(), Some("nosniff"));
    assert!(r.headers().get("access-control-allow-origin").is_none());
    let mut with_origin = stream_req("a", 2, "");
    with_origin.headers_mut().insert("origin", "https://other.example".parse().unwrap());
    let r2 = call(&app, with_origin).await;
    assert_eq!(r2.status(), 200);
    assert_eq!(header(&r2, "access-control-allow-origin").as_deref(), Some("https://other.example"));
    assert_eq!(header(&r2, "vary").as_deref(), Some("Origin"));
}

#[tokio::test]
async fn query_is_parsed_like_urlsearchparams() {
    let (app, _) = app();
    let t = ticket("a", 1);
    // the signature has no characters that need escaping, but a percent-encoded dot and a stray pair do
    let enc = t.replace('.', "%2E");
    assert_eq!(call(&app, get(&format!("/stream?x=1&&t={enc}&t=zzz"))).await.status(), 200);
    assert_eq!(call(&app, get(&format!("/stream?%74={enc}"))).await.status(), 200);
    assert_eq!(call(&app, get(&format!("/stream?t={t}+"))).await.status(), 401);
    assert_eq!(call(&app, get(&format!("/stream?T={t}"))).await.status(), 401);
}

#[tokio::test]
async fn capacity_and_person_caps_and_counters() {
    let (app, _) = app_with(LiveConfig { max_lines: 12, max_per_ip: 10, ..LiveConfig::default() });
    let mut keep = Vec::new();
    for _ in 0..8 {
        keep.push(call(&app, stream_req("s", 1, "")).await);
        assert_eq!(keep.last().unwrap().status(), 200);
    }
    let r = call(&app, stream_req("s", 1, "")).await;
    assert_eq!(r.status(), 429);
    assert_eq!(header(&r, "retry-after").as_deref(), Some("15"));
    // another person of the same shop still gets in
    keep.push(call(&app, stream_req("s", 2, "")).await);
    keep.push(call(&app, stream_req("s", 2, "")).await);
    // the address cap (10) is checked before the person's
    let r = call(&app, stream_req("s", 1, "")).await;
    assert_eq!(r.status(), 503);
    assert_eq!(header(&r, "retry-after").as_deref(), Some("15"));
    // a different address: the total cap (12)
    let other = |p: u32| {
        let mut q = stream_req("s", p, "");
        q.extensions_mut().insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 9], 4000))));
        q
    };
    keep.push(call(&app, other(3)).await);
    keep.push(call(&app, other(4)).await);
    assert_eq!(keep.last().unwrap().status(), 200);
    let r = call(&app, other(5)).await;
    assert_eq!(r.status(), 503);
    // dropping a response frees its slot
    keep.pop();
    keep.push(call(&app, other(6)).await);
    assert_eq!(keep.last().unwrap().status(), 200);
    let health = text(call(&app, get("/health")).await).await;
    assert!(health.contains(r#""clients":12,"shops":1"#), "{health}");
    drop(keep);
    let health = text(call(&app, get("/health")).await).await;
    assert!(health.contains(r#""clients":0,"shops":1"#), "{health}");
}

#[tokio::test]
async fn counters_in_status() {
    let (app, _) = app_with(LiveConfig { max_per_ip: 1, ..LiveConfig::default() });
    let _a = call(&app, stream_req("s", 1, "")).await;
    call(&app, stream_req("s", 1, "")).await;
    call(&app, get("/stream?t=x")).await;
    let bad = Request::builder().method("POST").uri("/push").header("x-live-time", format!("{}", now())).header("x-live-signature", "00").body(Body::from("{}")).unwrap();
    assert_eq!(call(&app, bad).await.status(), 401);
    push_ok(&app, r#"{"shops":{"s":[{"id":1,"person":1}]}}"#).await;
    let t = format!("{}", now());
    let r = call(&app, Request::builder().uri("/status").header("x-live-time", &t).header("x-live-signature", sign_push(&t, b"status", SECRET)).body(Body::empty()).unwrap()).await;
    let v = js::parse(&text(r).await).unwrap();
    let c = js::stringify(v.get("counts").unwrap());
    assert!(c.starts_with(r#"{"opened":1,"refusedFull":1,"refusedPerson":0,"refusedTicket":1,"pushes":1,"badPushes":1,"taken":1,"#), "{c}");
}

#[tokio::test]
async fn sse_bytes_and_push_coercions() {
    let (app, _) = app();
    let mut line = open(&app, stream_req("s1", 5, "")).await;
    let mut other = open(&app, stream_req("s1", 6, "")).await;
    let body = r#"{"shops":{"s1":[
        {"id":1,"person":5,"type":"sale.created","payload":{"b":1.0,"a":[1e2],"2":true}},
        {"id":2,"person":"5","type":"aB_c","payload":"{\"x\": 1}"},
        {"id":3,"person":5,"type":0,"payload":"not json"},
        {"id":"4","person":[5],"type":true},
        {"id":2,"person":5,"type":"dup"},
        null,
        7,
        "row",
        [1],
        {"id":5.5,"person":5},
        {"id":6,"person":5.5},
        {"id":7,"person":null},
        {"id":9007199254740992,"person":5},
        {"id":0,"person":5},
        {"id":8,"person":5,"type":"e\u00e9","payload":null},
        {"id":9,"person":5,"type":["x","y"],"payload":"\"\\ud800\""},
        {"id":10,"person":5,"type":{},"payload":12.50},
        {"id":11,"person":6,"type":"mine","payload":[1,{"z":null}]}
    ],"bad slug":[{"id":1,"person":5}],"UPPER":[{"id":1,"person":5}],"s2":{"id":1},"s3":"abc"}}"#;
    assert_eq!(push_ok(&app, body).await, r#"{"ok":true,"taken":9}"#);
    let got = drain(&mut line).await;
    let want = concat!(
        "id: 1\nevent: salecreated\ndata: {\"2\":true,\"b\":1,\"a\":[100]}\n\n",
        "id: 2\nevent: a_c\ndata: {\"x\":1}\n\n",
        "id: 3\nevent: \ndata: {}\n\n",
        "id: 4\nevent: true\ndata: {}\n\n",
        "id: 8\nevent: e\ndata: {}\n\n",
        "id: 9\nevent: xy\ndata: \"\\ud800\"\n\n",
        "id: 10\nevent: objectbject\ndata: 12.5\n\n",
    );
    assert_eq!(got, want);
    let got6 = drain(&mut other).await;
    assert_eq!(got6, "id: 11\nevent: mine\ndata: [1,{\"z\":null}]\n\n");
    // the shop "s1" took ids up to 11; a lower id now is dropped
    assert_eq!(push_ok(&app, r#"{"shops":{"s1":[{"id":11,"person":5},{"id":12,"person":5,"type":"later"}]}}"#).await, r#"{"ok":true,"taken":1}"#);
    assert_eq!(chunk(&mut line).await.as_deref(), Some("id: 12\nevent: later\ndata: {}\n\n"));
}

#[tokio::test]
async fn push_shops_as_array_and_odd_bodies() {
    let (app, _) = app();
    // arrays act as index-keyed objects: shops "0" and "1"
    assert_eq!(push_ok(&app, r#"{"shops":[[{"id":1,"person":1}],[],"x",[{"id":2,"person":1},{"id":3,"person":1}]]}"#).await, r#"{"ok":true,"taken":3}"#);
    for body in ["null", "0", "\"abc\"", "[]", "{}", r#"{"shops":null}"#, r#"{"shops":"ab"}"#, r#"{"shops":5}"#, r#"{"shops":true}"#, r#"{"shops":[]}"#] {
        assert_eq!(push_ok(&app, body).await, r#"{"ok":true,"taken":0}"#, "{body}");
    }
    let health = text(call(&app, get("/health")).await).await;
    assert!(health.contains(r#""shops":3"#), "{health}");
    let r = call(&app, push_req(r#"{"shops":{}}"#)).await;
    assert_eq!(header(&r, "content-type").as_deref(), Some("application/json"));
    assert_eq!(header(&r, "x-content-type-options").as_deref(), Some("nosniff"));
}

#[tokio::test]
async fn push_status_codes() {
    let (app, _) = app();
    assert_eq!(call(&app, push_req("{not json")).await.status(), 400);
    assert_eq!(call(&app, push_req("")).await.status(), 400);
    assert_eq!(call(&app, push_req("{} x")).await.status(), 400);
    // missing, wrong and stale signatures
    let plain = Request::builder().method("POST").uri("/push").body(Body::from("{}")).unwrap();
    assert_eq!(call(&app, plain).await.status(), 401);
    let stale = format!("{}", now() - 200.0);
    let r = Request::builder().method("POST").uri("/push").header("x-live-time", &stale).header("x-live-signature", sign_push(&stale, b"{}", SECRET)).body(Body::from("{}")).unwrap();
    assert_eq!(call(&app, r).await.status(), 401);
    // 2 MiB is fine (a bad signature), one byte more is 413 before the signature is looked at
    let big = vec![b' '; 2 * 1024 * 1024];
    let r = Request::builder().method("POST").uri("/push").body(Body::from(big.clone())).unwrap();
    assert_eq!(call(&app, r).await.status(), 401);
    let mut over = big;
    over.push(b' ');
    let r = Request::builder().method("POST").uri("/push").body(Body::from(over.clone())).unwrap();
    assert_eq!(call(&app, r).await.status(), 413);
    assert_eq!(call(&app, push_req(over)).await.status(), 413);
    // a signed 2 MiB body of spaces around valid JSON goes through
    let mut ok = b"{}".to_vec();
    ok.resize(2 * 1024 * 1024, b' ');
    assert_eq!(call(&app, push_req(ok)).await.status(), 200);
}

#[tokio::test]
async fn resume_by_last_event_id_and_after() {
    let (app, _) = app();
    let ids: Vec<String> = (1..=5).map(|i| format!(r#"{{"id":{i},"person":1,"type":"t"}}"#)).collect();
    push_ok(&app, &format!(r#"{{"shops":{{"s":[{}]}}}}"#, ids.join(","))).await;
    let frames = |from: u32| (from..=5).map(|i| format!("id: {i}\nevent: t\ndata: {{}}\n\n")).collect::<String>();
    async fn read(app: &Router, req: Request<Body>) -> String {
        let r = call(app, req).await;
        assert_eq!(r.status(), 200);
        let mut b = r.into_body();
        let s = drain(&mut b).await;
        s.strip_prefix("retry: 3000\n\n").unwrap().to_owned()
    }
    // only new
    assert_eq!(read(&app, stream_req("s", 1, "")).await, "");
    assert_eq!(read(&app, stream_req("s", 1, "&after=0")).await, "");
    assert_eq!(read(&app, stream_req("s", 1, "&after=-3")).await, "");
    assert_eq!(read(&app, stream_req("s", 1, "&after=abc")).await, "");
    assert_eq!(read(&app, stream_req("s", 1, "&after=5")).await, "");
    assert_eq!(read(&app, stream_req("s", 1, "&after=Infinity")).await, "");
    // replay
    assert_eq!(read(&app, stream_req("s", 1, "&after=2")).await, frames(3));
    assert_eq!(read(&app, stream_req("s", 1, "&after=2.9")).await, frames(3));
    assert_eq!(read(&app, stream_req("s", 1, "&after=0.5")).await, frames(1));
    assert_eq!(read(&app, stream_req("s", 1, "&after=0x3")).await, frames(4));
    assert_eq!(read(&app, stream_req("s", 1, "&after=%203%20")).await, frames(4));
    assert_eq!(read(&app, stream_req("s", 1, "&after=1e0")).await, frames(2));
    let mut r = stream_req("s", 1, "");
    r.headers_mut().insert("last-event-id", "3".parse().unwrap());
    assert_eq!(read(&app, r).await, frames(4));
    // the larger of the two wins
    let mut r = stream_req("s", 1, "&after=4");
    r.headers_mut().insert("last-event-id", "1".parse().unwrap());
    assert_eq!(read(&app, r).await, frames(5));
    let mut r = stream_req("s", 1, "&after=1");
    r.headers_mut().insert("last-event-id", "garbage".parse().unwrap());
    assert_eq!(read(&app, r).await, frames(2));
    // another person gets none of it
    assert_eq!(read(&app, stream_req("s", 2, "&after=1")).await, "");
    // a claimed offset in the future also hides live events up to it
    let mut line = open(&app, stream_req("s", 1, "&after=8")).await;
    push_ok(&app, r#"{"shops":{"s":[{"id":6,"person":1},{"id":9,"person":1}]}}"#).await;
    assert_eq!(chunk(&mut line).await.as_deref(), Some("id: 9\nevent: \ndata: {}\n\n"));
}

#[tokio::test]
async fn buffer_keeps_2000_per_shop() {
    let (app, _) = app();
    let rows: Vec<String> = (1..=2050).map(|i| format!(r#"{{"id":{i},"person":1}}"#)).collect();
    push_ok(&app, &format!(r#"{{"shops":{{"s":[{}]}}}}"#, rows.join(","))).await;
    let r = call(&app, stream_req("s", 1, "&after=1")).await;
    let mut b = r.into_body();
    let s = drain(&mut b).await;
    assert!(s.starts_with("retry: 3000\n\nid: 51\n"), "{}", &s[..60]);
    assert_eq!(s.matches("id: ").count(), 2000);
}

#[tokio::test(start_paused = true)]
async fn heartbeat_after_fifteen_quiet_seconds() {
    let (app, _) = app();
    let r = call(&app, stream_req("s", 1, "")).await;
    let mut b = r.into_body();
    let first = b.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(&first[..], b"retry: 3000\n\n");
    assert!(tokio::time::timeout(Duration::from_secs(14), b.frame()).await.is_err(), "no heartbeat before 15 s");
    let hb = tokio::time::timeout(Duration::from_secs(2), b.frame()).await.unwrap().unwrap().unwrap().into_data().unwrap();
    assert_eq!(&hb[..], b": hb\n\n");
    // the clock restarts at each write: an event pushes the next heartbeat back
    let t = format!("{}", now());
    let body = br#"{"shops":{"s":[{"id":1,"person":1,"type":"x"}]}}"#;
    let req = Request::builder().method("POST").uri("/push").header("x-live-time", &t).header("x-live-signature", sign_push(&t, body, SECRET)).body(Body::from(body.to_vec())).unwrap();
    assert_eq!(call(&app, req).await.status(), 200);
    let ev = b.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(&ev[..], b"id: 1\nevent: x\ndata: {}\n\n");
    assert!(tokio::time::timeout(Duration::from_secs(14), b.frame()).await.is_err());
    let hb = tokio::time::timeout(Duration::from_secs(2), b.frame()).await.unwrap().unwrap().unwrap().into_data().unwrap();
    assert_eq!(&hb[..], b": hb\n\n");
}

#[tokio::test]
async fn slow_line_is_dropped_not_waited_for() {
    let (app, hub) = app_with(LiveConfig { line_buffer: 4, ..LiveConfig::default() });
    let mut slow = open(&app, stream_req("s", 1, "")).await;
    let rows: Vec<String> = (1..=10).map(|i| format!(r#"{{"id":{i},"person":1,"type":"t"}}"#)).collect();
    // never read: the 5th event overflows the line's buffer of 4 and the line is dropped
    assert_eq!(push_ok(&app, &format!(r#"{{"shops":{{"s":[{}]}}}}"#, rows.join(","))).await, r#"{"ok":true,"taken":10}"#);
    assert_eq!(hub.stats().lines, 0);
    let got = drain(&mut slow).await;
    assert_eq!(got.matches("id: ").count(), 4);
    // a reconnect resumes by offset
    let r = call(&app, stream_req("s", 1, "&after=4")).await;
    assert_eq!(r.status(), 200);
    assert_eq!(StatusCode::OK, r.status());
}
