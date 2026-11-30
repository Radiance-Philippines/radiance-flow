//! The `[scripts]` runner against a fake Flow over a unix socket.
//!
//! Most tests use `Launcher::Direct` (no systemd, no root, no sandbox) as the current user; they are skipped when run
//! as root or when the current uid has no /etc/passwd entry. `real_sandbox` runs through real `systemd-run` and is
//! `#[ignore]`d: run it on ribs02 as root with a `flowscript` user:
//! `cargo test -p radiance-flow-worker --test scripts -- --ignored real_sandbox`. `real_sandbox_from_a_service` runs
//! that same test from inside a hardened transient unit, like the real `radiance-flow-worker.service` (#14).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod common;

use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::{State, assignment, serve};
use radiance_flow_proto::v1::{CancelJob, CompleteRequest, server_message};
use radiance_flow_worker::passwd::{Passwd, current_ids};
use radiance_flow_worker::{Config, Launcher, Worker, run_worker};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// Step programs are written and executed in this process: one test at a time avoids ETXTBSY races on fork.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Harness {
    dir: tempfile::TempDir,
    state: Arc<State>,
    stop: Arc<Notify>,
    task: JoinHandle<()>,
    work_root: PathBuf,
}

impl Harness {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    async fn finish(self) {
        self.stop.notify_one();
        tokio::time::timeout(Duration::from_secs(20), self.task).await.expect("worker did not stop").unwrap();
    }
}

fn bash_path() -> &'static str {
    ["/usr/bin/bash", "/bin/bash"].into_iter().find(|p| Path::new(p).exists()).expect("no bash")
}

/// A fake `radiance-flow` for `uses` steps: it writes what it got into `$FLOW_OUTPUT`.
fn fake_steps_bin(dir: &Path) -> PathBuf {
    let p = dir.join("fake-flow");
    let body = "#!/bin/sh\n{ echo \"argv=$*\"; echo \"repo=$FLOW_WITH_REPO\"; echo \"tok=$GITHUB_TOKEN\"; echo \"run=$FLOW_RUN_ID\"; } >> \"$FLOW_OUTPUT\"\n";
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o755).open(&p).unwrap();
    std::io::Write::write_all(&mut f, body.as_bytes()).unwrap();
    drop(f);
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// Starts a worker with `[scripts]` for `user`. `launcher`: `Some(Direct)` for the tests, `None` for real systemd.
async fn start(user: &str, work_root: Option<PathBuf>, launcher: Option<Launcher>) -> Harness {
    start_with(user, work_root, launcher, "").await
}

/// `extra`: more `[scripts]` lines (`cache_root = ...`); `$DIR` in it is the harness's temp folder.
async fn start_with(user: &str, work_root: Option<PathBuf>, launcher: Option<Launcher>, extra: &str) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let work_root = work_root.unwrap_or_else(|| dir.path().join("wr"));
    let state = State::new();
    let url = serve(&state, &dir.path().join("flow.sock"));
    let token = dir.path().join("worker.token");
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&token).unwrap();
    std::fs::write(&token, "frt_test_token\n").unwrap();
    let steps = fake_steps_bin(dir.path());
    let text = format!(
        "url = \"{url}\"\ntoken_file = \"{}\"\ncapacity = 2\nstate_dir = \"{}\"\nkill_grace = 1\ndrain = 20\n[scripts]\nenabled = true\nuser = \"{user}\"\nwork_root = \"{}\"\nsteps_bin = \"{}\"\n{}\n[scripts.shells]\nbash = \"{}\"\n",
        token.display(),
        dir.path().join("state").display(),
        work_root.display(),
        steps.display(),
        extra.replace("$DIR", &dir.path().display().to_string()),
        bash_path(),
    );
    let cfg = Config::parse(&text).unwrap();
    let users = cfg.resolve_users(&Passwd::load().unwrap()).unwrap();
    let worker = Arc::new(Worker::with_launcher(cfg.clone(), users, launcher).unwrap());
    let stop = Arc::new(Notify::new());
    let stop2 = Arc::clone(&stop);
    let task = tokio::spawn(async move {
        run_worker(cfg, "frt_test_token".into(), worker, async move { stop2.notified().await }).await.unwrap();
    });
    Harness { dir, state, stop, task, work_root }
}

/// The current user, or `None` (with a note) when the test cannot run.
fn current_user() -> Option<String> {
    let (uid, _) = current_ids().unwrap();
    if uid == 0 {
        eprintln!("skipped: running as root");
        return None;
    }
    let user = Passwd::load().unwrap().by_uid(uid).map(|u| u.name.clone());
    if user.is_none() {
        eprintln!("skipped: uid {uid} is not in /etc/passwd");
    }
    user
}

fn assign(h: &Harness, id: &str, name: &str, fence: u64, payload: &str, deadline: i64) {
    let mut a = assignment(id, name, &format!("lease-{id}"), fence);
    a.deadline = deadline;
    a.job.as_mut().unwrap().spec.as_mut().unwrap().payload = payload.as_bytes().to_vec();
    h.state.assign(a);
}

/// Like `assign`, for a worker that is already connected.
async fn assign_live(h: &Harness, id: &str, name: &str, fence: u64, payload: &str, deadline: i64) {
    let mut a = assignment(id, name, &format!("lease-{id}"), fence);
    a.deadline = deadline;
    a.job.as_mut().unwrap().spec.as_mut().unwrap().payload = payload.as_bytes().to_vec();
    h.state.assign_now(a).await;
}

fn result_of(h: &Harness, id: &str) -> CompleteRequest {
    h.state.results().into_iter().find(|r| r.job_id == id).unwrap()
}

fn now_ms() -> i64 {
    i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

fn pid_alive(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s.rsplit_once(") ").is_some_and(|(_, rest)| !rest.starts_with('Z')),
        Err(_) => false,
    }
}

async fn read_pid(path: &Path) -> u32 {
    for _ in 0..250 {
        if let Ok(s) = std::fs::read_to_string(path)
            && let Ok(p) = s.trim().parse()
        {
            return p;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no pid in {}", path.display());
}

async fn wait_dead(pid: u32) {
    for _ in 0..200 {
        if !pid_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("process {pid} is still alive");
}

fn run_payload(run_id: &str, script: &str, env: &serde_json::Value) -> String {
    serde_json::json!({"kind": "run", "shell": "bash", "script": script, "network": false, "env": env, "run_id": run_id}).to_string()
}

#[tokio::test]
async fn each_repo_gets_its_own_persistent_cache_folder() {
    let _g = SERIAL.lock().await;
    let Some(user) = current_user() else { return };
    let h = start_with(&user, None, Some(Launcher::Direct), "cache_root = \"$DIR/cache\"").await;
    let cache = h.path("cache");
    let payload = |run: &str, repo: &str, script: &str| {
        let mut p = serde_json::json!({"kind": "run", "script": script, "run_id": run});
        if !repo.is_empty() {
            p["repo"] = repo.into();
        }
        p.to_string()
    };
    let write = r#"echo x >> "$FLOW_CACHE_DIR/log"; { echo "dir=$FLOW_CACHE_DIR"; echo "had=$(wc -l < "$FLOW_CACHE_DIR/log" | tr -d ' ')"; } >> "$FLOW_OUTPUT""#;
    // two runs of one repo (any letter case) share the folder: the second sees the first one's file
    assign(&h, "01JA", "flow.run", 1, &payload("R1", "Acme/App", write), 0);
    h.state.wait("the first result", |s| !s.results().is_empty()).await;
    let r = result_of(&h, "01JA");
    assert!(r.ok, "{r:?}");
    assert_eq!(r.outputs["dir"], cache.join("acme/app").display().to_string());
    assert_eq!(r.outputs["had"], "1");
    assign_live(&h, "01JB", "flow.run", 1, &payload("R2", "acme/app", write), 0).await;
    h.state.wait("the second result", |s| s.results().len() >= 2).await;
    assert_eq!(result_of(&h, "01JB").outputs["had"], "2");
    // another repo gets another, empty folder; a run without a repo, or with a name that is no owner/name, gets none
    assign_live(&h, "01JC", "flow.run", 1, &payload("R3", "Acme/Other", write), 0).await;
    let none = r#"echo "v=${FLOW_CACHE_DIR-unset}" >> "$FLOW_OUTPUT""#;
    assign_live(&h, "01JD", "flow.run", 1, &payload("R4", "", none), 0).await;
    assign_live(&h, "01JE", "flow.run", 1, &payload("R5", "../x/..", none), 0).await;
    h.state.wait("all results", |s| s.results().len() >= 5).await;
    assert_eq!(result_of(&h, "01JC").outputs["dir"], cache.join("acme/other").display().to_string());
    assert_eq!(result_of(&h, "01JC").outputs["had"], "1");
    assert_eq!(result_of(&h, "01JD").outputs["v"], "unset");
    assert_eq!(result_of(&h, "01JE").outputs["v"], "unset");
    assert_eq!(std::fs::read_to_string(cache.join("acme/app/log")).unwrap(), "x\nx\n");
    assert!(!cache.join("x").exists() && !h.path("x").exists());
    h.finish().await;
}

#[tokio::test]
async fn bash_step_writes_outputs_and_the_workspace_is_shared() {
    let _g = SERIAL.lock().await;
    let Some(user) = current_user() else { return };
    let h = start(&user, None, Some(Launcher::Direct)).await;
    let script = r#"
echo "hello out"
echo "$GREETING" > greeting.txt
{ echo "files=$(ls | tr '\n' ' ')"; echo "self=$0"; echo "pwd=$(pwd)"; echo "run=$FLOW_RUN_ID"; echo "ws=$FLOW_WORKSPACE"
  echo "greeting=$GREETING"; echo "home=$HOME"
  echo "vars=$(env | cut -d= -f1 | sort | tr '\n' ' ')"
  printf 'multi<<EOF\nl1\nl2\nEOF\n'; } >> "$FLOW_OUTPUT"
"#;
    let env = serde_json::json!({"GREETING": "a b; $(touch /tmp/pwned) `x`"});
    assign(&h, "01JA", "flow.run", 1, &run_payload("01RUN", script, &env), 0);
    h.state.wait("the first result", |s| !s.results().is_empty()).await;
    let r = result_of(&h, "01JA");
    assert!(r.ok, "{r:?} {}", String::from_utf8_lossy(&r.output_tail));
    let o = &r.outputs;
    let ws = h.work_root.join("01RUN/ws");
    assert_eq!(o["ws"], ws.display().to_string());
    assert_eq!(o["pwd"], ws.display().to_string());
    assert_eq!(o["run"], "01RUN");
    assert_eq!(o["greeting"], "a b; $(touch /tmp/pwned) `x`", "the value is data, never code");
    assert_eq!(o["multi"], "l1\nl2");
    assert_eq!(o["home"], h.work_root.join("01RUN/home").display().to_string());
    assert!(o["self"].ends_with(".sh") && o["self"].starts_with(&h.work_root.display().to_string()), "{}", o["self"]);
    assert!(!Path::new("/tmp/pwned").exists());
    for v in o["vars"].split_whitespace() {
        assert!(
            matches!(v, "GREETING" | "HOME" | "PATH" | "FLOW_OUTPUT" | "FLOW_RUN_ID" | "FLOW_WORKSPACE" | "PWD" | "_" | "SHLVL" | "OLDPWD"),
            "leaked variable {v}"
        );
    }
    let logs = String::from_utf8_lossy(&h.state.logs()).to_string();
    assert!(logs.contains("hello out"), "{logs}");
    // the step's own files are gone, the workspace stays
    let left: Vec<String> =
        std::fs::read_dir(h.work_root.join("01RUN")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(left.iter().all(|n| !n.starts_with("step-") && !n.starts_with("out-")), "{left:?}");
    assert!(ws.join("greeting.txt").is_file());

    // the next step of the same run sees the file; another run does not
    let seen = run_payload("01RUN", "echo \"seen=$(cat greeting.txt)\" >> \"$FLOW_OUTPUT\"", &serde_json::json!({}));
    assign_live(&h, "01JB", "flow.run", 2, &seen, 0).await;
    let other = run_payload("02OTHER", "echo \"n=$(ls | wc -l)\" >> \"$FLOW_OUTPUT\"", &serde_json::json!({}));
    assign_live(&h, "01JC", "flow.run", 3, &other, 0).await;
    h.state.wait("three results", |s| s.results().len() == 3).await;
    assert_eq!(result_of(&h, "01JB").outputs["seen"], "a b; $(touch /tmp/pwned) `x`");
    assert_eq!(result_of(&h, "01JC").outputs["n"], "0");
    let hello = &h.state.hellos()[0];
    assert_eq!(hello.job_names, vec!["flow.run", "flow.uses"]);
    h.finish().await;
}

#[tokio::test]
async fn uses_step_runs_the_steps_binary_with_flow_with_env() {
    let _g = SERIAL.lock().await;
    let Some(user) = current_user() else { return };
    let h = start(&user, None, Some(Launcher::Direct)).await;
    let payload = serde_json::json!({
        "kind": "uses", "step": "checkout", "with": {"repo": "o/r"}, "network": true,
        "env": {"GITHUB_TOKEN": "ghp_secret"}, "run_id": "01RUN"
    })
    .to_string();
    assign(&h, "01U1", "flow.uses", 1, &payload, 0);
    h.state.wait("the result", |s| !s.results().is_empty()).await;
    let r = result_of(&h, "01U1");
    assert!(r.ok, "{r:?} {}", String::from_utf8_lossy(&r.output_tail));
    assert_eq!(r.outputs["argv"], "step checkout");
    assert_eq!(r.outputs["repo"], "o/r");
    assert_eq!(r.outputs["tok"], "ghp_secret");
    assert_eq!(r.outputs["run"], "01RUN");
    h.finish().await;
}

#[tokio::test]
async fn failures_and_refusals() {
    let _g = SERIAL.lock().await;
    let Some(user) = current_user() else { return };
    let h = start(&user, None, Some(Launcher::Direct)).await;
    let none = serde_json::json!({});
    assign(&h, "01F1", "flow.run", 1, &run_payload("01RUN", "exit 3", &none), 0);
    assign(&h, "01F2", "flow.run", 2, &run_payload("01RUN", "exit 64", &none), 0);
    // set -e and pipefail are on
    assign(&h, "01F3", "flow.run", 3, &run_payload("01RUN", "false | true\necho unreachable >> \"$FLOW_OUTPUT\"", &none), 0);
    assign(&h, "01R1", "flow.run", 4, "not json", 0);
    assign(&h, "01R2", "flow.run", 5, &run_payload("../escape", "echo hi", &none), 0);
    assign(&h, "01R3", "flow.uses", 6, &run_payload("01RUN", "echo hi", &none), 0);
    assign(&h, "01R4", "flow.run", 7, &run_payload("01RUN", "echo hi", &serde_json::json!({"FLOW_OUTPUT": "/etc/passwd"})), 0);
    h.state.wait("seven results", |s| s.results().len() == 7).await;
    let check = |id: &str, ok: bool, no_retry: bool| {
        let r = result_of(&h, id);
        assert_eq!((r.ok, r.no_retry), (ok, no_retry), "{id}: {r:?}");
        r
    };
    assert!(check("01F1", false, false).error.contains("code 3"));
    check("01F2", false, true);
    assert!(check("01F3", false, false).outputs.is_empty());
    for id in ["01R1", "01R2", "01R3", "01R4"] {
        assert!(check(id, false, true).error.starts_with("refused:"), "{id}");
    }
    assert!(!h.work_root.join("escape").exists() && !h.dir.path().join("escape").exists());
    h.finish().await;
}

#[tokio::test]
async fn deadline_kills_the_step() {
    let _g = SERIAL.lock().await;
    let Some(user) = current_user() else { return };
    let h = start(&user, None, Some(Launcher::Direct)).await;
    let pidfile = h.path("t.pid");
    let script = format!("sleep 300 &\necho $! > \"{}\"\nwait", pidfile.display());
    let t0 = std::time::Instant::now();
    assign(&h, "01TO", "flow.run", 1, &run_payload("01RUN", &script, &serde_json::json!({})), now_ms() + 2000);
    let child = read_pid(&pidfile).await;
    h.state.wait("the result", |s| !s.results().is_empty()).await;
    let r = result_of(&h, "01TO");
    assert!(!r.ok && !r.no_retry, "{r:?}");
    assert!(r.error.starts_with("timed out after"), "{}", r.error);
    assert!(t0.elapsed() < Duration::from_secs(10));
    wait_dead(child).await;
    h.finish().await;
}

#[tokio::test]
async fn cancel_kills_the_step_even_when_term_is_ignored() {
    let _g = SERIAL.lock().await;
    let Some(user) = current_user() else { return };
    let h = start(&user, None, Some(Launcher::Direct)).await;
    let pidfile = h.path("c.pid");
    let script = format!("trap '' TERM\nsleep 300 &\necho $! > \"{}\"\nwhile true; do sleep 1; done", pidfile.display());
    assign(&h, "01CA", "flow.run", 1, &run_payload("01RUN", &script, &serde_json::json!({})), 0);
    let child = read_pid(&pidfile).await;
    h.state
        .push(server_message::Msg::Cancel(CancelJob { job_id: "01CA".into(), lease: "lease-01CA".into(), reason: "test".into() }))
        .await;
    h.state.wait("the result", |s| !s.results().is_empty()).await;
    let r = result_of(&h, "01CA");
    assert!(!r.ok && r.no_retry && r.error == "cancelled", "{r:?}");
    wait_dead(child).await;
    h.finish().await;
}

/// Real `systemd-run`: needs root and a `flowscript` user, so it is ignored by default (ribs02:
/// `cargo test -p radiance-flow-worker --test scripts -- --ignored real_sandbox`). Checks the sandbox from the inside:
/// no network, /home unreadable, nothing outside the run folder writable, and the workspace works.
#[tokio::test]
#[ignore = "needs root, systemd and the user `flowscript`"]
async fn real_sandbox() {
    let _g = SERIAL.lock().await;
    let (uid, _) = current_ids().unwrap();
    assert_eq!(uid, 0, "run this test as root (sudo -E cargo test ... -- --ignored real_sandbox)");
    let passwd = Passwd::load().unwrap();
    let fs = passwd.by_name("flowscript").expect("create the user first: useradd --system flowscript");
    assert_ne!(fs.uid, 0);
    // PrivateTmp hides /tmp inside the unit, so the work root must be somewhere else
    let work_root = PathBuf::from(format!("/srv/build/flow-sandbox-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work_root);
    let h = start("flowscript", Some(work_root.clone()), None).await;
    let script = r#"
echo "journal-stdout-line"
echo "journal-stderr-line" >&2
IFACES=$(tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ' | tr '\n' ' ')
touch ws-ok && echo "ws_write=yes" >> "$FLOW_OUTPUT" || echo "ws_write=no" >> "$FLOW_OUTPUT"
if (exec 3<>/dev/tcp/1.1.1.1/53) 2>/dev/null; then echo "net_connect=yes"; else echo "net_connect=no"; fi >> "$FLOW_OUTPUT"
echo "ifaces=$IFACES" >> "$FLOW_OUTPUT"
echo "home_entries=$(ls -A /home 2>/dev/null | wc -l)" >> "$FLOW_OUTPUT"
if ls /root >/dev/null 2>&1; then echo "root_dir=readable"; else echo "root_dir=blocked"; fi >> "$FLOW_OUTPUT"
if touch /etc/flow-sandbox-test 2>/dev/null; then echo "etc_write=yes"; else echo "etc_write=no"; fi >> "$FLOW_OUTPUT"
if touch /srv/build/flow-sandbox-outside 2>/dev/null; then echo "outside_write=yes"; else echo "outside_write=no"; fi >> "$FLOW_OUTPUT"
echo "id=$(id -u)" >> "$FLOW_OUTPUT"
"#;
    assign(&h, "01SB", "flow.run", 1, &run_payload("01SBRUN", script, &serde_json::json!({})), 0);
    h.state.wait("the result", |s| !s.results().is_empty()).await;
    let r = result_of(&h, "01SB");
    let o = &r.outputs;
    let tail = String::from_utf8_lossy(&r.output_tail).to_string();
    assert!(r.ok, "{r:?} {tail}");
    // the log comes back through `journalctl --follow` (the step's stdio is the journal, not a pipe to the worker)
    assert!(tail.contains("journal-stdout-line"), "stdout through the journal: {tail:?}");
    assert!(tail.contains("journal-stderr-line"), "stderr through the journal: {tail:?}");
    assert!(!tail.contains("Deactivated successfully"), "only the unit's own lines: {tail:?}");
    assert_eq!(o["ws_write"], "yes", "the workspace is writable");
    assert_eq!(o["net_connect"], "no", "PrivateNetwork: no connection");
    assert_eq!(o["ifaces"].trim(), "lo", "PrivateNetwork: only the loopback interface");
    assert_eq!(o["home_entries"], "0", "ProtectHome: /home is empty");
    assert_eq!(o["root_dir"], "blocked", "ProtectHome: /root is inaccessible");
    assert_eq!(o["etc_write"], "no", "ProtectSystem=strict");
    assert_eq!(o["outside_write"], "no", "only the run folder is writable");
    assert_eq!(o["id"], fs.uid.to_string(), "the step runs as flowscript");
    assert!(work_root.join("01SBRUN/ws/ws-ok").exists());
    assert!(!Path::new("/etc/flow-sandbox-test").exists());

    // network: true gets the host's interfaces back
    let on = serde_json::json!({
        "kind": "run", "shell": "bash", "script": "echo \"ifaces=$(tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ' | tr '\\n' ' ')\" >> \"$FLOW_OUTPUT\"",
        "network": true, "env": {}, "run_id": "01SBRUN"
    })
    .to_string();
    assign_live(&h, "01SC", "flow.run", 2, &on, 0).await;
    h.state.wait("the second result", |s| s.results().len() == 2).await;
    let r2 = result_of(&h, "01SC");
    assert!(r2.ok, "{r2:?}");
    assert!(r2.outputs["ifaces"].trim() != "lo", "network: true keeps the host's interfaces: {}", r2.outputs["ifaces"]);

    // the environment is not readable through `systemctl show` while the step runs, but the script has it
    let secret = "tOpS3cretValue-9z";
    let script = "echo \"sec=$SECRETX\" >> \"$FLOW_OUTPUT\"\ntouch ready\nsleep 4";
    assign_live(&h, "01SE", "flow.run", 4, &run_payload("01SBRUN", script, &serde_json::json!({"SECRETX": secret})), 0).await;
    let ready = work_root.join("01SBRUN/ws/ready");
    for _ in 0..200 {
        if ready.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready.exists(), "the step did not start");
    let show = std::process::Command::new("systemctl")
        .args(["show", "-p", "Environment", "-p", "EnvironmentFiles", "flow-script-01SE-4.service"])
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&show.stdout).to_string();
    assert!(!shown.is_empty() && !shown.contains(secret), "systemctl show leaks the value: {shown}");
    let ps = std::process::Command::new("ps").args(["-eo", "args"]).output().unwrap();
    assert!(!String::from_utf8_lossy(&ps.stdout).contains(secret), "ps shows the value");
    h.state.wait("the third result", |s| s.results().len() == 3).await;
    let r4 = result_of(&h, "01SE");
    assert!(r4.ok, "{r4:?}");
    assert_eq!(r4.outputs["sec"], secret);
    let left: Vec<String> = std::fs::read_dir(radiance_flow_worker::scripts::ENV_DIR)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(left.iter().all(|n| !n.starts_with("01SBRUN-")), "the env file is gone: {left:?}");

    // a timeout stops the transient unit
    let script = "sleep 300";
    assign_live(&h, "01SD", "flow.run", 5, &run_payload("01SBRUN", script, &serde_json::json!({})), now_ms() + 3000).await;
    h.state.wait("the fourth result", |s| s.results().len() == 4).await;
    let r3 = result_of(&h, "01SD");
    assert!(!r3.ok && r3.error.starts_with("timed out after"), "{r3:?}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let units = std::process::Command::new("systemctl").args(["list-units", "--no-legend", "flow-script-*"]).output().unwrap();
    assert!(String::from_utf8_lossy(&units.stdout).trim().is_empty(), "a unit is still around: {}", String::from_utf8_lossy(&units.stdout));
    h.finish().await;
    let _ = std::fs::remove_dir_all(&work_root);
}

/// The worker runs as a hardened service, and from there `systemd-run --pipe` with a piped stdout failed ("Connection
/// reset by peer", radiance-flow#14). This runs `real_sandbox` (a real worker launching real steps with piped stdio)
/// inside a transient unit with the service's capability set and `ProtectSystem=full`, and expects it to pass. Same
/// requirements as `real_sandbox`; its own stdout here is a pipe too.
#[tokio::test]
#[ignore = "needs root, systemd and the user `flowscript`"]
async fn real_sandbox_from_a_service() {
    let (uid, _) = current_ids().unwrap();
    assert_eq!(uid, 0, "run this test as root");
    // SELinux (Fedora): a unit may not execute a file labelled for build output, so the test binary runs from a copy
    // under /usr/local/bin (labelled bin_t).
    let exe = PathBuf::from(format!("/usr/local/bin/flow-test-service-{}", std::process::id()));
    std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    let unit = format!("flow-test-service-{}", std::process::id());
    let out = tokio::process::Command::new("systemd-run")
        .args(["--wait", "--collect", "--quiet", &format!("--unit={unit}")])
        .args(["-p", "CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_CHOWN CAP_FOWNER CAP_DAC_OVERRIDE CAP_KILL"])
        .args(["-p", "ProtectSystem=full", "-p", "NoNewPrivileges=yes", "-p", "StandardOutput=journal"])
        .args(["-p", "StandardError=journal", "-p", "StandardInput=null", "--"])
        .arg(&exe)
        .args(["--ignored", "--exact", "real_sandbox", "--nocapture", "--test-threads=1"])
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .unwrap();
    let journal = std::process::Command::new("journalctl")
        .args(["--no-pager", "--output=cat", "--all", &format!("_SYSTEMD_UNIT={unit}.service")])
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&journal.stdout).to_string();
    let _ = std::fs::remove_file(&exe);
    assert!(
        out.status.success(),
        "real_sandbox failed inside a hardened unit: {:?}\n{}\n{log}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(log.contains("test real_sandbox ... ok"), "the inner test did not report ok: {log}");
}
