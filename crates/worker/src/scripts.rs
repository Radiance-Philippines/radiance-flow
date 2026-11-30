//! The script runner (`docs/STEPS.md` §2): `flow.run` (a bash, deno or lua script) and `flow.uses` (a compiled common
//! step) jobs, each run through `systemd-run` in a sandbox as an unprivileged user, in a per-run workspace.
//!
//! Nothing here pastes a value into a command line: the script is a file the worker writes, values reach it only
//! through the environment, and the argv is built as a `Vec<String>`, never a shell string.
//!
//! The launcher is pluggable ([`Launcher`]): [`Launcher::Systemd`] is the real sandbox, [`Launcher::Direct`] runs the
//! command as the worker's own user with no sandbox and exists so tests can run without systemd and without root.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use parking_lot::Mutex;
use serde::Deserialize;

use crate::config::ScriptsConfig;
use crate::passwd::User;
use crate::{Result, err};

/// The job name of a `run` step.
pub const RUN_JOB: &str = "flow.run";
/// The job name of a `uses` step.
pub const USES_JOB: &str = "flow.uses";
/// The longest script, in bytes.
pub const MAX_SCRIPT: usize = 1 << 20;
/// A run folder idle for longer than this is deleted.
pub const IDLE_MAX: Duration = Duration::from_secs(24 * 3600);
/// The timeout when the job carries no deadline.
pub const DEFAULT_TIMEOUT_S: u64 = 3600;
const MAX_ENV_VALUE: usize = 64 * 1024;
const MAX_ENV_TOTAL: usize = 256 * 1024;
const ACTIVE_MARKER: &str = ".active";

// ---- the payload ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shell {
    Bash,
    Deno,
    Lua,
}

impl Shell {
    fn ext(self) -> &'static str {
        match self {
            Self::Bash => "sh",
            Self::Deno => "ts",
            Self::Lua => "lua",
        }
    }
}

fn bash() -> Shell {
    Shell::Bash
}

/// What Flow puts in the payload of a `flow.run` / `flow.uses` job.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Payload {
    Run {
        #[serde(default = "bash")]
        shell: Shell,
        script: String,
        #[serde(default)]
        network: bool,
        #[serde(default)]
        env: BTreeMap<String, String>,
        run_id: String,
        /// `owner/name` of the run's repo: whose cache folder `$FLOW_CACHE_DIR` is. Empty for a pipeline without one.
        #[serde(default)]
        repo: String,
        /// Set by the server for a run whose source is untrusted (a pull request): the repo's cache is mounted
        /// read-only. Only the server's payload carries it; a step's `env` / `with` cannot reach it.
        #[serde(default)]
        cache_readonly: bool,
    },
    Uses {
        step: String,
        #[serde(default)]
        with: BTreeMap<String, String>,
        #[serde(default)]
        network: bool,
        #[serde(default)]
        env: BTreeMap<String, String>,
        run_id: String,
        /// The pipeline's name and the run's number: the folder an `upload-artifact` step's files go to.
        #[serde(default)]
        pipeline: String,
        #[serde(default)]
        run_number: i64,
        #[serde(default)]
        repo: String,
        #[serde(default)]
        cache_readonly: bool,
    },
}

fn valid_run_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn valid_env_key(s: &str) -> bool {
    let mut c = s.chars();
    s.len() <= 64
        && c.next().is_some_and(|f| f.is_ascii_uppercase() || f == '_')
        && c.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn valid_with_key(s: &str) -> bool {
    let mut c = s.chars();
    s.len() <= 64 && c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn valid_step_name(s: &str) -> bool {
    let mut c = s.chars();
    s.len() <= 41 && c.next().is_some_and(|f| f.is_ascii_lowercase()) && c.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

impl Payload {
    /// Parses and checks the payload bytes. Everything that reaches a path, an argv or the environment is checked.
    pub fn parse(bytes: &[u8]) -> std::result::Result<Self, String> {
        let p: Self = serde_json::from_slice(bytes).map_err(|e| format!("bad script payload: {e}"))?;
        p.check()?;
        Ok(p)
    }

    fn check(&self) -> std::result::Result<(), String> {
        if !valid_run_id(self.run_id()) {
            return Err("the payload's run_id must be 1-64 of letters, digits, _ and -".into());
        }
        let mut total = 0usize;
        for (k, v) in self.env() {
            if !valid_env_key(k) {
                return Err(format!("env name {k:?} must match ^[A-Z_][A-Z0-9_]{{0,63}}$"));
            }
            if k.starts_with("FLOW_") || k == "HOME" || k == "DENO_DIR" {
                return Err(format!("env name {k:?} is reserved for the worker"));
            }
            if v.contains(['\0', '\n']) || v.len() > MAX_ENV_VALUE {
                return Err(format!("env {k:?} has a NUL byte, a newline or is over {MAX_ENV_VALUE} bytes"));
            }
            total += k.len() + v.len();
        }
        match self {
            Self::Run { script, .. } => {
                if script.trim().is_empty() {
                    return Err("the script is empty".into());
                }
                if script.len() > MAX_SCRIPT || script.contains('\0') {
                    return Err(format!("the script has a NUL byte or is over {MAX_SCRIPT} bytes"));
                }
            }
            Self::Uses { step, with, .. } => {
                if !valid_step_name(step) {
                    return Err(format!("step name {step:?} must match ^[a-z][a-z0-9-]{{0,40}}$"));
                }
                let mut upper = HashSet::new();
                for (k, v) in with {
                    if !valid_with_key(k) {
                        return Err(format!("with key {k:?} must match ^[A-Za-z_][A-Za-z0-9_]{{0,63}}$"));
                    }
                    if !upper.insert(k.to_ascii_uppercase()) {
                        return Err(format!("with key {k:?} collides with another (they become FLOW_WITH_<KEY>)"));
                    }
                    if v.contains(['\0', '\n']) || v.len() > MAX_ENV_VALUE {
                        return Err(format!("with {k:?} has a NUL byte, a newline or is over {MAX_ENV_VALUE} bytes"));
                    }
                    total += k.len() + v.len();
                }
            }
        }
        if total > MAX_ENV_TOTAL {
            return Err(format!("the environment is over {MAX_ENV_TOTAL} bytes"));
        }
        Ok(())
    }

    pub fn run_id(&self) -> &str {
        match self {
            Self::Run { run_id, .. } | Self::Uses { run_id, .. } => run_id,
        }
    }

    /// The server marked this run's source untrusted (a pull request): its cache is read-only.
    pub fn cache_readonly(&self) -> bool {
        match self {
            Self::Run { cache_readonly, .. } | Self::Uses { cache_readonly, .. } => *cache_readonly,
        }
    }

    /// `owner/name` of the run's repo (empty when it has none).
    pub fn repo(&self) -> &str {
        match self {
            Self::Run { repo, .. } | Self::Uses { repo, .. } => repo,
        }
    }

    fn env(&self) -> &BTreeMap<String, String> {
        match self {
            Self::Run { env, .. } | Self::Uses { env, .. } => env,
        }
    }

    pub fn network(&self) -> bool {
        match self {
            Self::Run { network, .. } | Self::Uses { network, .. } => *network,
        }
    }

    /// The job name this payload belongs to.
    pub fn job_name(&self) -> &'static str {
        match self {
            Self::Run { .. } => RUN_JOB,
            Self::Uses { .. } => USES_JOB,
        }
    }
}

// ---- the folders ----

/// Where one step's files go. `<work_root>/<run_id>/ws` is shared by every step of the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub run: PathBuf,
    pub ws: PathBuf,
    pub home: PathBuf,
    pub deno: PathBuf,
    /// `$FLOW_OUTPUT` of this attempt.
    pub output: PathBuf,
    /// The step's environment for systemd's `EnvironmentFile=` (root-only, deleted when the step ends).
    pub envfile: PathBuf,
    /// `<job id>-<fence>`: names this attempt's unit and files.
    pub tag: String,
    /// The repo's persistent cache folder (`$FLOW_CACHE_DIR`), when `[scripts] cache_root` is set and the run has a repo.
    pub cache: Option<PathBuf>,
    /// `[scripts] cache_root`: hidden from the step except for its own repo's folder.
    pub cache_root: Option<PathBuf>,
    /// The cache is mounted read-only and `FLOW_CACHE_READONLY=1` is set (a pull request's untrusted code).
    pub cache_readonly: bool,
}

/// Where the steps' environment files live: tmpfs, root-only (0700). Not the run folder: on Fedora (systemd 259,
/// SELinux enforcing) PID 1 cannot read an `EnvironmentFile=` labelled `var_t` under /srv/build ("Failed to load
/// environment files: Permission denied", found on ribs02 by `real_sandbox`). On tmpfs secrets never touch a disk either.
pub const ENV_DIR: &str = "/run/radiance-flow-scripts";

impl Layout {
    pub fn new(work_root: &Path, run_id: &str, tag: &str) -> Self {
        let run = work_root.join(run_id);
        Self {
            ws: run.join("ws"),
            home: run.join("home"),
            deno: run.join("deno"),
            output: run.join(format!("out-{tag}")),
            envfile: Path::new(ENV_DIR).join(format!("{run_id}-{tag}.env")),
            run,
            tag: tag.to_owned(),
            cache: None,
            cache_root: None,
            cache_readonly: false,
        }
    }

    /// The layout with the cache folder of `repo` (when `cfg` has a cache and `repo` is a proper `owner/name`).
    #[must_use]
    pub fn with_cache(mut self, cfg: &ScriptsConfig, repo: &str, readonly: bool) -> Self {
        self.cache_readonly = readonly;
        self.cache = cfg.cache_dir(repo);
        self.cache_root = self.cache.as_ref().and(cfg.cache_root.clone());
        self
    }

    fn script(&self, shell: Shell) -> PathBuf {
        self.run.join(format!("step-{}.{}", self.tag, shell.ext()))
    }

    /// The systemd unit of this attempt.
    pub fn unit(&self) -> String {
        format!("flow-script-{}", self.tag)
    }
}

// ---- the step: command line and environment ----

/// What to run for one step, before it is wrapped in a launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepPlan {
    /// The command line, program first.
    pub command: Vec<String>,
    /// The whole environment of the command (the step's own, then the worker's).
    pub env: Vec<(String, String)>,
    pub network: bool,
    /// The script file to write, with its text.
    pub script: Option<(PathBuf, String)>,
}

const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn path_str(p: &Path) -> String {
    p.display().to_string()
}

impl Payload {
    /// The command line, environment and script file of this step.
    pub fn plan(&self, cfg: &ScriptsConfig, layout: &Layout) -> StepPlan {
        let mut env: Vec<(String, String)> = self.env().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        // a step may set its own PATH; HOME and the FLOW_* names are the worker's
        if !env.iter().any(|(k, _)| k == "PATH") {
            env.push(("PATH".into(), PATH.into()));
        }
        env.push(("HOME".into(), path_str(&layout.home)));
        env.push(("FLOW_OUTPUT".into(), path_str(&layout.output)));
        env.push(("FLOW_RUN_ID".into(), self.run_id().to_owned()));
        env.push(("FLOW_WORKSPACE".into(), path_str(&layout.ws)));
        if let Some(c) = &layout.cache {
            env.push(("FLOW_CACHE_DIR".into(), path_str(c)));
            if layout.cache_readonly {
                env.push(("FLOW_CACHE_READONLY".into(), "1".into()));
            }
        }
        match self {
            Self::Run { shell, script, network, env: step_env, .. } => {
                let file = layout.script(*shell);
                let command = match shell {
                    Shell::Bash => vec![
                        path_str(&cfg.shells.bash),
                        "--noprofile".into(),
                        "--norc".into(),
                        "-eo".into(),
                        "pipefail".into(),
                        path_str(&file),
                    ],
                    Shell::Deno => {
                        env.push(("DENO_DIR".into(), path_str(&layout.deno)));
                        // the step's own env names, plus the three names a script needs to find its output; the
                        // output file itself is the only thing outside the workspace that may be written
                        let mut names: Vec<&str> = step_env.keys().map(String::as_str).collect();
                        names.extend(["FLOW_OUTPUT", "FLOW_RUN_ID", "FLOW_WORKSPACE"]);
                        if layout.cache.is_some() {
                            names.push("FLOW_CACHE_DIR");
                            if layout.cache_readonly {
                                names.push("FLOW_CACHE_READONLY");
                            }
                        }
                        names.sort_unstable();
                        let cache = layout.cache.as_ref().map(|c| format!(",{}", path_str(c))).unwrap_or_default();
                        // a read-only cache is readable from deno but never writable
                        let cache_w = if layout.cache_readonly { String::new() } else { cache.clone() };
                        let mut c = vec![
                            path_str(&cfg.shells.deno),
                            "run".into(),
                            "--no-prompt".into(),
                            format!("--allow-read={}{cache}", path_str(&layout.ws)),
                            format!("--allow-write={},{}{cache_w}", path_str(&layout.ws), path_str(&layout.output)),
                        ];
                        if *network {
                            c.push("--allow-net".into());
                        }
                        c.push(format!("--allow-env={}", names.join(",")));
                        c.push(path_str(&file));
                        c
                    }
                    Shell::Lua => vec![path_str(&cfg.shells.lua), path_str(&file)],
                };
                StepPlan { command, env, network: *network, script: Some((file, script.clone())) }
            }
            Self::Uses { step, with, network, .. } => {
                for (k, v) in with {
                    env.push((format!("FLOW_WITH_{}", k.to_ascii_uppercase()), v.clone()));
                }
                StepPlan {
                    command: vec![path_str(&cfg.steps_bin), "step".into(), step.clone()],
                    env,
                    network: *network,
                    script: None,
                }
            }
        }
    }
}

/// The step's environment in systemd's `EnvironmentFile=` syntax: `NAME='value'`, single-quoted so nothing inside is
/// interpreted, with each `'` written as `'\''` (close, escaped quote, reopen). Values with a newline or NUL are
/// refused (the payload check already does).
pub fn environment_file(env: &[(String, String)]) -> std::result::Result<String, String> {
    let mut out = String::new();
    for (k, v) in env {
        if v.contains(['\0', '\n']) {
            return Err(format!("env {k:?} has a newline or NUL byte"));
        }
        out.push_str(k);
        out.push_str("='");
        out.push_str(&v.replace('\'', "'\\''"));
        out.push_str("'\n");
    }
    Ok(out)
}

/// The `journalctl` command line that follows a step's output (program first). It matches on `_SYSTEMD_UNIT`, which is
/// only what the unit itself wrote; `--unit=` would add systemd's own "Started" and "Deactivated" lines to the log.
/// The unit name is unique per attempt, so `--since` (whole seconds, `since_epoch`) is only a guard.
pub fn journalctl_argv(journalctl: &Path, unit: &str, since_epoch: u64) -> Vec<String> {
    vec![
        path_str(journalctl),
        "--follow".into(),
        "--output=cat".into(),
        "--no-tail".into(),
        "--all".into(),
        "--no-pager".into(),
        "--quiet".into(),
        format!("--since=@{since_epoch}"),
        format!("_SYSTEMD_UNIT={unit}.service"),
    ]
}

/// The exact `systemd-run` command line (program first). Environment values are not in it, and neither is `--setenv`:
/// they are in the step's `EnvironmentFile=` (root-only, read by PID 1), so neither `ps` nor `systemctl show` has them.
pub fn systemd_run_argv(
    systemd_run: &Path,
    cfg: &ScriptsConfig,
    user: &User,
    layout: &Layout,
    plan: &StepPlan,
    runtime_max_sec: u64,
) -> Vec<String> {
    let mut a: Vec<String> = vec![
        path_str(systemd_run),
        "--wait".into(),
        "--collect".into(),
        "--quiet".into(),
        format!("--unit={}", layout.unit()),
        format!("--uid={}", user.uid),
        format!("--gid={}", user.gid),
        format!("--working-directory={}", path_str(&layout.ws)),
    ];
    let mut props = vec![
        "PrivateTmp=yes".to_owned(),
        "ProtectSystem=strict".into(),
        "ProtectHome=yes".into(),
        match &layout.cache {
            Some(c) if !layout.cache_readonly => format!("ReadWritePaths={} {}", path_str(&layout.run), path_str(c)),
            _ => format!("ReadWritePaths={}", path_str(&layout.run)),
        },
        "NoNewPrivileges=yes".into(),
        "PrivateDevices=yes".into(),
        format!("MemoryMax={}", cfg.memory_max),
        format!("CPUQuota={}", cfg.cpu_quota),
        format!("TasksMax={}", cfg.tasks_max),
        format!("RuntimeMaxSec={runtime_max_sec}"),
        // No stdio fds are passed to PID 1 (`--pipe` would): from inside a hardened service the bus drops the
        // connection when a pipe owned by the service's domain comes along. The output goes to the journal and the
        // worker follows it with `journalctl` (see `journalctl_argv`).
        "StandardInput=null".into(),
        "StandardOutput=journal".into(),
        "StandardError=journal".into(),
    ];
    if let (Some(cache), Some(root)) = (&layout.cache, &layout.cache_root) {
        // the cache root is an empty read-only folder inside the sandbox; only this repo's folder is bound into it, so
        // a step can neither read nor write another repo's cache
        props.push(format!("TemporaryFileSystem={}:ro", path_str(root)));
        // a pull request's untrusted code only reads the cache: it cannot poison what later runs trust
        let bind = if layout.cache_readonly { "BindReadOnlyPaths" } else { "BindPaths" };
        props.push(format!("{bind}={}", path_str(cache)));
    }
    props.push(format!("EnvironmentFile={}", path_str(&layout.envfile)));
    if !plan.network {
        props.push("PrivateNetwork=yes".into());
    }
    for p in props {
        a.push("-p".into());
        a.push(p);
    }
    a.push("--".into());
    a.extend(plan.command.iter().cloned());
    a
}

// ---- launching ----

/// How a step is started.
#[derive(Debug, Clone)]
pub enum Launcher {
    /// The real thing: `systemd-run` as root; `systemctl` stops the unit on cancel and timeout.
    Systemd { systemd_run: PathBuf, systemctl: PathBuf, journalctl: PathBuf },
    /// No sandbox, no user switch: the command runs as the worker's own user. For tests only.
    Direct,
}

fn first_existing(paths: &[&str]) -> Option<PathBuf> {
    paths.iter().map(Path::new).find(|p| p.exists()).map(Path::to_path_buf)
}

impl Launcher {
    /// Finds `systemd-run`, `systemctl` and `journalctl`.
    pub fn systemd() -> Result<Self> {
        let systemd_run = first_existing(&["/usr/bin/systemd-run", "/bin/systemd-run"])
            .ok_or_else(|| err("[scripts] needs /usr/bin/systemd-run"))?;
        let systemctl = first_existing(&["/usr/bin/systemctl", "/bin/systemctl"])
            .ok_or_else(|| err("[scripts] needs /usr/bin/systemctl"))?;
        let journalctl = first_existing(&["/usr/bin/journalctl", "/bin/journalctl"])
            .ok_or_else(|| err("[scripts] needs /usr/bin/journalctl"))?;
        Ok(Self::Systemd { systemd_run, systemctl, journalctl })
    }
}

/// How to stop a step's transient unit.
#[derive(Debug, Clone)]
pub struct Stopper {
    pub systemctl: PathBuf,
    pub unit: String,
}

impl Stopper {
    /// `systemctl stop --no-block <unit>`: SIGTERM, then systemd's own SIGKILL timer.
    pub fn stop_args(&self) -> Vec<String> {
        vec!["stop".into(), "--no-block".into(), format!("{}.service", self.unit)]
    }

    /// `systemctl kill --signal=SIGKILL <unit>`.
    pub fn kill_args(&self) -> Vec<String> {
        vec!["kill".into(), "--signal=SIGKILL".into(), format!("{}.service", self.unit)]
    }
}

/// A process that follows the step's log (`journalctl`), started before the step so nothing is missed.
#[derive(Debug, Clone)]
pub struct Follower {
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// What to spawn.
#[derive(Debug, Clone)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub stopper: Option<Stopper>,
    pub follower: Option<Follower>,
}

/// Runs `flow.run` / `flow.uses` jobs.
#[derive(Debug, Clone)]
pub struct ScriptRunner {
    pub cfg: ScriptsConfig,
    pub user: User,
    pub launcher: Launcher,
    chown: Option<PathBuf>,
    find: Option<PathBuf>,
    active: Active,
}

impl ScriptRunner {
    /// Checks the user (root is always refused; with the systemd launcher so is the worker's own user, and the worker
    /// must be root) and finds what the launcher needs.
    pub fn new(cfg: &ScriptsConfig, users: &HashMap<String, User>, launcher: Launcher, own_uid: u32) -> Result<Self> {
        let user = users
            .get(&cfg.user)
            .ok_or_else(|| err(format!("[scripts]: user {:?} is not resolved", cfg.user)))?
            .clone();
        if user.uid == 0 {
            return Err(err("[scripts]: scripts never run as root"));
        }
        let chown = match &launcher {
            Launcher::Systemd { .. } => {
                if user.uid == own_uid {
                    return Err(err(format!(
                        "[scripts]: user {:?} is the user the worker runs as; use an unprivileged user of its own",
                        cfg.user
                    )));
                }
                if own_uid != 0 {
                    return Err(err("[scripts]: systemd-run --uid needs the worker to run as root"));
                }
                Some(first_existing(&["/usr/bin/chown", "/bin/chown"]).ok_or_else(|| err("chown not found"))?)
            }
            Launcher::Direct => None,
        };
        let find = first_existing(&["/usr/bin/find", "/bin/find"]);
        if cfg.cache_root.is_some() && find.is_none() {
            return Err(err("[scripts] cache_root needs /usr/bin/find"));
        }
        Ok(Self { cfg: cfg.clone(), user, launcher, chown, find, active: Active::default() })
    }

    /// The runs that have a step in flight (their folders are not cleaned up).
    pub fn enter(&self, run_id: &str) -> ActiveGuard {
        self.active.enter(run_id)
    }

    /// Deletes run folders idle for more than [`IDLE_MAX`]; returns their names.
    pub fn cleanup(&self) -> Vec<String> {
        let removed = cleanup_idle(&self.cfg.work_root, SystemTime::now(), IDLE_MAX, &self.active.ids());
        self.cleanup_caches();
        removed
    }

    /// Deletes the files of every repo cache not written for `cache_keep_days`, then the folders left empty.
    /// `find -delete` runs as the script user (never as root), so a symlink a step planted cannot point it elsewhere.
    pub fn cleanup_caches(&self) {
        let (Some(root), Some(find)) = (&self.cfg.cache_root, &self.find) else { return };
        for dir in cache_dirs(root) {
            let days = format!("+{}", self.cfg.cache_keep_days);
            let files = vec![path_str(&dir), "-xdev".into(), "-type".into(), "f".into(), "-mtime".into(), days, "-delete".into()];
            let empty = vec![path_str(&dir), "-xdev".into(), "-mindepth".into(), "1".into(), "-type".into(), "d".into(), "-empty".into(), "-delete".into()];
            for args in [files, empty] {
                let mut cmd = std::process::Command::new(find);
                cmd.args(&args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
                if matches!(self.launcher, Launcher::Systemd { .. }) {
                    std::os::unix::process::CommandExt::uid(&mut cmd, self.user.uid);
                    std::os::unix::process::CommandExt::gid(&mut cmd, self.user.gid);
                }
                if !cmd.status().is_ok_and(|st| st.success()) {
                    tracing::warn!("cache cleanup of {} failed", dir.display());
                }
            }
        }
    }

    /// Creates the run's folders (new ones belong to the script user) and this attempt's script and output files.
    pub async fn prepare(&self, layout: &Layout, plan: &StepPlan) -> Result<()> {
        let as_root = self.chown.is_some();
        std::fs::DirBuilder::new().recursive(true).mode(0o711).create(&self.cfg.work_root)?;
        // the run folder stays the worker's (the script user cannot add or swap entries in it); the folders the
        // script works in belong to the script user
        let mut new_dirs = Vec::new();
        for (dir, mode) in [(&layout.run, 0o711), (&layout.ws, 0o700), (&layout.home, 0o700), (&layout.deno, 0o700)] {
            match std::fs::DirBuilder::new().mode(mode).create(dir) {
                Ok(()) => {
                    if dir != &layout.run {
                        new_dirs.push(dir.clone());
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(err(format!("cannot create {}: {e}", dir.display()))),
            }
        }
        if let (Some(cache), Some(root)) = (&layout.cache, &layout.cache_root) {
            Self::prepare_cache(root, cache, &mut new_dirs)?;
        }
        touch(&layout.run);
        let write = |path: &Path, data: &[u8], mode: u32| -> std::io::Result<()> {
            let _ = std::fs::remove_file(path);
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(path)?;
            std::io::Write::write_all(&mut f, data)
        };
        if let Some((path, text)) = &plan.script {
            write(path, text.as_bytes(), 0o644)?;
        }
        write(&layout.output, b"", 0o600)?;
        if matches!(self.launcher, Launcher::Systemd { .. }) {
            // root's, mode 0600, in the root-only tmpfs folder ENV_DIR: only PID 1 reads it
            let text = environment_file(&plan.env).map_err(err)?;
            std::fs::create_dir_all(ENV_DIR)?;
            std::fs::set_permissions(ENV_DIR, std::fs::Permissions::from_mode(0o700))?;
            write(&layout.envfile, text.as_bytes(), 0o600)?;
        }
        if as_root {
            new_dirs.push(layout.output.clone());
            self.chown_to_user(&new_dirs).await?;
        }
        Ok(())
    }

    /// Creates `<cache_root>/<owner>/<name>` on demand: the two upper folders stay the worker's (mode 0711, so a step
    /// cannot add or swap entries there), the repo's own folder belongs to the script user (mode 0700).
    fn prepare_cache(root: &Path, cache: &Path, new_dirs: &mut Vec<PathBuf>) -> Result<()> {
        let owner = cache.parent().ok_or_else(|| err("the cache folder has no parent"))?;
        if !cache.starts_with(root) {
            return Err(err("the cache folder is outside cache_root"));
        }
        std::fs::DirBuilder::new().recursive(true).mode(0o711).create(owner).map_err(|e| err(format!("cannot create {}: {e}", owner.display())))?;
        match std::fs::DirBuilder::new().mode(0o700).create(cache) {
            Ok(()) => new_dirs.push(cache.to_path_buf()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(err(format!("cannot create {}: {e}", cache.display()))),
        }
        Ok(())
    }

    async fn chown_to_user(&self, paths: &[PathBuf]) -> Result<()> {
        let Some(chown) = &self.chown else { return Ok(()) };
        let status = tokio::process::Command::new(chown)
            .arg("-h")
            .arg(format!("{}:{}", self.user.uid, self.user.gid))
            .args(paths)
            .stdin(std::process::Stdio::null())
            .status()
            .await?;
        if status.success() { Ok(()) } else { Err(err("chown of the run folder failed")) }
    }

    /// Removes this attempt's script and output file, and marks the run as just used.
    pub fn finish(&self, layout: &Layout, plan: &StepPlan) {
        if let Some((path, _)) = &plan.script {
            let _ = std::fs::remove_file(path);
        }
        let _ = std::fs::remove_file(&layout.output);
        let _ = std::fs::remove_file(&layout.envfile);
        touch(&layout.run);
    }

    /// The process to spawn for `plan`. `timeout_s` becomes `RuntimeMaxSec` (a backstop for the worker's own timer).
    pub fn launch(&self, layout: &Layout, plan: &StepPlan, timeout_s: u64) -> Launch {
        match &self.launcher {
            Launcher::Systemd { systemd_run, systemctl, journalctl } => {
                let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                let argv = systemd_run_argv(systemd_run, &self.cfg, &self.user, layout, plan, timeout_s);
                Launch {
                    program: systemd_run.clone(),
                    args: argv[1..].to_vec(),
                    // the step's environment goes in the EnvironmentFile; systemd-run itself needs none
                    env: Vec::new(),
                    cwd: self.cfg.work_root.clone(),
                    stopper: Some(Stopper { systemctl: systemctl.clone(), unit: layout.unit() }),
                    follower: Some(Follower {
                        program: journalctl.clone(),
                        args: journalctl_argv(journalctl, &layout.unit(), since)[1..].to_vec(),
                    }),
                }
            }
            Launcher::Direct => Launch {
                program: PathBuf::from(&plan.command[0]),
                args: plan.command[1..].to_vec(),
                env: plan.env.clone(),
                cwd: layout.ws.clone(),
                stopper: None,
                follower: None,
            },
        }
    }
}

/// The repo cache folders under `root`: `<root>/<owner>/<name>`, real directories only (a symlink is skipped).
fn cache_dirs(root: &Path) -> Vec<PathBuf> {
    let dirs = |p: &Path| -> Vec<PathBuf> {
        let Ok(rd) = std::fs::read_dir(p) else { return Vec::new() };
        rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
    };
    dirs(root).iter().flat_map(|o| dirs(o)).collect()
}

/// Marks a run folder as used now (a file inside it that only the worker can write).
fn touch(run: &Path) {
    let _ = std::fs::write(run.join(ACTIVE_MARKER), b"");
}

// ---- cleanup ----

/// Which runs have a step in flight.
#[derive(Debug, Clone, Default)]
struct Active(Arc<Mutex<HashMap<String, usize>>>);

impl Active {
    fn enter(&self, run_id: &str) -> ActiveGuard {
        *self.0.lock().entry(run_id.to_owned()).or_default() += 1;
        ActiveGuard { map: Arc::clone(&self.0), run_id: run_id.to_owned() }
    }

    fn ids(&self) -> HashSet<String> {
        self.0.lock().keys().cloned().collect()
    }
}

/// Keeps a run's folder from being cleaned up while a step of it runs.
#[derive(Debug)]
pub struct ActiveGuard {
    map: Arc<Mutex<HashMap<String, usize>>>,
    run_id: String,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut m = self.map.lock();
        if let Some(n) = m.get_mut(&self.run_id) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.run_id);
            }
        }
    }
}

/// Deletes the run folders under `work_root` that have been idle for more than `max_idle` (the time of the last step
/// start or end, else the folder's own time), except the `keep` runs. Only plain directories named like a run id are
/// touched. Returns the names removed.
#[allow(clippy::implicit_hasher)]
pub fn cleanup_idle(work_root: &Path, now: SystemTime, max_idle: Duration, keep: &HashSet<String>) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(work_root) else { return Vec::new() };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !valid_run_id(&name) || keep.contains(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(md) = std::fs::symlink_metadata(&path) else { continue };
        if !md.is_dir() {
            continue;
        }
        let last = std::fs::metadata(path.join(ACTIVE_MARKER)).and_then(|m| m.modified()).or_else(|_| md.modified());
        let Ok(last) = last else { continue };
        if now.duration_since(last).is_ok_and(|idle| idle > max_idle) {
            match std::fs::remove_dir_all(&path) {
                Ok(()) => removed.push(name),
                Err(e) => tracing::warn!("cannot remove the idle run folder {}: {e}", path.display()),
            }
        }
    }
    removed
}

/// The seconds a step may run: what is left until the job's deadline (at least 1), else [`DEFAULT_TIMEOUT_S`].
pub fn timeout_seconds(deadline_ms: i64, now_ms: u64) -> u64 {
    match u64::try_from(deadline_ms) {
        Ok(d) if d > 0 => d.saturating_sub(now_ms).div_ceil(1000).max(1),
        _ => DEFAULT_TIMEOUT_S,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn cfg() -> ScriptsConfig {
        let c = Config::parse(
            "url = \"http://h:1\"\ntoken_file = \"/t\"\n[scripts]\nenabled = true\nuser = \"flowscript\"\nwork_root = \"/srv/build/flow-scripts\"\nsteps_bin = \"/opt/radiance-flow/radiance-flow\"\n",
        )
        .unwrap();
        c.scripts.unwrap()
    }

    fn user() -> User {
        User { name: "flowscript".into(), uid: 1500, gid: 1501, home: "/home/flowscript".into() }
    }

    fn payload(json: &str) -> Payload {
        Payload::parse(json.as_bytes()).unwrap()
    }

    fn layout() -> Layout {
        Layout::new(Path::new("/srv/build/flow-scripts"), "01RUN", "01JOB-7")
    }

    #[test]
    fn payload_run_parses() {
        let p = payload(r#"{"kind":"run","shell":"deno","script":"x","network":true,"env":{"A":"1"},"run_id":"01RUN"}"#);
        assert_eq!(
            p,
            Payload::Run {
                shell: Shell::Deno,
                script: "x".into(),
                network: true,
                env: [("A".to_owned(), "1".to_owned())].into(),
                run_id: "01RUN".into(),
                repo: String::new(),
                cache_readonly: false
            }
        );
        assert_eq!(p.job_name(), RUN_JOB);
        // shell, network and env default to bash, no network, nothing
        let d = payload(r#"{"kind":"run","script":"echo","run_id":"r"}"#);
        assert_eq!(d, Payload::Run { shell: Shell::Bash, script: "echo".into(), network: false, env: BTreeMap::new(), run_id: "r".into(), repo: String::new(), cache_readonly: false });
    }

    #[test]
    fn payload_uses_parses() {
        let p = payload(r#"{"kind":"uses","step":"wait-http","with":{"url":"u"},"network":false,"env":{},"run_id":"r1"}"#);
        assert_eq!(p.job_name(), USES_JOB);
        assert_eq!(p.run_id(), "r1");
        assert!(!p.network());
    }

    #[test]
    fn payload_refusals() {
        let bad = |j: &str| Payload::parse(j.as_bytes()).unwrap_err();
        assert!(bad("not json").contains("bad script payload"));
        assert!(bad(r#"{"kind":"zzz","run_id":"r"}"#).contains("bad script payload"));
        assert!(bad(r#"{"kind":"run","script":"x","shell":"python","run_id":"r"}"#).contains("bad script payload"));
        assert!(bad(r#"{"kind":"run","script":"x","run_id":"../x"}"#).contains("run_id"));
        assert!(bad(r#"{"kind":"run","script":"x","run_id":""}"#).contains("run_id"));
        assert!(bad(r#"{"kind":"run","script":"  ","run_id":"r"}"#).contains("empty"));
        assert!(bad(r#"{"kind":"run","script":"x","run_id":"r","env":{"lower":"1"}}"#).contains("env name"));
        assert!(bad(r#"{"kind":"run","script":"x","run_id":"r","env":{"FLOW_X":"1"}}"#).contains("reserved"));
        assert!(bad(r#"{"kind":"run","script":"x","run_id":"r","env":{"HOME":"1"}}"#).contains("reserved"));
        assert!(bad(r#"{"kind":"run","script":"x","run_id":"r","env":{"A":"a\u0000b"}}"#).contains("NUL"));
        assert!(bad(r#"{"kind":"uses","step":"../x","run_id":"r"}"#).contains("step name"));
        assert!(bad(r#"{"kind":"uses","step":"Tar","run_id":"r"}"#).contains("step name"));
        assert!(bad(r#"{"kind":"uses","step":"tar","with":{"a-b":"1"},"run_id":"r"}"#).contains("with key"));
        assert!(bad(r#"{"kind":"uses","step":"tar","with":{"a":"1","A":"2"},"run_id":"r"}"#).contains("collides"));
        let big = format!(r#"{{"kind":"run","script":"{}","run_id":"r"}}"#, "x".repeat(MAX_SCRIPT + 1));
        assert!(bad(&big).contains("over"));
    }

    #[test]
    fn layout_paths() {
        let l = layout();
        assert_eq!(l.run, Path::new("/srv/build/flow-scripts/01RUN"));
        assert_eq!(l.ws, Path::new("/srv/build/flow-scripts/01RUN/ws"));
        assert_eq!(l.unit(), "flow-script-01JOB-7");
        assert_eq!(l.script(Shell::Lua), Path::new("/srv/build/flow-scripts/01RUN/step-01JOB-7.lua"));
    }

    #[test]
    fn bash_command_and_env() {
        let p = payload(r#"{"kind":"run","script":"echo hi","env":{"SITE":"a b; $(x)"},"run_id":"01RUN"}"#);
        let plan = p.plan(&cfg(), &layout());
        assert_eq!(
            plan.command,
            ["/usr/bin/bash", "--noprofile", "--norc", "-eo", "pipefail", "/srv/build/flow-scripts/01RUN/step-01JOB-7.sh"]
        );
        assert_eq!(plan.script.as_ref().unwrap().1, "echo hi");
        assert!(!plan.network);
        let get = |k: &str| plan.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("SITE"), Some("a b; $(x)"));
        assert_eq!(get("HOME"), Some("/srv/build/flow-scripts/01RUN/home"));
        assert_eq!(get("FLOW_OUTPUT"), Some("/srv/build/flow-scripts/01RUN/out-01JOB-7"));
        assert_eq!(get("FLOW_RUN_ID"), Some("01RUN"));
        assert_eq!(get("FLOW_WORKSPACE"), Some("/srv/build/flow-scripts/01RUN/ws"));
        assert_eq!(get("PATH"), Some(PATH));
        assert_eq!(get("DENO_DIR"), None);
        let names: Vec<&str> = plan.env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names.len(), 6, "{names:?}");
        // a step may bring its own PATH
        let p2 = payload(r#"{"kind":"run","script":"x","env":{"PATH":"/opt/bin"},"run_id":"r"}"#);
        let env = p2.plan(&cfg(), &layout()).env;
        assert_eq!(env.iter().filter(|(k, _)| k == "PATH").count(), 1);
        assert!(env.contains(&("PATH".into(), "/opt/bin".into())));
    }

    #[test]
    fn deno_command_lines() {
        let off = payload(r#"{"kind":"run","shell":"deno","script":"x","env":{"B":"1","A":"2"},"run_id":"01RUN"}"#);
        let plan = off.plan(&cfg(), &layout());
        assert_eq!(
            plan.command,
            [
                "/usr/local/bin/deno",
                "run",
                "--no-prompt",
                "--allow-read=/srv/build/flow-scripts/01RUN/ws",
                "--allow-write=/srv/build/flow-scripts/01RUN/ws,/srv/build/flow-scripts/01RUN/out-01JOB-7",
                "--allow-env=A,B,FLOW_OUTPUT,FLOW_RUN_ID,FLOW_WORKSPACE",
                "/srv/build/flow-scripts/01RUN/step-01JOB-7.ts",
            ]
        );
        assert!(plan.env.contains(&("DENO_DIR".into(), "/srv/build/flow-scripts/01RUN/deno".into())));
        let on = payload(r#"{"kind":"run","shell":"deno","script":"x","network":true,"run_id":"01RUN"}"#);
        let c = on.plan(&cfg(), &layout()).command;
        assert!(c.contains(&"--allow-net".to_owned()));
        let net = c.iter().position(|a| a == "--allow-net").unwrap();
        assert!(c[net + 1].starts_with("--allow-env="));
    }

    #[test]
    fn lua_and_uses_command_lines() {
        let lua = payload(r#"{"kind":"run","shell":"lua","script":"x","run_id":"01RUN"}"#).plan(&cfg(), &layout());
        assert_eq!(lua.command, ["/usr/bin/lua", "/srv/build/flow-scripts/01RUN/step-01JOB-7.lua"]);
        let uses = payload(
            r#"{"kind":"uses","step":"checkout","with":{"repo":"o/r","sha":"abc","path":"."},"network":true,"env":{"GITHUB_TOKEN":"t"},"run_id":"01RUN"}"#,
        )
        .plan(&cfg(), &layout());
        assert_eq!(uses.command, ["/opt/radiance-flow/radiance-flow", "step", "checkout"]);
        assert!(uses.script.is_none());
        assert!(uses.network);
        let get = |k: &str| uses.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("FLOW_WITH_REPO"), Some("o/r"));
        assert_eq!(get("FLOW_WITH_SHA"), Some("abc"));
        assert_eq!(get("FLOW_WITH_PATH"), Some("."));
        assert_eq!(get("GITHUB_TOKEN"), Some("t"));
    }

    fn props(argv: &[String]) -> Vec<&str> {
        argv.windows(2).filter(|w| w[0] == "-p").map(|w| w[1].as_str()).collect()
    }

    #[test]
    fn systemd_run_argv_has_every_property() {
        let p = payload(r#"{"kind":"run","script":"x","env":{"SECRET":"s3cr3t"},"run_id":"01RUN"}"#);
        let plan = p.plan(&cfg(), &layout());
        let argv = systemd_run_argv(Path::new("/usr/bin/systemd-run"), &cfg(), &user(), &layout(), &plan, 600);
        assert_eq!(
            argv[..8],
            [
                "/usr/bin/systemd-run",
                "--wait",
                "--collect",
                "--quiet",
                "--unit=flow-script-01JOB-7",
                "--uid=1500",
                "--gid=1501",
                "--working-directory=/srv/build/flow-scripts/01RUN/ws",
            ]
        );
        assert_eq!(
            props(&argv),
            [
                "PrivateTmp=yes",
                "ProtectSystem=strict",
                "ProtectHome=yes",
                "ReadWritePaths=/srv/build/flow-scripts/01RUN",
                "NoNewPrivileges=yes",
                "PrivateDevices=yes",
                "MemoryMax=4G",
                "CPUQuota=200%",
                "TasksMax=1024",
                "RuntimeMaxSec=600",
                "StandardInput=null",
                "StandardOutput=journal",
                "StandardError=journal",
                "EnvironmentFile=/run/radiance-flow-scripts/01RUN-01JOB-7.env",
                "PrivateNetwork=yes",
            ]
        );
        // every -p is a pair, and no value of the environment is in the argv
        assert_eq!(argv.iter().filter(|a| *a == "-p").count(), 15);
        assert!(!argv.iter().any(|a| a == "--pipe" || a == "--pty"), "no stdio fd may go to PID 1");
        assert!(argv.iter().all(|a| !a.contains("s3cr3t") && !a.starts_with("--setenv")));
        // the command comes last, after `--`
        let dd = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(argv[dd + 1..], plan.command[..]);
    }

    fn cached_cfg() -> ScriptsConfig {
        let c = Config::parse(
            "url = \"http://h:1\"\ntoken_file = \"/t\"\n[scripts]\nenabled = true\nuser = \"flowscript\"\nwork_root = \"/srv/build/flow-scripts\"\nsteps_bin = \"/opt/radiance-flow/radiance-flow\"\ncache_root = \"/srv/build/flow-scripts-cache\"\n",
        )
        .unwrap();
        c.scripts.unwrap()
    }

    fn cached_layout(repo: &str) -> Layout {
        layout().with_cache(&cached_cfg(), repo, false)
    }

    #[test]
    fn the_cache_dir_is_per_repo_and_never_leaves_the_root() {
        let cfg = cached_cfg();
        assert_eq!(cfg.cache_dir("Radiance-Philippines/Board"), Some(PathBuf::from("/srv/build/flow-scripts-cache/radiance-philippines/board")));
        // case does not make a second folder
        assert_eq!(cfg.cache_dir("ACME/App"), cfg.cache_dir("acme/app"));
        assert_ne!(cfg.cache_dir("acme/app"), cfg.cache_dir("acme/other"));
        assert_ne!(cfg.cache_dir("acme/app"), cfg.cache_dir("other/app"));
        for bad in ["", "acme", "acme/", "/app", "../x", "acme/..", "./app", "acme/.git", "a/b/c", "a b/c", "acme/ap p", "acme/a;b", "acme/a\nb"] {
            assert_eq!(cfg.cache_dir(bad), None, "{bad:?}");
        }
        // no cache_root: no cache, whatever the repo
        assert_eq!(cfg_no_cache().cache_dir("acme/app"), None);
        assert_eq!(layout().with_cache(&cfg_no_cache(), "acme/app", false).cache, None);
    }

    fn cfg_no_cache() -> ScriptsConfig {
        cfg()
    }

    #[test]
    fn flow_cache_dir_is_in_the_step_env_only_with_a_cache() {
        let run = r#"{"kind":"run","script":"x","run_id":"01RUN","repo":"Acme/App"}"#;
        let p = payload(run);
        assert_eq!(p.repo(), "Acme/App");
        let get = |plan: &StepPlan, k: &str| plan.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let on = p.plan(&cached_cfg(), &cached_layout(p.repo()));
        assert_eq!(get(&on, "FLOW_CACHE_DIR").as_deref(), Some("/srv/build/flow-scripts-cache/acme/app"));
        // without [scripts] cache_root: unchanged
        let off = p.plan(&cfg(), &layout());
        assert_eq!(get(&off, "FLOW_CACHE_DIR"), None);
        // a run without a repo: none either
        let q = payload(r#"{"kind":"run","script":"x","run_id":"01RUN"}"#);
        assert_eq!(get(&q.plan(&cached_cfg(), &cached_layout(q.repo())), "FLOW_CACHE_DIR"), None);
        // a step may not set it itself
        assert!(Payload::parse(br#"{"kind":"run","script":"x","run_id":"r","env":{"FLOW_CACHE_DIR":"/etc"}}"#).unwrap_err().contains("reserved"));
        // a `uses` step gets it too
        let u = payload(r#"{"kind":"uses","step":"checkout","run_id":"01RUN","repo":"acme/app"}"#);
        assert_eq!(get(&u.plan(&cached_cfg(), &cached_layout(u.repo())), "FLOW_CACHE_DIR").as_deref(), Some("/srv/build/flow-scripts-cache/acme/app"));
    }

    #[test]
    fn deno_may_use_its_cache_folder_and_only_that() {
        let p = payload(r#"{"kind":"run","shell":"deno","script":"x","run_id":"01RUN","repo":"acme/app"}"#);
        let plan = p.plan(&cached_cfg(), &cached_layout("acme/app"));
        let c = &plan.command;
        assert!(c.contains(&"--allow-read=/srv/build/flow-scripts/01RUN/ws,/srv/build/flow-scripts-cache/acme/app".to_owned()), "{c:?}");
        assert!(c.iter().any(|a| a.starts_with("--allow-write=") && a.ends_with(",/srv/build/flow-scripts-cache/acme/app")), "{c:?}");
        assert!(c.contains(&"--allow-env=FLOW_CACHE_DIR,FLOW_OUTPUT,FLOW_RUN_ID,FLOW_WORKSPACE".to_owned()), "{c:?}");
        // without a cache: the old lists
        let plain = p.plan(&cfg(), &layout());
        assert!(plain.command.contains(&"--allow-read=/srv/build/flow-scripts/01RUN/ws".to_owned()));
    }

    #[test]
    fn the_sandbox_gets_its_repos_cache_and_hides_the_others() {
        let p = payload(r#"{"kind":"run","script":"x","run_id":"01RUN","repo":"Acme/App"}"#);
        let lay = cached_layout("Acme/App");
        let argv = systemd_run_argv(Path::new("/usr/bin/systemd-run"), &cached_cfg(), &user(), &lay, &p.plan(&cached_cfg(), &lay), 600);
        let pr = props(&argv);
        assert!(pr.contains(&"ReadWritePaths=/srv/build/flow-scripts/01RUN /srv/build/flow-scripts-cache/acme/app"), "{pr:?}");
        // the whole cache root is an empty read-only folder, and only this repo's folder is bound into it
        assert!(pr.contains(&"TemporaryFileSystem=/srv/build/flow-scripts-cache:ro"), "{pr:?}");
        assert!(pr.contains(&"BindPaths=/srv/build/flow-scripts-cache/acme/app"), "{pr:?}");
        let tmpfs = pr.iter().position(|x| x.starts_with("TemporaryFileSystem=")).unwrap();
        assert!(tmpfs < pr.iter().position(|x| x.starts_with("BindPaths=")).unwrap());
        assert_eq!(argv.iter().filter(|a| *a == "-p").count(), 17);
        // no repo, or no cache_root: the sandbox is exactly what it was
        for (c, l) in [(cached_cfg(), cached_layout("")), (cfg(), layout().with_cache(&cfg(), "acme/app", false))] {
            let argv = systemd_run_argv(Path::new("/usr/bin/systemd-run"), &c, &user(), &l, &p.plan(&c, &l), 600);
            assert!(props(&argv).contains(&"ReadWritePaths=/srv/build/flow-scripts/01RUN"));
            assert!(!props(&argv).iter().any(|x| x.starts_with("TemporaryFileSystem") || x.starts_with("BindPaths")));
            assert_eq!(props(&argv).len(), 15);
        }
    }

    #[test]
    fn a_pull_request_run_gets_its_repos_cache_read_only() {
        let push = payload(r#"{"kind":"run","script":"x","run_id":"01RUN","repo":"Acme/App","cache_readonly":false}"#);
        let pr = payload(r#"{"kind":"run","script":"x","run_id":"01RUN","repo":"Acme/App","cache_readonly":true}"#);
        let uses = payload(r#"{"kind":"uses","step":"tar","run_id":"01RUN","repo":"Acme/App","cache_readonly":true}"#);
        let absent = payload(r#"{"kind":"run","script":"x","run_id":"01RUN","repo":"Acme/App"}"#);
        assert!(!push.cache_readonly() && !absent.cache_readonly() && pr.cache_readonly() && uses.cache_readonly());
        let argv_of = |p: &Payload| {
            let lay = layout().with_cache(&cached_cfg(), p.repo(), p.cache_readonly());
            let a = systemd_run_argv(Path::new("/usr/bin/systemd-run"), &cached_cfg(), &user(), &lay, &p.plan(&cached_cfg(), &lay), 600);
            (props(&a).iter().map(|x| (*x).to_owned()).collect::<Vec<_>>(), p.plan(&cached_cfg(), &lay))
        };
        let (pp, ppl) = argv_of(&pr);
        assert!(pp.contains(&"ReadWritePaths=/srv/build/flow-scripts/01RUN".to_owned()), "{pp:?}");
        assert!(pp.contains(&"BindReadOnlyPaths=/srv/build/flow-scripts-cache/acme/app".to_owned()), "{pp:?}");
        assert!(pp.contains(&"TemporaryFileSystem=/srv/build/flow-scripts-cache:ro".to_owned()), "{pp:?}");
        assert!(!pp.iter().any(|x| x.starts_with("BindPaths=") || x.contains("flow-scripts-cache/acme/app") && x.starts_with("ReadWritePaths")), "{pp:?}");
        assert!(ppl.env.contains(&("FLOW_CACHE_READONLY".to_owned(), "1".to_owned())));
        assert!(ppl.env.contains(&("FLOW_CACHE_DIR".to_owned(), "/srv/build/flow-scripts-cache/acme/app".to_owned())));
        // push / manual / schedule: read-write, and no FLOW_CACHE_READONLY
        for p in [&push, &absent] {
            let (a, plan) = argv_of(p);
            assert!(a.contains(&"ReadWritePaths=/srv/build/flow-scripts/01RUN /srv/build/flow-scripts-cache/acme/app".to_owned()), "{a:?}");
            assert!(a.contains(&"BindPaths=/srv/build/flow-scripts-cache/acme/app".to_owned()), "{a:?}");
            assert!(!a.iter().any(|x| x.starts_with("BindReadOnlyPaths=")));
            assert!(!plan.env.iter().any(|(k, _)| k == "FLOW_CACHE_READONLY"));
        }
        // no cache at all: nothing changes, even for a pull request
        let lay = layout().with_cache(&cfg(), "acme/app", true);
        let a = systemd_run_argv(Path::new("/usr/bin/systemd-run"), &cfg(), &user(), &lay, &pr.plan(&cfg(), &lay), 600);
        assert_eq!(props(&a).len(), 15);
        assert!(!pr.plan(&cfg(), &lay).env.iter().any(|(k, _)| k.starts_with("FLOW_CACHE")));
        // deno: the pull request may read the cache folder, never write it
        let d = payload(r#"{"kind":"run","shell":"deno","script":"x","run_id":"01RUN","repo":"Acme/App","cache_readonly":true}"#);
        let lay = layout().with_cache(&cached_cfg(), d.repo(), true);
        let c = d.plan(&cached_cfg(), &lay).command;
        assert!(c.iter().any(|a| a.starts_with("--allow-read=") && a.ends_with(",/srv/build/flow-scripts-cache/acme/app")), "{c:?}");
        assert!(c.iter().any(|a| a.starts_with("--allow-write=") && !a.contains("flow-scripts-cache")), "{c:?}");
        assert!(c.iter().any(|a| a.starts_with("--allow-env=") && a.contains("FLOW_CACHE_READONLY")), "{c:?}");
    }

    #[test]
    fn a_step_cannot_choose_the_cache_trust_level() {
        // the env name is reserved, and `with` keys only become FLOW_WITH_*: neither reaches the payload field
        assert!(Payload::parse(br#"{"kind":"run","script":"x","run_id":"r","env":{"FLOW_CACHE_READONLY":"0"}}"#).unwrap_err().contains("reserved"));
        let u = payload(r#"{"kind":"uses","step":"tar","run_id":"r","repo":"Acme/App","cache_readonly":true,"with":{"cache_readonly":"false"}}"#);
        assert!(u.cache_readonly());
        let lay = layout().with_cache(&cached_cfg(), u.repo(), u.cache_readonly());
        let plan = u.plan(&cached_cfg(), &lay);
        assert_eq!(plan.env.iter().filter(|(k, _)| k == "FLOW_CACHE_READONLY").count(), 1);
        assert!(plan.env.contains(&("FLOW_WITH_CACHE_READONLY".to_owned(), "false".to_owned())));
    }

    #[test]
    fn prepare_creates_only_the_repos_folder_owned_by_the_script_user() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("cache");
        let cache = root.join("acme/app");
        let mut fresh = Vec::new();
        ScriptRunner::prepare_cache(&root, &cache, &mut fresh).unwrap();
        assert_eq!(fresh, [cache.clone()], "only the repo's own folder is chowned to the script user");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&root), mode(&root.join("acme")), mode(&cache)), (0o711, 0o711, 0o700));
        // existing folder (and its content) is left alone
        std::fs::write(cache.join("keep"), "1").unwrap();
        let mut again = Vec::new();
        ScriptRunner::prepare_cache(&root, &cache, &mut again).unwrap();
        assert!(again.is_empty() && cache.join("keep").is_file());
        // a folder outside the root is refused
        assert!(ScriptRunner::prepare_cache(&root, &d.path().join("elsewhere/x"), &mut Vec::new()).is_err());
    }

    #[test]
    fn cache_cleanup_removes_old_files_and_keeps_the_rest_and_other_folders_of_the_root() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("cache");
        let repo = root.join("acme/app");
        std::fs::create_dir_all(repo.join("tia/sub")).unwrap();
        std::fs::create_dir_all(repo.join("empty")).unwrap();
        std::fs::write(repo.join("tia/old.bin"), "o").unwrap();
        std::fs::write(repo.join("tia/sub/old2.bin"), "o").unwrap();
        std::fs::write(repo.join("new.bin"), "n").unwrap();
        let old = SystemTime::now() - Duration::from_secs(40 * 86400);
        for f in ["tia/old.bin", "tia/sub/old2.bin"] {
            std::fs::File::options().write(true).open(repo.join(f)).unwrap().set_modified(old).unwrap();
        }
        let mut cfg = cached_cfg();
        cfg.cache_root = Some(root.clone());
        let users: HashMap<String, User> = [("flowscript".to_owned(), user())].into();
        let me = users["flowscript"].uid;
        let r = ScriptRunner::new(&cfg, &users, Launcher::Direct, me).unwrap();
        r.cleanup_caches();
        assert!(!repo.join("tia/old.bin").exists() && !repo.join("tia/sub").exists() && !repo.join("tia").exists() && !repo.join("empty").exists());
        assert!(repo.join("new.bin").is_file(), "a recent file stays");
        assert!(repo.is_dir(), "the repo folder itself stays");
    }

    #[test]
    fn journalctl_argv_follows_the_unit() {
        let argv = journalctl_argv(Path::new("/usr/bin/journalctl"), "flow-script-01JOB-7", 1_700_000_000);
        assert_eq!(
            argv,
            [
                "/usr/bin/journalctl",
                "--follow",
                "--output=cat",
                "--no-tail",
                "--all",
                "--no-pager",
                "--quiet",
                "--since=@1700000000",
                "_SYSTEMD_UNIT=flow-script-01JOB-7.service",
            ]
        );
    }

    #[test]
    fn network_true_drops_private_network() {
        let p = payload(r#"{"kind":"uses","step":"checkout","network":true,"run_id":"01RUN"}"#);
        let plan = p.plan(&cfg(), &layout());
        let argv = systemd_run_argv(Path::new("/usr/bin/systemd-run"), &cfg(), &user(), &layout(), &plan, 60);
        assert!(!props(&argv).iter().any(|p| p.starts_with("PrivateNetwork")));
        assert_eq!(props(&argv).len(), 14);
        assert!(props(&argv).contains(&"RuntimeMaxSec=60"));
        let off = payload(r#"{"kind":"uses","step":"checkout","run_id":"01RUN"}"#).plan(&cfg(), &layout());
        let argv = systemd_run_argv(Path::new("/usr/bin/systemd-run"), &cfg(), &user(), &layout(), &off, 60);
        assert!(props(&argv).contains(&"PrivateNetwork=yes"));
    }

    #[test]
    fn custom_limits_reach_the_argv() {
        let mut c = cfg();
        c.memory_max = "512M".into();
        c.cpu_quota = "50%".into();
        c.tasks_max = 64;
        let plan = payload(r#"{"kind":"run","script":"x","run_id":"r"}"#).plan(&c, &layout());
        let argv = systemd_run_argv(Path::new("/usr/bin/systemd-run"), &c, &user(), &layout(), &plan, 5);
        let ps = props(&argv);
        assert!(ps.contains(&"MemoryMax=512M") && ps.contains(&"CPUQuota=50%") && ps.contains(&"TasksMax=64"));
    }

    /// systemd's parser for the value part of `NAME=value` lines, for the cases `environment_file` writes: unquoted
    /// text, `'...'` (literal), and a backslash escaping the next character outside quotes.
    fn systemd_parse(text: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for line in text.lines() {
            let (k, rest) = line.split_once('=').unwrap();
            let (mut v, mut quoted, mut esc) = (String::new(), false, false);
            for c in rest.chars() {
                if esc {
                    v.push(c);
                    esc = false;
                } else if quoted {
                    if c == '\'' {
                        quoted = false;
                    } else {
                        v.push(c);
                    }
                } else if c == '\\' {
                    esc = true;
                } else if c == '\'' {
                    quoted = true;
                } else {
                    v.push(c);
                }
            }
            assert!(!quoted && !esc);
            out.push((k.to_owned(), v));
        }
        out
    }

    #[test]
    fn environment_file_round_trips() {
        let env: Vec<(String, String)> = [
            ("A", "plain"),
            ("B", "with space  and\ttab"),
            ("C", "it's \"quoted\" 'twice'"),
            ("D", "$HOME ${X} `cmd` $(cmd) % #not-a-comment"),
            ("E", "back\\slash \\' end\\"),
            ("F", ""),
            ("G", "'"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
        let text = environment_file(&env).unwrap();
        assert_eq!(text.lines().count(), env.len());
        assert_eq!(systemd_parse(&text), env);
        assert!(environment_file(&[("A".into(), "a\nb".into())]).is_err());
        assert!(environment_file(&[("A".into(), "a\0b".into())]).is_err());
    }

    #[test]
    fn newline_values_are_refused_in_the_payload() {
        let bad = |j: &str| Payload::parse(j.as_bytes()).unwrap_err();
        assert!(bad(r#"{"kind":"run","script":"x","run_id":"r","env":{"A":"a\nb"}}"#).contains("newline"));
        assert!(bad(r#"{"kind":"uses","step":"tar","with":{"a":"a\nb"},"run_id":"r"}"#).contains("newline"));
    }

    #[test]
    fn stopper_args() {
        let s = Stopper { systemctl: "/usr/bin/systemctl".into(), unit: "flow-script-a-1".into() };
        assert_eq!(s.stop_args(), ["stop", "--no-block", "flow-script-a-1.service"]);
        assert_eq!(s.kill_args(), ["kill", "--signal=SIGKILL", "flow-script-a-1.service"]);
    }

    #[test]
    fn timeouts() {
        assert_eq!(timeout_seconds(0, 5), DEFAULT_TIMEOUT_S);
        assert_eq!(timeout_seconds(-1, 5), DEFAULT_TIMEOUT_S);
        assert_eq!(timeout_seconds(10_000, 4_000), 6);
        assert_eq!(timeout_seconds(10_001, 4_000), 7);
        assert_eq!(timeout_seconds(10_000, 20_000), 1);
    }

    #[test]
    fn runner_refuses_root_and_the_workers_own_user() {
        let c = cfg();
        let mk = |uid| HashMap::from([("flowscript".to_owned(), User { name: "flowscript".into(), uid, gid: 1, home: "/h".into() })]);
        let sys = Launcher::Systemd {
            systemd_run: "/usr/bin/systemd-run".into(),
            systemctl: "/usr/bin/systemctl".into(),
            journalctl: "/usr/bin/journalctl".into(),
        };
        if first_existing(&["/usr/bin/chown", "/bin/chown"]).is_some() {
            assert!(ScriptRunner::new(&c, &mk(0), sys.clone(), 0).unwrap_err().to_string().contains("root"));
            assert!(ScriptRunner::new(&c, &mk(1500), sys.clone(), 1500).unwrap_err().to_string().contains("runs as"));
            assert!(ScriptRunner::new(&c, &mk(1500), sys.clone(), 1000).unwrap_err().to_string().contains("run as root"));
            assert!(ScriptRunner::new(&c, &mk(1500), sys, 0).is_ok());
        }
        assert!(ScriptRunner::new(&c, &mk(0), Launcher::Direct, 1000).is_err());
        assert!(ScriptRunner::new(&c, &HashMap::new(), Launcher::Direct, 1000).is_err());
    }

    #[tokio::test]
    async fn workspace_is_shared_and_files_are_per_attempt() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = cfg();
        c.work_root = tmp.path().join("wr");
        let users = HashMap::from([("flowscript".to_owned(), user())]);
        let r = ScriptRunner::new(&c, &users, Launcher::Direct, 1000).unwrap();
        let p = payload(r#"{"kind":"run","script":"echo hi","run_id":"01RUN"}"#);
        let l1 = Layout::new(&c.work_root, "01RUN", "A-1");
        let plan1 = p.plan(&c, &l1);
        r.prepare(&l1, &plan1).await.unwrap();
        assert!(l1.ws.is_dir() && l1.home.is_dir() && l1.deno.is_dir());
        assert_eq!(c.work_root.join("01RUN/ws"), l1.ws);
        assert_eq!(std::fs::read_to_string(l1.script(Shell::Bash)).unwrap(), "echo hi");
        assert!(l1.output.is_file());
        std::fs::write(l1.ws.join("kept"), "x").unwrap();
        assert!(!l1.envfile.exists(), "the direct launcher passes env directly, no file");
        r.finish(&l1, &plan1);
        assert!(!l1.script(Shell::Bash).exists() && !l1.output.exists() && !l1.envfile.exists());
        // the second step of the same run sees the first one's workspace
        let l2 = Layout::new(&c.work_root, "01RUN", "B-1");
        r.prepare(&l2, &p.plan(&c, &l2)).await.unwrap();
        assert_eq!(std::fs::read_to_string(l2.ws.join("kept")).unwrap(), "x");
    }

    #[test]
    fn cleanup_removes_only_idle_run_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in ["old", "fresh", "busy", "not a run id", "x.y"] {
            std::fs::create_dir_all(root.join(d).join("ws")).unwrap();
            std::fs::write(root.join(d).join("ws/f"), "1").unwrap();
        }
        std::fs::write(root.join("plain-file"), "1").unwrap();
        std::os::unix::fs::symlink(root.join("fresh"), root.join("link")).unwrap();
        let keep: HashSet<String> = ["busy".to_owned()].into();
        // 25 h later every folder is idle, a 23 h-old one is not
        let later = SystemTime::now() + Duration::from_secs(25 * 3600);
        let mut removed = cleanup_idle(root, later, IDLE_MAX, &keep);
        removed.sort();
        assert_eq!(removed, ["fresh", "old"]);
        assert!(root.join("busy/ws/f").exists(), "a run with a step in flight stays");
        assert!(root.join("not a run id").exists() && root.join("x.y").exists(), "only run-id names are touched");
        assert!(root.join("plain-file").exists());
        let soon = SystemTime::now() + Duration::from_secs(23 * 3600);
        assert!(cleanup_idle(root, soon, IDLE_MAX, &HashSet::new()).is_empty(), "23 h is not idle");
        assert!(cleanup_idle(&root.join("missing"), later, IDLE_MAX, &keep).is_empty());
    }

    #[test]
    fn marker_keeps_a_used_run_alive() {
        let tmp = tempfile::tempdir().unwrap();
        let run = tmp.path().join("r1");
        std::fs::create_dir_all(&run).unwrap();
        touch(&run);
        let now = SystemTime::now();
        assert!(cleanup_idle(tmp.path(), now + Duration::from_secs(3600), IDLE_MAX, &HashSet::new()).is_empty());
        assert_eq!(cleanup_idle(tmp.path(), now + Duration::from_secs(25 * 3600), IDLE_MAX, &HashSet::new()), ["r1"]);
    }

    #[test]
    fn active_guard_counts() {
        let a = Active::default();
        let g1 = a.enter("r");
        let g2 = a.enter("r");
        assert!(a.ids().contains("r"));
        drop(g1);
        assert!(a.ids().contains("r"));
        drop(g2);
        assert!(a.ids().is_empty());
    }
}
