//! Per-job GitHub tokens (#28): a pipeline `job:` step with `github_token: read | write` is given a token made at lease
//! time, cut down to one repository and one permission. The request (never a token) is stored with the job; the token
//! rides in the `Assignment` only, to a machine runner, and is masked in everything the attempt writes.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use parking_lot::Mutex;
use radiance_flow_core::pb::{self, JobState};
use radiance_flow_core::{Engine, Installation, ManualClock, PullRequest, RepoIn, RepoTokens, ScopedError, ScopedFuture, SyncOutcome, TokenFuture};

/// Records what is asked of the "App" and answers with a recognisable token, or with `fail`.
#[derive(Default)]
struct App {
    asked: Mutex<Vec<(String, String)>>,
    made: AtomicUsize,
    /// What steps' `secrets.github_app` asked for: (repo, level).
    steps: Mutex<Vec<(String, String)>>,
    fail: Mutex<Option<ScopedError>>,
}

impl RepoTokens for App {
    fn token<'a>(&'a self, repo: &'a str) -> TokenFuture<'a> {
        // what steps get as `secrets.github_app`: a cut-down read token (the real one asks for contents: read), recorded apart
        Box::pin(async move {
            self.steps.lock().push((repo.to_owned(), "read".to_owned()));
            Some("ghs_steps_read_0123456789".to_owned())
        })
    }

    fn scoped<'a>(&'a self, repo: &'a str, level: &'a str) -> ScopedFuture<'a> {
        Box::pin(async move {
            self.asked.lock().push((repo.to_owned(), level.to_owned()));
            if let Some(why) = self.fail.lock().clone() {
                return Err(why);
            }
            let n = self.made.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(format!("ghs_jobtoken_{level}_{n}_0123456789"))
        })
    }
}

fn open_app(dir: &Path, app: &Arc<App>) -> Arc<Engine> {
    let e = Engine::open_with_clock(cfg(dir), Arc::new(ManualClock::new(T0)) as Arc<dyn radiance_flow_core::Clock>).unwrap();
    e.set_repo_tokens(app.clone());
    e
}

async fn repo(e: &Arc<Engine>) {
    e.gh_put_installation(Installation { id: 77, account: "Acme".into(), account_type: "Organization".into(), repo_selection: "selected".into(), suspended: false })
        .await
        .unwrap();
    e.gh_add_repos(77, vec![RepoIn { full_name: "Acme/app".into(), default_branch: "main".into() }]).await.unwrap();
}

/// A machine runner (as registered and approved by the owner) allowed to run `site.deploy`.
async fn machine(e: &Arc<Engine>, names: &[&str]) -> Line {
    let reg = e
        .create_registration(
            pb::CreateRegistrationRequest {
                kind: pb::RunnerKind::Machine as i32,
                name: "ribs02".into(),
                labels: vec!["ribs02".into()],
                queues: vec!["default".into()],
                capacity: 4,
                ..Default::default()
            },
            "http://x:1",
            "owner",
        )
        .await
        .unwrap();
    let r = e.register_runner(&pb::RegisterRequest { code: reg.code.clone(), host: "ribs02".into(), ..Default::default() }, "100.1.1.1").await.unwrap();
    let id = e.runner_for_token(&r.token).unwrap();
    let line = connect(e, id, names).await;
    e.runner_action(&id.to_string(), pb::RunnerActionKind::Approve, "owner").await.unwrap();
    line
}

fn pipe(level: &str) -> String {
    format!(
        "name: dep\non:\n  push: {{ branches: [main, dev] }}\n  pull_request: {{ branches: [main] }}\nsteps:\n  d:\n    job: site.deploy\n    runs_on: [ribs02]\n    retries: 0\n    github_token: {level}\n"
    )
}

async fn push(e: &Arc<Engine>, git_ref: &str, sha: &str, level: &str) -> String {
    let files = vec![(".flow/dep.yml".to_string(), pipe(level))];
    let mut out = e.sync_repo("Acme/app", git_ref, sha, files, serde_json::json!({})).await.unwrap();
    let SyncOutcome::Started(id) = out.remove(0).1 else { panic!("not started: {out:?}") };
    id
}

async fn step_error(e: &Arc<Engine>, run: &str) -> String {
    e.get_run(run).await.unwrap().steps[0].error.clone()
}

fn has(bytes: &[u8], needle: &str) -> bool {
    bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
}

fn db_files_have(dir: &Path, needle: &str) -> bool {
    std::fs::read_dir(dir).unwrap().filter_map(Result::ok).any(|f| match std::fs::read(f.path()) {
        Ok(bytes) => has(&bytes, needle),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => panic!("cannot read {}: {e}", f.path().display()),
    })
}

const SHA1: &str = "1111111111111111111111111111111111111111";
const SHA2: &str = "2222222222222222222222222222222222222222";

#[tokio::test]
async fn a_write_token_reaches_a_machine_runner_only_in_the_assignment_and_is_masked() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(App::default());
    let e = open_app(dir.path(), &app);
    repo(&e).await;
    let mut line = machine(&e, &["site.deploy"]).await;
    let run = push(&e, "refs/heads/main", SHA1, "write").await;
    e.pump_now().await;
    let a = line.assignments().remove(0);
    let token = a.github_token.clone();
    assert!(token.starts_with("ghs_jobtoken_write_1_"), "{token}");
    assert_eq!(a.github_token_level, "write");
    assert_eq!(*app.asked.lock(), [("Acme/app".to_owned(), "write".to_owned())], "one repository, one level");
    // the stored job carries the request and nothing else: no token in the spec the runner gets, nor in the database
    let job = a.job.as_ref().unwrap();
    let spec = job.spec.as_ref().unwrap();
    assert_eq!((spec.github_token.as_str(), spec.github_token_repo.as_str()), ("write", "Acme/app"));
    assert!(!format!("{spec:?}").contains(&token));
    e.checkpoint(&job.id, &a.lease, b"x".to_vec()).await.unwrap();
    assert!(!db_files_have(dir.path(), &token), "the token reached the database");
    let detail = format!("{:?}", e.get_job(&job.id).await.unwrap());
    assert!(!detail.contains(&token));
    // what the job logs and reports is masked
    e.log(&job.id, &a.lease, format!("cloning https://x:{token}@github.com/Acme/app\n").as_bytes()).unwrap();
    let req = pb::CompleteRequest {
        job_id: job.id.clone(),
        lease: a.lease.clone(),
        ok: false,
        no_retry: true,
        error: format!("push with {token} failed"),
        outputs: [("t".to_owned(), token.clone())].into(),
        output_tail: format!("tail {token} end").into_bytes(),
    };
    e.complete(&req).await.unwrap();
    e.follow_ups_now().await;
    let attempts = e.get_job(&job.id).await.unwrap().attempts;
    let shown = format!("{attempts:?}{:?}", e.get_run(&run).await.unwrap());
    assert!(!shown.contains(&token), "{shown}");
    assert!(shown.contains("push with *** failed"), "{shown}");
    let tail = String::from_utf8_lossy(&attempts[0].output_tail).into_owned();
    assert!(tail.contains("tail *** end"), "{tail}");
    assert!(tail.contains("GitHub token: write (app)"), "the Set up job section says which: {tail}");
    assert!(!db_files_have(dir.path(), &token), "the token reached the database");
}

#[tokio::test]
async fn write_is_refused_off_the_default_branch_and_read_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(App::default());
    let e = open_app(dir.path(), &app);
    repo(&e).await;
    let mut line = machine(&e, &["site.deploy"]).await;
    let run = push(&e, "refs/heads/dev", SHA1, "write").await;
    e.pump_now().await;
    assert!(line.assignments().is_empty(), "nothing runs");
    assert_eq!(step_error(&e, &run).await, "github_token: write only on main runs");
    assert!(app.asked.lock().is_empty(), "no token was asked for");
    // read works on any branch of the repository
    let run = push(&e, "refs/heads/dev", SHA2, "read").await;
    e.pump_now().await;
    let a = line.assignments().remove(0);
    assert_eq!(a.github_token_level, "read");
    assert!(a.github_token.starts_with("ghs_jobtoken_read_"));
    assert_eq!(*app.asked.lock(), [("Acme/app".to_owned(), "read".to_owned())]);
    complete(&e, &a, true).await;
    e.follow_ups_now().await;
    assert!(step_error(&e, &run).await.is_empty());
}

#[tokio::test]
async fn pull_request_runs_never_get_a_token() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(App::default());
    let e = open_app(dir.path(), &app);
    repo(&e).await;
    let mut line = machine(&e, &["site.deploy"]).await;
    for (n, level) in [(1u64, "read"), (2, "write")] {
        let pr = PullRequest { repo: "Acme/app".into(), number: n, base_branch: "main".into(), head_sha: format!("{n:040x}") };
        let files = vec![(".flow/dep.yml".to_string(), pipe(level))];
        let mut out = e.sync_pull_request(&pr, files, None, serde_json::json!({"action": "opened"})).await.unwrap();
        let SyncOutcome::Started(run) = out.remove(0).1 else { panic!("not started") };
        e.pump_now().await;
        assert_eq!(step_error(&e, &run).await, "github_token: not available on pull request runs");
    }
    assert!(line.assignments().is_empty());
    assert!(app.asked.lock().is_empty());
}

#[tokio::test]
async fn a_run_without_a_repository_cannot_ask_for_a_token() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(App::default());
    let e = open_app(dir.path(), &app);
    let mut line = machine(&e, &["site.deploy"]).await;
    e.put_pipeline(pb::PutPipelineRequest { yaml: pipe("read"), ..Default::default() }, "owner").await.unwrap();
    let run = e.run_pipeline(pb::RunPipelineRequest { pipeline: "dep".into(), ..Default::default() }, "owner", "manual").await.unwrap();
    e.pump_now().await;
    assert_eq!(step_error(&e, &run.id).await, "github_token needs a run from a repository");
    assert!(line.assignments().is_empty());
    assert!(app.asked.lock().is_empty());
}

#[tokio::test]
async fn no_covering_installation_fails_the_attempt_naming_the_repo_and_never_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(App::default());
    *app.fail.lock() = Some(ScopedError::permanent("no GitHub App installation covers Acme/app"));
    let e = open_app(dir.path(), &app);
    repo(&e).await;
    let mut line = machine(&e, &["site.deploy"]).await;
    let run = push(&e, "refs/heads/main", SHA1, "read").await;
    e.pump_now().await;
    e.follow_ups_now().await;
    assert!(line.assignments().is_empty(), "the job was never sent");
    let err = step_error(&e, &run).await;
    assert!(err.contains("no GitHub App installation covers Acme/app"), "{err}");
    let run_detail = e.get_run(&run).await.unwrap();
    let job = e.get_job(&run_detail.steps[0].job_id).await.unwrap();
    assert_eq!(job.job.unwrap().state, JobState::Failed as i32);
    assert_eq!(job.attempts.len(), 1);
    assert!(job.attempts[0].error.contains("Acme/app"));
    // no App wired at all: the same, from the engine itself
    let dir2 = tempfile::tempdir().unwrap();
    let c = Arc::new(ManualClock::new(T0));
    let e2 = open(dir2.path(), &c);
    repo(&e2).await;
    let mut line2 = machine(&e2, &["site.deploy"]).await;
    let run2 = push(&e2, "refs/heads/main", SHA2, "read").await;
    e2.pump_now().await;
    e2.follow_ups_now().await;
    assert!(line2.assignments().is_empty());
    assert!(step_error(&e2, &run2).await.contains("no GitHub App installation covers Acme/app"));
}

#[tokio::test]
async fn only_a_machine_runner_gets_a_token_job_and_nobody_else_can_ask_for_one() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(App::default());
    let e = open_app(dir.path(), &app);
    repo(&e).await;
    // a stream runner (an app on the Work stream) that would take anything
    let mut stream = runner(&e, "app", &["default"], 4).await;
    let run = push(&e, "refs/heads/main", SHA1, "read").await;
    e.pump_now().await;
    assert!(stream.assignments().is_empty(), "a stream runner is never given a token job");
    assert!(app.asked.lock().is_empty());
    // a machine runner takes it
    let mut machine = machine(&e, &["site.deploy"]).await;
    e.pump_now().await;
    assert_eq!(machine.assignments().len(), 1);
    assert!(step_error(&e, &run).await.is_empty());
    // a client's own dispatch cannot carry the request
    let mut s = spec("site.deploy");
    s.github_token = "write".into();
    s.github_token_repo = "Acme/app".into();
    let err = e.dispatch("test", pb::DispatchRequest { spec: Some(s), request_id: String::new() }).await.unwrap_err();
    assert!(err.to_string().contains("pipeline steps only"), "{err}");
    assert_eq!(app.made.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_job_that_asks_for_nothing_gets_no_token() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(App::default());
    let e = open_app(dir.path(), &app);
    repo(&e).await;
    let mut line = machine(&e, &["site.deploy"]).await;
    let y = "name: dep\non:\n  push: { branches: [main] }\nsteps:\n  d: { job: site.deploy, runs_on: [ribs02], retries: 0 }\n";
    let files = vec![(".flow/dep.yml".to_string(), y.to_string())];
    e.sync_repo("Acme/app", "refs/heads/main", SHA1, files, serde_json::json!({})).await.unwrap();
    e.pump_now().await;
    let a = line.assignments().remove(0);
    assert!(a.github_token.is_empty() && a.github_token_level.is_empty());
    assert!(app.asked.lock().is_empty());
}

#[tokio::test]
async fn a_transient_mint_failure_goes_through_the_normal_backoff_and_a_permanent_one_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(App::default());
    *app.fail.lock() = Some(ScopedError::transient("could not make a GitHub read token for Acme/app: GitHub 502"));
    let e = open_app(dir.path(), &app);
    repo(&e).await;
    let mut line = machine(&e, &["site.deploy"]).await;
    let y = pipe("read").replace("retries: 0", "retries: 2");
    let files = vec![(".flow/dep.yml".to_string(), y)];
    let mut out = e.sync_repo("Acme/app", "refs/heads/main", SHA1, files, serde_json::json!({})).await.unwrap();
    let SyncOutcome::Started(run) = out.remove(0).1 else { panic!("not started") };
    e.pump_now().await;
    e.follow_ups_now().await;
    assert!(line.assignments().is_empty(), "nothing was sent");
    let detail = e.get_run(&run).await.unwrap();
    let job = e.get_job(&detail.steps[0].job_id).await.unwrap();
    assert_eq!(job.job.as_ref().unwrap().state, JobState::Retrying as i32, "waits for its backoff, not failed");
    assert!(job.attempts[0].error.contains("Acme/app"));
    assert_ne!(detail.steps[0].state, pb::StepState::Failed as i32);
}

#[tokio::test]
async fn the_app_token_steps_render_is_the_read_scoped_one_and_a_write_token_is_never_a_secret() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(App::default());
    let e = open_app(dir.path(), &app);
    repo(&e).await;
    let mut line = machine(&e, &["flow.uses"]).await;
    let y = "name: co\non:\n  push: { branches: [main] }\nsteps:\n  c:\n    uses: checkout\n    runs_on: [ribs02]\n    retries: 0\n    env: { GITHUB_TOKEN: \"${{ secrets.github_app }}\", ALSO: \"${{ secrets.github }}\" }\n    with: { repo: \"${{ source.repo }}\", sha: \"${{ source.sha }}\" }\n";
    let files = vec![(".flow/co.yml".to_string(), y.to_string())];
    e.sync_repo("Acme/app", "refs/heads/main", SHA1, files, serde_json::json!({})).await.unwrap();
    e.pump_now().await;
    let a = line.assignments().remove(0);
    let payload = String::from_utf8(a.job.unwrap().spec.unwrap().payload).unwrap();
    assert!(payload.contains("ghs_steps_read_"), "{payload}");
    assert!(!payload.contains("ghs_jobtoken_"));
    assert!(app.steps.lock().iter().all(|(r, l)| r == "Acme/app" && l == "read"), "{:?}", app.steps.lock());
    assert!(!app.steps.lock().is_empty());
    assert!(app.asked.lock().iter().all(|(_, l)| l != "write"), "a write token is never asked for by a step");
    assert!(a.github_token.is_empty(), "a step is not a job token");
}
