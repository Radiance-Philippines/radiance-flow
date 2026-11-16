#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
//! `kill -9` of a running `radiance-flow serve` — while runners hold jobs and while dispatches are being committed —
//! three times over, then a restart each time: every dispatch that was answered is still there and ends completed,
//! with exactly one successful attempt (a repeated run only ever comes from an attempt that was fenced first).
use std::collections::HashSet;
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use radiance_flow_client::{Client, JobResult, Runner, RunnerOptions};
use radiance_flow_core::{pb, sha256_hex};

const ADMIN: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

fn config(dir: &std::path::Path, port: u16) -> std::path::PathBuf {
    std::fs::write(
        dir.join("apps.toml"),
        format!("[[token]]\napp = \"admin\"\nname = \"t\"\nsha256 = \"{}\"\nscopes = [\"admin\"]\nrate_per_min = 1000000\n", sha256_hex(ADMIN)),
    )
    .unwrap();
    let p = dir.join("flow.toml");
    std::fs::write(
        &p,
        format!(
            "db = \"{db}\"\napps = \"{apps}\"\ntailnet = \"127.0.0.1:{port}\"\nrunner_url = \"http://127.0.0.1:{port}\"\n[compat]\nenabled = false\n[engine]\nlease_ttl_ms = 5000\nheartbeat_ms = 1000\ndefault_backoff_s = [1, 1, 2]\ndefault_max_attempts = 20\n",
            db = dir.join("flow.sqlite").display(),
            apps = dir.join("apps.toml").display()
        ),
    )
    .unwrap();
    p
}

/// The server process; killed when dropped, so a failing test never leaves it running.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(cfg: &std::path::Path) -> Server {
    Server(
        Command::new(env!("CARGO_BIN_EXE_radiance-flow"))
            .args(["serve", "--config"])
            .arg(cfg)
            .env("RUST_LOG", "warn")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    )
}

async fn wait_up(url: &str) -> Client {
    for _ in 0..100 {
        if let Ok(c) = Client::connect(url, Some(ADMIN.to_string())).await {
            if c.monitor().overview(pb::Empty {}).await.is_ok() {
                return c;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("flow did not come up");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kill_9_mid_job_and_mid_commit_loses_nothing() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let port = 39_000 + (std::process::id() % 1000) as u16;
    let url = format!("http://127.0.0.1:{port}");
    let cfg = config(dir.path(), port);
    let mut child = serve(&cfg);
    let admin = wait_up(&url).await;
    // a runner registered and approved the owner's way
    let reg = admin
        .admin()
        .create_registration(pb::CreateRegistrationRequest { kind: pb::RunnerKind::Stream as i32, name: "crash".into(), queues: vec!["crash".into()], capacity: 8, ..Default::default() })
        .await
        .unwrap()
        .into_inner();
    let r = admin.work().register(pb::RegisterRequest { code: reg.code, ..Default::default() }).await.unwrap().into_inner();
    admin.admin().runner_action(pb::RunnerActionRequest { id: r.runner_id, action: pb::RunnerActionKind::Approve as i32 }).await.unwrap();
    let runs: Arc<Mutex<Vec<String>>> = Arc::default();
    let runs2 = Arc::clone(&runs);
    let worker_client = Client::connect_lazy(&url, Some(r.token)).unwrap();
    let runner = Runner::new(worker_client, RunnerOptions { capacity: 8, ..Default::default() });
    let handler: radiance_flow_client::Handler = Arc::new(move |ctx: radiance_flow_client::JobCtx| {
        let runs = Arc::clone(&runs2);
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            runs.lock().push(ctx.job().id.clone());
            JobResult::Ok(std::collections::HashMap::new())
        })
    });
    tokio::spawn(runner.run(handler));
    let acked: Arc<Mutex<HashSet<String>>> = Arc::default();
    for round in 0..3 {
        // dispatch steadily until the kill
        let acked2 = Arc::clone(&acked);
        let url2 = url.clone();
        let dispatcher = tokio::spawn(async move {
            let Ok(c) = Client::connect(&url2, Some(ADMIN.to_string())).await else { return };
            let mut n = 0u64;
            loop {
                let spec = pb::JobSpec { name: "crash.job".into(), queue: "crash".into(), payload: format!("{{\"r\":{round},\"n\":{n}}}").into_bytes(), ..Default::default() };
                match c.dispatch(spec).await {
                    Ok(j) => {
                        acked2.lock().insert(j.id);
                    }
                    Err(_) => return,
                }
                n += 1;
            }
        });
        tokio::time::sleep(Duration::from_millis(1500)).await;
        child.0.kill().unwrap(); // SIGKILL: mid-job (runners hold leases) and mid-commit (dispatches in flight)
        let _ = child.0.wait();
        let _ = dispatcher.await;
        child = serve(&cfg);
        wait_up(&url).await;
    }
    let admin = wait_up(&url).await;
    let ids: Vec<String> = acked.lock().iter().cloned().collect();
    assert!(ids.len() > 50, "only {} dispatches went through", ids.len());
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut open: Vec<String> = ids.clone();
    while !open.is_empty() && Instant::now() < deadline {
        let mut still = Vec::new();
        for id in open {
            let d = admin.jobs().get(pb::JobRef { id: id.clone() }).await.unwrap_or_else(|e| panic!("acknowledged job {id} lost: {e}")).into_inner();
            if d.job.unwrap().state != pb::JobState::Completed as i32 {
                still.push(id);
            }
        }
        open = still;
        if !open.is_empty() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    assert!(open.is_empty(), "{} jobs never completed, e.g. {:?}", open.len(), &open[..open.len().min(3)]);
    let mut twice = 0;
    for id in &ids {
        let d = admin.jobs().get(pb::JobRef { id: id.clone() }).await.unwrap().into_inner();
        let ok = d.attempts.iter().filter(|a| a.state == pb::AttemptState::Succeeded as i32).count();
        assert_eq!(ok, 1, "job {id}: {ok} successful attempts");
        if runs.lock().iter().filter(|r| *r == id).count() > 1 {
            twice += 1;
        }
    }
    eprintln!("{} jobs acknowledged across 3 kills, all completed once; {twice} ran more than once (each extra run was fenced)", ids.len());
    drop(child);
}
