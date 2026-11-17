//! Pre-merge CI through the repo hook, against a mock GitHub: which pull request events run, the files API paging
//! and its fallback, and the commit statuses (with their retries).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;
use radiance_flow_core::{Config, Engine, pb};
use radiance_flow_server::github::GitHub;
use radiance_flow_server::hooks::{Hooks, pr_event};
use ring::hmac;
use serde_json::{Value, json};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const HEAD2: &str = "fedcba9876543210fedcba9876543210fedcba98";

const PR_PIPE: &str = "name: pr-gate\non: { pull_request: { branches: [main] } }\nsteps:\n  test:\n    run: cargo test\n    retries: 0\n";

/// How the mock answers `pulls/7/files`.
#[derive(Clone)]
enum Files {
    /// This many files in total, 100 a page.
    Total(usize),
    /// Every page is full.
    Endless,
    /// One renamed file.
    Rename,
    Status(u16),
}

struct Gh {
    yaml: Mutex<String>,
    files: Mutex<Files>,
    files_calls: AtomicUsize,
    statuses: Mutex<Vec<Value>>,
    /// Answers for the next posts, front first; then 201.
    post_answers: Mutex<Vec<u16>>,
    post_calls: AtomicUsize,
}

async fn mock(State(gh): State<Arc<Gh>>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let method = req.method().clone();
    let host = req.headers().get("host").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
    let body = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap();
    if method == axum::http::Method::POST && path.contains("/statuses/") {
        gh.post_calls.fetch_add(1, Ordering::SeqCst);
        let answer = {
            let mut a = gh.post_answers.lock();
            if a.is_empty() { 201 } else { a.remove(0) }
        };
        if answer == 201 {
            gh.statuses.lock().push(serde_json::from_slice(&body).unwrap());
        }
        return (StatusCode::from_u16(answer).unwrap(), "{}").into_response();
    }
    if path.ends_with("/contents/.flow") {
        let size = gh.yaml.lock().len();
        return axum::Json(json!([{"name": "pr.yml", "path": ".flow/pr.yml", "type": "file", "size": size}])).into_response();
    }
    if path.ends_with("/contents/.flow/pr.yml") {
        return gh.yaml.lock().clone().into_response();
    }
    if path.ends_with("/pulls/7/files") {
        gh.files_calls.fetch_add(1, Ordering::SeqCst);
        let page: usize = query.split('&').find_map(|p| p.strip_prefix("page=")).and_then(|v| v.parse().ok()).unwrap_or(1);
        assert!(query.contains("per_page=100"), "{query}");
        let files = gh.files.lock().clone();
        // like GitHub: the next page is the `Link` header's `rel="next"`, a full URL
        let more = match files {
            Files::Endless => true,
            Files::Total(n) => page * 100 < n,
            _ => false,
        };
        let items: Vec<Value> = match files {
            Files::Status(s) => return (StatusCode::from_u16(s).unwrap(), "{}").into_response(),
            Files::Rename => vec![json!({"filename": "new/b.rs", "previous_filename": "old/a.rs"})],
            Files::Endless => (0..100).map(|i| json!({"filename": format!("app/{page}-{i}.rs")})).collect(),
            Files::Total(n) => ((page - 1) * 100..(page * 100).min(n)).map(|i| json!({"filename": format!("app/{i}.rs")})).collect(),
        };
        let mut res = axum::Json(items).into_response();
        if more {
            let next = format!("<http://{host}{path}?per_page=100&page={}>; rel=\"next\"", page + 1);
            res.headers_mut().insert("link", next.parse().unwrap());
        }
        return res;
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn mock_github() -> (Arc<Gh>, GitHub) {
    let gh = Arc::new(Gh {
        yaml: Mutex::new(PR_PIPE.into()),
        files: Mutex::new(Files::Total(0)),
        files_calls: AtomicUsize::new(0),
        statuses: Mutex::new(Vec::new()),
        post_answers: Mutex::new(Vec::new()),
        post_calls: AtomicUsize::new(0),
    });
    let app = Router::new().fallback(mock).with_state(Arc::clone(&gh));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await });
    let client = GitHub::new("t0ken".into()).unwrap().with_api(&format!("http://{addr}")).with_retry_delays(&[1, 1, 1]);
    (gh, client)
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

// ---- the files API and the status post, on their own ----

#[tokio::test]
async fn pull_files_pages_through_the_list_and_gives_up_at_the_page_limit() {
    let (gh, client) = mock_github().await;
    *gh.files.lock() = Files::Total(250);
    let all = client.pull_files("Acme/app", 7).await.unwrap().unwrap();
    assert_eq!((all.len(), gh.files_calls.load(Ordering::SeqCst)), (250, 3));
    // the list is over when the Link header has no next page, even at an exact multiple of a page
    gh.files_calls.store(0, Ordering::SeqCst);
    *gh.files.lock() = Files::Total(100);
    assert_eq!(client.pull_files("Acme/app", 7).await.unwrap().unwrap().len(), 100);
    assert_eq!(gh.files_calls.load(Ordering::SeqCst), 1);
    // a rename lists the old path as changed too
    *gh.files.lock() = Files::Rename;
    assert_eq!(client.pull_files("Acme/app", 7).await.unwrap().unwrap(), ["old/a.rs", "new/b.rs"]);
    // 30 full pages: the list may be longer, so it is not complete
    gh.files_calls.store(0, Ordering::SeqCst);
    *gh.files.lock() = Files::Endless;
    assert_eq!(client.pull_files("Acme/app", 7).await.unwrap(), None);
    assert_eq!(gh.files_calls.load(Ordering::SeqCst), 30);
    // an API failure is an error
    *gh.files.lock() = Files::Status(500);
    assert!(client.pull_files("Acme/app", 7).await.is_err());
    assert!(client.pull_files("../x", 7).await.is_err());
}

fn status(state: radiance_flow_core::StatusState) -> radiance_flow_core::CommitStatus {
    radiance_flow_core::CommitStatus {
        repo: "Acme/app".into(),
        sha: HEAD.into(),
        state,
        context: "flow/pr-gate".into(),
        description: "d".repeat(300),
        target_url: "https://flow.radianceph.com/runs/01X".into(),
    }
}

#[tokio::test]
async fn a_status_post_retries_on_5xx_and_429_but_not_on_a_refusal() {
    let (gh, client) = mock_github().await;
    let s = status(radiance_flow_core::StatusState::Success);
    *gh.post_answers.lock() = vec![500, 429];
    client.post_status(&s).await.unwrap();
    assert_eq!(gh.post_calls.load(Ordering::SeqCst), 3);
    let body = gh.statuses.lock()[0].clone();
    assert_eq!(body["state"], "success");
    assert_eq!(body["context"], "flow/pr-gate");
    assert_eq!(body["target_url"], "https://flow.radianceph.com/runs/01X");
    assert_eq!(body["description"].as_str().unwrap().chars().count(), 140);
    // a 422 (unknown commit, no permission) is final
    gh.post_calls.store(0, Ordering::SeqCst);
    *gh.post_answers.lock() = vec![422];
    assert!(client.post_status(&s).await.is_err());
    assert_eq!(gh.post_calls.load(Ordering::SeqCst), 1);
    // a GitHub that stays down: the first try and three retries, then it gives up
    gh.post_calls.store(0, Ordering::SeqCst);
    *gh.post_answers.lock() = vec![503, 503, 503, 503, 503];
    assert!(client.post_status(&s).await.is_err());
    assert_eq!(gh.post_calls.load(Ordering::SeqCst), 4);
    assert!(client.post_status(&radiance_flow_core::CommitStatus { sha: "abc".into(), ..s }).await.is_err());
}

// ---- the event rules ----

fn event(action: &str) -> Value {
    json!({
        "action": action,
        "number": 7,
        "pull_request": {
            "number": 7,
            "draft": false,
            "base": {"ref": "main", "repo": {"full_name": "Acme/app"}},
            "head": {"sha": HEAD, "repo": {"full_name": "Acme/app"}},
        },
    })
}

#[test]
fn only_four_actions_of_a_same_repo_non_draft_pull_request_run() {
    for a in ["opened", "synchronize", "reopened", "ready_for_review"] {
        let p = pr_event(&event(a), "acme/APP").unwrap();
        assert_eq!((p.repo.as_str(), p.number, p.base_branch.as_str(), p.head_sha.as_str()), ("acme/APP", 7, "main", HEAD), "{a}");
    }
    for a in ["closed", "labeled", "edited", "converted_to_draft", "assigned", ""] {
        assert!(pr_event(&event(a), "Acme/app").is_err(), "{a}");
    }
    let mut draft = event("opened");
    draft["pull_request"]["draft"] = json!(true);
    assert!(pr_event(&draft, "Acme/app").unwrap_err().contains("draft"));
    let mut fork = event("opened");
    fork["pull_request"]["head"]["repo"]["full_name"] = json!("mallory/app");
    assert!(pr_event(&fork, "Acme/app").unwrap_err().contains("fork"));
    let mut gone = event("synchronize");
    gone["pull_request"]["head"]["repo"] = Value::Null;
    assert!(pr_event(&gone, "Acme/app").unwrap_err().contains("fork"), "a deleted fork has no head repo");
    let mut other = event("opened");
    other["pull_request"]["base"]["repo"]["full_name"] = json!("Acme/other");
    assert!(pr_event(&other, "Acme/app").is_err());
    let mut sha = event("opened");
    sha["pull_request"]["head"]["sha"] = json!("main");
    assert!(pr_event(&sha, "Acme/app").is_err());
}

// ---- the hook ----

fn sig(secret: &str, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    format!("sha256={}", hex::encode(hmac::sign(&key, body).as_ref()))
}

struct Env {
    engine: Arc<Engine>,
    hooks: Hooks,
    gh: Arc<Gh>,
    hook: pb::HookSecret,
    n: AtomicUsize,
    _dir: tempfile::TempDir,
}

impl Env {
    async fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(Config { db: dir.path().join("flow.sqlite"), ..Config::default() }).unwrap();
        let (gh, client) = mock_github().await;
        engine.set_status_poster(Arc::new(client.clone()));
        let hook = engine
            .put_hook(
                pb::Hook {
                    name: "app".into(),
                    target: Some(pb::hook::Target::Repo("Acme/app".into())),
                    auth: pb::HookAuth::Github as i32,
                    // the filter the store-vps hook has today: pushes to main only
                    filters: vec![pb::HookFilter { field: "ref".into(), equals: "refs/heads/main".into(), matches: String::new() }],
                    enabled: true,
                    rate_per_min: 600,
                    ..Default::default()
                },
                "owner",
            )
            .await
            .unwrap();
        let hooks = Hooks::new(Arc::clone(&engine), Some(client));
        Env { engine, hooks, gh, hook, n: AtomicUsize::new(0), _dir: dir }
    }

    async fn send(&self, event: &str, body: &Value) -> (StatusCode, Value) {
        let raw = serde_json::to_vec(body).unwrap();
        let mut h = HeaderMap::new();
        h.insert("x-hub-signature-256", HeaderValue::from_str(&sig(&self.hook.secret, &raw)).unwrap());
        h.insert("x-github-event", HeaderValue::from_str(event).unwrap());
        h.insert("x-github-delivery", HeaderValue::from_str(&format!("d{}", self.n.fetch_add(1, Ordering::SeqCst))).unwrap());
        let res = self.hooks.handle(&self.hook.id, &h, &Bytes::from(raw)).await;
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn runs(&self) -> Vec<pb::PipelineRun> {
        self.engine.list_runs(pb::ListRunsRequest::default()).await.unwrap().runs
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_repo_hook_ignores_forks_drafts_and_other_actions_with_200() {
    let e = Env::new().await;
    let mut fork = event("opened");
    fork["pull_request"]["head"]["repo"]["full_name"] = json!("mallory/app");
    let mut draft = event("synchronize");
    draft["pull_request"]["draft"] = json!(true);
    for (what, body) in [("fork", fork), ("draft", draft), ("closed", event("closed")), ("labeled", event("labeled"))] {
        let (st, v) = e.send("pull_request", &body).await;
        assert_eq!(st, StatusCode::OK, "{what}");
        assert!(v["ignored"].is_string(), "{what}: {v}");
    }
    let (st, v) = e.send("issues", &json!({"action": "opened"})).await;
    assert_eq!((st, v["ignored"].is_string()), (StatusCode::OK, true));
    assert!(e.runs().await.is_empty());
    assert_eq!(e.gh.post_calls.load(Ordering::SeqCst), 0);
    assert_eq!(e.gh.files_calls.load(Ordering::SeqCst), 0);
    // ready_for_review is what starts a PR that was a draft
    let (st, v) = e.send("pull_request", &event("ready_for_review")).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v}");
    assert_eq!(e.runs().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_request_runs_and_reports_on_the_commit() {
    let e = Env::new().await;
    // the hook's `ref equals refs/heads/main` filter still holds for pushes, and does not apply to pull requests
    let (st, v) = e.send("push", &json!({"ref": "refs/heads/dev", "after": HEAD})).await;
    assert_eq!((st, v["filtered"].clone()), (StatusCode::OK, json!(true)));
    let (st, v) = e.send("pull_request", &event("opened")).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v}");
    let run_id = v["ref"].as_str().unwrap().to_string();
    assert!(!run_id.is_empty());
    assert!(e.engine.list_pipelines(pb::ListPipelinesRequest::default()).await.unwrap().pipelines.is_empty(), "nothing saved");
    until("the pending status", || e.gh.statuses.lock().len() == 1).await;
    {
        let s = e.gh.statuses.lock();
        assert_eq!(s[0]["state"], "pending");
        assert_eq!(s[0]["context"], "flow/pr-gate");
        assert_eq!(s[0]["target_url"], format!("https://flow.radianceph.com/runs/{run_id}"));
    }
    // a runner takes the step and it passes
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let rid = e.engine.ensure_internal_runner("t", &["default"], 4).await.unwrap();
    e.engine.connect_runner(rid, &pb::Hello::default(), tx, "127.0.0.1").unwrap();
    e.engine.pump_now().await;
    let mut got = None;
    while let Ok(m) = rx.try_recv() {
        if let Some(pb::server_message::Msg::Assign(a)) = m.msg {
            got = Some(a);
        }
    }
    let a = got.expect("the step's job");
    e.engine
        .complete(&pb::CompleteRequest { job_id: a.job.as_ref().unwrap().id.clone(), lease: a.lease.clone(), ok: true, ..Default::default() })
        .await
        .unwrap();
    e.engine.follow_ups_now().await;
    until("the success status", || e.gh.statuses.lock().len() == 2).await;
    assert_eq!(e.gh.statuses.lock()[1]["state"], "success");
    // a new commit makes a second run
    let mut next = event("synchronize");
    next["pull_request"]["head"]["sha"] = json!(HEAD2);
    let (st, _) = e.send("pull_request", &next).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(e.runs().await.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn path_filters_use_the_files_api_and_run_when_it_cannot_answer() {
    let e = Env::new().await;
    let filtered = "name: app-ci\non: { pull_request: { branches: [main], paths: [\"src/**\"] } }\nsteps:\n  t: { run: echo hi }\n";
    *e.gh.yaml.lock() = filtered.into();
    // no changed file under src/: skipped, and no status either
    *e.gh.files.lock() = Files::Total(3);
    let (st, v) = e.send("pull_request", &event("opened")).await;
    assert_eq!((st, v["ref"].clone()), (StatusCode::ACCEPTED, json!("")));
    assert!(e.runs().await.is_empty());
    // a file under src/ (a rename into it counts)
    *e.gh.files.lock() = Files::Rename;
    *e.gh.yaml.lock() = filtered.replace("src/**", "new/**");
    let (_, v) = e.send("pull_request", &event("synchronize")).await;
    assert!(!v["ref"].as_str().unwrap().is_empty(), "{v}");
    assert_eq!(e.runs().await.len(), 1);
    // the files API fails: the pipeline runs
    *e.gh.files.lock() = Files::Status(500);
    let mut next = event("synchronize");
    next["pull_request"]["head"]["sha"] = json!(HEAD2);
    let (_, v) = e.send("pull_request", &next).await;
    assert!(!v["ref"].as_str().unwrap().is_empty(), "{v}");
    // too many files to list: the pipeline runs
    *e.gh.files.lock() = Files::Endless;
    *e.gh.yaml.lock() = filtered.into();
    let mut third = event("synchronize");
    third["pull_request"]["head"]["sha"] = json!("a".repeat(40));
    let (_, v) = e.send("pull_request", &third).await;
    assert!(!v["ref"].as_str().unwrap().is_empty(), "{v}");
    assert_eq!(e.runs().await.len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pipeline_that_cannot_start_shows_as_an_error_on_the_pull_request() {
    let e = Env::new().await;
    *e.gh.yaml.lock() = "name: BAD NAME\nsteps: {}\n".into();
    let (st, v) = e.send("pull_request", &event("opened")).await;
    assert_eq!((st, v["ref"].clone()), (StatusCode::ACCEPTED, json!("")));
    until("the error status", || e.gh.statuses.lock().len() == 1).await;
    let s = e.gh.statuses.lock();
    assert_eq!(s[0]["state"], "error");
    assert_eq!(s[0]["context"], "flow/pr");
    assert!(s[0]["description"].as_str().unwrap().starts_with("Not started:"));
    assert!(s[0].get("target_url").is_none());
}
