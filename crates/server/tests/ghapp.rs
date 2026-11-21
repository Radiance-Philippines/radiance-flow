//! The GitHub App (issue #22) against a mock GitHub: the manifest flow and how its result is stored, the App JWT,
//! installation tokens (cache and refresh), the `/hooks/github-app` webhook (signature, replay, installations, push and
//! pull request), Check Runs from queued to completed, and the fallback to the personal token.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use parking_lot::Mutex;
use radiance_flow_core::{Config, Engine, Error, pb};
use radiance_flow_server::api::Api;
use radiance_flow_server::auth::Principal;
use radiance_flow_server::ghapp::GhApp;
use radiance_flow_server::github::GitHub;
use radiance_flow_server::hooks::Hooks;
use ring::hmac;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaKeyPair, UnparsedPublicKey};
use serde_json::{Value, json};

/// A throwaway 2048-bit RSA key made for these tests only (it signs nothing real).
const TEST_KEY: &str = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAxOBQsSOj0EVFthCDQT2th3Bdf9fNqNVkHZXOWaXvUT9EFAmZ\nvwHNgG4MCbCpGbPyP7V5zLZVVr6jqrxrLW1X/N0VgGy54C1jnYntPr+rfwTX64sX\nm0G3G2t0nZZPBCueudjea0eAdgc7XiSj/w9opRCv8qbMx1GeAhqnkWXEJubgwe7v\nn4L06RJiom9/4HGsVU9/LStlqseFx1qgHpg8DpP3XHvZRTJumKQMsVRcDupa12/6\n7acD5fnHEv1Q7PRU70LzPjWVXy3aZHaHpk48qectmp4OQ7yseK+V5AaLUtvDhIEy\nLgm7kJ5amBEvyxkTFH1yv6467EkuVfWQ5a5AeQIDAQABAoIBACCa7Mo1dpUQz+eD\n6xT0N8e5PIbmcN0///1lWMAgmtaYFXiDEYcgb44QS6aULyE+W8Wg0rvsS4xa9MSb\nQV3L4NlULRIwj4UYx0lpNRUiDa8y2GaeScnQ85gTLwRFRy9P4RDy4X0fYZ9KedLQ\n2ycsAF7r+VPEu5/b/MDo9K0AD2EIq0XNs0vz7lLluulF1+MyhrlpLPghIuYaCxPm\nLuzBz1thhG7VzH5vMR+Cs/LrxEYDlB7isHtYx6opul/WlF65wrf1cbrejpZhKA+9\nCjcR3a/l1yGCSkFXXEfJ6GgFS6D4eT0fcflS9eVxzNGgFRFgBPtxAwCwazNnVJ0s\nzQo2HQ0CgYEA+z67HUd0F8QrRMSu+Wwe84u7c2zYXu9xo+XuTt/gHT7ad+/Wi55E\nClVm5D96NOVpDbFtCVqHGc8XLgnuoxwvbOtsRNa5U0w7iOS2z3p1eSRhDx7HkgVY\n6Vlcvn4XJOLRVelwIraWiPkcO4suljryvtr3lkqpKaclRiIfcD2PcX0CgYEAyJor\nlO7yN7a5VA5DWtAWdevzquwXlo43Wf1Fu/r6y9MJGZ4WxnYrA1X28shutPHVQ/Zj\nqZgkctgeW9bQTM9AK3LxqluRSUx/UBebZcgcLd841nvyIlFZsaEsczeMQ2leibTg\npa/55NX72xmTsXN9g2d2miU0nr02KZVova6t+60CgYEA06qk32TsZH1rapM9SnsR\nlGNbeEHyBAE8PzWeUKsB2AG08qiHmraqYf5TIeZsoZXIrLWWw/OVsGOtBqdtedNs\nDRpF67TvC0NFQO5XKXLk9ztz3dYzkkyY/HbB0ObPvs6sR/HT/BrRtfIRHAUFKaHe\nEnbNcbvSynm7yFtFGz1x1M0CgYABXkPT1TljteRXtW0yLl8o2L4luUyD415vR7H1\nEUYqo7rZKOHg4qdyc2Cm0UUoCMo6l3CglIATJHQ4jiOHkpZOdY8+aTd5d4Mayb5u\nmEnQ6kfZ9qh1IXbqJj5GXuefAhX5/HjXyHZ84BTCrs76E96USd1eOci9GG9JI1K+\nkHVxVQKBgGFTOGTo1fP8pCC2gfuJ50/q5rmabTPX7Rmg9QWs47NNgn5eiU+/M6L/\nQk/h+DEuph16uUCxq9tKa6pMvYUy7XZWaEjJNIPnZTXI43h/T9C+g0Tv+4kfJ30S\nwa5S89+cgpRE0um4VnCbiQ2bA7+mRZ5bo/cTdyk8x3xCSoznqiRk\n-----END RSA PRIVATE KEY-----\n";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const PIPE: &str = "name: ci\non: { push: { branches: [main] }, pull_request: { branches: [main] } }\nsteps:\n  t:\n    run: cargo test\n    retries: 0\n";

#[derive(Clone, Debug)]
struct Call {
    method: String,
    path: String,
    /// The bearer: an installation token, the personal token or an App JWT.
    auth: String,
    body: Value,
    /// `accept`, `x-github-api-version` and `user-agent` as sent.
    headers: [String; 3],
}

struct Gh {
    calls: Mutex<Vec<Call>>,
    mints: AtomicUsize,
    /// How long a minted token lives, in seconds.
    life: AtomicI64,
    checks: AtomicI64,
    /// The answer to a PUT of a pipeline file.
    put_status: AtomicI64,
    yaml: Mutex<String>,
    /// When set, the token mint answers this: (status, extra header, message).
    mint_fail: Mutex<Option<(u16, Option<(&'static str, &'static str)>, &'static str)>>,
}

impl Gh {
    fn calls(&self, method: &str, contains: &str) -> Vec<Call> {
        self.calls.lock().iter().filter(|c| c.method == method && c.path.contains(contains)).cloned().collect()
    }
}

fn iso(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// GitHub's answers carry the rate limit of the credential that asked.
async fn mock(State(gh): State<Arc<Gh>>, req: Request) -> Response {
    let mut res = mock_answer(State(gh), req).await;
    for (k, v) in [("x-ratelimit-limit", "5000"), ("x-ratelimit-remaining", "4321"), ("x-ratelimit-reset", "1900000000"), ("x-ratelimit-resource", "core")] {
        res.headers_mut().insert(k, v.parse().unwrap());
    }
    res
}

async fn mock_answer(State(gh): State<Arc<Gh>>, req: Request) -> Response {
    let method = req.method().to_string();
    let headers = ["accept", "x-github-api-version", "user-agent"].map(|n| req.headers().get(n).and_then(|v| v.to_str().ok()).unwrap_or("").to_string());
    let path = req.uri().path().to_string();
    let auth = req.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").trim_start_matches("Bearer ").to_string();
    let raw = req.headers().get("accept").and_then(|v| v.to_str().ok()).is_some_and(|a| a.contains("raw"));
    let bytes = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    gh.calls.lock().push(Call { method: method.clone(), path: path.clone(), auth, body, headers });
    let json = |v: Value| axum::Json(v).into_response();
    match (method.as_str(), path.as_str()) {
        ("POST", "/app-manifests/good-code/conversions") => (
            StatusCode::CREATED,
            axum::Json(json!({
                "id": 4242, "slug": "radiance-flow", "name": "Radiance Flow", "html_url": "https://github.com/apps/radiance-flow",
                "client_id": "Iv1.client", "client_secret": "client-secret-VALUE", "webhook_secret": "webhook-secret-VALUE", "pem": TEST_KEY,
            })),
        )
            .into_response(),
        ("GET", "/repos/Acme/app/installation") => json(json!({"id": 77, "account": {"login": "Acme", "type": "Organization"}, "repository_selection": "selected"})),
        ("POST", "/app/installations/77/access_tokens") if gh.mint_fail.lock().is_some() => {
            let (status, header, message) = gh.mint_fail.lock().unwrap();
            let mut res = (StatusCode::from_u16(status).unwrap(), axum::Json(json!({"message": message}))).into_response();
            if let Some((k, v)) = header {
                res.headers_mut().insert(k, v.parse().unwrap());
            }
            res
        }
        ("POST", "/app/installations/77/access_tokens") => {
            let n = gh.mints.fetch_add(1, Ordering::SeqCst) + 1;
            (StatusCode::CREATED, axum::Json(json!({"token": format!("ghs_{n}"), "expires_at": iso(now_s() + gh.life.load(Ordering::SeqCst))}))).into_response()
        }
        ("GET", "/app/installations") => json(json!([{"id": 77, "account": {"login": "Acme", "type": "Organization"}, "repository_selection": "selected"}])),
        ("GET", "/installation/repositories") => json(json!({"repositories": [
            {"full_name": "Acme/app", "default_branch": "main"}, {"full_name": "Acme/web", "default_branch": "trunk"}]})),
        ("POST", "/repos/Acme/app/check-runs") => (StatusCode::CREATED, axum::Json(json!({"id": 900 + gh.checks.fetch_add(1, Ordering::SeqCst)}))).into_response(),
        ("PATCH", p) if p.starts_with("/repos/Acme/app/check-runs/") => json(json!({"id": p.rsplit('/').next().unwrap().parse::<i64>().unwrap()})),
        ("POST", p) if p.contains("/statuses/") => (StatusCode::CREATED, "{}").into_response(),
        ("GET", "/repos/Acme/app/pulls") => json(json!([{"number": 7, "title": "Add checks", "html_url": "https://github.com/Acme/app/pull/7", "user": {"login": "dev"}, "head": {"sha": HEAD}}])),
        ("GET", p) if p.ends_with("/contents/.flow") => {
            let size = gh.yaml.lock().len();
            json(json!([{"name": "ci.yml", "path": ".flow/ci.yml", "type": "file", "size": size}]))
        }
        ("GET", p) if p.ends_with("/contents/.flow/ci.yml") && raw => gh.yaml.lock().clone().into_response(),
        ("GET", p) if p.ends_with("/contents/.flow/ci.yml") => json(json!({"sha": "filesha"})),
        ("PUT", p) if p.ends_with("/contents/.flow/ci.yml") => {
            let s = gh.put_status.load(Ordering::SeqCst) as u16;
            if s == 200 { json(json!({"commit": {"sha": HEAD}})) } else { (StatusCode::from_u16(s).unwrap(), "{\"message\":\"nope\"}").into_response() }
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn start_mock() -> (Arc<Gh>, String) {
    let gh = Arc::new(Gh {
        calls: Mutex::new(Vec::new()),
        mints: AtomicUsize::new(0),
        life: AtomicI64::new(3600),
        checks: AtomicI64::new(0),
        put_status: AtomicI64::new(200),
        yaml: Mutex::new(PIPE.into()),
        mint_fail: Mutex::new(None),
    });
    let app = Router::new().fallback(mock).with_state(Arc::clone(&gh));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await });
    (gh, format!("http://{addr}"))
}

struct Env {
    engine: Arc<Engine>,
    gh: Arc<Gh>,
    url: String,
    dir: tempfile::TempDir,
    app: Arc<GhApp>,
    github: GitHub,
    hooks: Hooks,
    n: AtomicUsize,
}

impl Env {
    fn app_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("github-app")
    }

    /// An engine, a mock GitHub, and no App yet.
    async fn bare(personal: Option<&str>) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(Config { db: dir.path().join("flow.sqlite"), ..Config::default() }).unwrap();
        let (gh, url) = start_mock().await;
        let app = Arc::new(GhApp::new(Arc::clone(&engine), dir.path().join("github-app"), "Acme", "https://flow.example.org").unwrap().with_urls(&url, &url));
        let github = GitHub::build(personal.map(str::to_owned), Some(Arc::clone(&app))).unwrap().with_api(&url).with_retry_delays(&[1, 1, 1]);
        engine.set_status_poster(Arc::new(github.clone()));
        engine.set_check_poster(Arc::new(github.clone()));
        engine.set_repo_tokens(Arc::new(github.clone()));
        let hooks = Hooks::new(Arc::clone(&engine), Some(github.clone()));
        Env { engine, gh, url, dir, app, github, hooks, n: AtomicUsize::new(0) }
    }

    /// The whole manifest flow done: the App exists.
    async fn connected(personal: Option<&str>) -> Env {
        let e = Self::bare(personal).await;
        let state = e.app.new_state().await.unwrap();
        e.app.complete("good-code", &state).await.unwrap();
        // Acme/app is installed
        e.engine.gh_put_installation(radiance_flow_core::Installation { id: 77, account: "Acme".into(), account_type: "Organization".into(), repo_selection: "selected".into(), suspended: false }).await.unwrap();
        e.engine.gh_add_repos(77, vec![radiance_flow_core::RepoIn { full_name: "Acme/app".into(), default_branch: "main".into() }]).await.unwrap();
        e
    }

    async fn send(&self, event: &str, body: &Value) -> (StatusCode, Value) {
        let id = format!("d{}", self.n.fetch_add(1, Ordering::SeqCst));
        self.send_with(event, body, Some(&id), None).await
    }

    async fn send_with(&self, event: &str, body: &Value, delivery: Option<&str>, secret: Option<&str>) -> (StatusCode, Value) {
        let raw = serde_json::to_vec(body).unwrap();
        let mut h = HeaderMap::new();
        h.insert("x-hub-signature-256", HeaderValue::from_str(&sig(secret.unwrap_or("webhook-secret-VALUE"), &raw)).unwrap());
        h.insert("x-github-event", HeaderValue::from_str(event).unwrap());
        if let Some(d) = delivery {
            h.insert("x-github-delivery", HeaderValue::from_str(d).unwrap());
        }
        let res = self.hooks.handle_app(&h, &Bytes::from(raw)).await;
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn runs(&self) -> Vec<pb::PipelineRun> {
        self.engine.list_runs(pb::ListRunsRequest::default()).await.unwrap().runs
    }
}

fn sig(secret: &str, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    format!("sha256={}", hex::encode(hmac::sign(&key, body).as_ref()))
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..300 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

fn pr_event(action: &str) -> Value {
    json!({
        "action": action, "number": 7,
        "repository": {"full_name": "Acme/app", "default_branch": "main"},
        "installation": {"id": 77},
        "pull_request": {"number": 7, "draft": false,
            "base": {"ref": "main", "repo": {"full_name": "Acme/app"}},
            "head": {"sha": HEAD, "repo": {"full_name": "Acme/app"}}},
    })
}

fn push_event() -> Value {
    json!({"ref": "refs/heads/main", "after": HEAD, "repository": {"full_name": "Acme/app", "default_branch": "main"}, "installation": {"id": 77}})
}

/// A runner takes the next job and finishes it.
async fn finish_next_job(engine: &Arc<Engine>, ok: bool) {
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let rid = engine.ensure_internal_runner("t", &["default"], 4).await.unwrap();
    engine.connect_runner(rid, &pb::Hello::default(), tx, "127.0.0.1").unwrap();
    engine.pump_now().await;
    let mut got = None;
    while let Ok(m) = rx.try_recv() {
        if let Some(pb::server_message::Msg::Assign(a)) = m.msg {
            got = Some(a);
        }
    }
    let a = got.expect("the step's job");
    engine.complete(&pb::CompleteRequest { job_id: a.job.as_ref().unwrap().id.clone(), lease: a.lease.clone(), ok, ..Default::default() }).await.unwrap();
    engine.follow_ups_now().await;
}

// ---- the manifest flow and its storage ----

#[tokio::test]
async fn the_manifest_names_what_the_app_may_do() {
    let e = Env::bare(None).await;
    let m = e.app.manifest();
    assert_eq!(m["name"], "Radiance Flow");
    assert_eq!(m["url"], "https://flow.example.org");
    assert_eq!(m["hook_attributes"]["url"], "https://flow.example.org/hooks/github-app");
    assert_eq!(m["redirect_url"], "https://flow.example.org/github/app/created");
    assert_eq!(m["public"], false);
    assert_eq!(m["default_permissions"], json!({"contents": "write", "metadata": "read", "pull_requests": "read", "checks": "write", "statuses": "write"}));
    // GitHub refuses `installation` and `installation_repositories` here: an App always gets them (found 2026-11-18)
    assert_eq!(m["default_events"], json!(["push", "pull_request", "check_run", "check_suite"]));
    // the page posts it to the organisation's "new app" address with the one-time state, and carries no script
    let page = e.app.connect_page("STATE").unwrap();
    assert!(page.contains(&format!("action=\"{}/organizations/Acme/settings/apps/new?state=STATE\"", e.url)));
    assert!(page.contains("method=\"post\"") && !page.contains("<script"));
    assert!(page.contains("&quot;name&quot;:&quot;Radiance Flow&quot;"));
}

#[tokio::test]
async fn the_manifest_state_works_once_and_a_bad_one_never() {
    let e = Env::bare(None).await;
    // never issued, wrong length
    assert!(matches!(e.app.complete("good-code", "nope").await, Err(Error::Denied(_))));
    let forged = "0".repeat(48);
    assert!(matches!(e.app.complete("good-code", &forged).await, Err(Error::Denied(_))));
    assert!(e.gh.calls("POST", "/app-manifests").is_empty(), "GitHub is not asked with a state that was not issued");
    // spent by the first use, even when GitHub then refuses the code
    let state = e.app.new_state().await.unwrap();
    assert!(e.app.complete("bad-code", &state).await.is_err());
    assert!(matches!(e.app.complete("good-code", &state).await, Err(Error::Denied(_))));
    assert!(e.app.creds().is_none());
    // a fresh state and the right code: connected, and a second Connect is refused
    let state = e.app.new_state().await.unwrap();
    assert_eq!(e.app.complete("good-code", &state).await.unwrap(), "radiance-flow");
    let again = e.app.new_state().await.unwrap();
    assert!(matches!(e.app.complete("good-code", &again).await, Err(Error::AlreadyExists(_))));
}

#[tokio::test]
async fn the_conversion_is_stored_with_strict_modes_and_no_secret_leaves() {
    let e = Env::connected(None).await;
    let dir = e.app_dir();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    for f in ["app.json", "client_secret", "webhook_secret", "private-key.pem"] {
        assert_eq!(mode(&dir.join(f)), 0o600, "{f}");
    }
    assert_eq!(std::fs::read_to_string(dir.join("webhook_secret")).unwrap(), "webhook-secret-VALUE");
    assert_eq!(std::fs::read_to_string(dir.join("client_secret")).unwrap(), "client-secret-VALUE");
    assert!(std::fs::read_to_string(dir.join("private-key.pem")).unwrap().contains("BEGIN RSA PRIVATE KEY"));
    // app.json is what is not secret
    let info = std::fs::read_to_string(dir.join("app.json")).unwrap();
    assert!(info.contains("radiance-flow") && info.contains("4242"));
    assert!(!info.contains("secret-VALUE") && !info.contains("PRIVATE KEY"));
    // a restart reads it back
    let again = GhApp::new(Arc::clone(&e.engine), dir.clone(), "Acme", "").unwrap();
    assert_eq!(again.creds().unwrap().info.app_id, 4242);
    assert_eq!(again.creds().unwrap().webhook_secret(), "webhook-secret-VALUE");
    // the browser's view of the App (GetApp, ListRepos, GetRepo) holds none of it
    let api = Api {
        engine: Arc::clone(&e.engine),
        hub: radiance_flow_events::LiveHub::new(radiance_flow_events::LiveConfig::default()),
        live_topic: "pos.live".into(),
        runner_url: String::new(),
        github: Some(e.github.clone()),
        started: std::time::Instant::now(),
        secret_reads: Default::default(),
    };
    let owner = Principal { app: "web".into(), name: "o".into(), scopes: vec!["admin".into()], runner: None, actor: "o".into(), ip: "local".into() };
    let a = api.github_get_app(&owner, pb::Empty {}).await.unwrap();
    let seen = format!("{a:?} {:?} {:?}", api.github_list_repos(&owner, pb::ListReposRequest::default()).await.unwrap(), api.github_get_repo(&owner, pb::RepoRef { full_name: "Acme/app".into() }).await.unwrap());
    assert!(a.configured && a.slug == "radiance-flow" && a.app_id == 4242);
    assert!(a.install_url.ends_with("/apps/radiance-flow/installations/new"));
    for secret in ["client-secret-VALUE", "webhook-secret-VALUE", "PRIVATE KEY", "ghs_"] {
        assert!(!seen.contains(secret), "{secret} reached an API answer");
    }
    // staff may look but not refresh
    let staff = Principal { scopes: vec!["monitor".into()], ..owner };
    assert!(api.github_get_app(&staff, pb::Empty {}).await.is_ok());
    assert!(api.github_refresh(&staff, pb::Empty {}).await.is_err());
}

// ---- tokens ----

fn b64d(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).unwrap()
}

#[tokio::test]
async fn the_app_jwt_is_rs256_with_short_claims_and_verifies() {
    let e = Env::connected(None).await;
    let creds = e.app.creds().unwrap();
    let now = 1_800_000_000;
    let jwt = e.app.jwt(&creds, now).unwrap();
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(serde_json::from_slice::<Value>(&b64d(parts[0])).unwrap(), json!({"alg": "RS256", "typ": "JWT"}));
    let claims: Value = serde_json::from_slice(&b64d(parts[1])).unwrap();
    assert_eq!(claims["iat"], now - 60);
    assert!(claims["exp"].as_i64().unwrap() - now <= 600, "GitHub allows at most 10 minutes");
    assert_eq!(claims["iss"], "4242");
    let pair = RsaKeyPair::from_der(rustls_pemfile::private_key(&mut TEST_KEY.as_bytes()).unwrap().unwrap().secret_der()).unwrap();
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, pair.public().as_ref()).verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &b64d(parts[2])).expect("the signature verifies");
}

#[tokio::test]
async fn installation_tokens_are_cached_until_five_minutes_before_expiry() {
    let e = Env::connected(None).await;
    let first = e.app.token_for_repo("Acme/app").await.unwrap().unwrap();
    let second = e.app.token_for_repo("Acme/app").await.unwrap().unwrap();
    assert_eq!((first.as_str(), second.as_str()), ("ghs_1", "ghs_1"));
    assert_eq!(e.gh.mints.load(Ordering::SeqCst), 1, "one hour of life: minted once");
    // the mint was asked with an App JWT, not a token
    let asked = e.gh.calls("POST", "/access_tokens");
    assert!(asked[0].auth.starts_with("eyJ") && asked[0].auth.matches('.').count() == 2);
    // a token with 4 minutes left is inside the 5-minute margin: every call mints a new one
    let short = Env::connected(None).await;
    short.gh.life.store(240, Ordering::SeqCst);
    let a = short.app.token_for_repo("Acme/app").await.unwrap().unwrap();
    let b = short.app.token_for_repo("Acme/app").await.unwrap().unwrap();
    assert_ne!(a, b);
    assert_eq!(short.gh.mints.load(Ordering::SeqCst), 2);
    // 6 minutes left is outside it: cached
    let ok = Env::connected(None).await;
    ok.gh.life.store(360, Ordering::SeqCst);
    ok.app.token_for_repo("Acme/app").await.unwrap();
    ok.app.token_for_repo("Acme/app").await.unwrap();
    assert_eq!(ok.gh.mints.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_job_token_is_cut_down_to_one_repo_and_one_permission_and_cached_apart() {
    let e = Env::connected(None).await;
    let write = e.app.scoped_token_for_repo("Acme/app", "write").await.unwrap().unwrap();
    // the body asks for the repository's name alone, contents at the level, and metadata read: nothing else
    let asked = e.gh.calls("POST", "/app/installations/77/access_tokens");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].body, json!({"repositories": ["app"], "permissions": {"contents": "write", "metadata": "read"}}));
    assert!(asked[0].auth.starts_with("eyJ"), "asked with the App JWT");
    // the same (installation, repo, level) is cached
    assert_eq!(e.app.scoped_token_for_repo("Acme/app", "write").await.unwrap().unwrap(), write);
    assert_eq!(e.gh.mints.load(Ordering::SeqCst), 1);
    // another level is another token, with its own body
    let read = e.app.scoped_token_for_repo("Acme/app", "read").await.unwrap().unwrap();
    assert_ne!(read, write);
    let asked = e.gh.calls("POST", "/app/installations/77/access_tokens");
    assert_eq!(asked[1].body, json!({"repositories": ["app"], "permissions": {"contents": "read", "metadata": "read"}}));
    // the full-scope cache is not shared in either direction: Flow's own token has no body and is not a job's token
    let full = e.app.token_for_repo("Acme/app").await.unwrap().unwrap();
    assert!(full != write && full != read, "a job request never gets the full-scope token");
    let asked = e.gh.calls("POST", "/app/installations/77/access_tokens");
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[2].body, Value::Null);
    assert_eq!(e.app.scoped_token_for_repo("Acme/app", "read").await.unwrap().unwrap(), read, "and a full-scope mint did not displace it");
    assert_eq!(e.gh.mints.load(Ordering::SeqCst), 3);
    // the same rules as the full cache: inside the 5-minute margin every request mints a new one
    let short = Env::connected(None).await;
    short.gh.life.store(240, Ordering::SeqCst);
    let a = short.app.scoped_token_for_repo("Acme/app", "read").await.unwrap().unwrap();
    let b = short.app.scoped_token_for_repo("Acme/app", "read").await.unwrap().unwrap();
    assert_ne!(a, b);
    // bad requests never reach GitHub
    assert!(e.app.scoped_token_for_repo("Acme/app", "admin").await.is_err());
    assert!(e.app.scoped_token_for_repo("Acme", "read").await.is_err());
    assert!(e.app.scoped_token_for_repo("Acme/app/x", "read").await.is_err());
    assert_eq!(e.gh.mints.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_job_token_is_refused_in_words_when_no_app_covers_the_repo_and_never_falls_back_to_the_personal_token() {
    use radiance_flow_core::RepoTokens as _;
    let e = Env::connected(Some("pat-token")).await;
    // an uncovered repo: None from the App, and the engine's door says so by name (the personal token is not offered)
    assert!(e.app.scoped_token_for_repo("Other/repo", "read").await.unwrap().is_none());
    let err = e.github.scoped("Other/repo", "read").await.unwrap_err().message;
    assert!(err.contains("no GitHub App installation covers Other/repo"), "{err}");
    assert!(!err.contains("pat-token"));
    // a covered one is a scoped token, not the personal one
    let ok = e.github.scoped("Acme/app", "write").await.unwrap();
    assert_ne!(ok, "pat-token");
    assert!(ok.starts_with("ghs_"));
    // no App connected at all
    let bare = Env::bare(Some("pat-token")).await;
    let err = bare.github.scoped("Acme/app", "read").await.unwrap_err().message;
    assert!(err.contains("no GitHub App installation covers Acme/app"), "{err}");
    assert!(bare.gh.calls("POST", "/access_tokens").is_empty());
}

#[tokio::test]
async fn a_repo_is_looked_up_by_installation_then_remembered_and_an_uncovered_one_is_not_asked_twice() {
    let e = Env::bare(None).await;
    let state = e.app.new_state().await.unwrap();
    e.app.complete("good-code", &state).await.unwrap();
    // nothing in the database: GitHub says which installation covers Acme/app, and it is remembered
    assert!(e.app.token_for_repo("Acme/app").await.unwrap().is_some());
    assert_eq!(e.engine.gh_installation_of("Acme/app").await.unwrap(), Some(77));
    assert_eq!(e.gh.calls("GET", "/installation").len(), 1);
    e.app.token_for_repo("Acme/app").await.unwrap();
    assert_eq!(e.gh.calls("GET", "/repos/Acme/app/installation").len(), 1, "known now");
    // a repo the App does not cover: None, and GitHub is asked once
    assert!(e.app.token_for_repo("Other/repo").await.unwrap().is_none());
    assert!(e.app.token_for_repo("Other/repo").await.unwrap().is_none());
    assert_eq!(e.gh.calls("GET", "/repos/Other/repo/installation").len(), 1);
}

#[tokio::test]
async fn the_app_token_is_used_where_the_app_covers_the_repo_and_the_personal_token_elsewhere() {
    let e = Env::connected(Some("pat-token")).await;
    let files = e.github.flow_files("Acme/app", HEAD).await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(e.gh.calls("GET", "/repos/Acme/app/contents/.flow")[0].auth, "ghs_1");
    // not covered: the personal token, and no mint for it
    e.github.flow_files("Other/repo", HEAD).await.unwrap();
    assert_eq!(e.gh.calls("GET", "/repos/Other/repo/contents/.flow")[0].auth, "pat-token");
    // statuses follow the same rule
    let st = |repo: &str| radiance_flow_core::CommitStatus { repo: repo.into(), sha: HEAD.into(), state: radiance_flow_core::StatusState::Success, context: "flow/ci".into(), description: "ok".into(), target_url: String::new() };
    e.github.post_status(&st("Acme/app")).await.unwrap();
    e.github.post_status(&st("Other/repo")).await.unwrap();
    assert_eq!(e.gh.calls("POST", "/repos/Acme/app/statuses/")[0].auth, "ghs_1");
    assert_eq!(e.gh.calls("POST", "/repos/Other/repo/statuses/")[0].auth, "pat-token");
    // an online edit: the App first; refused (it only reads contents), the personal token commits
    e.gh.put_status.store(403, Ordering::SeqCst);
    let sha = e.github.commit_file("Acme/app", ".flow/ci.yml", "main", b"name: ci\nsteps: {}\n", "edit").await;
    assert!(sha.is_err(), "the personal token hits the same mock refusal");
    let puts = e.gh.calls("PUT", "/contents/.flow/ci.yml");
    assert_eq!(puts.iter().map(|c| c.auth.as_str()).collect::<Vec<_>>(), ["ghs_1", "pat-token"]);
    // with no personal token configured at all and no App cover, the call says so
    let none = Env::connected(None).await;
    let err = none.github.flow_files("Other/repo", HEAD).await.unwrap_err().to_string();
    assert!(err.contains("no GitHub App installation or token covers Other/repo"), "{err}");
}

#[tokio::test]
async fn only_the_apps_token_goes_into_steps_and_the_personal_one_is_kept_when_there_is_one() {
    use radiance_flow_core::RepoTokens as _;
    let e = Env::connected(Some("pat-token")).await;
    assert_eq!(e.github.token("Acme/app").await.as_deref(), Some("ghs_1"));
    assert_eq!(e.github.token("Other/repo").await, None, "the personal token never goes through this door");
}

// ---- the webhook ----

#[tokio::test]
async fn the_app_webhook_checks_the_signature_and_spends_each_delivery_once() {
    let e = Env::connected(None).await;
    let body = json!({"zen": "x"});
    let (st, _) = e.send_with("issues", &body, Some("d-1"), Some("wrong-secret")).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, v) = e.send_with("ping", &body, None, None).await;
    assert_eq!((st, v["pong"].clone()), (StatusCode::OK, json!(true)));
    let (st, _) = e.send_with("issues", &body, None, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "a delivery needs its id");
    let (st, v) = e.send_with("issues", &body, Some("d-1"), None).await;
    assert_eq!((st, v["ignored"].is_string()), (StatusCode::OK, true));
    let (st, v) = e.send_with("issues", &body, Some("d-1"), None).await;
    assert_eq!((st, v["error"].clone()), (StatusCode::CONFLICT, json!("replay")));
    // a refused signature does not spend the delivery id
    let (st, _) = e.send_with("issues", &body, Some("d-2"), Some("wrong")).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = e.send_with("issues", &body, Some("d-2"), None).await;
    assert_eq!(st, StatusCode::OK);
    // no App connected: nothing answers
    let bare = Env::bare(None).await;
    let (st, _) = bare.send_with("ping", &body, None, Some("x")).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn installation_events_keep_the_installed_repo_list() {
    let e = Env::bare(None).await;
    let state = e.app.new_state().await.unwrap();
    e.app.complete("good-code", &state).await.unwrap();
    let inst = |action: &str, extra: Value| {
        let mut v = json!({"action": action, "installation": {"id": 5, "account": {"login": "Acme", "type": "Organization"}, "repository_selection": "selected"}});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    };
    let names = |e: &Env| {
        let e2 = Arc::clone(&e.engine);
        async move { e2.gh_list_repos("", None).await.unwrap().0.into_iter().map(|r| r.full_name).collect::<Vec<_>>() }
    };
    let (st, _) = e.send("installation", &inst("created", json!({"repositories": [{"full_name": "Acme/app"}, {"full_name": "Acme/web"}]}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(names(&e).await, ["Acme/app", "Acme/web"]);
    assert_eq!(e.engine.gh_installations().await.unwrap()[0].account, "Acme");
    let (st, _) = e.send("installation_repositories", &inst("added", json!({"repositories_added": [{"full_name": "Acme/api"}], "repositories_removed": []}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(names(&e).await, ["Acme/api", "Acme/app", "Acme/web"]);
    let (st, _) = e.send("installation_repositories", &inst("removed", json!({"repositories_added": [], "repositories_removed": [{"full_name": "Acme/web"}]}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(names(&e).await, ["Acme/api", "Acme/app"]);
    // a suspended installation does not cover its repos; unsuspended it does again
    e.send("installation", &inst("suspend", json!({}))).await;
    assert_eq!(e.engine.gh_installation_of("Acme/app").await.unwrap(), None);
    e.send("installation", &inst("unsuspend", json!({}))).await;
    assert_eq!(e.engine.gh_installation_of("Acme/app").await.unwrap(), Some(5));
    // uninstalled: everything goes
    e.send("installation", &inst("deleted", json!({}))).await;
    assert!(names(&e).await.is_empty() && e.engine.gh_installations().await.unwrap().is_empty());
    // an event with no installation is refused, not guessed at
    let (st, _) = e.send("installation", &json!({"action": "created"})).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refresh_rereads_installations_and_repos_from_github() {
    let e = Env::connected(None).await;
    let api = Api {
        engine: Arc::clone(&e.engine),
        hub: radiance_flow_events::LiveHub::new(radiance_flow_events::LiveConfig::default()),
        live_topic: "pos.live".into(),
        runner_url: String::new(),
        github: Some(e.github.clone()),
        started: std::time::Instant::now(),
        secret_reads: Default::default(),
    };
    let owner = Principal { app: "web".into(), name: "o".into(), scopes: vec!["admin".into()], runner: None, actor: "o".into(), ip: "local".into() };
    let r = api.github_refresh(&owner, pb::Empty {}).await.unwrap();
    assert_eq!((r.installations, r.repos), (1, 2));
    let list = api.github_list_repos(&owner, pb::ListReposRequest::default()).await.unwrap();
    assert_eq!(list.repos.iter().map(|r| (r.full_name.as_str(), r.default_branch.as_str(), r.flow_files)).collect::<Vec<_>>(), [("Acme/app", "main", 1), ("Acme/web", "trunk", 1)]);
    assert_eq!(list.repos[0].account, "Acme");
    // the search narrows it
    let q = api.github_list_repos(&owner, pb::ListReposRequest { search: "web".into(), page: None }).await.unwrap();
    assert_eq!(q.repos.len(), 1);
    // the detail: open pull requests from GitHub, the saved pipelines, no runs yet
    let d = api.github_get_repo(&owner, pb::RepoRef { full_name: "Acme/app".into() }).await.unwrap();
    assert_eq!((d.pulls.len(), d.pulls[0].number, d.pulls[0].check_state.as_str(), d.flow_paths.clone()), (1, 7, "none", vec![".flow/ci.yml".to_owned()]));
    assert!(api.github_get_repo(&owner, pb::RepoRef { full_name: "No/such".into() }).await.is_err());
}

// ---- pipelines and check runs through the app webhook ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_request_through_the_app_webhook_gets_a_check_run_from_queued_to_completed() {
    let e = Env::connected(Some("pat-token")).await;
    let (st, v) = e.send("pull_request", &pr_event("opened")).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v}");
    let run_id = v["ref"].as_str().unwrap().to_owned();
    // the pipeline was read with the installation token
    assert_eq!(e.gh.calls("GET", "/repos/Acme/app/contents/.flow")[0].auth, "ghs_1");
    // queued, then in_progress (the step is running)
    until("the in_progress update", || !e.gh.calls("PATCH", "/check-runs/").is_empty()).await;
    let created = e.gh.calls("POST", "/repos/Acme/app/check-runs");
    assert_eq!(created.len(), 1);
    let b = &created[0].body;
    assert_eq!((b["status"].as_str(), b["name"].as_str(), b["head_sha"].as_str(), b["external_id"].as_str()), (Some("queued"), Some("flow/ci"), Some(HEAD), Some(run_id.as_str())));
    assert_eq!(b["details_url"], format!("https://flow.radianceph.com/runs/{run_id}"));
    assert_eq!(created[0].auth, "ghs_1");
    let progress = e.gh.calls("PATCH", "/check-runs/900");
    assert_eq!(progress[0].body["status"], "in_progress");
    assert!(progress[0].body["output"]["summary"].as_str().unwrap().contains("| t |"));
    // a runner finishes the step: completed, success, the steps in the summary
    finish_next_job(&e.engine, true).await;
    until("the completed update", || e.gh.calls("PATCH", "/check-runs/900").iter().any(|c| c.body["status"] == "completed")).await;
    let done = e.gh.calls("PATCH", "/check-runs/900").into_iter().find(|c| c.body["status"] == "completed").unwrap();
    assert_eq!(done.body["conclusion"], "success");
    assert!(done.body["output"]["title"].as_str().unwrap().starts_with("Passed in "));
    assert!(done.body["output"]["summary"].as_str().unwrap().contains("| t | passed |"));
    // the App covers the repo: no commit status
    assert!(e.gh.calls("POST", "/statuses/").is_empty());
    assert_eq!(e.engine.gh_check_state(&run_id).await.unwrap(), Some((900, "completed".to_owned())));
    // reporting again changes nothing (each rung is posted once)
    let before = e.gh.calls.lock().len();
    assert!(e.engine.report_status(radiance_flow_core::Id::parse(&run_id).unwrap()).await);
    assert_eq!(e.gh.calls.lock().len(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_or_cancelled_run_completes_its_check_run_with_that_conclusion() {
    let e = Env::connected(None).await;
    let (_, v) = e.send("pull_request", &pr_event("opened")).await;
    assert!(!v["ref"].as_str().unwrap().is_empty(), "{v}");
    finish_next_job(&e.engine, false).await;
    until("the completed update", || e.gh.calls("PATCH", "/check-runs/").iter().any(|c| c.body["status"] == "completed")).await;
    let done = e.gh.calls("PATCH", "/check-runs/").into_iter().find(|c| c.body["status"] == "completed").unwrap();
    assert_eq!(done.body["conclusion"], "failure");
    assert!(done.body["output"]["title"].as_str().unwrap().starts_with("Failed at step t"));
    // a new commit's run is cancelled by hand
    let mut next = pr_event("synchronize");
    next["pull_request"]["head"]["sha"] = json!("fedcba9876543210fedcba9876543210fedcba98");
    let (_, v) = e.send("pull_request", &next).await;
    let id = v["ref"].as_str().unwrap().to_owned();
    e.engine.cancel_run(&id, "owner").await.unwrap();
    until("the cancelled check", || e.gh.calls("PATCH", "/check-runs/").iter().any(|c| c.body["conclusion"] == "cancelled")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_run_of_a_repo_pipeline_also_gets_a_check_run() {
    let e = Env::connected(None).await;
    let (st, v) = e.send("push", &push_event()).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v}");
    assert_eq!(e.runs().await.len(), 1);
    until("the check run", || !e.gh.calls("POST", "/repos/Acme/app/check-runs").is_empty()).await;
    assert_eq!(e.gh.calls("POST", "/repos/Acme/app/check-runs")[0].body["head_sha"], HEAD);
    finish_next_job(&e.engine, true).await;
    until("completed", || e.gh.calls("PATCH", "/check-runs/").iter().any(|c| c.body["conclusion"] == "success")).await;
    // the push read the default branch: the repo has one pipeline file now
    assert_eq!(e.engine.gh_get_repo("Acme/app").await.unwrap().unwrap().flow_files, 1);
    assert!(e.engine.gh_get_repo("Acme/app").await.unwrap().unwrap().last_event_at > 0);
    // the push's delivery cannot be replayed into a second run
    let (st, _) = e.send_with("push", &push_event(), Some("same"), None).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let (st, _) = e.send_with("push", &push_event(), Some("same"), None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(e.runs().await.len(), 1, "the same commit is the same run");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_app_for_a_repo_pull_requests_keep_commit_statuses_and_the_old_hook_works() {
    // the old per-repo hook, for a repo the App does not cover: the personal token and commit statuses
    let e = Env::connected(Some("pat-token")).await;
    let hook = e
        .engine
        .put_hook(
            pb::Hook {
                name: "other".into(),
                target: Some(pb::hook::Target::Repo("Other/repo".into())),
                auth: pb::HookAuth::Github as i32,
                enabled: true,
                rate_per_min: 600,
                ..Default::default()
            },
            "owner",
        )
        .await
        .unwrap();
    let mut ev = pr_event("opened");
    ev["pull_request"]["base"]["repo"]["full_name"] = json!("Other/repo");
    ev["pull_request"]["head"]["repo"]["full_name"] = json!("Other/repo");
    ev["repository"]["full_name"] = json!("Other/repo");
    let raw = serde_json::to_vec(&ev).unwrap();
    let mut h = HeaderMap::new();
    h.insert("x-hub-signature-256", HeaderValue::from_str(&sig(&hook.secret, &raw)).unwrap());
    h.insert("x-github-event", HeaderValue::from_static("pull_request"));
    h.insert("x-github-delivery", HeaderValue::from_static("old-1"));
    let res = e.hooks.handle(&hook.id, &h, &Bytes::from(raw)).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    until("the pending commit status", || !e.gh.calls("POST", "/repos/Other/repo/statuses/").is_empty()).await;
    let s = &e.gh.calls("POST", "/repos/Other/repo/statuses/")[0];
    assert_eq!((s.auth.as_str(), s.body["state"].as_str()), ("pat-token", Some("pending")));
    assert!(e.gh.calls("POST", "/check-runs").is_empty(), "no check run without the App");
    assert!(e.gh.calls("GET", "/repos/Other/repo/contents/.flow")[0].auth == "pat-token");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steps_get_the_installation_token_as_github_app_and_as_github_only_without_a_personal_token() {
    let e = Env::connected(None).await;
    // `uses: checkout` renders ${{ secrets.github }}: with no personal token that is the installation token
    let yaml = "name: ci\non: { push: { branches: [main] } }\nsteps:\n  co:\n    uses: checkout\n    with: { repo: Acme/app, sha: 0123456789abcdef0123456789abcdef01234567 }\n    env: { GITHUB_TOKEN: \"${{ secrets.github }}\", ALSO: \"${{ secrets.github_app }}\" }\n";
    *e.gh.yaml.lock() = yaml.into();
    let (st, v) = e.send("push", &push_event()).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v}");
    let run = e.runs().await.remove(0);
    let job = e.engine.get_job(&run.steps[0].job_id).await.unwrap().job.unwrap();
    let payload = String::from_utf8_lossy(&job.spec.unwrap().payload).into_owned();
    // the stored spec never holds the token (#24): it holds placeholders that the lease fills in, so the runner gets it
    assert!(!payload.contains("ghs_1"), "a token is never stored: {payload}");
    assert!(payload.contains("flow-secret:github\u{27e7}") && payload.contains("flow-secret:github_app\u{27e7}"), "both secrets.github and secrets.github_app: {payload}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_github_call_carries_the_required_headers_and_the_rate_limit_shows_in_the_app_panel() {
    let e = Env::connected(Some("pat-token")).await;
    // a push, a refresh and an online edit: App-level, installation-level and repo calls
    let (st, _) = e.send("push", &push_event()).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    e.app.sync().await.unwrap();
    e.github.commit_file("Acme/app", ".flow/ci.yml", "main", b"name: ci\n", "edit").await.unwrap();
    let calls = e.gh.calls.lock().clone();
    assert!(calls.len() > 5);
    for c in &calls {
        assert!(c.headers[0].contains("application/vnd.github"), "{c:?}");
        assert_eq!(c.headers[1], "2026-03-10", "{c:?}");
        assert_eq!(c.headers[2], "radiance-flow", "{c:?}");
    }
    // the Repositories page's app panel: one entry per credential, from the last answer, no token anywhere
    let api = Api {
        engine: Arc::clone(&e.engine),
        hub: radiance_flow_events::LiveHub::new(radiance_flow_events::LiveConfig::default()),
        live_topic: "pos.live".into(),
        runner_url: String::new(),
        github: Some(e.github.clone()),
        started: std::time::Instant::now(),
        secret_reads: Default::default(),
    };
    let owner = Principal { app: "web".into(), name: "o".into(), scopes: vec!["admin".into()], runner: None, actor: "o".into(), ip: "local".into() };
    let app = api.github_get_app(&owner, pb::Empty {}).await.unwrap();
    let names: Vec<&str> = app.rate_limits.iter().map(|r| r.credential.as_str()).collect();
    assert!(names.contains(&"app:77") && names.contains(&"app-jwt"), "{names:?}");
    for r in &app.rate_limits {
        assert_eq!((r.limit, r.remaining, r.reset_at, r.resource.as_str()), (5000, 4321, 1_900_000_000, "core"));
        assert_eq!(r.blocked_until, 0);
    }
    let seen = format!("{app:?}");
    assert!(!seen.contains("ghs_") && !seen.contains("pat-token"), "{seen}");
}

#[tokio::test]
async fn a_mint_failure_is_retried_only_when_waiting_can_help() {
    use radiance_flow_core::RepoTokens as _;
    let e = Env::connected(None).await;
    let cases: [(u16, Option<(&'static str, &'static str)>, &'static str, bool); 10] = [
        (500, None, "boom", true),
        (502, None, "bad gateway", true),
        (503, None, "unavailable", true),
        (429, None, "slow down", true),
        (403, Some(("retry-after", "1")), "You have exceeded a secondary rate limit", true),
        (403, None, "API rate limit exceeded for installation", true),
        (401, None, "Bad credentials", false),
        (403, None, "Resource not accessible by integration", false),
        (404, None, "Not Found", false),
        (422, None, "repositories: not installed", false),
    ];
    for (status, header, message, retry) in cases {
        *e.gh.mint_fail.lock() = Some((status, header, message));
        let err = e.github.scoped("Acme/app", "read").await.unwrap_err();
        assert_eq!(err.retry, retry, "{status} {message}: {err:?}");
        assert!(err.message.contains("Acme/app"), "names the repo: {}", err.message);
    }
    // a network error is transient: the App's API address is a closed port
    let app = Arc::new(GhApp::new(Arc::clone(&e.engine), e.app_dir(), "Acme", "https://flow.example.org").unwrap().with_urls("http://127.0.0.1:1", "http://127.0.0.1:1"));
    let github = GitHub::build(None, Some(app)).unwrap().with_api("http://127.0.0.1:1").with_retry_delays(&[1, 1, 1]);
    let err = github.scoped("Acme/app", "read").await.unwrap_err();
    assert!(err.retry && err.message.contains("Acme/app"), "{err:?}");
    // permanent without a call: no App connected, or a repo it does not cover
    *e.gh.mint_fail.lock() = None;
    let none = Env::bare(None).await;
    let err = none.github.scoped("Acme/app", "read").await.unwrap_err();
    assert!(!err.retry && err.message.contains("no GitHub App installation covers Acme/app"));
    let err = e.github.scoped("Other/repo", "read").await.unwrap_err();
    assert!(!err.retry && err.message.contains("Other/repo"));
}

#[tokio::test]
async fn the_token_steps_get_is_cut_down_to_the_repo_with_contents_and_pull_requests_read() {
    use radiance_flow_core::RepoTokens as _;
    let e = Env::connected(Some("pat-token")).await;
    let t = e.github.token("Acme/app").await.unwrap();
    assert!(t.starts_with("ghs_"));
    let asked = e.gh.calls("POST", "/app/installations/77/access_tokens");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].body, json!({"repositories": ["app"], "permissions": {"contents": "read", "pull_requests": "read", "metadata": "read"}}));
    // cached apart from a job's read token, which has no pull_requests
    let job = e.app.scoped_token_for_repo("Acme/app", "read").await.unwrap().unwrap();
    assert_ne!(job, t);
    let asked = e.gh.calls("POST", "/app/installations/77/access_tokens");
    assert_eq!(asked[1].body, json!({"repositories": ["app"], "permissions": {"contents": "read", "metadata": "read"}}));
    assert_eq!(e.github.token("Acme/app").await.unwrap(), t, "cached");
    assert_eq!(e.gh.mints.load(Ordering::SeqCst), 2);
}
