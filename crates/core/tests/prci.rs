//! Pre-merge CI in the engine: a pull request run carries the head commit's YAML, never saves it, is untrusted, and
//! reports its commit status through a poster that may fail without hurting the run.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::*;
use parking_lot::Mutex;
use radiance_flow_core::pb::{self, RunState};
use radiance_flow_core::{CommitStatus, Config, Engine, ManualClock, PostFuture, PullRequest, StatusPoster, StatusState, SyncOutcome};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const HEAD2: &str = "fedcba9876543210fedcba9876543210fedcba98";

const PR_PIPE: &str = r#"
name: pr-gate
on: { pull_request: { branches: [main] } }
steps:
  test:
    run: cargo test
    retries: 0
    env: { REF: "${{ source.ref }}", SHA: "${{ source.sha }}", REPO: "${{ source.repo }}" }
"#;

fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(T0))
}

fn pr(sha: &str) -> PullRequest {
    PullRequest { repo: "Acme/app".into(), number: 7, base_branch: "main".into(), head_sha: sha.into() }
}

fn files(yaml: &str) -> Vec<(String, String)> {
    vec![(".flow/pr.yml".to_string(), yaml.to_string())]
}

async fn sync(e: &Arc<Engine>, p: &PullRequest, yaml: &str, changed: Option<Vec<String>>) -> SyncOutcome {
    let mut out = e.sync_pull_request(p, files(yaml), changed, serde_json::json!({"action": "opened"})).await.unwrap();
    assert_eq!(out.len(), 1);
    out.remove(0).1
}

fn started(o: SyncOutcome) -> String {
    let SyncOutcome::Started(id) = o else { panic!("{o:?}") };
    id
}

/// Records the statuses; fails while `down` is set.
#[derive(Default)]
struct Mock {
    seen: Mutex<Vec<CommitStatus>>,
    tries: AtomicUsize,
    down: AtomicBool,
}

impl StatusPoster for Mock {
    fn post<'a>(&'a self, s: &'a CommitStatus) -> PostFuture<'a> {
        Box::pin(async move {
            self.tries.fetch_add(1, Ordering::SeqCst);
            if self.down.load(Ordering::SeqCst) {
                return Err("GitHub is down".to_string());
            }
            self.seen.lock().push(s.clone());
            Ok(())
        })
    }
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

async fn run_state(e: &Arc<Engine>, id: &str) -> RunState {
    RunState::try_from(e.get_run(id).await.unwrap().state).unwrap()
}

#[tokio::test]
async fn a_pull_request_run_uses_the_head_yaml_and_leaves_the_saved_pipeline_alone() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;

    // no saved pipeline: the run is made and nothing is saved
    let id = started(sync(&e, &pr(HEAD), PR_PIPE, None).await);
    assert!(e.list_pipelines(pb::ListPipelinesRequest::default()).await.unwrap().pipelines.is_empty());
    let run = e.get_run(&id).await.unwrap();
    assert_eq!((run.pipeline.as_str(), run.number, run.trigger.as_str(), run.sha.as_str()), ("pr-gate", 1, "pull_request", HEAD));
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a.len(), 1);
    let spec = a[0].job.as_ref().unwrap().spec.as_ref().unwrap();
    assert_eq!(spec.name, "flow.run");
    let payload: serde_json::Value = serde_json::from_slice(&spec.payload).unwrap();
    assert_eq!(payload["env"]["REF"], "refs/pull/7/head");
    assert_eq!(payload["env"]["SHA"], HEAD);
    assert_eq!(payload["env"]["REPO"], "Acme/app");
    // the same commit again is the same run
    assert_eq!(started(sync(&e, &pr(HEAD), PR_PIPE, None).await), id);
    // a new commit is a new run, numbered after the first
    let second = e.get_run(&started(sync(&e, &pr(HEAD2), PR_PIPE, None).await)).await.unwrap();
    assert_eq!(second.number, 2);

    // a saved pipeline of the same repo: its definition is not overwritten, the run still uses the head YAML
    let saved = "name: pr-gate\nsteps:\n  old:\n    job: demo.old\n";
    let req = pb::PutPipelineRequest {
        yaml: saved.into(),
        source: pb::PipelineSource::Repo as i32,
        repo: "Acme/app".into(),
        path: ".flow/pr.yml".into(),
        sha: "a".repeat(40),
        r#ref: "refs/heads/main".into(),
        ..Default::default()
    };
    e.put_pipeline(req, "github").await.unwrap();
    let third = e.get_run(&started(sync(&e, &pr(&"c".repeat(40)), PR_PIPE, None).await)).await.unwrap();
    assert_eq!(third.steps.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), ["test"]);
    let p = e.get_pipeline("pr-gate").await.unwrap();
    assert_eq!(p.yaml, saved);
    assert_eq!(p.sha, "a".repeat(40));
    assert_eq!(p.r#ref, "refs/heads/main");
    // a manual run of the saved pipeline still uses the saved steps
    let manual = e.run_pipeline(pb::RunPipelineRequest { pipeline: "pr-gate".into(), ..Default::default() }, "owner", "manual").await.unwrap();
    assert_eq!(manual.steps.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), ["old"]);
    assert_eq!(manual.trigger, "manual");
}

#[tokio::test]
async fn a_pull_request_run_sees_its_base_commit_and_branch_and_a_manual_run_sees_none() {
    let y = "name: base-ci\non: { pull_request: { branches: [main] } }\nsteps:\n  t:\n    run: echo\n    retries: 0\n    env: { BASE: \"${{ source.base_sha }}\", BREF: \"${{ source.base_ref }}\", REPO: \"${{ source.repo }}\" }\n";
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    let body = serde_json::json!({"action": "opened", "pull_request": {"base": {"sha": HEAD2, "ref": "main"}}});
    let mut out = e.sync_pull_request(&pr(HEAD), files(y), None, body).await.unwrap();
    started(out.remove(0).1);
    e.pump_now().await;
    let a = line.assignments();
    let payload: serde_json::Value = serde_json::from_slice(&a[0].job.as_ref().unwrap().spec.as_ref().unwrap().payload).unwrap();
    assert_eq!(payload["env"]["BASE"], HEAD2);
    assert_eq!(payload["env"]["BREF"], "main");
    // the worker is told whose cache folder this is
    assert_eq!(payload["repo"], "Acme/app");
    // a pull request's untrusted code gets the repo cache read-only (set by the server, not by the YAML)
    assert_eq!(payload["cache_readonly"], true);

    // a malformed base in the event is dropped, not rendered
    let bad = serde_json::json!({"pull_request": {"base": {"sha": "$(id)", "ref": "a b"}}});
    let mut out = e.sync_pull_request(&pr(&"d".repeat(40)), files(y), None, bad).await.unwrap();
    started(out.remove(0).1);
    e.pump_now().await;
    let a = line.assignments();
    let payload: serde_json::Value = serde_json::from_slice(&a[0].job.as_ref().unwrap().spec.as_ref().unwrap().payload).unwrap();
    assert_eq!((payload["env"]["BASE"].as_str(), payload["env"]["BREF"].as_str()), (Some(""), Some("")));

    // a push or manual run: empty even when its body carries a pull_request object
    let saved = pb::PutPipelineRequest { yaml: y.into(), source: pb::PipelineSource::Repo as i32, repo: "Acme/app".into(), path: ".flow/b.yml".into(), sha: HEAD.into(), r#ref: "refs/heads/main".into(), ..Default::default() };
    e.put_pipeline(saved, "github").await.unwrap();
    let body = serde_json::json!({"pull_request": {"base": {"sha": HEAD2, "ref": "main"}}});
    e.start_run("base-ci", Default::default(), "manual", body, "owner", None).await.unwrap();
    e.pump_now().await;
    let a = line.assignments();
    let payload: serde_json::Value = serde_json::from_slice(&a[0].job.as_ref().unwrap().spec.as_ref().unwrap().payload).unwrap();
    assert_eq!((payload["env"]["BASE"].as_str(), payload["env"]["BREF"].as_str()), (Some(""), Some("")));
}

#[tokio::test]
async fn a_pull_request_never_runs_under_another_repos_pipeline_name() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let other = pb::PutPipelineRequest {
        yaml: PR_PIPE.into(),
        source: pb::PipelineSource::Repo as i32,
        repo: "Acme/other".into(),
        path: ".flow/pr.yml".into(),
        ..Default::default()
    };
    e.put_pipeline(other, "github").await.unwrap();
    let o = sync(&e, &pr(HEAD), PR_PIPE, None).await;
    let SyncOutcome::Failed(why) = o else { panic!("{o:?}") };
    assert!(why.contains("not a pipeline of Acme/app"), "{why}");
    // nor under a pipeline saved in Flow itself
    let dir2 = tempfile::tempdir().unwrap();
    let e2 = open(dir2.path(), &c);
    e2.put_pipeline(pb::PutPipelineRequest { yaml: PR_PIPE.into(), ..Default::default() }, "owner").await.unwrap();
    assert!(matches!(sync(&e2, &pr(HEAD), PR_PIPE, None).await, SyncOutcome::Failed(_)));
}

#[tokio::test]
async fn base_branch_triggers_and_path_filters_decide_whether_a_pull_request_runs() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);

    let mut dev = pr(HEAD);
    dev.base_branch = "dev".into();
    assert_eq!(sync(&e, &dev, PR_PIPE, None).await, SyncOutcome::NotTriggered);
    let push_only = "name: push-only\non: { push: { branches: [main] } }\nsteps:\n  t: { run: echo hi }\n";
    assert_eq!(sync(&e, &pr(HEAD), push_only, None).await, SyncOutcome::NotTriggered);
    let broken = "name: BAD NAME\nsteps: {}\n";
    assert!(matches!(sync(&e, &pr(HEAD), broken, None).await, SyncOutcome::Failed(_)));

    let filtered = "name: app-ci\non: { pull_request: { branches: [main], paths: [\"app/**\"] } }\nsteps:\n  t: { run: echo hi }\n";
    let o = sync(&e, &pr(HEAD), filtered, Some(vec!["README.md".into()])).await;
    let SyncOutcome::Skipped(why) = o else { panic!("{o:?}") };
    assert!(why.contains("paths"), "{why}");
    started(sync(&e, &pr(HEAD), filtered, Some(vec!["README.md".into(), "app/x.rs".into()])).await);
    // the list is not complete (the API failed or the page limit was hit): run
    started(sync(&e, &pr(HEAD2), filtered, None).await);

    // a malformed head sha or number is refused outright
    let mut bad = pr("main");
    assert!(e.sync_pull_request(&bad, files(PR_PIPE), None, serde_json::json!({})).await.is_err());
    bad = pr(HEAD);
    bad.number = 0;
    assert!(e.sync_pull_request(&bad, files(PR_PIPE), None, serde_json::json!({})).await.is_err());
}

async fn failed_step_error(yaml: &str, secrets: &[(&str, &str)]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let cfg = Config { secrets: secrets.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect(), ..cfg(dir.path()) };
    let e = Engine::open_with_clock(cfg, Arc::clone(&c) as Arc<dyn radiance_flow_core::Clock>).unwrap();
    let id = started(sync(&e, &pr(HEAD), yaml, None).await);
    let run = e.get_run(&id).await.unwrap();
    assert_eq!(RunState::try_from(run.state).unwrap(), RunState::Failed, "{run:?}");
    run.steps.iter().find(|s| !s.error.is_empty()).map(|s| s.error.clone()).unwrap_or_default()
}

#[tokio::test]
async fn pull_request_runs_are_untrusted() {
    let on = "on: { pull_request: { branches: [main] } }\n";
    // a job step (the allow-listed machine jobs, site.deploy and the like) never runs on PR code
    let y = format!("name: j\n{on}steps:\n  d: {{ job: site.deploy, runs_on: [store-vps] }}\n");
    assert_eq!(failed_step_error(&y, &[]).await, "job steps don't run on pull requests");
    // an approval is never waited for
    let y = format!("name: a\n{on}steps:\n  d: {{ run: echo hi, approval: true }}\n");
    assert_eq!(failed_step_error(&y, &[]).await, "approvals don't run on pull requests");
    // a secret is not rendered into a run step
    let y = format!("name: s\n{on}steps:\n  d:\n    run: echo hi\n    env: {{ T: \"${{{{ secrets.github }}}}\" }}\n");
    assert!(failed_step_error(&y, &[("github", "ghp_x")]).await.contains("secrets.github is not allowed here"));
    // ... nor into the `with` of a compiled step
    let y = format!("name: w\n{on}steps:\n  d:\n    uses: http\n    with: {{ url: \"https://x/${{{{ secrets.github }}}}\" }}\n");
    assert!(failed_step_error(&y, &[("github", "ghp_x")]).await.contains("not allowed here"));
}

#[tokio::test]
async fn a_pull_request_secret_reaches_only_the_env_of_a_uses_step() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let cfg = Config { secrets: [("github".to_string(), "ghp_x".to_string())].into(), ..cfg(dir.path()) };
    let e = Engine::open_with_clock(cfg, Arc::clone(&c) as Arc<dyn radiance_flow_core::Clock>).unwrap();
    let mut line = runner(&e, "t", &["default"], 4).await;
    let y = "name: u\non: { pull_request: { branches: [main] } }\nsteps:\n  c:\n    uses: checkout\n    env: { GITHUB_TOKEN: \"${{ secrets.github }}\" }\n    with: { repo: \"${{ source.repo }}\", sha: \"${{ source.sha }}\" }\n";
    started(sync(&e, &pr(HEAD), y, None).await);
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a.len(), 1);
    let spec = a[0].job.as_ref().unwrap().spec.as_ref().unwrap();
    assert_eq!(spec.name, "flow.uses");
    let payload: serde_json::Value = serde_json::from_slice(&spec.payload).unwrap();
    assert_eq!(payload["env"]["GITHUB_TOKEN"], "ghp_x");
    assert_eq!(payload["with"]["sha"], HEAD);
}

#[tokio::test]
async fn statuses_go_out_pending_then_success_or_failure() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mock = Arc::new(Mock::default());
    e.set_status_poster(mock.clone());
    let mut line = runner(&e, "t", &["default"], 4).await;

    let id = started(sync(&e, &pr(HEAD), PR_PIPE, None).await);
    until("the pending status", || mock.seen.lock().len() == 1).await;
    {
        let seen = mock.seen.lock();
        assert_eq!(seen[0].state, StatusState::Pending);
        assert_eq!((seen[0].repo.as_str(), seen[0].sha.as_str(), seen[0].context.as_str()), ("Acme/app", HEAD, "flow/pr-gate"));
        assert_eq!(seen[0].target_url, format!("https://flow.radianceph.com/runs/{id}"));
        assert!(!seen[0].description.is_empty() && seen[0].description.chars().count() <= 140);
    }
    e.pump_now().await;
    let a = line.assignments();
    complete(&e, &a[0], true).await;
    e.follow_ups_now().await;
    assert_eq!(run_state(&e, &id).await, RunState::Succeeded);
    until("the success status", || mock.seen.lock().len() == 2).await;
    assert_eq!(mock.seen.lock()[1].state, StatusState::Success);

    // a failing run: failure, naming the step and its error, never longer than 140 characters
    let id2 = started(sync(&e, &pr(HEAD2), PR_PIPE, None).await);
    until("the second pending status", || mock.seen.lock().len() == 3).await;
    e.pump_now().await;
    let a = line.assignments();
    complete(&e, &a[0], false).await;
    e.follow_ups_now().await;
    assert_eq!(run_state(&e, &id2).await, RunState::Failed);
    until("the failure status", || mock.seen.lock().len() == 4).await;
    let seen = mock.seen.lock();
    assert_eq!(seen[3].state, StatusState::Failure);
    assert!(seen[3].description.starts_with("Failed at step test: boom"), "{}", seen[3].description);
    assert!(seen[3].description.chars().count() <= 140);
    assert_eq!(seen[3].sha, HEAD2);
    assert!(seen[3].target_url.ends_with(&id2));
}

#[tokio::test]
async fn only_pull_request_runs_post_statuses() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mock = Arc::new(Mock::default());
    e.set_status_poster(mock.clone());
    e.put_pipeline(pb::PutPipelineRequest { yaml: "name: plain\nsteps:\n  a: { job: demo.a }\n".into(), ..Default::default() }, "owner").await.unwrap();
    let run = e.run_pipeline(pb::RunPipelineRequest { pipeline: "plain".into(), ..Default::default() }, "owner", "manual").await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    e.sweep_statuses().await;
    assert!(e.report_status(radiance_flow_core::Id::parse(&run.id).unwrap()).await);
    assert_eq!(mock.tries.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_failed_post_never_fails_the_run_and_a_sweep_catches_up() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mock = Arc::new(Mock::default());
    mock.down.store(true, Ordering::SeqCst);
    e.set_status_poster(mock.clone());
    let mut line = runner(&e, "t", &["default"], 4).await;

    let id = started(sync(&e, &pr(HEAD), PR_PIPE, None).await);
    until("the pending attempt", || mock.tries.load(Ordering::SeqCst) == 1).await;
    e.pump_now().await;
    let a = line.assignments();
    complete(&e, &a[0], true).await;
    e.follow_ups_now().await;
    until("the final attempt", || mock.tries.load(Ordering::SeqCst) == 2).await;
    assert_eq!(run_state(&e, &id).await, RunState::Succeeded, "GitHub being down does not fail the run");
    assert!(mock.seen.lock().is_empty());

    // GitHub is back: the sweep posts the final status (the pending one is moot now), exactly once
    mock.down.store(false, Ordering::SeqCst);
    e.sweep_statuses().await;
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].state, StatusState::Success);
    }
    e.sweep_statuses().await;
    assert_eq!(mock.seen.lock().len(), 1);
}

#[tokio::test]
async fn a_restart_posts_the_statuses_that_were_missed() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    // Flow was down or had no poster while this run started and finished
    let id = started(sync(&e, &pr(HEAD), PR_PIPE, None).await);
    e.pump_now().await;
    let a = line.assignments();
    complete(&e, &a[0], false).await;
    e.follow_ups_now().await;
    assert_eq!(run_state(&e, &id).await, RunState::Failed);
    // the next start finds it
    let mock = Arc::new(Mock::default());
    e.set_status_poster(mock.clone());
    e.start();
    until("the startup sweep", || !mock.seen.lock().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let seen = mock.seen.lock();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].state, StatusState::Failure);
}

#[tokio::test]
async fn schema_v4_adds_status_posted_to_an_existing_database() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let id = started(sync(&e, &pr(HEAD), PR_PIPE, None).await);
    e.shutdown().await;
    drop(e);
    let db = dir.path().join("flow.sqlite");
    {
        // back to a v3 database: no status_posted
        let conn = rusqlite::Connection::open(&db).unwrap();
        let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 7);
        conn.execute_batch("ALTER TABLE pipeline_runs DROP COLUMN status_posted; ALTER TABLE alerts DROP COLUMN closed_by; DROP TABLE secrets; DROP TABLE variables; PRAGMA user_version = 3;").unwrap();
        assert!(conn.prepare("SELECT status_posted FROM pipeline_runs").is_err());
    }
    let e = open(dir.path(), &c);
    let run = e.get_run(&id).await.unwrap();
    assert_eq!(run.trigger, "pull_request", "the old run is intact");
    e.shutdown().await;
    drop(e);
    let conn = rusqlite::Connection::open(&db).unwrap();
    let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, 7);
    let posted: i64 = conn.query_row("SELECT status_posted FROM pipeline_runs", [], |r| r.get(0)).unwrap();
    assert_eq!(posted, 0, "old rows start at 0");
    // the run's YAML snapshot column (v1) is what a pull request run carries
    let yaml: String = conn.query_row("SELECT yaml FROM pipeline_runs", [], |r| r.get(0)).unwrap();
    assert!(yaml.contains("cargo test"));
}

#[tokio::test]
async fn schema_opens_from_v4_v5_and_a_v5_that_only_had_the_secrets_tables() {
    for (label, sql) in [
        ("v4", "ALTER TABLE alerts DROP COLUMN closed_by; DROP TABLE secrets; DROP TABLE variables; PRAGMA user_version = 4;"),
        ("v5 with closed_by only", "DROP TABLE secrets; DROP TABLE variables; PRAGMA user_version = 5;"),
        ("v5 with the secrets tables only", "ALTER TABLE alerts DROP COLUMN closed_by; PRAGMA user_version = 5;"),
        ("v6 again", "PRAGMA user_version = 6;"),
        ("v6 without the groups table", "DROP TABLE variable_groups; PRAGMA user_version = 6;"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let c = clock();
        let e = open(dir.path(), &c);
        e.shutdown().await;
        drop(e);
        let db = dir.path().join("flow.sqlite");
        rusqlite::Connection::open(&db).unwrap().execute_batch(sql).unwrap();
        let e = open(dir.path(), &c);
        e.shutdown().await;
        drop(e);
        let conn = rusqlite::Connection::open(&db).unwrap();
        let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 7, "{label}");
        conn.prepare("SELECT description FROM variable_groups").unwrap_or_else(|e| panic!("{label}: {e}"));
        conn.prepare("SELECT closed_by FROM alerts").unwrap_or_else(|e| panic!("{label}: {e}"));
        conn.prepare("SELECT ciphertext FROM secrets").unwrap_or_else(|e| panic!("{label}: {e}"));
        conn.prepare("SELECT value FROM variables").unwrap_or_else(|e| panic!("{label}: {e}"));
    }
}
