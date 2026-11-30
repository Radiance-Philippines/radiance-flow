#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
//! The Artifacts tab's endpoints: who may list/open/download, the sandbox headers, expiry, and the runner behind it.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use radiance_flow_core::{Config, Engine, Id, ManualClock};
use radiance_flow_proto::artifact_wire::{self as aw, Entry};
use radiance_flow_server::artifacts_web::{ArtifactSource, SANDBOX_CSP, allowed, file, list};
use radiance_flow_server::auth::Principal;
use radiance_flow_server::web::{COOKIE, WebCtx};

const RUN: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const HTML: &str = "<html><script>document.title='x'</script><body>report</body></html>";

#[derive(Clone)]
struct Runner {
    hits: Arc<AtomicUsize>,
}

/// A stand-in for the worker's listener: one stored file, a bearer secret, a counter of authorised fetches.
async fn runner_file(State(r): State<Runner>, headers: HeaderMap, Path((p, n, f)): Path<(String, String, String)>) -> axum::response::Response {
    if headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) != Some("Bearer s3cret") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    r.hits.fetch_add(1, Ordering::SeqCst);
    if format!("{p}/{n}/{f}") == aw::key("826 ci", 5, "evidence") { HTML.into_response() } else { StatusCode::NOT_FOUND.into_response() }
}

struct Fx {
    w: WebCtx,
    engine: Arc<Engine>,
    clock: Arc<ManualClock>,
    hits: Arc<AtomicUsize>,
    owner: HeaderMap,
    staff: HeaderMap,
    _dir: tempfile::TempDir,
}

async fn fx(with_source: bool) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(1_800_000_000_000));
    let engine = Engine::open_with_clock(Config { db: dir.path().join("flow.sqlite"), ..Config::default() }, clock.clone()).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = Router::new().route("/a/{p}/{n}/{f}", get(runner_file)).with_state(Runner { hits: hits.clone() });
    tokio::spawn(async move { axum::serve(l, app).await });
    let w = WebCtx {
        engine: engine.clone(),
        hosts: vec!["flow.test".into()],
        dir: dir.path().into(),
        oidc: radiance_flow_server::oidc::OidcCtx::new(
            &radiance_flow_server::config::OidcToml {
                issuer: "http://127.0.0.1:1".into(),
                client_id: "c".into(),
                client_secret_file: "/none".into(),
                redirect_uri: "http://flow.test/auth/callback".into(),
                owners: vec![],
                staff: vec![],
            },
            "secret".into(),
        )
        .unwrap(),
        session_hours: 24,
        loopback_only: false,
        artifacts: with_source.then(|| ArtifactSource::new(&format!("http://{addr}/"), "s3cret".into()).unwrap()),
    };
    let (owner, staff) = (session(&engine, "owner").await, session(&engine, "staff").await);
    let e = Entry { name: "evidence".into(), path: String::new(), size: HTML.len() as u64, sha256: "a".repeat(64), key: aw::key("826 ci", 5, "evidence") };
    engine.artifacts_ingest(Id::parse(RUN).unwrap(), "826 ci", 5, "evidence_upload", &aw::encode(&[e]).unwrap()).await.unwrap();
    Fx { w, engine, clock, hits, owner, staff, _dir: dir }
}

/// A signed-in cookie (sessions last at most a day, so a test that moves the clock signs in again).
async fn session(e: &Arc<Engine>, role: &str) -> HeaderMap {
    let (t, _) = e.create_web_session(role, role, role, 24, "127.0.0.1").await.unwrap();
    let mut h = HeaderMap::new();
    h.insert(header::COOKIE, format!("{COOKIE}={t}").parse().unwrap());
    h
}

fn principal(scopes: &[&str]) -> Principal {
    Principal { app: "web".into(), name: "n".into(), scopes: scopes.iter().map(|s| (*s).into()).collect(), runner: None, actor: String::new(), ip: String::new() }
}

async fn body(r: axum::response::Response) -> String {
    String::from_utf8(axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap()
}

#[tokio::test]
async fn opening_serves_the_file_sandboxed_and_download_attaches_it() {
    let f = fx(true).await;
    for who in [&f.owner, &f.staff] {
        let r = file(&f.w, who, "1.2.3.4", RUN, "evidence", false).await;
        assert_eq!(r.status(), StatusCode::OK);
        let h = r.headers().clone();
        assert_eq!(h[header::CONTENT_SECURITY_POLICY], SANDBOX_CSP);
        assert!(h[header::CONTENT_SECURITY_POLICY].to_str().unwrap().starts_with("sandbox allow-scripts;"));
        assert!(!h[header::CONTENT_SECURITY_POLICY].to_str().unwrap().contains("allow-same-origin"));
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(h[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(h[header::CONTENT_DISPOSITION], "inline; filename=\"evidence.html\"");
        assert_eq!(body(r).await, HTML);
    }
    let d = file(&f.w, &f.owner, "ip", RUN, "evidence", true).await;
    assert_eq!(d.headers()[header::CONTENT_DISPOSITION], "attachment; filename=\"evidence.html\"");
    assert!(d.headers().contains_key(header::CONTENT_SECURITY_POLICY));
}

#[tokio::test]
async fn permission_is_the_one_for_viewing_a_run() {
    let f = fx(true).await;
    // no cookie, a bad cookie
    let r = file(&f.w, &HeaderMap::new(), "ip", RUN, "evidence", false).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let mut bad = HeaderMap::new();
    bad.insert(header::COOKIE, format!("{COOKIE}=nope").parse().unwrap());
    assert_eq!(list(&f.w, &bad, "ip", RUN).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(f.hits.load(Ordering::SeqCst), 0, "a refused caller never reaches the runner");
    // monitor and admin may; a principal with neither may not
    assert!(allowed(&principal(&["monitor"])).is_ok());
    assert!(allowed(&principal(&["admin"])).is_ok());
    assert_eq!(allowed(&principal(&["dispatch:x*"])).unwrap_err().status(), StatusCode::FORBIDDEN);
    assert_eq!(allowed(&principal(&[])).unwrap_err().status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_list_has_name_size_step_and_time_and_shows_expiry() {
    let f = fx(true).await;
    let r = list(&f.w, &f.staff, "ip", RUN).await;
    assert_eq!(r.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body(r).await).unwrap();
    let a = &v["artifacts"][0];
    assert_eq!((a["name"].as_str(), a["step"].as_str(), a["size"].as_u64(), a["expired"].as_bool()), (Some("evidence"), Some("evidence_upload"), Some(HTML.len() as u64), Some(false)));
    assert_eq!(a["createdAt"].as_i64(), Some(1_800_000_000_000));
    // another run has none
    let other = list(&f.w, &f.staff, "ip", "01ARZ3NDEKTSV4RRFFQ69G5FAW").await;
    assert_eq!(serde_json::from_str::<serde_json::Value>(&body(other).await).unwrap()["artifacts"].as_array().unwrap().len(), 0);
    // 30 days on: expired, and the runner is not asked
    f.clock.advance(30 * 86_400_000);
    let (staff, owner) = (session(&f.engine, "staff").await, session(&f.engine, "owner").await);
    let v: serde_json::Value = serde_json::from_str(&body(list(&f.w, &staff, "ip", RUN).await).await).unwrap();
    assert_eq!(v["artifacts"][0]["expired"], true);
    let r = file(&f.w, &owner, "ip", RUN, "evidence", false).await;
    assert_eq!(r.status(), StatusCode::GONE);
    assert!(body(r).await.contains("expired after 30 days"));
    assert_eq!(f.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn odd_requests_and_a_missing_runner() {
    let f = fx(true).await;
    for name in ["nope", "../evidence", "evidence.html", "evi%2fdence"] {
        assert_eq!(file(&f.w, &f.owner, "ip", RUN, name, false).await.status(), StatusCode::NOT_FOUND, "{name}");
    }
    assert_eq!(file(&f.w, &f.owner, "ip", "not-a-run", "evidence", false).await.status(), StatusCode::BAD_REQUEST);
    let none = fx(false).await;
    assert_eq!(file(&none.w, &none.owner, "ip", RUN, "evidence", false).await.status(), StatusCode::SERVICE_UNAVAILABLE);
    // the runner lost the file (its own cleanup): the same "expired" answer
    let e = Entry { name: "gone".into(), path: String::new(), size: 1, sha256: "b".repeat(64), key: aw::key("826 ci", 5, "gone") };
    f.engine.artifacts_ingest(Id::parse(RUN).unwrap(), "826 ci", 5, "s", &aw::encode(&[e]).unwrap()).await.unwrap();
    assert_eq!(file(&f.w, &f.owner, "ip", RUN, "gone", false).await.status(), StatusCode::GONE);
}

#[tokio::test]
async fn only_what_the_worker_rewrote_is_ingested() {
    let f = fx(true).await;
    let run = Id::parse(RUN).unwrap();
    let sha = "c".repeat(64);
    let entry = |name: &str, path: &str, key: &str| Entry { name: name.into(), path: path.into(), size: 1, sha256: sha.clone(), key: key.into() };
    let ingest = |e: Entry| {
        let engine = f.engine.clone();
        async move { engine.artifacts_ingest(run, "826 ci", 5, "s", &aw::encode(&[e]).unwrap()).await }
    };
    // what the step itself printed (a workspace path, no key) is refused: the worker did not rewrite it
    assert!(ingest(entry("a", "out/a.html", "")).await.unwrap_err().contains("not stored by a runner"));
    // a key but still a path
    assert!(ingest(entry("a", "out/a.html", &aw::key("826 ci", 5, "a"))).await.is_err());
    // a key of another pipeline, another run, another name, or a traversal
    for bad in [aw::key("other", 5, "a"), aw::key("826 ci", 6, "a"), aw::key("826 ci", 5, "b"), "../../etc/passwd".to_owned(), String::new()] {
        assert!(ingest(entry("a", "", &bad)).await.is_err(), "{bad}");
    }
    assert!(f.engine.artifact_of(run, "a").await.unwrap().is_none());
    // the exact key is accepted, and it is the one stored
    ingest(entry("a", "", &aw::key("826 ci", 5, "a"))).await.unwrap();
    assert_eq!(f.engine.artifact_of(run, "a").await.unwrap().unwrap().key, aw::key("826 ci", 5, "a"));
    // limits still hold
    for (name, size, hash) in [("../x", 1u64, sha.clone()), ("b", aw::MAX_FILE_BYTES + 1, sha.clone()), ("b", 1, "zz".to_owned())] {
        let e = Entry { name: name.into(), path: String::new(), size, sha256: hash, key: aw::key("826 ci", 5, "b") };
        assert!(f.engine.artifacts_ingest(run, "826 ci", 5, "s", &aw::encode(&[e]).unwrap()).await.is_err(), "{name} {size}");
    }
    let too_many: Vec<Entry> = (0..11).map(|i| entry(&format!("n{i}"), "", &aw::key("826 ci", 5, &format!("n{i}")))).collect();
    assert!(f.engine.artifacts_ingest(run, "826 ci", 5, "s", &serde_json::to_string(&too_many).unwrap()).await.is_err());
}
