//! Running one job: refusals, the private directory, the command (never a shell, never root), logs, checkpoint,
//! outputs, cancel and timeout.

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use radiance_flow_client::{Handler, JobCtx, JobResult};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};

use crate::config::{Config, JobConfig, TokenLevel};
use crate::outputs::{OUTPUTS_MAX, outputs_size, parse_outputs};
use crate::params::{Param, validate_params};
use crate::passwd::{User, current_ids};
use crate::scripts::{Follower, Launch, Launcher, Payload, ScriptRunner, Stopper, timeout_seconds};
use crate::{Result, err};

/// Logs go out every 500 ms or 8 KB.
const LOG_CHUNK: usize = 8 * 1024;
/// After the step's unit is gone, the journal follower is read until it has been quiet this long (journald batches
/// what `journalctl --follow` sees for up to 0.5 s, measured 0.1 to 0.5 s on ribs02)...
const JOURNAL_IDLE: Duration = Duration::from_millis(800);
/// ...and for at most this long, then it is killed.
const JOURNAL_DRAIN: Duration = Duration::from_millis(2500);
const LOG_EVERY: Duration = Duration::from_millis(500);
/// The result keeps the last 64 KB of the log.
const TAIL_MAX: usize = 64 * 1024;
/// Checkpoints are limited to 64 KB.
const CHECKPOINT_MAX: usize = 64 * 1024;
const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// What a command's exit means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    /// Failed; Flow may retry.
    Retry(String),
    /// Failed for good (sysexits 64..=78 except 75).
    Fail(String),
}

/// 0 is ok; 75 (`EX_TEMPFAIL`) and signals are retryable; the other sysexits (64..=78) are not; anything else retries.
pub fn classify_exit(code: Option<i32>, signal: Option<i32>) -> Outcome {
    match (code, signal) {
        (Some(0), _) => Outcome::Ok,
        (Some(75), _) => Outcome::Retry("exited with code 75 (temporary failure)".into()),
        (Some(c @ 64..=78), _) => Outcome::Fail(format!("exited with code {c}")),
        (Some(c), _) => Outcome::Retry(format!("exited with code {c}")),
        (None, Some(s)) => Outcome::Retry(format!("killed by signal {s}")),
        (None, None) => Outcome::Retry("ended without an exit status".into()),
    }
}

/// The identity of one attempt, for the `FLOW_*` variables.
#[derive(Debug, Clone)]
pub struct JobMeta {
    pub id: String,
    pub name: String,
    pub attempt: i32,
    pub fence: u64,
}

/// The files in the job's private directory.
#[derive(Debug, Clone)]
pub struct JobFiles {
    pub dir: PathBuf,
    pub payload: PathBuf,
    pub output: PathBuf,
    pub checkpoint: PathBuf,
    /// The private file that holds the job's GitHub token (`FLOW_GITHUB_TOKEN_FILE`), when it has one.
    pub github_token: Option<PathBuf>,
}

impl JobFiles {
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            payload: dir.join("payload"),
            output: dir.join("output"),
            checkpoint: dir.join("checkpoint"),
            github_token: None,
        }
    }
}

/// Exactly what will be spawned. Nothing from the parameters is in `args`.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The whole environment (the child starts empty).
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
}

/// Builds the command. With `setpriv` it is `setpriv --reuid --regid --init-groups -- <argv…>` (the worker runs as
/// root and the job as its user); without, `argv` runs directly. The parameters only go in the environment.
pub fn build_plan(
    job: &JobConfig,
    user: &User,
    params: &[Param],
    files: &JobFiles,
    meta: &JobMeta,
    setpriv: Option<&Path>,
    lang: &str,
) -> Prepared {
    let (program, args) = match setpriv {
        Some(sp) => {
            let mut a = vec![
                format!("--reuid={}", user.uid),
                format!("--regid={}", user.gid),
                "--init-groups".to_string(),
                "--".to_string(),
            ];
            a.extend(job.command.iter().cloned());
            (sp.to_path_buf(), a)
        }
        None => (PathBuf::from(&job.command[0]), job.command[1..].to_vec()),
    };
    let mut env: Vec<(String, String)> = vec![
        ("PATH".into(), PATH.into()),
        ("HOME".into(), user.home.clone()),
        ("LANG".into(), lang.to_string()),
    ];
    env.extend(job.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    env.push(("FLOW_JOB_ID".into(), meta.id.clone()));
    env.push(("FLOW_JOB_NAME".into(), meta.name.clone()));
    env.push(("FLOW_ATTEMPT".into(), meta.attempt.to_string()));
    env.push(("FLOW_FENCE".into(), meta.fence.to_string()));
    let mut json = serde_json::Map::new();
    for p in params {
        env.push((format!("FLOW_PARAM_{}", p.name.to_ascii_uppercase()), p.value.clone()));
        json.insert(p.name.clone(), p.json.clone());
    }
    env.push(("FLOW_PARAMS".into(), serde_json::Value::Object(json).to_string()));
    env.push(("FLOW_PAYLOAD_FILE".into(), files.payload.display().to_string()));
    env.push(("FLOW_OUTPUT".into(), files.output.display().to_string()));
    env.push(("FLOW_CHECKPOINT".into(), files.checkpoint.display().to_string()));
    // the token itself is never in the environment or argv: only the path of the private file that holds it
    if let Some(f) = &files.github_token {
        env.push(("FLOW_GITHUB_TOKEN_FILE".into(), f.display().to_string()));
    }
    let cwd = job.workdir.clone().unwrap_or_else(|| files.dir.clone());
    Prepared { program, args, env, cwd }
}

fn first_existing(paths: &[&str]) -> Option<PathBuf> {
    paths.iter().map(Path::new).find(|p| p.exists()).map(Path::to_path_buf)
}

fn refused(why: impl std::fmt::Display) -> JobResult {
    JobResult::Fail(format!("refused: {why}"), true)
}

/// The GitHub token a job may be given. `token` and `level` are what the assignment brought, `asked` is whether the
/// job's spec asked for one, and `allowed` is the job's `github_token` in worker.toml (the most it may get; `None`:
/// never any). The messages never contain the token.
fn token_for_job(token: &str, level: &str, asked: bool, allowed: Option<TokenLevel>) -> std::result::Result<Option<(String, TokenLevel)>, String> {
    if token.is_empty() {
        return if asked { Err("the job asked for a GitHub token but Flow sent none".into()) } else { Ok(None) };
    }
    let Some(allowed) = allowed else {
        return Err("this job may not have a GitHub token: its worker.toml entry has no github_token".into());
    };
    let Some(got) = TokenLevel::parse(level) else {
        return Err("the GitHub token Flow sent has no known level".into());
    };
    if got > allowed {
        return Err(format!("the GitHub token Flow sent is {} but worker.toml allows at most {}", got.as_str(), allowed.as_str()));
    }
    Ok(Some((token.to_owned(), got)))
}

/// A job's private token directory: removed when this is dropped, whatever way the job ended (result, timeout, cancel,
/// a dropped future).
struct TokenDir {
    dir: PathBuf,
}

impl TokenDir {
    fn file(&self) -> PathBuf {
        self.dir.join("github-token")
    }
}

impl Drop for TokenDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("cannot remove {}: {e}", self.dir.display());
        }
    }
}

/// `flow.artifacts` is the answer of an `upload-artifact` step after THIS worker stored its files (it holds the keys Flow
/// trusts). Any other job, script or allow-listed, could print the same line, so it is taken out of every other result.
pub fn strip_artifacts(job_name: &str, payload: &[u8], result: JobResult) -> JobResult {
    let JobResult::Ok(mut map) = result else { return result };
    let upload = job_name == crate::scripts::USES_JOB && matches!(Payload::parse(payload), Ok(Payload::Uses { step, .. }) if step == "upload-artifact");
    if !upload {
        map.remove(radiance_flow_proto::artifact_wire::OUTPUT_KEY);
    }
    JobResult::Ok(map)
}

/// Reads a file the job user controls: no symlinks, no FIFOs, at most `max` bytes (`None` when larger).
fn read_untrusted(path: &Path, max: usize) -> std::io::Result<Option<Vec<u8>>> {
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut buf = Vec::new();
    f.take(max as u64 + 1).read_to_end(&mut buf)?;
    Ok((buf.len() <= max).then_some(buf))
}

/// Runs the jobs of one `worker.toml`.
pub struct Worker {
    cfg: Config,
    users: HashMap<String, User>,
    uid: u32,
    state_dir: PathBuf,
    setpriv: Option<PathBuf>,
    chown: Option<PathBuf>,
    kill: PathBuf,
    lang: String,
    scripts: Option<ScriptRunner>,
}

impl Worker {
    pub fn new(cfg: Config, users: HashMap<String, User>) -> Result<Self> {
        Self::with_launcher(cfg, users, None)
    }

    /// Like [`Worker::new`], with another launcher for `[scripts]` steps (`None`: the real systemd sandbox). Tests use
    /// [`Launcher::Direct`]: no systemd, no root, no sandbox.
    pub fn with_launcher(cfg: Config, users: HashMap<String, User>, launcher: Option<Launcher>) -> Result<Self> {
        let (uid, _) = current_ids()?;
        let as_root = uid == 0;
        let setpriv = first_existing(&["/usr/bin/setpriv", "/bin/setpriv"]);
        if as_root && setpriv.is_none() {
            return Err(err("running as root needs /usr/bin/setpriv (util-linux) to switch to the job users"));
        }
        let kill = first_existing(&["/bin/kill", "/usr/bin/kill"]).ok_or_else(|| err("/bin/kill not found"))?;
        let state_dir = cfg.state_dir.clone().unwrap_or_else(|| {
            if as_root {
                PathBuf::from("/run/radiance-flow-worker")
            } else {
                std::env::temp_dir().join(format!("radiance-flow-worker-{uid}"))
            }
        });
        let lang = std::env::var("LANG").ok().filter(|l| !l.is_empty()).unwrap_or_else(|| "C.UTF-8".into());
        // a worker that was killed may have left token directories behind: nothing is running yet, so none is wanted
        let _ = std::fs::remove_dir_all(state_dir.join("tok"));
        let scripts = match cfg.scripts.as_ref().filter(|s| s.enabled) {
            Some(sc) => {
                let launcher = match launcher {
                    Some(l) => l,
                    None => Launcher::systemd()?,
                };
                Some(ScriptRunner::new(sc, &users, launcher, uid)?)
            }
            None => None,
        };
        Ok(Self {
            scripts,
            cfg,
            users,
            uid,
            state_dir,
            setpriv: as_root.then_some(setpriv).flatten(),
            chown: first_existing(&["/usr/bin/chown", "/bin/chown"]),
            kill,
            lang,
        })
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// Is `[scripts]` on?
    pub fn has_scripts(&self) -> bool {
        self.scripts.is_some()
    }

    /// Deletes script run folders idle for more than 24 h; returns their names.
    pub fn cleanup_scripts(&self) -> Vec<String> {
        self.scripts.as_ref().map(ScriptRunner::cleanup).unwrap_or_default()
    }

    /// The handler for `radiance_flow_client::Runner`.
    pub fn handler(self: &Arc<Self>) -> Handler {
        let me = Arc::clone(self);
        Arc::new(move |ctx| {
            let me = Arc::clone(&me);
            Box::pin(async move { me.run_job(&ctx).await })
        })
    }

    /// Runs one attempt to its result.
    pub async fn run_job(&self, ctx: &JobCtx) -> JobResult {
        let result = self.run_job_inner(ctx).await;
        match ctx.job().spec.as_ref() {
            Some(spec) => strip_artifacts(&spec.name, &spec.payload, result),
            None => result,
        }
    }

    async fn run_job_inner(&self, ctx: &JobCtx) -> JobResult {
        let Some(spec) = ctx.job().spec.as_ref() else {
            return refused("the job has no spec");
        };
        if spec.name == crate::scripts::RUN_JOB || spec.name == crate::scripts::USES_JOB {
            // script steps are never given a GitHub token
            if let Err(e) = token_for_job(ctx.github_token(), ctx.github_token_level(), !spec.github_token.is_empty(), None) {
                return refused(e);
            }
            return self.run_script(ctx, &spec.name, &spec.payload).await;
        }
        let Some(job) = self.cfg.job(&spec.name) else {
            return refused(format!("job {:?} is not in this worker's worker.toml", spec.name));
        };
        let token = match token_for_job(ctx.github_token(), ctx.github_token_level(), !spec.github_token.is_empty(), job.github_token) {
            Ok(t) => t,
            Err(e) => return refused(e),
        };
        let params = match validate_params(job, &spec.params) {
            Ok(p) => p,
            Err(e) => return refused(e),
        };
        let Some(user) = self.users.get(&job.user) else {
            return refused(format!("user {:?} is not resolved", job.user));
        };
        if self.setpriv.is_none() && user.uid != self.uid {
            return refused(format!(
                "the job's user {:?} is not the user this worker runs as; run the worker as root to switch users",
                job.user
            ));
        }
        if user.uid == 0 {
            return refused("jobs never run as root");
        }
        let job_id = ctx.job().id.clone();
        if job_id.is_empty() || !job_id.chars().all(|c| c.is_ascii_alphanumeric()) {
            return refused("the job id is not a plain ULID");
        }
        let meta = JobMeta { id: job_id.clone(), name: spec.name.clone(), attempt: ctx.attempt(), fence: ctx.fence() };
        let dir = self.state_dir.join(format!("{job_id}-{}", ctx.fence()));
        let files = JobFiles::in_dir(&dir);
        if let Err(e) = self.prepare_dir(&files, user, &spec.payload, ctx.checkpoint()).await {
            tracing::error!(job = %job_id, "cannot prepare the job directory: {e}");
            let _ = std::fs::remove_dir_all(&dir);
            return JobResult::Retry(format!("cannot prepare the job directory: {e}"));
        }
        let mut files = files;
        // the token's own private directory; removed when `token_dir` goes, on every path out of here
        let token_dir = match &token {
            Some((t, _)) => match self.write_token(user, &format!("{job_id}-{}", ctx.fence()), t).await {
                Ok(d) => {
                    files.github_token = Some(d.file());
                    Some(d)
                }
                Err(e) => {
                    tracing::error!(job = %job_id, "cannot write the GitHub token file: {e}");
                    let _ = std::fs::remove_dir_all(&dir);
                    return JobResult::Retry(format!("cannot write the GitHub token file: {e}"));
                }
            },
            None => None,
        };
        let plan = build_plan(job, user, &params, &files, &meta, self.setpriv.as_deref(), &self.lang);
        let result = self.supervise(ctx, job.timeout, plan, Some(&files.checkpoint), &files.output, Aux::default()).await;
        drop(token_dir);
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            tracing::warn!(job = %job_id, "cannot remove {}: {e}", dir.display());
        }
        result
    }

    /// A `flow.run` / `flow.uses` job: the script runner (`[scripts]`).
    async fn run_script(&self, ctx: &JobCtx, name: &str, payload: &[u8]) -> JobResult {
        let Some(runner) = &self.scripts else {
            return refused("[scripts] is not enabled on this worker");
        };
        let payload = match Payload::parse(payload) {
            Ok(p) => p,
            Err(e) => return refused(e),
        };
        if payload.job_name() != name {
            return refused(format!("the payload is a {:?} step but the job is {name}", payload.job_name()));
        }
        let job_id = ctx.job().id.clone();
        if job_id.is_empty() || !job_id.chars().all(|c| c.is_ascii_alphanumeric()) {
            return refused("the job id is not a plain ULID");
        }
        let layout = crate::scripts::Layout::new(&runner.cfg.work_root, payload.run_id(), &format!("{job_id}-{}", ctx.fence()))
            .with_cache(&runner.cfg, payload.repo(), payload.cache_readonly());
        let plan = payload.plan(&runner.cfg, &layout);
        let _active = runner.enter(payload.run_id());
        if let Err(e) = runner.prepare(&layout, &plan).await {
            tracing::error!(job = %job_id, "cannot prepare the run folder: {e}");
            runner.finish(&layout, &plan);
            return JobResult::Retry(format!("cannot prepare the run folder: {e}"));
        }
        let now = now_ms();
        let timeout_s = timeout_seconds(ctx.deadline_ms(), now);
        // RuntimeMaxSec is a backstop a few seconds after the worker's own timer, so the worker reports the timeout
        let Launch { program, args, env, cwd, stopper, follower } =
            runner.launch(&layout, &plan, timeout_s + self.cfg.kill_grace + 5);
        let prepared = Prepared { program, args, env, cwd };
        let result = self.supervise(ctx, timeout_s, prepared, None, &layout.output, Aux { stopper, follower }).await;
        let result = self.keep_artifacts(&payload, &layout.ws, result).await;
        runner.finish(&layout, &plan);
        result
    }

    /// After an `upload-artifact` step: copies its `.html` files to the artifact folder (docs/STEPS.md §10).
    async fn keep_artifacts(&self, payload: &Payload, ws: &Path, result: JobResult) -> JobResult {
        let Payload::Uses { step, pipeline, run_number, .. } = payload else { return result };
        if step != "upload-artifact" {
            return result;
        }
        let JobResult::Ok(map) = result else { return result };
        let Some(cfg) = self.cfg.artifacts.clone() else {
            return JobResult::Fail("this runner has no [artifacts] folder in worker.toml".into(), true);
        };
        let (pipeline, number, ws) = (pipeline.clone(), *run_number, ws.to_path_buf());
        let mut map: HashMap<String, String> = map;
        let done = tokio::task::spawn_blocking(move || crate::artifacts::store(&cfg, &pipeline, number, &ws, &mut map).map(|()| map)).await;
        match done {
            Ok(Ok(map)) => JobResult::Ok(map),
            Ok(Err(e)) => JobResult::Fail(e, true),
            Err(e) => JobResult::Retry(format!("artifact copy failed: {e}")),
        }
    }

    async fn prepare_dir(&self, files: &JobFiles, user: &User, payload: &[u8], checkpoint: &[u8]) -> Result<()> {
        let as_root = self.setpriv.is_some();
        // The parent must let the job user in (0711) but not list it; as the job's own user 0700 is enough.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(if as_root { 0o711 } else { 0o700 })
            .create(&self.state_dir)?;
        if files.dir.exists() {
            std::fs::remove_dir_all(&files.dir)?;
        }
        std::fs::DirBuilder::new().mode(0o700).create(&files.dir)?;
        for (path, data) in [(&files.payload, payload), (&files.output, &[][..]), (&files.checkpoint, checkpoint)] {
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
            std::io::Write::write_all(&mut f, data)?;
        }
        if as_root {
            let chown = self.chown.as_ref().ok_or_else(|| err("chown not found"))?;
            let status = Command::new(chown)
                .arg("-R")
                .arg(format!("{}:{}", user.uid, user.gid))
                .arg(&files.dir)
                .stdin(Stdio::null())
                .status()
                .await?;
            if !status.success() {
                return Err(err("chown of the job directory failed"));
            }
        }
        Ok(())
    }

    /// Writes a job's GitHub token to `<state_dir>/tok/<name>/github-token`: the directory 0700 and the file 0600, both
    /// the job user's. Nothing but the job user (and root) can read it, and it is not under the job's own directory.
    async fn write_token(&self, user: &User, name: &str, token: &str) -> Result<TokenDir> {
        let as_root = self.setpriv.is_some();
        let parent_mode = if as_root { 0o711 } else { 0o700 };
        std::fs::DirBuilder::new().recursive(true).mode(parent_mode).create(&self.state_dir)?;
        let parent = self.state_dir.join("tok");
        std::fs::DirBuilder::new().recursive(true).mode(parent_mode).create(&parent)?;
        // the umask may have narrowed it: the job user must be able to walk through to its own directory
        std::fs::set_permissions(&parent, std::os::unix::fs::PermissionsExt::from_mode(parent_mode))?;
        let dir = parent.join(name);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let guard = TokenDir { dir };
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(guard.file())?;
        std::io::Write::write_all(&mut f, token.as_bytes())?;
        drop(f);
        if as_root {
            let chown = self.chown.as_ref().ok_or_else(|| err("chown not found"))?;
            let status = Command::new(chown)
                .arg("-R")
                .arg(format!("{}:{}", user.uid, user.gid))
                .arg(&guard.dir)
                .stdin(Stdio::null())
                .status()
                .await?;
            if !status.success() {
                return Err(err("chown of the token directory failed"));
            }
        }
        Ok(guard)
    }

    /// `kill -<sig> -- -<pgid>`: no libc, no unsafe.
    async fn signal_group(&self, sig: &str, pgid: u32) {
        let r = Command::new(&self.kill)
            .arg(format!("-{sig}"))
            .arg("--")
            .arg(format!("-{pgid}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        match r {
            Ok(s) if s.success() => {}
            Ok(_) => tracing::debug!(pgid, sig, "kill found no process in the group"),
            Err(e) => tracing::warn!(pgid, sig, "cannot run kill: {e}"),
        }
    }

    /// `systemctl <args>` for a script step's transient unit. Best effort.
    async fn systemctl(&self, st: &Stopper, args: &[String]) {
        let r = Command::new(&st.systemctl)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        match r {
            Ok(s) if s.success() => {}
            Ok(_) => tracing::debug!(unit = %st.unit, ?args, "systemctl found no running unit"),
            Err(e) => tracing::warn!(unit = %st.unit, "cannot run systemctl: {e}"),
        }
    }

    /// Asks the command to stop: SIGTERM to its process group, or for a systemd unit `systemctl stop` (systemd-run
    /// itself is left alone so `--wait` returns when the unit is really gone).
    async fn terminate(&self, pgid: u32, stopper: Option<&Stopper>) {
        match stopper {
            Some(st) => self.systemctl(st, &st.stop_args()).await,
            None => self.signal_group("TERM", pgid).await,
        }
    }

    async fn kill_now(&self, pgid: u32, stopper: Option<&Stopper>) {
        if let Some(st) = stopper {
            self.systemctl(st, &st.kill_args()).await;
        }
        self.signal_group("KILL", pgid).await;
    }

    async fn supervise(
        &self,
        ctx: &JobCtx,
        timeout_s: u64,
        plan: Prepared,
        checkpoint: Option<&Path>,
        output: &Path,
        aux: Aux,
    ) -> JobResult {
        let Aux { stopper, follower } = aux;
        // The log follower starts first, so nothing the step prints can be missed. It is killed in every path out of
        // here (`kill_on_drop` covers an early return or a dropped future).
        let (log_tx, mut log_rx) = mpsc::channel::<Vec<u8>>(64);
        let mut journal: Option<Child> = None;
        if let Some(f) = &follower {
            let mut jc = Command::new(&f.program);
            jc.args(&f.args)
                .env_clear()
                .env("PATH", PATH)
                .current_dir("/")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0)
                .kill_on_drop(true);
            match jc.spawn() {
                Ok(mut c) => {
                    if let Some(o) = c.stdout.take() {
                        spawn_reader(o, log_tx.clone());
                    }
                    journal = Some(c);
                }
                Err(e) => {
                    tracing::error!(job = %ctx.job().id, "cannot start {}: {e}", f.program.display());
                    return JobResult::Retry(format!("cannot follow the step's log: {e}"));
                }
            }
        }
        let mut cmd = Command::new(&plan.program);
        cmd.args(&plan.args)
            .env_clear()
            .envs(plan.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&plan.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(job = %ctx.job().id, "cannot start {}: {e}", plan.program.display());
                return JobResult::Retry(format!("cannot start the command: {e}"));
            }
        };
        let Some(pgid) = child.id() else {
            return JobResult::Retry("the command ended before it could be watched".into());
        };
        if let Some(o) = child.stdout.take() {
            spawn_reader(o, log_tx.clone());
        }
        if let Some(e) = child.stderr.take() {
            spawn_reader(e, log_tx.clone());
        }
        drop(log_tx);

        let mut limit = Duration::from_secs(timeout_s);
        if ctx.deadline_ms() > 0 {
            let left = u64::try_from(ctx.deadline_ms()).unwrap_or(0).saturating_sub(now_ms());
            limit = limit.min(Duration::from_millis(left.max(1)));
        }
        let timeout = tokio::time::sleep(limit);
        let escalate = tokio::time::sleep(Duration::from_secs(365 * 86_400));
        let cancelled = ctx.cancelled();
        tokio::pin!(timeout, escalate, cancelled);
        let mut flush_tick = tokio::time::interval(LOG_EVERY);
        flush_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let beat = ctx.heartbeat_interval().clamp(Duration::from_millis(100), Duration::from_secs(30));
        let mut cp_tick = tokio::time::interval(beat);
        cp_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

        let mut pending: Vec<u8> = Vec::new();
        let mut tail: VecDeque<u8> = VecDeque::new();
        let mut cp = CpState { sent: ctx.checkpoint().to_vec(), seen: ctx.checkpoint().to_vec(), warned: false };
        let mut stop: Option<Stop> = None;
        let mut killed = false;
        let mut readers_done = false;

        let status: std::io::Result<ExitStatus> = loop {
            tokio::select! {
                s = child.wait() => break s,
                chunk = log_rx.recv(), if !readers_done => match chunk {
                    Some(c) => {
                        absorb(&mut tail, &mut pending, &c);
                        flush(ctx, &mut pending, false).await;
                    }
                    None => readers_done = true,
                },
                _ = flush_tick.tick() => flush(ctx, &mut pending, true).await,
                _ = cp_tick.tick() => if let Some(path) = checkpoint { sync_checkpoint(ctx, path, &mut cp, false).await },
                () = &mut cancelled, if stop.is_none() => {
                    tracing::info!(job = %ctx.job().id, "cancelled: SIGTERM to the process group");
                    stop = Some(Stop::Cancel);
                    self.terminate(pgid, stopper.as_ref()).await;
                    escalate.as_mut().reset(Instant::now() + Duration::from_secs(self.cfg.kill_grace));
                }
                () = &mut timeout, if stop.is_none() => {
                    tracing::warn!(job = %ctx.job().id, ?limit, "timed out: SIGTERM to the process group");
                    stop = Some(Stop::Timeout(limit));
                    self.terminate(pgid, stopper.as_ref()).await;
                    escalate.as_mut().reset(Instant::now() + Duration::from_secs(self.cfg.kill_grace));
                }
                () = &mut escalate, if stop.is_some() && !killed => {
                    killed = true;
                    self.kill_now(pgid, stopper.as_ref()).await;
                }
            }
        };

        // The command is gone. The journal follower never ends by itself: read it for a short drain (until it has been
        // quiet for `JOURNAL_IDLE`, at most `JOURNAL_DRAIN`), then kill it and wait for it, so it cannot hang the job.
        if let Some(mut j) = journal.take() {
            let end = Instant::now() + JOURNAL_DRAIN;
            loop {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                match tokio::time::timeout(left.min(JOURNAL_IDLE), log_rx.recv()).await {
                    Ok(Some(c)) => {
                        absorb(&mut tail, &mut pending, &c);
                        flush(ctx, &mut pending, false).await;
                    }
                    Ok(None) | Err(_) => break,
                }
            }
            let _ = j.start_kill();
            if tokio::time::timeout(Duration::from_secs(2), j.wait()).await.is_err() {
                tracing::warn!(job = %ctx.job().id, "journalctl did not exit after the kill");
            }
        }
        // Collect what it wrote; a grandchild that keeps the pipes open is killed.
        let mut lingering = false;
        while !readers_done {
            match tokio::time::timeout(Duration::from_secs(2), log_rx.recv()).await {
                Ok(Some(c)) => {
                    absorb(&mut tail, &mut pending, &c);
                    flush(ctx, &mut pending, false).await;
                }
                Ok(None) => readers_done = true,
                Err(_) => {
                    lingering = true;
                    break;
                }
            }
        }
        if lingering || stop.is_some() {
            self.kill_now(pgid, stopper.as_ref()).await;
        }
        while let Ok(c) = log_rx.try_recv() {
            absorb(&mut tail, &mut pending, &c);
        }
        flush(ctx, &mut pending, true).await;
        if let Some(path) = checkpoint {
            sync_checkpoint(ctx, path, &mut cp, true).await;
        }
        ctx.set_output_tail(tail.into_iter().collect());

        match (stop, status) {
            (Some(Stop::Timeout(d)), _) => JobResult::Retry(format!("timed out after {}s", d.as_secs())),
            (Some(Stop::Cancel), _) => JobResult::Fail("cancelled".into(), true),
            (None, Err(e)) => JobResult::Retry(format!("cannot wait for the command: {e}")),
            (None, Ok(s)) => match classify_exit(s.code(), s.signal()) {
                Outcome::Ok => collect_outputs(output),
                Outcome::Retry(e) => JobResult::Retry(e),
                Outcome::Fail(e) => JobResult::Fail(e, true),
            },
        }
    }
}

/// What only a systemd script step has: how to stop its unit, and the process that follows its log.
#[derive(Debug, Default)]
struct Aux {
    stopper: Option<Stopper>,
    follower: Option<Follower>,
}

#[derive(Debug, Clone, Copy)]
enum Stop {
    Cancel,
    Timeout(Duration),
}

/// Adds a chunk of log to the pending batch and to the output tail (the last `TAIL_MAX` bytes).
fn absorb(tail: &mut VecDeque<u8>, pending: &mut Vec<u8>, c: &[u8]) {
    tail.extend(c);
    let over = tail.len().saturating_sub(TAIL_MAX);
    tail.drain(..over);
    pending.extend_from_slice(c);
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn spawn_reader<R: AsyncRead + Unpin + Send + 'static>(mut r: R, tx: mpsc::Sender<Vec<u8>>) {
    tokio::spawn(async move {
        let mut buf = vec![0u8; LOG_CHUNK];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
}

/// Sends full 8 KB chunks; with `all`, whatever is pending too.
async fn flush(ctx: &JobCtx, pending: &mut Vec<u8>, all: bool) {
    while pending.len() >= LOG_CHUNK || (all && !pending.is_empty()) {
        let n = pending.len().min(LOG_CHUNK);
        let chunk: Vec<u8> = pending.drain(..n).collect();
        if ctx.write_log(&chunk).await.is_err() {
            // no stream: the tail still carries it
            pending.clear();
            return;
        }
    }
}

/// Sends the checkpoint file when it differs from what Flow has. A change must be seen twice in a row (one tick
/// apart) so a half-written file (truncated, not yet filled) is not sent; the final call sends at once.
async fn sync_checkpoint(ctx: &JobCtx, path: &Path, st: &mut CpState, last: bool) {
    match read_untrusted(path, CHECKPOINT_MAX) {
        Ok(Some(data)) => {
            if data != st.sent && (last || data == st.seen) && ctx.set_checkpoint(data.clone()).await.is_ok() {
                st.sent.clone_from(&data);
            }
            st.seen = data;
        }
        Ok(None) => {
            if !st.warned {
                st.warned = true;
                ctx.log("worker: FLOW_CHECKPOINT is over 64 KB; it was not saved");
            }
        }
        Err(e) => tracing::debug!("checkpoint file not readable: {e}"),
    }
}

/// What the checkpoint watcher remembers.
struct CpState {
    /// What Flow has.
    sent: Vec<u8>,
    /// The previous read.
    seen: Vec<u8>,
    warned: bool,
}

fn collect_outputs(path: &Path) -> JobResult {
    match read_untrusted(path, OUTPUTS_MAX * 4) {
        Ok(Some(bytes)) => {
            let map = parse_outputs(&String::from_utf8_lossy(&bytes));
            if outputs_size(&map) > OUTPUTS_MAX {
                return JobResult::Fail("outputs are over 64 KB".into(), true);
            }
            JobResult::Ok(map.into_iter().collect())
        }
        Ok(None) => JobResult::Fail("outputs are over 64 KB".into(), true),
        Err(e) => {
            tracing::warn!("FLOW_OUTPUT not readable: {e}");
            JobResult::Ok(HashMap::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_upload_artifact_step_keeps_flow_artifacts() {
        let out = || JobResult::Ok(HashMap::from([("flow.artifacts".to_string(), "[]".to_string()), ("x".to_string(), "1".to_string())]));
        let keys = |r: JobResult| match r {
            JobResult::Ok(m) => {
                let mut k: Vec<String> = m.into_keys().collect();
                k.sort();
                k
            }
            _ => panic!("not ok"),
        };
        let up = br#"{"kind":"uses","step":"upload-artifact","run_id":"r"}"#;
        let other = br#"{"kind":"uses","step":"tar","run_id":"r"}"#;
        let run = br#"{"kind":"run","script":"echo","run_id":"r"}"#;
        assert_eq!(keys(strip_artifacts("flow.uses", up, out())), ["flow.artifacts", "x"]);
        assert_eq!(keys(strip_artifacts("flow.uses", other, out())), ["x"]);
        assert_eq!(keys(strip_artifacts("flow.run", run, out())), ["x"]);
        // a run step cannot pass as an upload step by naming its job flow.uses with a run payload
        assert_eq!(keys(strip_artifacts("flow.uses", run, out())), ["x"]);
        // an allow-listed job and a garbled payload
        assert_eq!(keys(strip_artifacts("ribs.backup", b"{}", out())), ["x"]);
        assert_eq!(keys(strip_artifacts("flow.uses", b"nope", out())), ["x"]);
        assert!(matches!(strip_artifacts("flow.run", run, JobResult::Fail("x".into(), true)), JobResult::Fail(..)));
    }

    fn cfg() -> (JobConfig, User) {
        let c = Config::parse(
            r#"
url = "http://h:1"
token_file = "/t"
[[job]]
name = "ribs.backup"
command = ["/usr/local/bin/ribs-backup", "--quiet"]
user = "radmin"
workdir = "/srv/build"
env = { NICE = "19" }
[job.params.day]
type = "string"
pattern = '.*'
[job.params.level]
type = "int"
"#,
        )
        .unwrap();
        (c.jobs[0].clone(), User { name: "radmin".into(), uid: 1001, gid: 1002, home: "/home/radmin".into() })
    }

    fn params() -> Vec<Param> {
        let (job, _) = cfg();
        validate_params(
            &job,
            &HashMap::from([("day".into(), "2026-11-16 $(reboot); `x`".into()), ("level".into(), "3".into())]),
        )
        .unwrap()
    }

    fn meta() -> JobMeta {
        JobMeta { id: "01JOB".into(), name: "ribs.backup".into(), attempt: 2, fence: 99 }
    }

    #[test]
    fn systemd_run_wait_statuses_map_to_outcomes() {
        // `systemd-run --wait` exits with the unit's code; a unit killed by a signal or by RuntimeMaxSec gives 1, and a
        // failed spawn (bad USER=) 217: all retry. Only a unit's own sysexits 64..=78 (but 75) are final.
        for code in [1, 217] {
            assert!(matches!(classify_exit(Some(code), None), Outcome::Retry(_)), "{code}");
        }
        assert!(matches!(classify_exit(Some(75), None), Outcome::Retry(_)));
        assert!(matches!(classify_exit(Some(65), None), Outcome::Fail(_)));
        assert_eq!(classify_exit(Some(0), None), Outcome::Ok);
    }

    #[test]
    fn exit_codes() {
        assert_eq!(classify_exit(Some(0), None), Outcome::Ok);
        assert!(matches!(classify_exit(Some(75), None), Outcome::Retry(_)));
        for c in (64..=78).filter(|c| *c != 75) {
            assert!(matches!(classify_exit(Some(c), None), Outcome::Fail(_)), "{c}");
        }
        for c in [1, 2, 63, 79, 127, 255] {
            assert!(matches!(classify_exit(Some(c), None), Outcome::Retry(_)), "{c}");
        }
        assert_eq!(classify_exit(None, Some(9)), Outcome::Retry("killed by signal 9".into()));
        assert!(matches!(classify_exit(None, None), Outcome::Retry(_)));
    }

    #[test]
    fn no_param_value_is_ever_in_argv() {
        let (job, user) = cfg();
        let files = JobFiles::in_dir(Path::new("/run/x/job"));
        let secret = "2026-11-16 $(reboot); `x`";
        for setpriv in [None, Some(Path::new("/usr/bin/setpriv"))] {
            let p = build_plan(&job, &user, &params(), &files, &meta(), setpriv, "C.UTF-8");
            let argv: Vec<&str> = std::iter::once(p.program.to_str().unwrap()).chain(p.args.iter().map(String::as_str)).collect();
            for a in &argv {
                assert!(!a.contains(secret) && !a.contains("2026-11-16"), "{a}");
                assert_ne!(*a, "3");
            }
            let get = |k: &str| p.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            assert_eq!(get("FLOW_PARAM_DAY").as_deref(), Some(secret));
            assert_eq!(get("FLOW_PARAM_LEVEL").as_deref(), Some("3"));
            let json: serde_json::Value = serde_json::from_str(&get("FLOW_PARAMS").unwrap()).unwrap();
            assert_eq!(json["level"], 3);
            assert_eq!(json["day"], secret);
        }
    }

    #[test]
    fn user_switch_is_setpriv_without_a_shell() {
        let (job, user) = cfg();
        let files = JobFiles::in_dir(Path::new("/run/x/job"));
        let p = build_plan(&job, &user, &params(), &files, &meta(), Some(Path::new("/usr/bin/setpriv")), "C.UTF-8");
        assert_eq!(p.program, Path::new("/usr/bin/setpriv"));
        assert_eq!(
            p.args,
            ["--reuid=1001", "--regid=1002", "--init-groups", "--", "/usr/local/bin/ribs-backup", "--quiet"]
        );
        assert!(!p.args.iter().any(|a| a == "-c" || a.ends_with("sh")));
        let direct = build_plan(&job, &user, &params(), &files, &meta(), None, "C.UTF-8");
        assert_eq!(direct.program, Path::new("/usr/local/bin/ribs-backup"));
        assert_eq!(direct.args, ["--quiet"]);
    }

    #[test]
    fn environment_is_explicit() {
        let (job, user) = cfg();
        let files = JobFiles::in_dir(Path::new("/run/x/job"));
        let p = build_plan(&job, &user, &params(), &files, &meta(), None, "en_US.UTF-8");
        let get = |k: &str| p.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("PATH"), Some("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"));
        assert_eq!(get("HOME"), Some("/home/radmin"));
        assert_eq!(get("LANG"), Some("en_US.UTF-8"));
        assert_eq!(get("NICE"), Some("19"));
        assert_eq!(get("FLOW_JOB_ID"), Some("01JOB"));
        assert_eq!(get("FLOW_JOB_NAME"), Some("ribs.backup"));
        assert_eq!(get("FLOW_ATTEMPT"), Some("2"));
        assert_eq!(get("FLOW_FENCE"), Some("99"));
        assert_eq!(get("FLOW_PAYLOAD_FILE"), Some("/run/x/job/payload"));
        assert_eq!(get("FLOW_OUTPUT"), Some("/run/x/job/output"));
        assert_eq!(get("FLOW_CHECKPOINT"), Some("/run/x/job/checkpoint"));
        assert_eq!(p.cwd, Path::new("/srv/build"));
        let names: Vec<&str> = p.env.iter().map(|(k, _)| k.as_str()).collect();
        assert!(names.iter().all(|n| matches!(*n, "PATH" | "HOME" | "LANG" | "NICE") || n.starts_with("FLOW_")), "{names:?}");
    }

    #[test]
    fn the_token_allow_list_and_level_cap() {
        use TokenLevel::{Read, Write};
        let ok = |t: &str, l: &str, asked, allowed| token_for_job(t, l, asked, allowed);
        // no token and none asked: nothing happens
        assert_eq!(ok("", "", false, None), Ok(None));
        assert_eq!(ok("", "", false, Some(Read)), Ok(None));
        // asked but not sent
        assert!(ok("", "", true, Some(Write)).unwrap_err().contains("sent none"));
        // a token for a job whose worker.toml entry has no github_token: refused
        assert!(ok("ghs_x", "read", true, None).unwrap_err().contains("no github_token"));
        assert!(ok("ghs_x", "read", false, None).is_err());
        // the cap
        assert_eq!(ok("ghs_x", "read", true, Some(Read)), Ok(Some(("ghs_x".into(), Read))));
        assert_eq!(ok("ghs_x", "read", true, Some(Write)), Ok(Some(("ghs_x".into(), Read))));
        assert_eq!(ok("ghs_x", "write", true, Some(Write)), Ok(Some(("ghs_x".into(), Write))));
        assert!(ok("ghs_x", "write", true, Some(Read)).unwrap_err().contains("allows at most read"));
        assert!(ok("ghs_x", "admin", true, Some(Write)).is_err());
        assert!(ok("ghs_x", "", true, Some(Write)).is_err());
        // no message carries the token
        for allowed in [None, Some(Read), Some(Write)] {
            for level in ["read", "write", "admin", ""] {
                if let Err(e) = ok("ghs_SECRETVALUE", level, true, allowed) {
                    assert!(!e.contains("SECRETVALUE"), "{e}");
                }
            }
        }
    }

    #[test]
    fn the_token_is_only_a_file_path_in_the_environment() {
        let (job, user) = cfg();
        let mut files = JobFiles::in_dir(Path::new("/run/x/job"));
        let none = build_plan(&job, &user, &params(), &files, &meta(), None, "C.UTF-8");
        assert!(none.env.iter().all(|(k, _)| k != "FLOW_GITHUB_TOKEN_FILE"), "no token, no variable");
        files.github_token = Some(PathBuf::from("/run/x/tok/01JOB-99/github-token"));
        for setpriv in [None, Some(Path::new("/usr/bin/setpriv"))] {
            let p = build_plan(&job, &user, &params(), &files, &meta(), setpriv, "C.UTF-8");
            let get = |k: &str| p.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
            assert_eq!(get("FLOW_GITHUB_TOKEN_FILE"), Some("/run/x/tok/01JOB-99/github-token"));
            assert!(p.args.iter().all(|a| !a.contains("github-token") && !a.contains("tok/")));
            assert!(p.env.iter().filter(|(k, _)| k.contains("TOKEN")).count() == 1, "only the file variable has TOKEN in its name");
        }
    }

    #[test]
    fn a_token_dir_removes_itself_when_dropped() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("tok-1");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("github-token"), "x").unwrap();
        let t = TokenDir { dir: dir.clone() };
        assert_eq!(t.file(), dir.join("github-token"));
        drop(t);
        assert!(!dir.exists());
        // already gone is fine
        drop(TokenDir { dir });
    }

    #[test]
    fn untrusted_file_reads() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        std::fs::write(&f, "hello").unwrap();
        assert_eq!(read_untrusted(&f, 10).unwrap().unwrap(), b"hello");
        assert_eq!(read_untrusted(&f, 4).unwrap(), None);
        let link = d.path().join("l");
        std::os::unix::fs::symlink(&f, &link).unwrap();
        assert!(read_untrusted(&link, 10).is_err(), "symlinks are not followed");
        assert!(read_untrusted(d.path(), 10).is_err());
    }
}
