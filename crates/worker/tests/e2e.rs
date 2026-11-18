//! The worker against a fake Flow over a unix socket. The commands are `/bin/sh` scripts written to a tempdir and
//! executed as the command file itself (shebang, no `sh -c`), as the current user. Skipped when run as root or when
//! the current uid has no /etc/passwd entry.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod common;

use std::collections::HashMap;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::{State, assignment, serve};
use radiance_flow_proto::v1::{CancelJob, CompleteRequest, server_message};
use radiance_flow_worker::passwd::{Passwd, current_ids};
use radiance_flow_worker::{Config, run_config};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// Scripts are written and executed in this process: one test at a time avoids ETXTBSY races on fork.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Harness {
    dir: tempfile::TempDir,
    state: Arc<State>,
    stop: Arc<Notify>,
    task: JoinHandle<()>,
    user: String,
}

impl Harness {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn state_dir(&self) -> PathBuf {
        self.path("state")
    }

    async fn finish(self) {
        self.stop.notify_one();
        tokio::time::timeout(Duration::from_secs(20), self.task).await.expect("worker did not stop").unwrap();
    }
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o755).open(&p).unwrap();
    std::io::Write::write_all(&mut f, format!("#!/bin/sh\n{body}\n").as_bytes()).unwrap();
    drop(f);
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn job_toml(user: &str, name: &str, path: &Path, extra: &str) -> String {
    format!("[[job]]\nname = \"{name}\"\ncommand = [\"{}\"]\nuser = \"{user}\"\n{extra}\n", path.display())
}

/// Builds the sandbox: `jobs(dir, user)` returns the `[[job]]` tables (writing the scripts first).
#[allow(clippy::unused_async)] // `serve` and `spawn` need the runtime, and every caller awaits
async fn start(jobs: impl FnOnce(&Path, &str) -> String) -> Option<Harness> {
    let (uid, _) = current_ids().unwrap();
    if uid == 0 {
        eprintln!("skipped: running as root");
        return None;
    }
    let user = Passwd::load().unwrap().by_uid(uid).map(|u| u.name.clone());
    let Some(user) = user else {
        eprintln!("skipped: uid {uid} is not in /etc/passwd");
        return None;
    };
    let dir = tempfile::tempdir().unwrap();
    let jobs_text = jobs(dir.path(), &user);
    let state = State::new();
    let url = serve(&state, &dir.path().join("flow.sock"));
    let token = dir.path().join("worker.token");
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&token).unwrap();
    std::fs::write(&token, "frt_test_token\n").unwrap();
    let text = format!(
        "url = \"{url}\"\ntoken_file = \"{}\"\ncapacity = 2\nstate_dir = \"{}\"\nkill_grace = 1\ndrain = 20\n{jobs_text}",
        token.display(),
        dir.path().join("state").display()
    );
    let cfg = Config::parse(&text).unwrap();
    let stop = Arc::new(Notify::new());
    let stop2 = Arc::clone(&stop);
    let task = tokio::spawn(async move {
        run_config(cfg, "frt_test_token".into(), async move { stop2.notified().await }).await.unwrap();
    });
    Some(Harness { dir, state, stop, task, user })
}

fn other_user(me: &str) -> Option<String> {
    Passwd::load().unwrap().by_name("nobody").filter(|u| u.name != me && u.uid != 0).map(|u| u.name.clone())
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

fn result_of(h: &Harness, job_id: &str) -> CompleteRequest {
    h.state.results().into_iter().find(|r| r.job_id == job_id).unwrap()
}

fn assign(h: &Harness, id: &str, name: &str, fence: u64, params: &[(&str, &str)]) {
    let mut a = assignment(id, name, &format!("lease-{id}"), fence);
    let spec = a.job.as_mut().unwrap().spec.as_mut().unwrap();
    spec.params = params.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
    h.state.assign(a);
}

#[tokio::test]
async fn outputs_environment_logs_and_cleanup() {
    let _g = SERIAL.lock().await;
    let Some(h) = start(|dir, user| {
        let body = r#"
echo "hello out"
echo "oops err" >&2
{ echo "self=$0"; echo "argc=$#"; echo "day=$FLOW_PARAM_DAY"; echo "params=$FLOW_PARAMS"
  echo "ids=$FLOW_JOB_ID,$FLOW_JOB_NAME,$FLOW_ATTEMPT,$FLOW_FENCE,$FOO"
  echo "payload=$(cat "$FLOW_PAYLOAD_FILE")"; echo "prev=$(cat "$FLOW_CHECKPOINT")"
  echo "pwd=$(pwd)"; echo "home=$HOME"
  echo "dirmode=$(stat -c %a "$(dirname "$FLOW_OUTPUT")")"
  echo "vars=$(env | cut -d= -f1 | grep -v '^FLOW_' | sort | tr '\n' ' ')"
  printf 'multi<<EOF\nl1\nl2\nEOF\n'; } >> "$FLOW_OUTPUT"
"#;
        let p = script(dir, "outputs.sh", body);
        job_toml(user, "t.outputs", &p, "env = { FOO = \"bar\" }\n[job.params.day]\ntype = \"string\"\npattern = '^\\d{4}-\\d{2}-\\d{2}$'\n")
    })
    .await
    else {
        return;
    };
    let mut a = assignment("01JA", "t.outputs", "lease-01JA", 11);
    {
        let j = a.job.as_mut().unwrap();
        j.spec.as_mut().unwrap().params = HashMap::from([("day".to_string(), "2026-11-16".to_string())]);
        j.spec.as_mut().unwrap().payload = br#"{"x":1}"#.to_vec();
        j.checkpoint = b"prev".to_vec();
    }
    a.attempt = 3;
    h.state.assign(a);
    h.state.wait("the result", |s| !s.results().is_empty()).await;

    let r = result_of(&h, "01JA");
    assert!(r.ok, "{r:?}");
    let o = &r.outputs;
    assert_eq!(o["self"], h.path("outputs.sh").display().to_string(), "the script itself ran, not `sh -c`");
    assert_eq!(o["argc"], "0", "nothing was put on the command line");
    assert_eq!(o["day"], "2026-11-16");
    assert_eq!(o["params"], r#"{"day":"2026-11-16"}"#);
    assert_eq!(o["ids"], "01JA,t.outputs,3,11,bar");
    assert_eq!(o["payload"], r#"{"x":1}"#);
    assert_eq!(o["prev"], "prev");
    assert_eq!(o["multi"], "l1\nl2");
    assert_eq!(o["dirmode"], "700");
    assert!(o["pwd"].ends_with("01JA-11"), "cwd is the private job dir: {}", o["pwd"]);
    let home = Passwd::load().unwrap().by_name(&h.user).unwrap().home.clone();
    assert_eq!(o["home"], home);
    for v in o["vars"].split_whitespace() {
        assert!(matches!(v, "FOO" | "HOME" | "LANG" | "PATH" | "PWD" | "_" | "SHLVL" | "OLDPWD"), "leaked variable {v}");
    }
    let logs = String::from_utf8_lossy(&h.state.logs()).to_string();
    assert!(logs.contains("hello out") && logs.contains("oops err"), "{logs}");
    let tail = String::from_utf8_lossy(&r.output_tail).to_string();
    assert!(tail.contains("hello out") && tail.contains("oops err"), "{tail}");
    assert!(h.state.tokens.lock().iter().all(|t| t == "Bearer frt_test_token"));
    let hello = &h.state.hellos()[0];
    assert_eq!(hello.job_names, vec!["t.outputs"]);
    assert_eq!(hello.capacity, 2);
    assert!(hello.stats.as_ref().is_some_and(|s| s.mem_total > 0 && s.cpus >= 1));
    // the private directory is gone
    assert_eq!(std::fs::read_dir(h.state_dir()).unwrap().count(), 0);
    h.finish().await;
}

#[tokio::test]
async fn checkpoint_is_sent_when_it_changes() {
    let _g = SERIAL.lock().await;
    let Some(h) = start(|dir, user| {
        let p = script(dir, "cp.sh", "echo one > \"$FLOW_CHECKPOINT\"\nsleep 1\necho two > \"$FLOW_CHECKPOINT\"\nsleep 0.5\necho three > \"$FLOW_CHECKPOINT\"");
        job_toml(user, "t.cp", &p, "")
    })
    .await
    else {
        return;
    };
    h.state.heartbeat_ms.store(100, std::sync::atomic::Ordering::SeqCst);
    assign(&h, "01CP", "t.cp", 1, &[]);
    h.state.wait("the result", |s| !s.results().is_empty()).await;
    assert!(result_of(&h, "01CP").ok);
    let cps: Vec<String> = h.state.checkpoints().iter().map(|c| String::from_utf8_lossy(c).to_string()).collect();
    assert_eq!(cps, ["one\n", "two\n", "three\n"]);
    h.finish().await;
}

#[tokio::test]
async fn cancel_kills_the_whole_process_group_even_when_term_is_ignored() {
    let _g = SERIAL.lock().await;
    let Some(h) = start(|dir, user| {
        let pidfile = dir.join("child.pid");
        let body = format!("trap '' TERM\nsleep 300 &\necho $! > \"{}\"\necho started\nwhile true; do sleep 1; done", pidfile.display());
        let p = script(dir, "cancel.sh", &body);
        job_toml(user, "t.cancel", &p, "timeout = 600")
    })
    .await
    else {
        return;
    };
    assign(&h, "01CA", "t.cancel", 1, &[]);
    let child = read_pid(&h.path("child.pid")).await;
    h.state.wait("the first log", |s| String::from_utf8_lossy(&s.logs()).contains("started")).await;
    assert!(pid_alive(child));
    h.state
        .push(server_message::Msg::Cancel(CancelJob { job_id: "01CA".into(), lease: "lease-01CA".into(), reason: "test".into() }))
        .await;
    h.state.wait("the result", |s| !s.results().is_empty()).await;
    let r = result_of(&h, "01CA");
    assert!(!r.ok && r.no_retry && r.error == "cancelled", "{r:?}");
    wait_dead(child).await;
    h.finish().await;
}

#[tokio::test]
async fn timeout_kills_the_command_and_retries() {
    let _g = SERIAL.lock().await;
    let Some(h) = start(|dir, user| {
        let pidfile = dir.join("t.pid");
        let body = format!("sleep 300 &\necho $! > \"{}\"\nwait", pidfile.display());
        let p = script(dir, "slow.sh", &body);
        job_toml(user, "t.slow", &p, "timeout = 1")
    })
    .await
    else {
        return;
    };
    let t0 = std::time::Instant::now();
    assign(&h, "01TO", "t.slow", 1, &[]);
    let child = read_pid(&h.path("t.pid")).await;
    h.state.wait("the result", |s| !s.results().is_empty()).await;
    let r = result_of(&h, "01TO");
    assert!(!r.ok && !r.no_retry, "{r:?}");
    assert_eq!(r.error, "timed out after 1s");
    assert!(t0.elapsed() < Duration::from_secs(10));
    wait_dead(child).await;
    h.finish().await;
}

#[tokio::test]
async fn exit_codes_map_to_retry_or_no_retry() {
    let _g = SERIAL.lock().await;
    let Some(h) = start(|dir, user| {
        let exit = script(dir, "exit.sh", "exit \"$FLOW_PARAM_CODE\"");
        let sig = script(dir, "sig.sh", "kill -KILL $$");
        job_toml(user, "t.exit", &exit, "[job.params.code]\ntype = \"int\"\nmin = 0\nmax = 255\nrequired = true\n")
            + &job_toml(user, "t.sig", &sig, "")
    })
    .await
    else {
        return;
    };
    for (i, code) in ["0", "75", "64", "78", "3", "1"].iter().enumerate() {
        assign(&h, &format!("01E{i}"), "t.exit", i as u64 + 1, &[("code", code)]);
    }
    assign(&h, "01SIG", "t.sig", 20, &[]);
    h.state.wait("seven results", |s| s.results().len() == 7).await;
    let check = |id: &str, ok: bool, no_retry: bool| {
        let r = result_of(&h, id);
        assert_eq!((r.ok, r.no_retry), (ok, no_retry), "{id}: {r:?}");
        r
    };
    check("01E0", true, false);
    check("01E1", false, false);
    check("01E2", false, true);
    check("01E3", false, true);
    check("01E4", false, false);
    check("01E5", false, false);
    let sig = check("01SIG", false, false);
    assert!(sig.error.contains("signal 9"), "{}", sig.error);
    h.finish().await;
}

#[tokio::test]
async fn refusals_never_start_anything() {
    let _g = SERIAL.lock().await;
    let Some(h) = start(|dir, user| {
        let marker = dir.join("ran");
        let p = script(dir, "marker.sh", &format!("touch \"{}\"", marker.display()));
        let mut t = job_toml(
            user,
            "t.marker",
            &p,
            "[job.params.n]\ntype = \"string\"\npattern = '[0-9]+'\n[job.params.mode]\ntype = \"choice\"\nchoices = [\"a\", \"b\"]\n",
        );
        // a job whose user is somebody else: refused unless the worker runs as root
        if let Some(other) = other_user(user) {
            t += &job_toml(&other, "t.other", &p, "");
        }
        t
    })
    .await
    else {
        return;
    };
    let nobody_listed = other_user(&h.user).is_some();
    assign(&h, "01R1", "no.such.job", 1, &[]);
    assign(&h, "01R2", "t.marker", 2, &[("n", "12x")]);
    assign(&h, "01R3", "t.marker", 3, &[("n", "12"), ("surprise", "1")]);
    assign(&h, "01R4", "t.marker", 4, &[("mode", "c")]);
    let mut expected = 4;
    if nobody_listed {
        assign(&h, "01R5", "t.other", 5, &[]);
        expected = 5;
    }
    h.state.wait("the refusals", |s| s.results().len() == expected).await;
    for r in h.state.results() {
        assert!(!r.ok && r.no_retry && r.error.starts_with("refused: "), "{r:?}");
        assert!(!r.error.contains("12x"), "the value leaked into the error");
    }
    assert!(result_of(&h, "01R1").error.contains("not in this worker's worker.toml"));
    assert!(result_of(&h, "01R3").error.contains("unknown param 'surprise'"));
    assert!(!h.path("ran").exists(), "a refused job ran");
    // and an allowed one still works
    let mut ok = assignment("01OK", "t.marker", "lease-01OK", 9);
    ok.job.as_mut().unwrap().spec.as_mut().unwrap().params =
        HashMap::from([("n".to_string(), "7".to_string()), ("mode".to_string(), "a".to_string())]);
    h.state.assign_now(ok).await;
    h.state.wait("the allowed job", |s| s.results().iter().any(|r| r.job_id == "01OK")).await;
    assert!(result_of(&h, "01OK").ok);
    assert!(h.path("ran").exists());
    h.finish().await;
}

const TOKEN: &str = "ghs_TokenValueForTests0123456789";

/// An assignment for `name` that carries a GitHub token (and the spec's request for one).
fn token_assign(h: &Harness, id: &str, name: &str, fence: u64, token: &str, level: &str, asked: bool) {
    let mut a = assignment(id, name, &format!("lease-{id}"), fence);
    a.github_token = token.into();
    a.github_token_level = level.into();
    if asked {
        let spec = a.job.as_mut().unwrap().spec.as_mut().unwrap();
        spec.github_token = level.into();
        spec.github_token_repo = "Acme/app".into();
    }
    h.state.assign(a);
}

#[tokio::test]
async fn a_github_token_is_a_private_file_and_gone_after_the_job() {
    let _g = SERIAL.lock().await;
    let Some(h) = start(|dir, user| {
        let body = r#"
f="$FLOW_GITHUB_TOKEN_FILE"
{ echo "filemode=$(stat -c %a "$f")"; echo "fileowner=$(stat -c %U "$f")"
  echo "dirmode=$(stat -c %a "$(dirname "$f")")"; echo "dirowner=$(stat -c %U "$(dirname "$f")")"
  echo "path=$f"
  echo "content=$(cat "$f")"
  echo "argc=$#"
  echo "cmdline_has=$(tr '\0' ' ' < /proc/$$/cmdline | grep -c ghs_ || true)"
  echo "env_has=$(env | grep -c ghs_TokenValue || true)"
  echo "envfile=$(env | grep -c '^FLOW_GITHUB_TOKEN_FILE=' || true)"
} >> "$FLOW_OUTPUT"
echo "never printed"
"#;
        let p = script(dir, "tok.sh", body);
        job_toml(user, "t.tok", &p, "github_token = \"read\"")
    })
    .await
    else {
        return;
    };
    token_assign(&h, "01TK", "t.tok", 5, TOKEN, "read", true);
    h.state.wait("the result", |s| !s.results().is_empty()).await;
    let r = result_of(&h, "01TK");
    assert!(r.ok, "{r:?}");
    let o = &r.outputs;
    assert_eq!(o["filemode"], "600");
    assert_eq!(o["fileowner"], h.user, "the job user owns the file");
    assert_eq!(o["dirmode"], "700");
    assert_eq!(o["dirowner"], h.user);
    assert_eq!(o["content"], TOKEN);
    assert!(o["path"].starts_with(&h.state_dir().join("tok").display().to_string()) && o["path"].ends_with("01TK-5/github-token"), "{}", o["path"]);
    assert_eq!(o["argc"], "0");
    assert_eq!(o["cmdline_has"], "0", "the token is not in argv");
    assert_eq!(o["env_has"], "0", "the token is not in the environment");
    assert_eq!(o["envfile"], "1", "only the path is");
    // it is gone: the file, its directory, and nothing is left under the state directory
    assert!(!Path::new(&o["path"]).exists());
    let left: Vec<_> = std::fs::read_dir(h.state_dir().join("tok")).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(std::fs::read_dir(h.state_dir()).unwrap().count(), 1, "only the empty tok directory");
    // the worker never sent the value anywhere
    assert!(!String::from_utf8_lossy(&h.state.logs()).contains(TOKEN));
    assert!(!r.error.contains(TOKEN) && !String::from_utf8_lossy(&r.output_tail).contains(TOKEN));
    h.finish().await;
}

#[tokio::test]
async fn a_job_without_a_token_allowance_never_gets_one_and_the_level_is_capped() {
    let _g = SERIAL.lock().await;
    let Some(h) = start(|dir, user| {
        let marker = dir.join("ran");
        let p = script(dir, "marker.sh", &format!("touch \"{}\"\ntest -z \"$FLOW_GITHUB_TOKEN_FILE\"", marker.display()));
        job_toml(user, "t.none", &p, "") + &job_toml(user, "t.read", &p, "github_token = \"read\"")
    })
    .await
    else {
        return;
    };
    // a token for a job with no allowance, a write token for a read-only job, an unknown level, and a token the job
    // asked for that never came
    token_assign(&h, "01N1", "t.none", 1, TOKEN, "read", true);
    token_assign(&h, "01N2", "t.read", 2, TOKEN, "write", true);
    token_assign(&h, "01N3", "t.read", 3, TOKEN, "admin", true);
    {
        let mut a = assignment("01N4", "t.read", "lease-01N4", 4);
        a.job.as_mut().unwrap().spec.as_mut().unwrap().github_token = "read".into();
        h.state.assign(a);
    }
    h.state.wait("the refusals", |s| s.results().len() == 4).await;
    for r in h.state.results() {
        assert!(!r.ok && r.no_retry && r.error.starts_with("refused: "), "{r:?}");
        assert!(!r.error.contains(TOKEN));
    }
    assert!(result_of(&h, "01N1").error.contains("no github_token"));
    assert!(result_of(&h, "01N2").error.contains("allows at most read"));
    assert!(!h.path("ran").exists(), "a refused job ran");
    assert!(!h.state_dir().join("tok").exists() || std::fs::read_dir(h.state_dir().join("tok")).unwrap().count() == 0);
    // a job that asked for nothing and got nothing still runs, with no token variable
    h.state.assign_now(assignment("01N5", "t.none", "lease-01N5", 9)).await;
    h.state.wait("the plain job", |s| s.results().iter().any(|r| r.job_id == "01N5")).await;
    assert!(result_of(&h, "01N5").ok);
    assert!(h.path("ran").exists());
    h.finish().await;
}

#[tokio::test]
async fn the_token_directory_is_removed_when_the_job_is_cancelled() {
    let _g = SERIAL.lock().await;
    let Some(h) = start(|dir, user| {
        let p = script(dir, "wait.sh", "echo started\nwhile true; do sleep 1; done");
        job_toml(user, "t.wait", &p, "github_token = \"write\"\ntimeout = 600")
    })
    .await
    else {
        return;
    };
    token_assign(&h, "01WA", "t.wait", 1, TOKEN, "write", true);
    h.state.wait("the first log", |s| String::from_utf8_lossy(&s.logs()).contains("started")).await;
    let during: Vec<_> = std::fs::read_dir(h.state_dir().join("tok")).unwrap().collect();
    assert_eq!(during.len(), 1, "the token directory exists while the job runs");
    h.state
        .push(server_message::Msg::Cancel(CancelJob { job_id: "01WA".into(), lease: "lease-01WA".into(), reason: "test".into() }))
        .await;
    h.state.wait("the result", |s| !s.results().is_empty()).await;
    assert_eq!(std::fs::read_dir(h.state_dir().join("tok")).unwrap().count(), 0);
    h.finish().await;
}

#[tokio::test]
async fn stopping_lets_the_running_job_finish_first() {
    let _g = SERIAL.lock().await;
    let Some(h) = start(|dir, user| {
        let p = script(dir, "nap.sh", "echo napping\nsleep 1\necho \"done=yes\" >> \"$FLOW_OUTPUT\"");
        job_toml(user, "t.nap", &p, "")
    })
    .await
    else {
        return;
    };
    assign(&h, "01N", "t.nap", 1, &[]);
    h.state.wait("the job to start", |s| String::from_utf8_lossy(&s.logs()).contains("napping")).await;
    let state = Arc::clone(&h.state);
    h.finish().await; // returns only after the drain
    let results = state.results();
    assert_eq!(results.len(), 1);
    assert!(results[0].ok);
    assert_eq!(results[0].outputs["done"], "yes");
}
