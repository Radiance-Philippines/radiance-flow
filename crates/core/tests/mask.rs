//! Secret masking (#24): a secret a job was given never appears in what Flow stores or emits for that job.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use common::*;
use radiance_flow_core::pb::{self, JobState};
use parking_lot::Mutex;
use radiance_flow_core::{CheckFuture, CheckPoster, CheckRun, Config, Engine, ManualClock, PullRequest, RepoTokens, SecretKey, SyncOutcome, TokenFuture};

const SECRET: &str = "sup3r-s3cret-value-XYZ";
const TOML_SECRET: &str = "toml-secret-0123456789";

fn open_with(dir: &Path) -> Arc<Engine> {
    let cfg = Config {
        secret_key: Some(SecretKey::from_bytes([1; 32])),
        secrets: [("legacy".to_string(), TOML_SECRET.to_string())].into(),
        ..cfg(dir)
    };
    Engine::open_with_clock(cfg, Arc::new(ManualClock::new(T0)) as Arc<dyn radiance_flow_core::Clock>).unwrap()
}

const PIPE: &str = "name: u\non: { pull_request: { branches: [main] } }\nsteps:\n  c:\n    uses: checkout\n    env: { TOK: \"${{ secrets.tok }}\", OLD: \"${{ secrets.legacy }}\" }\n    with: { repo: \"${{ source.repo }}\", sha: \"${{ source.sha }}\" }\n";

async fn start(e: &Arc<Engine>, n: u64) -> String {
    let sha = format!("{n:040x}");
    let pr = PullRequest { repo: "Acme/App".into(), number: n, base_branch: "main".into(), head_sha: sha };
    let files = vec![(".flow/u.yml".to_string(), PIPE.to_string())];
    let mut out = e.sync_pull_request(&pr, files, None, serde_json::json!({"action": "opened"})).await.unwrap();
    let SyncOutcome::Started(id) = out.remove(0).1 else { panic!("not started") };
    id
}

async fn put_secret(e: &Arc<Engine>) {
    e.put_secret(pb::PutSecretRequest { scope: "org".into(), name: "TOK".into(), value: SECRET.into() }, "owner").await.unwrap();
}

fn has(bytes: &[u8], needle: &str) -> bool {
    bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// Scans every file in the database directory (db, WAL, shm, whatever is there). Files can appear and vanish
/// between the directory listing and the read (WAL/shm come and go), so a missing file or a failed listing
/// entry is skipped; any other read error is a real failure.
fn db_files_have(dir: &Path, needle: &str) -> bool {
    let entries = std::fs::read_dir(dir).unwrap();
    entries.filter_map(Result::ok).any(|f| match std::fs::read(f.path()) {
        Ok(bytes) => has(&bytes, needle),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => panic!("cannot read {}: {e}", f.path().display()),
    })
}

async fn attempts(e: &Arc<Engine>, job: &str) -> Vec<pb::Attempt> {
    e.get_job(job).await.unwrap().attempts
}

#[tokio::test]
async fn a_secret_is_masked_in_logs_outputs_errors_and_never_reaches_the_database_or_live_events() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path());
    put_secret(&e).await;
    let mut watch = e.subscribe_watch();
    let mut line = runner(&e, "t", &["default"], 16).await;

    // run 1 succeeds, run 2 fails
    for (n, ok) in [(1_u64, true), (2, false)] {
        start(&e, n).await;
        e.pump_now().await;
        let a = line.assignments().remove(0);
        let job = a.job.clone().unwrap();
        // the runner got the real values, filled in at the moment of the lease
        let payload = String::from_utf8(job.spec.as_ref().unwrap().payload.clone()).unwrap();
        assert!(payload.contains(SECRET) && payload.contains(TOML_SECRET), "{payload}");
        // the value is split across two chunks; the token of flow.toml arrives whole
        e.log(&job.id, &a.lease, b"checking out with sup3r-s3c").unwrap();
        e.log(&job.id, &a.lease, format!("ret-value-XYZ ok\nlegacy={TOML_SECRET}\nnext sup3r").as_bytes()).unwrap();
        e.log(&job.id, &a.lease, b"-s3cret-value-XYZ!\ndone").unwrap();
        let mut o = HashMap::new();
        o.insert("token".to_string(), format!("x-{SECRET}"));
        e.output(&job.id, &a.lease, &o).unwrap();
        let req = pb::CompleteRequest {
            job_id: job.id.clone(),
            lease: a.lease.clone(),
            ok,
            error: if ok { String::new() } else { format!("auth failed for {SECRET}") },
            outputs: [("final".to_string(), format!("{SECRET}/{TOML_SECRET}"))].into(),
            output_tail: format!("the tail has {SECRET} in it").into_bytes(),
            ..Default::default()
        };
        assert!(e.complete(&req).await.unwrap().accepted);
        let at = attempts(&e, &job.id).await;
        let all = format!("{at:?}");
        assert!(!all.contains(SECRET) && !all.contains(TOML_SECRET), "{all}");
        assert!(String::from_utf8_lossy(&at[0].output_tail).contains("the tail has *** in it"));
        if !ok {
            assert!(at[0].error.contains("auth failed for ***"), "{}", at[0].error);
        }
        let detail = format!("{:?}", e.get_job(&job.id).await.unwrap());
        assert!(!detail.contains(SECRET) && !detail.contains(TOML_SECRET), "{detail}");
        assert!(detail.contains("x-***") || !ok, "outputs are masked: {detail}");
    }

    // a log that was never replaced by a runner's tail: the chunks kept are masked, the split value too
    start(&e, 3).await;
    e.pump_now().await;
    let a = line.assignments().remove(0);
    let job = a.job.clone().unwrap();
    for c in ["x sup3r-s3c", "ret-value-XYZ y ", "sup3r-s3cret-val"] {
        e.log(&job.id, &a.lease, c.as_bytes()).unwrap();
    }
    e.complete(&pb::CompleteRequest { job_id: job.id.clone(), lease: a.lease.clone(), ok: true, ..Default::default() }).await.unwrap();
    let tail = String::from_utf8_lossy(&attempts(&e, &job.id).await[0].output_tail).into_owned();
    assert!(tail.contains("x *** y sup3r-s3cret-val"), "{tail}");
    assert!(!tail.contains(SECRET));

    // nothing live carried a value (log chunks, job events, run events: everything on the watch bus)
    let mut seen = 0;
    while let Ok(ev) = watch.try_recv() {
        seen += 1;
        let text = format!("{} {} {}", ev.topic, ev.kind, ev.payload);
        assert!(!text.contains(SECRET) && !text.contains(TOML_SECRET), "{text}");
    }
    assert!(seen > 6);
    // nothing at rest: the jobs table keeps a placeholder, the files (database, WAL) never see a value
    e.store.write(|_| Ok(())).await.unwrap();
    assert!(!db_files_have(dir.path(), SECRET), "secret value in the database files");
    assert!(!db_files_have(dir.path(), TOML_SECRET), "flow.toml secret in the database files");
    let specs: Vec<Vec<u8>> = e.store.read(|c| c.prepare("SELECT spec FROM jobs")?.query_map([], |r| r.get(0))?.collect()).await.unwrap();
    assert!(specs.iter().any(|s| has(s, "flow-secret:TOK")), "the stored spec holds a placeholder");
    e.shutdown().await;
    assert!(!db_files_have(dir.path(), SECRET));
}

#[tokio::test]
async fn a_lease_recovered_after_a_restart_gets_its_mask_back() {
    let dir = tempfile::tempdir().unwrap();
    let (job, lease) = {
        let e = open_with(dir.path());
        put_secret(&e).await;
        let mut line = runner(&e, "t", &["default"], 16).await;
        start(&e, 1).await;
        e.pump_now().await;
        let a = line.assignments().remove(0);
        e.shutdown().await;
        (a.job.unwrap().id, a.lease)
    };
    assert!(!db_files_have(dir.path(), SECRET), "not at rest, so the mask must be rebuilt from the store");
    let e = open_with(dir.path());
    assert_eq!(e.get_job(&job).await.unwrap().job.unwrap().state, JobState::Running as i32);
    // the runner keeps logging into the recovered lease before anything looked its secrets up
    let mut watch = e.subscribe_watch();
    e.log(&job, &lease, b"half sup3r-s3c").unwrap();
    e.log(&job, &lease, b"ret-value-XYZ done").unwrap();
    // the secrets are looked up as the engine starts (here by hand: start() needs a runtime of its own)
    e.arm_recovered().await;
    e.complete(&pb::CompleteRequest { job_id: job.clone(), lease, ok: false, error: format!("bad {SECRET}"), ..Default::default() }).await.unwrap();
    let at = attempts(&e, &job).await;
    let all = format!("{at:?}");
    assert!(!all.contains(SECRET), "{all}");
    assert!(String::from_utf8_lossy(&at[0].output_tail).contains("half *** done"), "{:?}", String::from_utf8_lossy(&at[0].output_tail));
    assert!(at[0].error.contains("bad ***"));
    while let Ok(ev) = watch.try_recv() {
        assert!(!format!("{}", ev.payload).contains(SECRET));
    }
    e.store.write(|_| Ok(())).await.unwrap();
    assert!(!db_files_have(dir.path(), SECRET));
}

#[tokio::test]
async fn completing_a_recovered_lease_before_the_lookup_still_masks() {
    let dir = tempfile::tempdir().unwrap();
    let (job, lease) = {
        let e = open_with(dir.path());
        put_secret(&e).await;
        let mut line = runner(&e, "t", &["default"], 16).await;
        start(&e, 1).await;
        e.pump_now().await;
        let a = line.assignments().remove(0);
        e.shutdown().await;
        (a.job.unwrap().id, a.lease)
    };
    let e = open_with(dir.path());
    e.log(&job, &lease, format!("leak {SECRET} here").as_bytes()).unwrap();
    // the held output is never stored before a mask exists
    assert!(attempts(&e, &job).await.iter().all(|a| !has(&a.output_tail, SECRET)));
    e.complete(&pb::CompleteRequest { job_id: job.clone(), lease, ok: true, ..Default::default() }).await.unwrap();
    let tail = String::from_utf8_lossy(&attempts(&e, &job).await[0].output_tail).into_owned();
    assert!(tail.contains("leak *** here"), "{tail}");
}

const APP_TOKEN: &str = "ghs_installation_token_0123";

#[derive(Default)]
struct Checks(Mutex<Vec<CheckRun>>);

impl CheckPoster for Checks {
    fn post<'a>(&'a self, c: &'a CheckRun) -> CheckFuture<'a> {
        Box::pin(async move {
            self.0.lock().push(c.clone());
            Ok(Some(7))
        })
    }
}

struct Tokens;

impl RepoTokens for Tokens {
    fn token<'a>(&'a self, _repo: &'a str) -> TokenFuture<'a> {
        Box::pin(async { Some(APP_TOKEN.to_string()) })
    }
}

#[tokio::test]
async fn the_github_app_token_is_masked_and_a_check_run_summary_never_carries_a_secret() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path());
    let checks = Arc::new(Checks::default());
    e.set_check_poster(checks.clone());
    e.set_repo_tokens(Arc::new(Tokens));
    let mut line = runner(&e, "t", &["default"], 16).await;
    let y = "name: u\non: { pull_request: { branches: [main] } }\nsteps:\n  c:\n    uses: checkout\n    retries: 0\n    env: { GITHUB_TOKEN: \"${{ secrets.github_app }}\" }\n    with: { repo: \"${{ source.repo }}\", sha: \"${{ source.sha }}\" }\n";
    let sha = format!("{:040x}", 9);
    let pr = PullRequest { repo: "Acme/App".into(), number: 9, base_branch: "main".into(), head_sha: sha };
    let mut out = e.sync_pull_request(&pr, vec![(".flow/u.yml".into(), y.into())], None, serde_json::json!({})).await.unwrap();
    let SyncOutcome::Started(run) = out.remove(0).1 else { panic!("not started") };
    e.pump_now().await;
    let a = line.assignments().remove(0);
    let job = a.job.clone().unwrap();
    let payload = String::from_utf8(job.spec.as_ref().unwrap().payload.clone()).unwrap();
    assert!(payload.contains(APP_TOKEN), "the runner gets the installation token");
    // the job fails and its error quotes the token
    let req = pb::CompleteRequest { job_id: job.id.clone(), lease: a.lease.clone(), ok: false, no_retry: true, error: format!("clone https://x:{APP_TOKEN}@github.com failed"), ..Default::default() };
    e.complete(&req).await.unwrap();
    e.follow_ups_now().await;
    let run_text = format!("{:?}", e.get_run(&run).await.unwrap());
    assert!(!run_text.contains(APP_TOKEN), "{run_text}");
    assert!(run_text.contains("https://x:***@github.com"), "{run_text}");
    // the background report of the run has finished its ladder (queued, in progress, completed)
    for _ in 0..200 {
        if checks.0.lock().iter().any(|c| c.status.as_str() == "completed") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let first = checks.0.lock().clone();
    assert!(first.iter().all(|c| !format!("{} {}", c.title, c.summary).contains(APP_TOKEN)));
    checks.0.lock().clear();
    // an unmasked error already in the table (older data) still never goes out in a check run
    let poisoned = format!("old: {APP_TOKEN} and {SECRET}");
    let r = run.clone();
    e.store
        .write(move |c| {
            let id = radiance_flow_core::Id::parse(&r).unwrap();
            c.execute("UPDATE pipeline_steps SET error = ?2 WHERE run_id = ?1", rusqlite::params![id.to_bytes(), poisoned]).map(|_| ())
        })
        .await
        .unwrap();
    e.store.write(|c| c.execute_batch("UPDATE pipeline_runs SET status_posted = 0; DELETE FROM gh_check_runs;")).await.unwrap();
    e.put_secret(pb::PutSecretRequest { scope: "org".into(), name: "TOK".into(), value: SECRET.into() }, "owner").await.unwrap();
    let id = radiance_flow_core::Id::parse(&run).unwrap();
    assert!(e.report_status(id).await);
    let posted = checks.0.lock().clone();
    assert!(!posted.is_empty());
    for c in &posted {
        let text = format!("{} {}", c.title, c.summary);
        assert!(!text.contains(APP_TOKEN) && !text.contains(SECRET), "{text}");
    }
    let last = posted.last().unwrap();
    assert!(last.summary.contains("old: ***"), "{}", last.summary);
}
