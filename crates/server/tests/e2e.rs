#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
//! End to end over real sockets: gRPC with tokens and scopes, a runner on Work.Stream, Connect JSON, the WebSocket
//! with a POS ticket, inbound hooks with signatures and replays, and the Hostinger HTTPS caller.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use prost::Message as _;
use radiance_flow_core::{Config, Engine, pb, sha256_hex};
use radiance_flow_server::config::{AppsToml, FlowToml, TicketEntry, TokenEntry};
use radiance_flow_server::{build, serve};
use ring::hmac;
use tonic::metadata::MetadataValue;

const ADMIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const POSV3: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const LIVE_SECRET: &str = "live-secret-live-secret-live-secret-42";

struct Srv {
    addr: SocketAddr,
    engine: Arc<Engine>,
    _dir: tempfile::TempDir,
}

async fn start() -> Srv {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("live-secret"), LIVE_SECRET).unwrap();
    let flow: FlowToml = toml::from_str(&format!(
        r#"
db = "{db}"
public_url = "http://flow.test"
runner_url = "http://flow.test:50052"
[compat]
secret_file = "{secret}"
origins = ["https://posv3.example.test"]
[ws]
origins = ["https://posv3.example.test"]
"#,
        db = dir.path().join("flow.sqlite").display(),
        secret = dir.path().join("live-secret").display()
    ))
    .unwrap();
    let apps = AppsToml {
        token: vec![
            TokenEntry { app: "admin".into(), name: "admin".into(), sha256: sha256_hex(ADMIN), scopes: vec!["admin".into()], rate_per_min: 0 },
            TokenEntry {
                app: "posv3".into(),
                name: "posv3".into(),
                sha256: sha256_hex(POSV3),
                scopes: vec!["dispatch:posv3*".into(), "publish:pos.*".into()],
                rate_per_min: 0,
            },
        ],
        ticket: vec![TicketEntry { app: "posv3".into(), kind: "pos".into(), secret_file: dir.path().join("live-secret") }],
    };
    let engine = Engine::open(Config { db: dir.path().join("flow.sqlite"), public_url: "http://flow.test".into(), ..Config::default() }).unwrap();
    let built = build(flow, &apps, Arc::clone(&engine)).await.unwrap();
    engine.start();
    radiance_flow_server::internal::start(Arc::clone(&engine)).await.unwrap();
    radiance_flow_server::https::HttpsCaller::new(Arc::clone(&engine), built.flow.https_runner.clone()).unwrap().start();
    let router = serve::split(Some(serve::grpc_router(&built.app)), serve::http_router(built.app.clone(), built.compat.clone()));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router.into_make_service_with_connect_info::<SocketAddr>()).await });
    Srv { addr, engine, _dir: dir }
}

fn bearer<T>(mut r: tonic::Request<T>, token: &str) -> tonic::Request<T> {
    r.metadata_mut().insert("authorization", MetadataValue::try_from(format!("Bearer {token}")).unwrap());
    r
}

async fn channel(addr: SocketAddr) -> tonic::transport::Channel {
    tonic::transport::Endpoint::from_shared(format!("http://{addr}")).unwrap().connect().await.unwrap()
}

fn spec(name: &str, queue: &str) -> pb::JobSpec {
    pb::JobSpec { name: name.into(), queue: queue.into(), payload: b"{}".to_vec(), ..Default::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_scopes_and_a_runner_on_the_work_stream() {
    let s = start().await;
    let ch = channel(s.addr).await;
    let mut jobs = pb::jobs_client::JobsClient::new(ch.clone());
    // no token, wrong scope, right scope
    let e = jobs.dispatch(pb::DispatchRequest { spec: Some(spec("posv3.x", "posv3")), request_id: String::new() }).await.unwrap_err();
    assert_eq!(e.code(), tonic::Code::Unauthenticated);
    let e = jobs.dispatch(bearer(tonic::Request::new(pb::DispatchRequest { spec: Some(spec("store.x", "store")), request_id: String::new() }), POSV3)).await.unwrap_err();
    assert_eq!(e.code(), tonic::Code::PermissionDenied);
    // register a machine runner: code from the admin, Register without a token, approval
    let mut admin = pb::admin_client::AdminClient::new(ch.clone());
    let reg = admin
        .create_registration(bearer(
            tonic::Request::new(pb::CreateRegistrationRequest {
                kind: pb::RunnerKind::Machine as i32,
                name: "ribs02".into(),
                labels: vec!["ribs02".into()],
                queues: vec!["posv3".into()],
                capacity: 2,
                ..Default::default()
            }),
            ADMIN,
        ))
        .await
        .unwrap()
        .into_inner();
    let mut work = pb::work_client::WorkClient::new(ch.clone());
    let r = work.register(pb::RegisterRequest { code: reg.code, host: "ribs02".into(), ..Default::default() }).await.unwrap().into_inner();
    admin
        .runner_action(bearer(tonic::Request::new(pb::RunnerActionRequest { id: r.runner_id.clone(), action: pb::RunnerActionKind::Approve as i32 }), ADMIN))
        .await
        .unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    tx.send(pb::WorkerMessage { msg: Some(pb::worker_message::Msg::Hello(pb::Hello { job_names: vec!["posv3.x".into()], capacity: 2, ..Default::default() })) })
        .await
        .unwrap();
    let mut down = work.stream(bearer(tonic::Request::new(tokio_stream::wrappers::ReceiverStream::new(rx)), &r.token)).await.unwrap().into_inner();
    let first = down.message().await.unwrap().unwrap();
    assert!(matches!(first.msg, Some(pb::server_message::Msg::Welcome(_))));
    let job = jobs
        .dispatch(bearer(tonic::Request::new(pb::DispatchRequest { spec: Some(spec("posv3.x", "posv3")), request_id: "r1".into() }), POSV3))
        .await
        .unwrap()
        .into_inner()
        .job
        .unwrap();
    let a = loop {
        let m = tokio::time::timeout(Duration::from_secs(5), down.message()).await.unwrap().unwrap().unwrap();
        if let Some(pb::server_message::Msg::Assign(a)) = m.msg {
            break a;
        }
    };
    assert_eq!(a.job.as_ref().unwrap().id, job.id);
    tx.send(pb::WorkerMessage {
        msg: Some(pb::worker_message::Msg::Result(pb::CompleteRequest {
            job_id: job.id.clone(),
            lease: a.lease.clone(),
            ok: true,
            outputs: [("n".to_string(), "1".to_string())].into(),
            ..Default::default()
        })),
    })
    .await
    .unwrap();
    let ack = loop {
        let m = tokio::time::timeout(Duration::from_secs(5), down.message()).await.unwrap().unwrap().unwrap();
        if let Some(pb::server_message::Msg::Ack(a)) = m.msg {
            break a;
        }
    };
    assert!(ack.accepted);
    let got = jobs.get(bearer(tonic::Request::new(pb::JobRef { id: job.id.clone() }), ADMIN)).await.unwrap().into_inner();
    assert_eq!(got.job.unwrap().state, pb::JobState::Completed as i32);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connect_json_for_php() {
    let s = start().await;
    let http = reqwest::Client::new();
    let url = |m: &str| format!("http://{}/radiance.flow.v1.{m}", s.addr);
    let r = http
        .post(url("Jobs/Dispatch"))
        .bearer_auth(POSV3)
        .header("Content-Type", "application/json")
        .body(r#"{"spec":{"name":"posv3.shops","queue":"posv3","payload":"e30="},"requestId":"php-1"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["job"]["spec"]["name"], "posv3.shops");
    assert!(v["job"]["id"].as_str().unwrap().len() == 26);
    let r = http.post(url("Jobs/Dispatch")).bearer_auth(POSV3).header("Content-Type", "application/json").body(r#"{"spec":{"name":"x","queue":"store"}}"#).send().await.unwrap();
    assert_eq!(r.status(), 403);
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["code"], "permission_denied");
    let r = http.post(url("Monitor/Overview")).bearer_auth(ADMIN).header("Content-Type", "application/json").body("{}").send().await.unwrap();
    assert_eq!(r.status(), 200);
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["status"], "running");
    // binary protobuf works too
    let body = pb::ListJobsRequest::default().encode_to_vec();
    let r = http.post(url("Jobs/List")).bearer_auth(ADMIN).header("Content-Type", "application/proto").body(body).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let list = pb::ListJobsResponse::decode(r.bytes().await.unwrap()).unwrap();
    assert_eq!(list.jobs.len(), 1);
    let r = http.post(url("Jobs/Nope")).bearer_auth(ADMIN).body("{}").send().await.unwrap();
    assert_eq!(r.status(), 404);
}

fn pos_ticket(shop: &str, person: i64) -> String {
    let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(r#"{{"s":"{shop}","p":{person},"e":9999999999}}"#));
    let key = hmac::Key::new(hmac::HMAC_SHA256, LIVE_SECRET.as_bytes());
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hmac::sign(&key, body.as_bytes()).as_ref());
    format!("{body}.{sig}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_live_line_with_a_pos_ticket() {
    let s = start().await;
    let mut req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!("ws://{}/ws", s.addr)).unwrap();
    req.headers_mut().insert("Origin", "https://posv3.example.test".parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let hello = ws.next().await.unwrap().unwrap();
    let f = pb::ServerFrame::decode(hello.into_data()).unwrap();
    assert!(matches!(f.frame, Some(pb::server_frame::Frame::Hello(_))));
    let sub = pb::ClientFrame {
        frame: Some(pb::client_frame::Frame::Subscribe(pb::Subscribe { id: "s1".into(), ticket: pos_ticket("demo", 7), topic: String::new(), key: String::new(), after: 0 })),
    };
    ws.send(tokio_tungstenite::tungstenite::Message::Binary(sub.encode_to_vec().into())).await.unwrap();
    let ok = ws.next().await.unwrap().unwrap();
    let f = pb::ServerFrame::decode(ok.into_data()).unwrap();
    let Some(pb::server_frame::Frame::Hello(h)) = f.frame else { panic!("{f:?}") };
    assert_eq!(h.subscribed, "s1");
    // live-forward publishes over Connect: one event for person 7, one for person 8
    let http = reqwest::Client::new();
    let ev = |id: u64, person: &str| {
        serde_json::json!({"topic": "pos.live", "key": "demo", "offset": id.to_string(), "type": "notice", "audience": person,
            "payload": base64::engine::general_purpose::STANDARD.encode(r#"{"z": 1, "a": "é"}"#.as_bytes())})
    };
    let r = http
        .post(format!("http://{}/radiance.flow.v1.Events/PublishBatch", s.addr))
        .bearer_auth(POSV3)
        .json(&serde_json::json!({"events": [ev(5, "8"), ev(6, "7")]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    let m = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.unwrap().unwrap().unwrap();
    let f = pb::ServerFrame::decode(m.into_data()).unwrap();
    let Some(pb::server_frame::Frame::Event(e)) = f.frame else { panic!("{f:?}") };
    let ev = e.event.unwrap();
    assert_eq!((ev.offset, ev.audience.as_str()), (6, "7"));
    assert_eq!(String::from_utf8(ev.payload).unwrap(), "{\"z\":1,\"a\":\"é\"}");
    // a bad Origin is refused on connect
    let mut bad = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!("ws://{}/ws", s.addr)).unwrap();
    bad.headers_mut().insert("Origin", "https://evil.example".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(bad).await.is_err());
}

fn gh_sig(secret: &str, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    format!("sha256={}", hex::encode(hmac::sign(&key, body).as_ref()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_hooks_check_signatures_filters_and_replays() {
    let s = start().await;
    let mut j = spec("posv3.deploy", "posv3");
    j.payload.clear();
    let h = s
        .engine
        .put_hook(
            pb::Hook {
                name: "deploy".into(),
                target: Some(pb::hook::Target::Job(j)),
                auth: pb::HookAuth::Github as i32,
                filters: vec![pb::HookFilter { field: "ref".into(), equals: "refs/heads/main".into(), matches: String::new() }],
                param_map: [("sha".to_string(), "after".to_string())].into(),
                enabled: true,
                ..Default::default()
            },
            "owner",
        )
        .await
        .unwrap();
    assert!(h.url.ends_with(&format!("/hooks/{}", h.id)));
    let http = reqwest::Client::new();
    let url = format!("http://{}/hooks/{}", s.addr, h.id);
    let body = br#"{"ref":"refs/heads/main","after":"abc123"}"#.to_vec();
    let post = |b: Vec<u8>, sig: String, delivery: &str| http.post(&url).header("X-Hub-Signature-256", sig).header("X-GitHub-Delivery", delivery).body(b).send();
    assert_eq!(post(body.clone(), "sha256=00".into(), "d0").await.unwrap().status(), 401);
    let r = post(body.clone(), gh_sig(&h.secret, &body), "d1").await.unwrap();
    assert_eq!(r.status(), 202);
    let v: serde_json::Value = r.json().await.unwrap();
    let job = s.engine.get_job(v["ref"].as_str().unwrap()).await.unwrap().job.unwrap();
    assert_eq!(job.spec.unwrap().params.get("sha").map(String::as_str), Some("abc123"));
    assert_eq!(post(body.clone(), gh_sig(&h.secret, &body), "d1").await.unwrap().status(), 409, "replay");
    let other = br#"{"ref":"refs/heads/dev","after":"x"}"#.to_vec();
    let r = post(other.clone(), gh_sig(&h.secret, &other), "d2").await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<serde_json::Value>().await.unwrap()["filtered"], true);
    assert_eq!(http.post(format!("http://{}/hooks/01ARYZ6S41TSV4RRFFQ69G5FAV", s.addr)).body("{}").send().await.unwrap().status(), 404);
}

/// A stand-in for POS v3's /_flow/run: checks the signature, then streams NDJSON (or drops the line).
type Seen = Arc<parking_lot::Mutex<Option<pb::Assignment>>>;

async fn fake_php(secret: String, drop_line: bool) -> (SocketAddr, Seen) {
    use axum::routing::post;
    let seen: Seen = Arc::default();
    let seen2 = Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/_flow/run",
        post(move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let secret = secret.clone();
            let seen = Arc::clone(&seen2);
            async move {
                let t = headers.get("x-flow-time").unwrap().to_str().unwrap().to_string();
                let sig = headers.get("x-flow-signature").unwrap().to_str().unwrap().to_string();
                let want = radiance_flow_server::https::signature(&secret, "POST", "/_flow/run", &t, &body);
                if sig != want {
                    return (axum::http::StatusCode::UNAUTHORIZED, String::new());
                }
                let a: pb::Assignment = serde_json::from_slice(&body).unwrap();
                assert!(!a.lease.is_empty());
                *seen.lock() = Some(a);
                if drop_line {
                    return (axum::http::StatusCode::OK, "{\"type\":\"log\",\"data\":\"started\"}\n".to_string());
                }
                let lines = [
                    r#"{"type":"log","data":"snapshot shop demo"}"#,
                    r#"{"type":"heartbeat"}"#,
                    r#"{"type":"output","outputs":{"rows":"12"}}"#,
                    r#"{"type":"result","ok":true,"outputs":{"done":"yes"}}"#,
                ];
                (axum::http::StatusCode::OK, lines.join("\n") + "\n")
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await });
    (addr, seen)
}

async fn wait_state(e: &Arc<Engine>, id: &str, want: pb::JobState) -> pb::Job {
    for _ in 0..100 {
        let j = e.get_job(id).await.unwrap().job.unwrap();
        if j.state == want as i32 {
            return j;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("job {id} never reached {want:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_https_caller_runs_a_hostinger_job_and_takes_a_late_answer() {
    let s = start().await;
    // the site's runner (its signing secret is shown once)
    let secret_holder = s
        .engine
        .put_https_runner(pb::HttpsRunnerRequest { name: "posv3".into(), url: "http://127.0.0.1:1".into(), queues: vec!["posv3".into()], capacity: 3, ..Default::default() }, "owner")
        .await
        .unwrap();
    let (php, _) = fake_php(secret_holder.secret.clone(), false).await;
    s.engine
        .put_https_runner(pb::HttpsRunnerRequest { name: "posv3".into(), url: format!("http://{php}"), queues: vec!["posv3".into()], capacity: 3, ..Default::default() }, "owner")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Hostinger jobs carry a timeout under the HTTPS limit (220 s by default)
    let mut snap = spec("posv3.snapshot", "posv3");
    snap.timeout_s = 120;
    let job = s.engine.dispatch("posv3", pb::DispatchRequest { spec: Some(snap), request_id: String::new() }).await.unwrap().job.unwrap();
    let j = wait_state(&s.engine, &job.id, pb::JobState::Completed).await;
    assert_eq!(j.outputs.get("rows").map(String::as_str), Some("12"));
    assert_eq!(j.outputs.get("done").map(String::as_str), Some("yes"));
    let d = s.engine.get_job(&job.id).await.unwrap();
    assert!(String::from_utf8_lossy(&d.attempts[0].output_tail).contains("snapshot shop demo"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hostinger_job_longer_than_the_limit_is_refused_at_once() {
    let s = start().await;
    let first = s
        .engine
        .put_https_runner(pb::HttpsRunnerRequest { name: "lim".into(), url: "http://127.0.0.1:1".into(), queues: vec!["lim".into()], ..Default::default() }, "owner")
        .await
        .unwrap();
    let (php, seen) = fake_php(first.secret.clone(), false).await;
    s.engine
        .put_https_runner(pb::HttpsRunnerRequest { name: "lim".into(), url: format!("http://{php}"), queues: vec!["lim".into()], ..Default::default() }, "owner")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut too_long = spec("site.rollup", "lim");
    too_long.timeout_s = 300;
    let job = s.engine.dispatch("site", pb::DispatchRequest { spec: Some(too_long), request_id: String::new() }).await.unwrap().job.unwrap();
    let j = wait_state(&s.engine, &job.id, pb::JobState::Failed).await;
    assert!(j.last_error.contains("split it into pipeline steps"), "{}", j.last_error);
    assert_eq!(j.attempts, 1, "no retry");
    assert!(seen.lock().is_none(), "the site was never called");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_hostinger_call_waits_for_the_late_complete() {
    let s = start().await;
    let first = s
        .engine
        .put_https_runner(pb::HttpsRunnerRequest { name: "site".into(), url: "http://127.0.0.1:1".into(), queues: vec!["site".into()], ..Default::default() }, "owner")
        .await
        .unwrap();
    let (php, seen) = fake_php(first.secret.clone(), true).await;
    s.engine
        .put_https_runner(pb::HttpsRunnerRequest { name: "site".into(), url: format!("http://{php}"), queues: vec!["site".into()], ..Default::default() }, "owner")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // capture the lease the way PHP would see it: from the attempts
    let mut long = spec("site.long", "site");
    long.timeout_s = 200;
    let job = s.engine.dispatch("site", pb::DispatchRequest { spec: Some(long), request_id: String::new() }).await.unwrap().job.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let j = s.engine.get_job(&job.id).await.unwrap().job.unwrap();
    assert_eq!(j.state, pb::JobState::Running as i32, "detached, not lost");
    // PHP finished later and reports with its app token and the lease it was given
    let a = seen.lock().clone().unwrap();
    let r = reqwest::Client::new()
        .post(format!("http://{}/radiance.flow.v1.Work/Complete", s.addr))
        .bearer_auth(POSV3)
        .json(&serde_json::json!({"jobId": job.id, "lease": a.lease, "ok": true, "outputs": {"late": "1"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<serde_json::Value>().await.unwrap()["accepted"], true);
    let j = wait_state(&s.engine, &job.id, pb::JobState::Completed).await;
    assert_eq!(j.outputs.get("late").map(String::as_str), Some("1"));
}

/// The public listener is TLS (hub swap): hyper's timeouts need a timer there, or the first request panics; this
/// serves the real router over TLS and makes real requests (the first hub swap attempt died on exactly this).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tls_listener_serves_health_compat_and_connect() {
    let dir = tempfile::tempdir().unwrap();
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    std::fs::write(dir.path().join("cert.pem"), ck.cert.pem()).unwrap();
    std::fs::write(dir.path().join("key.pem"), ck.signing_key.serialize_pem()).unwrap();
    std::fs::write(dir.path().join("live-secret"), LIVE_SECRET).unwrap();
    let flow: FlowToml = toml::from_str(&format!(
        "db = \"{}\"\n[compat]\nsecret_file = \"{}\"\n",
        dir.path().join("flow.sqlite").display(),
        dir.path().join("live-secret").display()
    ))
    .unwrap();
    let apps = AppsToml {
        token: vec![TokenEntry { app: "admin".into(), name: "admin".into(), sha256: sha256_hex(ADMIN), scopes: vec!["admin".into()], rate_per_min: 0 }],
        ticket: vec![],
    };
    let engine = Engine::open(Config { db: dir.path().join("flow.sqlite"), ..Config::default() }).unwrap();
    let built = build(flow, &apps, Arc::clone(&engine)).await.unwrap();
    engine.start();
    let router = serve::split(None, serve::http_router(built.app.clone(), built.compat.clone()));
    let tls = radiance_flow_server::tls::server_config(dir.path().join("cert.pem"), dir.path().join("key.pem")).unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(serve::serve_tls_on(l, tls, router));
    let http = reqwest::Client::builder().danger_accept_invalid_certs(true).build().unwrap();
    for _ in 0..3 {
        let r = http.get(format!("https://localhost:{port}/health")).send().await.unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["source"], "push");
    }
    let r = http.get(format!("https://localhost:{port}/_flow/health")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let r = http
        .post(format!("https://localhost:{port}/radiance.flow.v1.Monitor/Overview"))
        .bearer_auth(ADMIN)
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    // an SSE line over TLS: 401 without a ticket, as the Node hub
    let r = http.get(format!("https://localhost:{port}/stream")).send().await.unwrap();
    assert_eq!(r.status(), 401);
}

/// Flow's own web app (flow.radianceph.com): the admin's one-time link → a session cookie; pages need it, files
/// don't; the API takes the cookie only with X-Flow-CSRF; staff look, the owner changes; other host names unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_web_app_signs_in_through_the_admins_link_and_guards_its_api() {
    let dir = tempfile::tempdir().unwrap();
    let dist = dir.path().join("dist");
    std::fs::create_dir_all(dist.join("assets")).unwrap();
    std::fs::write(dist.join("index.html"), "<!doctype html><title>Flow</title>").unwrap();
    std::fs::write(dist.join("assets/app.js"), "console.log(1)").unwrap();
    std::fs::write(dir.path().join("handoff"), "handoff-secret-handoff-secret-0123456789").unwrap();
    std::fs::write(dir.path().join("live-secret"), LIVE_SECRET).unwrap();
    let flow: FlowToml = toml::from_str(&format!(
        "db = \"{db}\"\n[compat]\nsecret_file = \"{live}\"\n[web]\ndir = \"{dist}\"\nhosts = [\"localhost\"]\nhandoff_secret_file = \"{h}\"\nadmin_url = \"https://admin.example.test\"\n",
        db = dir.path().join("flow.sqlite").display(),
        live = dir.path().join("live-secret").display(),
        dist = dist.display(),
        h = dir.path().join("handoff").display()
    ))
    .unwrap();
    let apps = AppsToml::default();
    let engine = Engine::open(Config { db: dir.path().join("flow.sqlite"), ..Config::default() }).unwrap();
    let built = build(flow, &apps, Arc::clone(&engine)).await.unwrap();
    engine.start();
    let web = built.app.web.clone().map(|w| (w, serve::web_router(built.app.clone())));
    let router = serve::split_web(None, serve::http_router(built.app.clone(), built.compat.clone()), web);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, router.into_make_service_with_connect_info::<SocketAddr>()).await });
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let base = format!("http://localhost:{port}");
    let link = |role: &str, nonce: &str, ttl: i64| {
        let e = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 + ttl;
        let body = serde_json::json!({"u": "7", "n": "Juan", "r": role, "e": e, "j": nonce}).to_string();
        format!("{base}/auth/handoff?t={}", radiance_flow_events::ticket::sign_ticket(&body, b"handoff-secret-handoff-secret-0123456789"))
    };
    // HTTP/2 (every browser over TLS) carries no Host header, only :authority: the app must still be picked
    let h2 = reqwest::Client::builder().http2_prior_knowledge().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let r = h2.get(format!("{base}/jobs")).send().await.unwrap();
    assert_eq!(r.version(), reqwest::Version::HTTP_2);
    assert_eq!(r.status(), 303, "HTTP/2 request reached the app");
    let r = h2.get(format!("{base}/auth/me")).send().await.unwrap();
    assert_eq!(r.status(), 401, "HTTP/2 /auth/me answered by the app, not the API");
    // no session: a page goes to the admin, a file is served
    let r = http.get(format!("{base}/jobs")).send().await.unwrap();
    assert_eq!(r.status(), 303);
    assert_eq!(r.headers()["location"], "https://admin.example.test/flow/open");
    let r = http.get(format!("{base}/assets/app.js")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers()["content-security-policy"].to_str().unwrap().contains("default-src 'self'"));
    // a link that lives too long, or a forged one, is refused
    assert_eq!(http.get(link("owner", "nonce-too-long-0001", 600)).send().await.unwrap().headers()["location"], "https://admin.example.test/flow/open");
    // the owner signs in once with a link; the same link again is refused
    let good = link("owner", "nonce-owner-000000001", 60);
    let r = http.get(&good).send().await.unwrap();
    assert_eq!(r.status(), 303);
    assert_eq!(r.headers()["location"], "/");
    let cookie = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert!(cookie.starts_with("flow_session="));
    assert!(r.headers()["set-cookie"].to_str().unwrap().contains("HttpOnly"));
    assert_eq!(http.get(&good).send().await.unwrap().headers()["location"], "https://admin.example.test/flow/open", "once");
    let r = http.get(format!("{base}/runners")).header("cookie", &cookie).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["cache-control"], "no-store");
    let me: serde_json::Value = http.get(format!("{base}/auth/me")).header("cookie", &cookie).send().await.unwrap().json().await.unwrap();
    assert_eq!((me["name"].as_str(), me["role"].as_str()), (Some("Juan"), Some("owner")));
    // the run page's Artifacts tab is answered by the API on the app's host, not by the app's index.html
    let r = http.get(format!("{base}/_flow/artifacts/01M83ZK5F66R6RKBFADJTW3252")).header("cookie", &cookie).send().await.unwrap();
    let ct = r.headers().get("content-type").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    assert!(ct.starts_with("application/json"), "artifacts list on the web host is JSON, got {} {ct}", r.status());
    // the API: the cookie needs X-Flow-CSRF; then the owner may change things
    let call = |m: &str, csrf: bool, c: &str| {
        let mut b = http.post(format!("{base}/radiance.flow.v1.{m}")).header("cookie", c.to_string()).header("Content-Type", "application/json");
        if csrf {
            b = b.header("x-flow-csrf", "1");
        }
        b
    };
    assert_eq!(call("Monitor/Overview", false, &cookie).body("{}").send().await.unwrap().status(), 403);
    assert_eq!(call("Monitor/Overview", true, &cookie).body("{}").send().await.unwrap().status(), 200);
    assert_eq!(call("Admin/PutQueue", true, &cookie).body(r#"{"name":"q1","paused":true}"#).send().await.unwrap().status(), 200);
    assert_eq!(call("Monitor/Overview", true, "flow_session=00").body("{}").send().await.unwrap().status(), 401);
    // staff look but cannot change
    let r = http.get(link("staff", "nonce-staff-000000001", 60)).send().await.unwrap();
    let staff = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert_eq!(call("Monitor/Overview", true, &staff).body("{}").send().await.unwrap().status(), 200);
    assert_eq!(call("Admin/PutQueue", true, &staff).body(r#"{"name":"q1","paused":false}"#).send().await.unwrap().status(), 403);
    // sign out
    assert_eq!(http.post(format!("{base}/auth/logout")).header("cookie", &cookie).header("x-flow-csrf", "1").send().await.unwrap().status(), 204);
    assert_eq!(http.get(format!("{base}/auth/me")).header("cookie", &cookie).send().await.unwrap().status(), 401);
    // GitHub calls /hooks/<id> on the web host too: no session, the hook's own signature is the auth
    let mut j = spec("posv3.deploy", "posv3");
    j.payload.clear();
    let hook = engine
        .put_hook(
            pb::Hook {
                name: "web-host".into(),
                target: Some(pb::hook::Target::Job(j)),
                auth: pb::HookAuth::Github as i32,
                enabled: true,
                ..Default::default()
            },
            "owner",
        )
        .await
        .unwrap();
    let hook_url = format!("{base}/hooks/{}", hook.id);
    let unknown = http.post(format!("{base}/hooks/01ARYZ6S41TSV4RRFFQ69G5FAV")).body("{}").send().await.unwrap();
    assert_eq!(unknown.status(), 404);
    assert_eq!(unknown.headers()["content-type"], "application/json", "the hook handler answered, not the app");
    assert_eq!(unknown.json::<serde_json::Value>().await.unwrap(), serde_json::json!({"ok": false}));
    let body = br#"{"ref":"refs/heads/main"}"#.to_vec();
    let r = http.post(&hook_url).header("X-Hub-Signature-256", "sha256=00").body(body.clone()).send().await.unwrap();
    assert_eq!(r.status(), 401, "a bad signature is refused by the hook, with no cookie involved");
    let r = http.post(&hook_url).header("X-Hub-Signature-256", gh_sig(&hook.secret, &body)).header("X-GitHub-Delivery", "w1").body(body).send().await.unwrap();
    assert_eq!(r.status(), 202);
    // and only POST: a GET of the same path is still the app's (a page: sent to the admin)
    assert_eq!(http.get(&hook_url).send().await.unwrap().status(), 303);
    // another host name gets Flow as before (here the live hub compat routes)
    let v: serde_json::Value = http.get(format!("http://127.0.0.1:{port}/health")).send().await.unwrap().json().await.unwrap();
    assert_eq!(v["source"], "push");
    // the owner's change was audited with the web user's name
    let audit = engine.audit_list(pb::AuditRequest::default()).await.unwrap();
    assert!(audit.entries.iter().any(|e| e.actor.contains("Juan (owner, flow web)") && e.action == "queue.pause"), "{:?}", audit.entries);
}
