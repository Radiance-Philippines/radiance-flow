//! `worker.toml`: the local allow-list of jobs this machine runs.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::Deserialize;

use crate::passwd::{Passwd, User};
use crate::{Result, err};

const SHELLS: [&str; 8] = ["sh", "bash", "dash", "zsh", "ash", "ksh", "csh", "fish"];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// `http://host:port`, `https://host` or `unix:///path`.
    pub url: String,
    /// The runner token; must not be readable by group or other.
    pub token_file: PathBuf,
    /// Jobs at once.
    #[serde(default = "default_capacity")]
    pub capacity: usize,
    /// Per-job private directories live here (default `/run/radiance-flow-worker` as root, else under the temp dir).
    #[serde(default)]
    pub state_dir: Option<PathBuf>,
    /// Seconds between SIGTERM and SIGKILL when a job is cancelled or times out.
    #[serde(default = "default_kill_grace")]
    pub kill_grace: u64,
    /// Seconds running jobs get to finish when the worker is told to stop.
    #[serde(default = "default_drain")]
    pub drain: u64,
    #[serde(default, rename = "job")]
    pub jobs: Vec<JobConfig>,
    /// The script runner (`flow.run` and `flow.uses` jobs); see `docs/STEPS.md` §2.
    #[serde(default)]
    pub scripts: Option<ScriptsConfig>,
    /// Where `upload-artifact` files are kept and served from; see `docs/STEPS.md` §10.
    #[serde(default)]
    pub artifacts: Option<ArtifactsConfig>,
}

fn default_keep_days() -> i64 {
    30
}

/// `[artifacts]`: the folder the `upload-artifact` step's `.html` files go to, and the read-only listener Flow fetches
/// them from when someone opens one (the bytes stay on this machine).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactsConfig {
    /// `/srv/data/flow-artifacts`: `<root>/<pipeline>/<run number>/<name>.html`.
    pub root: PathBuf,
    /// `ip:port` to listen on (the mesh address). Without it nothing is served and Flow cannot show the files.
    #[serde(default)]
    pub listen: Option<String>,
    /// The shared secret Flow sends as `Authorization: Bearer`; 0600 like `token_file`. Required with `listen`.
    #[serde(default)]
    pub secret_file: Option<PathBuf>,
    /// Folders older than this many days are deleted (default 30).
    #[serde(default = "default_keep_days")]
    pub keep_days: i64,
}

impl ArtifactsConfig {
    fn validate(&self) -> Result<()> {
        if !plain_path(&self.root) || self.root == Path::new("/") {
            return Err(err("[artifacts] root must be an absolute path of letters, digits and / . _ - (not /)"));
        }
        if self.listen.is_some() && self.secret_file.is_none() {
            return Err(err("[artifacts] listen needs secret_file"));
        }
        if let Some(l) = &self.listen
            && l.parse::<std::net::SocketAddr>().is_err()
        {
            return Err(err(format!("[artifacts] listen {l:?} must look like 100.73.89.34:7421")));
        }
        if let Some(f) = &self.secret_file
            && !f.is_absolute()
        {
            return Err(err("[artifacts] secret_file must be an absolute path"));
        }
        if !(1..=3650).contains(&self.keep_days) {
            return Err(err("[artifacts] keep_days must be 1..=3650"));
        }
        Ok(())
    }
}

fn default_memory_max() -> String {
    "4G".into()
}
fn default_cpu_quota() -> String {
    "200%".into()
}
fn default_tasks_max() -> u32 {
    1024
}
fn default_cache_keep_days() -> i64 {
    30
}
fn default_bash() -> PathBuf {
    PathBuf::from("/usr/bin/bash")
}
fn default_deno() -> PathBuf {
    PathBuf::from("/usr/local/bin/deno")
}
fn default_lua() -> PathBuf {
    PathBuf::from("/usr/bin/lua")
}

/// `[scripts]`: pipelines' `run` and `uses` steps, run in a systemd sandbox as an unprivileged user.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptsConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Unprivileged. root and the worker's own user are refused.
    #[serde(default)]
    pub user: String,
    /// Per-run folders `<work_root>/<run_id>/ws` live here.
    #[serde(default)]
    pub work_root: PathBuf,
    /// `radiance-flow`, which runs `uses` steps as `<steps_bin> step <name>`.
    #[serde(default)]
    pub steps_bin: PathBuf,
    #[serde(default = "default_memory_max")]
    pub memory_max: String,
    #[serde(default = "default_cpu_quota")]
    pub cpu_quota: String,
    #[serde(default = "default_tasks_max")]
    pub tasks_max: u32,
    #[serde(default)]
    pub shells: ShellsConfig,
    /// A persistent cache for steps (docs/STEPS.md section 2.4): each repo gets `<cache_root>/<owner>/<name>/`, writable
    /// by its own steps only and exposed as `$FLOW_CACHE_DIR`. Unset: no cache and no `FLOW_CACHE_DIR`.
    #[serde(default)]
    pub cache_root: Option<PathBuf>,
    /// Files in a repo's cache not written for this many days are deleted (1..=365).
    #[serde(default = "default_cache_keep_days")]
    pub cache_keep_days: i64,
}

/// Absolute paths of the interpreters.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellsConfig {
    #[serde(default = "default_bash")]
    pub bash: PathBuf,
    #[serde(default = "default_deno")]
    pub deno: PathBuf,
    #[serde(default = "default_lua")]
    pub lua: PathBuf,
}

impl Default for ShellsConfig {
    fn default() -> Self {
        Self { bash: default_bash(), deno: default_deno(), lua: default_lua() }
    }
}

/// Paths that end up inside `-p ReadWritePaths=` and deno's comma-separated allow lists: no space, comma or quote.
fn plain_path(p: &Path) -> bool {
    p.is_absolute()
        && p.to_str().is_some_and(|s| {
            s.len() <= 200
                && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
                && !s.split('/').any(|seg| seg == "..")
        })
}

/// `owner/name` of a GitHub repo as one cache folder pair `owner/name` (lower case: GitHub names are not case
/// sensitive). `None` for anything else, `.`, `..` and hidden names included: the path never leaves the cache root.
pub fn cache_slug(repo: &str) -> Option<(String, String)> {
    let (o, n) = repo.split_once('/')?;
    let ok = |p: &str| {
        (1..=100).contains(&p.len()) && !p.starts_with('.') && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    (ok(o) && ok(n)).then(|| (o.to_ascii_lowercase(), n.to_ascii_lowercase()))
}

impl ScriptsConfig {
    /// The cache folder of `repo`, when a cache is configured and the repo name is a proper `owner/name`.
    pub fn cache_dir(&self, repo: &str) -> Option<PathBuf> {
        let root = self.cache_root.as_ref()?;
        let (o, n) = cache_slug(repo)?;
        Some(root.join(o).join(n))
    }

    fn validate(&self) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        if self.user.is_empty() {
            return Err(err("[scripts] user is required"));
        }
        if self.user == "root" || self.user == "0" {
            return Err(err("[scripts] user: scripts never run as root"));
        }
        if !plain_path(&self.work_root) || self.work_root == Path::new("/") {
            return Err(err("[scripts] work_root must be an absolute path of letters, digits and / . _ - (not /)"));
        }
        if !self.steps_bin.is_absolute() {
            return Err(err("[scripts] steps_bin must be an absolute path"));
        }
        if let Some(c) = &self.cache_root {
            if !plain_path(c) || c == Path::new("/") {
                return Err(err("[scripts] cache_root must be an absolute path of letters, digits and / . _ - (not /)"));
            }
            if c.starts_with(&self.work_root) || self.work_root.starts_with(c) {
                return Err(err("[scripts] cache_root and work_root must be separate folders (neither inside the other)"));
            }
            if !(1..=365).contains(&self.cache_keep_days) {
                return Err(err("[scripts] cache_keep_days must be 1..=365"));
            }
        }
        for (name, p) in [("bash", &self.shells.bash), ("deno", &self.shells.deno), ("lua", &self.shells.lua)] {
            if !p.is_absolute() {
                return Err(err(format!("[scripts.shells] {name} must be an absolute path")));
            }
        }
        let size_ok = self.memory_max == "infinity" || {
            let digits = self.memory_max.strip_suffix(['K', 'M', 'G', 'T']).unwrap_or(&self.memory_max);
            !digits.is_empty() && digits.len() <= 12 && digits.bytes().all(|b| b.is_ascii_digit())
        };
        if !size_ok {
            return Err(err(format!("[scripts] memory_max {:?} must look like 512M, 4G or infinity", self.memory_max)));
        }
        let pct_ok = self.cpu_quota.strip_suffix('%').is_some_and(|n| !n.is_empty() && n.len() <= 5 && n.bytes().all(|b| b.is_ascii_digit()) && n != "0");
        if !pct_ok {
            return Err(err(format!("[scripts] cpu_quota {:?} must look like 200%", self.cpu_quota)));
        }
        if self.tasks_max == 0 || self.tasks_max > 1_000_000 {
            return Err(err("[scripts] tasks_max must be 1..=1000000"));
        }
        Ok(())
    }
}

fn default_capacity() -> usize {
    1
}
fn default_kill_grace() -> u64 {
    10
}
fn default_drain() -> u64 {
    60
}
fn default_timeout() -> u64 {
    3600
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobConfig {
    pub name: String,
    /// argv; the first element is an absolute path and is executed directly.
    pub command: Vec<String>,
    /// Required. root (uid 0) is refused.
    pub user: String,
    /// Default: the job's private directory.
    #[serde(default)]
    pub workdir: Option<PathBuf>,
    /// Seconds; the worker kills the job after this even if Flow does not.
    #[serde(default = "default_timeout")]
    pub timeout: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub params: BTreeMap<String, ParamConfig>,
    /// The most this job may get from a pipeline step's `github_token`: `"read"` or `"write"`. Absent: the job never
    /// receives a GitHub token, and the worker refuses it if Flow sends one (docs/STEPS.md §8).
    #[serde(default)]
    pub github_token: Option<TokenLevel>,
}

/// A GitHub token's permission on repository contents. `Read` is less than `Write`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TokenLevel {
    Read,
    Write,
}

impl TokenLevel {
    /// `read` or `write`; anything else (including an empty text) is `None`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamType {
    String,
    Int,
    Bool,
    Choice,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamConfig {
    #[serde(rename = "type")]
    pub kind: ParamType,
    /// Regex, required for `string`; the whole value must match.
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
    #[serde(skip)]
    pub(crate) regex: Option<Regex>,
}

impl Config {
    /// Reads, checks the token file's mode and validates (users are resolved later, see [`Config::resolve_users`]).
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| err(format!("cannot read {}: {e}", path.display())))?;
        let cfg = Self::parse(&text).map_err(|e| err(format!("{}: {e}", path.display())))?;
        check_token_file(&cfg.token_file)?;
        Ok(cfg)
    }

    /// Parses and validates the text.
    pub fn parse(text: &str) -> Result<Self> {
        let mut cfg: Config = toml::from_str(text).map_err(|e| err(format!("invalid worker.toml: {e}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&mut self) -> Result<()> {
        if !(self.url.starts_with("http://") || self.url.starts_with("https://") || self.url.starts_with("unix:///")) {
            return Err(err(format!("url {:?} must start with http://, https:// or unix:///", self.url)));
        }
        if !self.token_file.is_absolute() {
            return Err(err("token_file must be an absolute path"));
        }
        if self.capacity == 0 || self.capacity > 256 {
            return Err(err("capacity must be 1..=256"));
        }
        if self.kill_grace == 0 {
            return Err(err("kill_grace must be at least 1 second"));
        }
        if let Some(d) = &self.state_dir
            && !d.is_absolute()
        {
            return Err(err("state_dir must be an absolute path"));
        }
        if let Some(a) = &self.artifacts {
            a.validate()?;
        }
        if let Some(scripts) = &self.scripts {
            scripts.validate()?;
        }
        let mut seen = std::collections::HashSet::new();
        for job in &mut self.jobs {
            if self.scripts.as_ref().is_some_and(|s| s.enabled) && matches!(job.name.as_str(), "flow.run" | "flow.uses") {
                return Err(err(format!("job {:?} is reserved for [scripts]", job.name)));
            }
            if !seen.insert(job.name.clone()) {
                return Err(err(format!("job {:?} is listed twice", job.name)));
            }
            job.validate().map_err(|e| err(format!("job {:?}: {e}", job.name)))?;
        }
        Ok(())
    }

    /// Resolves every job's user from passwd; unknown users and uid 0 are refused.
    pub fn resolve_users(&self, passwd: &Passwd) -> Result<HashMap<String, User>> {
        let mut users = HashMap::new();
        if let Some(sc) = self.scripts.as_ref().filter(|s| s.enabled) {
            let user = passwd
                .by_name(&sc.user)
                .ok_or_else(|| err(format!("[scripts]: user {:?} is not in /etc/passwd", sc.user)))?;
            if user.uid == 0 {
                return Err(err(format!("[scripts]: user {:?} has uid 0; scripts never run as root", sc.user)));
            }
            users.insert(sc.user.clone(), user.clone());
        }
        for job in &self.jobs {
            let user = passwd
                .by_name(&job.user)
                .ok_or_else(|| err(format!("job {:?}: user {:?} is not in /etc/passwd", job.name, job.user)))?;
            if user.uid == 0 {
                return Err(err(format!("job {:?}: user {:?} has uid 0; jobs never run as root", job.name, job.user)));
            }
            users.insert(job.user.clone(), user.clone());
        }
        Ok(users)
    }

    pub fn job(&self, name: &str) -> Option<&JobConfig> {
        self.jobs.iter().find(|j| j.name == name)
    }

    /// The jobs this worker takes: its `[[job]]` names, plus `flow.run` and `flow.uses` when `[scripts]` is enabled.
    pub fn job_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.jobs.iter().map(|j| j.name.clone()).collect();
        if self.scripts.as_ref().is_some_and(|s| s.enabled) {
            names.push(crate::scripts::RUN_JOB.to_owned());
            names.push(crate::scripts::USES_JOB.to_owned());
        }
        names
    }
}

fn ok_name(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':'))
}

fn ok_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|c| c.is_ascii_alphanumeric() || c == '_') && s.len() <= 64
}

impl JobConfig {
    fn validate(&mut self) -> Result<()> {
        if !ok_name(&self.name, 128) {
            return Err(err("the name may only use letters, digits and . _ - :"));
        }
        let Some(first) = self.command.first() else {
            return Err(err("command is empty"));
        };
        if !first.starts_with('/') {
            return Err(err(format!("command[0] must be an absolute path, got {first:?}")));
        }
        if self.command.iter().any(|a| a.contains('\0')) {
            return Err(err("command contains a NUL byte"));
        }
        let base = Path::new(first).file_name().and_then(|f| f.to_str()).unwrap_or("");
        if SHELLS.contains(&base) && self.command.iter().skip(1).any(|a| a.starts_with('-') && a.contains('c')) {
            return Err(err("jobs never run through a shell (`sh -c`); point command at the script itself"));
        }
        if self.user.is_empty() {
            return Err(err("user is required"));
        }
        if self.user == "root" || self.user == "0" {
            return Err(err("jobs never run as root"));
        }
        if let Some(w) = &self.workdir
            && !w.is_absolute()
        {
            return Err(err("workdir must be an absolute path"));
        }
        if self.timeout == 0 || self.timeout > 7 * 86_400 {
            return Err(err("timeout must be 1..=604800 seconds"));
        }
        for (k, v) in &self.env {
            if !ok_ident(k) {
                return Err(err(format!("env name {k:?} is not a valid variable name")));
            }
            if k.starts_with("FLOW_") {
                return Err(err(format!("env name {k:?}: FLOW_ names belong to the worker")));
            }
            if v.contains('\0') {
                return Err(err(format!("env {k:?} contains a NUL byte")));
            }
        }
        let mut upper = std::collections::HashSet::new();
        for (name, p) in &mut self.params {
            if !ok_ident(name) || name.starts_with('_') {
                return Err(err(format!("param name {name:?} must start with a letter and use letters, digits, _")));
            }
            if !upper.insert(name.to_ascii_uppercase()) {
                return Err(err(format!("param {name:?} collides with another param (names are upper-cased for FLOW_PARAM_)")));
            }
            p.validate().map_err(|e| err(format!("param {name:?}: {e}")))?;
        }
        Ok(())
    }
}

impl ParamConfig {
    fn validate(&mut self) -> Result<()> {
        match self.kind {
            ParamType::String => {
                let pat = self.pattern.as_deref().ok_or_else(|| err("type string needs a pattern"))?;
                let re = Regex::new(&format!("^(?:{pat})$")).map_err(|e| err(format!("bad pattern: {e}")))?;
                self.regex = Some(re);
            }
            ParamType::Choice => {
                if self.choices.is_empty() {
                    return Err(err("type choice needs choices"));
                }
            }
            ParamType::Int => {
                if let (Some(a), Some(b)) = (self.min, self.max)
                    && a > b
                {
                    return Err(err("min is above max"));
                }
            }
            ParamType::Bool => {}
        }
        Ok(())
    }
}

/// The token file must exist, be a regular file and not be readable by group or other.
pub fn check_token_file(path: &Path) -> Result<()> {
    let md = std::fs::metadata(path).map_err(|e| err(format!("cannot read token_file {}: {e}", path.display())))?;
    if !md.is_file() {
        return Err(err(format!("token_file {} is not a regular file", path.display())));
    }
    let mode = md.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(err(format!(
            "token_file {} is readable by group or other (mode {mode:o}); run: chmod 600 {}",
            path.display(),
            path.display()
        )));
    }
    Ok(())
}

/// Reads the token (trimmed), after the mode check.
pub fn read_token(path: &Path) -> Result<String> {
    check_token_file(path)?;
    let t = std::fs::read_to_string(path).map_err(|e| err(format!("cannot read token_file {}: {e}", path.display())))?;
    let t = t.trim().to_string();
    if t.is_empty() {
        return Err(err(format!("token_file {} is empty", path.display())));
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::OpenOptionsExt;

    /// deploy/ribs02/worker.posv3.toml (POS v3 staging jobs) is appended to ribs02's worker.toml as is.
    #[test]
    fn the_ribs02_posv3_staging_jobs_parse() {
        let text = format!("url = \"http://100.115.18.3:50052\"\ntoken_file = \"/etc/radiance-flow/worker.token\"\n{}", include_str!("../../../deploy/ribs02/worker.posv3.toml"));
        let c = Config::parse(&text).unwrap();
        let names: Vec<&str> = c.jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, ["posv3.stage.deploy", "posv3.stage.refresh", "posv3.stage.check"]);
        assert!(c.jobs.iter().all(|j| j.command[0] == "/opt/radiance-flow/flow-posv3"));
        let users: Vec<&str> = c.jobs.iter().map(|j| j.user.as_str()).collect();
        assert_eq!(users, ["ghrunner", "posv3stg", "posv3stg"], "the GitHub token's user downloads; posv3stg only starts units");
    }

    /// deploy/ribs02/worker.posv3-build.toml (POS v3 CI and release build, radiance-flow#26) is appended as is.
    #[test]
    fn the_ribs02_posv3_build_jobs_parse() {
        let text = format!("url = \"http://100.115.18.3:50052\"\ntoken_file = \"/etc/radiance-flow/worker.token\"\n{}", include_str!("../../../deploy/ribs02/worker.posv3-build.toml"));
        let c = Config::parse(&text).unwrap();
        let names: Vec<&str> = c.jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, ["posv3.fetch-ci", "posv3.ci", "posv3.fetch-release", "posv3.build", "posv3.push"]);
        assert!(c.jobs.iter().all(|j| j.command[0] == "/opt/radiance-flow/flow-posv3-build"));
        let modes: Vec<&str> = c.jobs.iter().map(|j| j.command[1].as_str()).collect();
        assert_eq!(modes, ["fetch-ci", "ci", "fetch-release", "build", "push"], "the mode is fixed in the command");
        assert!(c.jobs.iter().all(|j| j.command.len() == 2), "no other argument");
        // the user that can reach GitHub (posv3git: git and curl) never runs repo code; the one that runs it (posv3ci) has no token
        let users: Vec<&str> = c.jobs.iter().map(|j| j.user.as_str()).collect();
        assert_eq!(users, ["posv3git", "posv3ci", "posv3git", "posv3ci", "posv3git"]);
        let timeouts: Vec<u64> = c.jobs.iter().map(|j| j.timeout).collect();
        assert_eq!(timeouts, [600, 1800, 600, 2700, 600]);
        for j in &c.jobs {
            assert_eq!(j.params.keys().collect::<Vec<_>>(), ["sha"], "{}: only the sha parameter", j.name);
            assert_eq!(j.env.contains_key("POSV3_PHPUNIT_PHAR"), j.user == "posv3ci", "{}: the phar path is for the jobs that run PHPUnit", j.name);
        }
        // appended to the other ribs02 job files, as the real worker.toml is: the names stay unique
        let all = format!("{text}{}{}", include_str!("../../../deploy/ribs02/worker.posv3.toml"), include_str!("../../../deploy/ribs02/worker.site.toml"));
        assert_eq!(Config::parse(&all).unwrap().jobs.len(), 10);
    }

    /// `github_token` in the ribs02 job files: the most each job may be given (radiance-flow#28).
    #[test]
    fn the_ribs02_github_token_levels() {
        fn levels(file: &str) -> Vec<(String, &'static str)> {
            let text = format!("url = \"http://100.115.18.3:50052\"\ntoken_file = \"/etc/radiance-flow/worker.token\"\n{file}");
            Config::parse(&text).unwrap().jobs.iter().map(|j| (j.name.clone(), j.github_token.map_or("", TokenLevel::as_str))).collect()
        }
        let pair = |a: &str, b: &'static str| (a.to_owned(), b);
        assert_eq!(
            levels(include_str!("../../../deploy/ribs02/worker.posv3-build.toml")),
            [pair("posv3.fetch-ci", "read"), pair("posv3.ci", ""), pair("posv3.fetch-release", "read"), pair("posv3.build", ""), pair("posv3.push", "write")],
            "read for the fetches, write only for the push, nothing for the jobs that run repo code"
        );
        assert_eq!(
            levels(include_str!("../../../deploy/ribs02/worker.posv3.toml")),
            [pair("posv3.stage.deploy", "read"), pair("posv3.stage.refresh", ""), pair("posv3.stage.check", "")]
        );
        // site.build makes the GitHub Release (site-deploy release); site.deploy only downloads it
        assert_eq!(levels(include_str!("../../../deploy/ribs02/worker.site.toml")), [pair("site.build", "write"), pair("site.deploy", "read")]);
    }

    /// deploy/ribs02/worker.site.toml is appended to ribs02's worker.toml as is: it must stay valid.
    #[test]
    fn the_ribs02_site_jobs_parse() {
        let text = format!("url = \"http://100.115.18.3:50052\"\ntoken_file = \"/etc/radiance-flow/worker.token\"\n{}", include_str!("../../../deploy/ribs02/worker.site.toml"));
        let c = Config::parse(&text).unwrap();
        let names: Vec<&str> = c.jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, ["site.build", "site.deploy"]);
        assert!(c.jobs.iter().all(|j| j.user == "sitedeploy" && j.workdir.as_deref() == Some(std::path::Path::new("/srv/build/sitedeploy")) && j.command[0] == "/opt/radiance-flow/flow-site"));
    }

    #[test]
    fn github_token_level_is_read_or_write_and_absent_means_none() {
        let with = |extra: &str| {
            format!(
                "url = \"http://h:1\"\ntoken_file = \"/etc/t\"\n[[job]]\nname = \"a.b\"\ncommand = [\"/bin/x\"]\nuser = \"u\"\n{extra}\n"
            )
        };
        assert_eq!(Config::parse(&with("")).unwrap().jobs[0].github_token, None);
        assert_eq!(Config::parse(&with("github_token = \"read\"")).unwrap().jobs[0].github_token, Some(TokenLevel::Read));
        assert_eq!(Config::parse(&with("github_token = \"write\"")).unwrap().jobs[0].github_token, Some(TokenLevel::Write));
        for bad in ["\"admin\"", "\"\"", "\"Read\"", "true", "1"] {
            let e = Config::parse(&with(&format!("github_token = {bad}"))).unwrap_err().to_string();
            assert!(e.contains("github_token") || e.contains("variant") || e.contains("invalid"), "{bad}: {e}");
        }
        assert!(TokenLevel::Read < TokenLevel::Write);
        assert_eq!(TokenLevel::parse("write"), Some(TokenLevel::Write));
        assert_eq!(TokenLevel::parse(""), None);
    }

    const BASE: &str = r#"
url = "http://100.115.18.3:50052"
token_file = "/etc/radiance-flow/worker.token"
capacity = 2
[[job]]
name = "ribs.backup"
command = ["/usr/local/bin/ribs-backup", "--quiet"]
user = "radmin"
workdir = "/srv/build"
timeout = 3600
env = { NICE = "19" }
[job.params.day]
type = "string"
pattern = '^\d{4}-\d{2}-\d{2}$'
[job.params.level]
type = "choice"
choices = ["full", "incr"]
required = true
[[job]]
name = "ribs.sync"
command = ["/usr/bin/true"]
user = "radmin"
"#;

    fn with(job_extra: &str) -> String {
        format!("url = \"http://h:1\"\ntoken_file = \"/t\"\n[[job]]\nname=\"j\"\ncommand=[\"/bin/true\"]\nuser=\"u\"\n{job_extra}\n")
    }

    #[test]
    fn parses_the_documented_file() {
        let c = Config::parse(BASE).unwrap();
        assert_eq!(c.capacity, 2);
        assert_eq!(c.jobs.len(), 2);
        let j = c.job("ribs.backup").unwrap();
        assert_eq!(j.command, ["/usr/local/bin/ribs-backup", "--quiet"]);
        assert_eq!(j.timeout, 3600);
        assert_eq!(j.env["NICE"], "19");
        assert!(j.params["level"].required);
        assert!(j.params["day"].regex.is_some());
        assert_eq!(c.job("ribs.sync").unwrap().timeout, 3600);
        assert_eq!((c.kill_grace, c.drain), (10, 60));
        assert_eq!(c.job_names(), ["ribs.backup", "ribs.sync"]);
    }

    #[test]
    fn refuses_root() {
        for u in ["root", "0"] {
            let e = Config::parse(&BASE.replace("user = \"radmin\"\nworkdir", &format!("user = \"{u}\"\nworkdir"))).unwrap_err();
            assert!(e.to_string().contains("root"), "{e}");
        }
        // uid 0 under another name is caught when users are resolved
        let c = Config::parse(&with("")).unwrap();
        let pw = Passwd::parse("u:x:0:0::/root:/bin/sh\n");
        assert!(c.resolve_users(&pw).unwrap_err().to_string().contains("uid 0"));
        let ok = Passwd::parse("u:x:1000:1000::/home/u:/bin/sh\n");
        assert_eq!(c.resolve_users(&ok).unwrap()["u"].uid, 1000);
        assert!(c.resolve_users(&Passwd::default()).unwrap_err().to_string().contains("not in /etc/passwd"));
    }

    #[test]
    fn refuses_relative_command_and_shell_c() {
        let e = Config::parse(&BASE.replace("/usr/bin/true", "true")).unwrap_err();
        assert!(e.to_string().contains("absolute"), "{e}");
        let e = Config::parse(&with("").replace("[\"/bin/true\"]", "[\"/bin/sh\", \"-c\", \"echo hi\"]")).unwrap_err();
        assert!(e.to_string().contains("shell"), "{e}");
        let e = Config::parse(&with("").replace("[\"/bin/true\"]", "[]")).unwrap_err();
        assert!(e.to_string().contains("empty"), "{e}");
    }

    #[test]
    fn refuses_other_mistakes() {
        for (snippet, needle) in [
            ("timeout = 0", "timeout"),
            ("workdir = \"rel\"", "workdir"),
            ("env = { FLOW_X = \"1\" }", "FLOW_"),
            ("env = { \"A B\" = \"1\" }", "variable name"),
            ("[job.params.x]\ntype = \"string\"", "pattern"),
            ("[job.params.x]\ntype = \"string\"\npattern = \"(\"", "pattern"),
            ("[job.params.x]\ntype = \"choice\"", "choices"),
            ("[job.params.x]\ntype = \"wat\"", "wat"),
            ("[job.params.a]\ntype=\"bool\"\n[job.params.A]\ntype=\"bool\"", "collides"),
            ("surprise = 1", "surprise"),
        ] {
            let e = Config::parse(&with(snippet)).unwrap_err().to_string();
            assert!(e.contains(needle), "{snippet}: {e}");
        }
        let e = Config::parse(&format!("{}\n[[job]]\nname=\"j\"\ncommand=[\"/bin/true\"]\nuser=\"u\"\n", with(""))).unwrap_err();
        assert!(e.to_string().contains("twice"), "{e}");
        assert!(Config::parse("url = \"ftp://x\"\ntoken_file = \"/t\"").is_err());
        assert!(Config::parse("url = \"http://x:1\"\ntoken_file = \"t\"").is_err());
        assert!(Config::parse("url = \"http://x:1\"\ntoken_file = \"/t\"\ncapacity = 0").is_err());
    }

    #[test]
    fn user_is_required() {
        let e = Config::parse("url=\"http://h:1\"\ntoken_file=\"/t\"\n[[job]]\nname=\"j\"\ncommand=[\"/bin/true\"]\n").unwrap_err();
        assert!(e.to_string().contains("user"), "{e}");
    }

    fn token(dir: &Path, mode: u32) -> PathBuf {
        let p = dir.join("worker.token");
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(&p).unwrap();
        std::fs::write(&p, "frt_abc\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    #[test]
    fn readable_token_file_is_refused() {
        let d = tempfile::tempdir().unwrap();
        for mode in [0o640, 0o644, 0o604, 0o660] {
            let p = token(d.path(), mode);
            let e = check_token_file(&p).unwrap_err().to_string();
            assert!(e.contains("readable by group or other"), "{mode:o}: {e}");
            assert!(read_token(&p).is_err());
        }
        let p = token(d.path(), 0o600);
        assert!(check_token_file(&p).is_ok());
        assert_eq!(read_token(&p).unwrap(), "frt_abc");
        let p400 = token(d.path(), 0o400);
        assert!(check_token_file(&p400).is_ok());
        assert!(check_token_file(&d.path().join("missing")).is_err());
    }

    #[test]
    fn load_checks_the_token_file() {
        let d = tempfile::tempdir().unwrap();
        let t = token(d.path(), 0o644);
        let cfg = d.path().join("worker.toml");
        std::fs::write(&cfg, format!("url=\"http://h:1\"\ntoken_file=\"{}\"\n", t.display())).unwrap();
        assert!(Config::load(&cfg).unwrap_err().to_string().contains("readable by group or other"));
        std::fs::set_permissions(&t, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(Config::load(&cfg).is_ok());
    }

    const URL: &str = "url = \"http://h:1\"\ntoken_file = \"/t\"\n";

    fn scripts(extra: &str) -> String {
        format!(
            "{URL}[scripts]\nenabled = true\nuser = \"flowscript\"\nwork_root = \"/srv/build/flow-scripts\"\nsteps_bin = \"/opt/radiance-flow/radiance-flow\"\n{extra}\n"
        )
    }

    fn scripts_err(text: &str) -> String {
        Config::parse(text).unwrap_err().to_string()
    }

    /// deploy/ribs02/worker.scripts.toml is appended to ribs02's worker.toml as is: it must stay valid.
    #[test]
    fn cache_root_is_checked_and_off_by_default() {
        assert!(Config::parse(&scripts("")).unwrap().scripts.unwrap().cache_root.is_none());
        let on = Config::parse(&scripts("cache_root = \"/srv/build/flow-scripts-cache\"\ncache_keep_days = 7")).unwrap().scripts.unwrap();
        assert_eq!((on.cache_root.as_deref(), on.cache_keep_days), (Some(Path::new("/srv/build/flow-scripts-cache")), 7));
        assert_eq!(Config::parse(&scripts("cache_root = \"/srv/c\"")).unwrap().scripts.unwrap().cache_keep_days, 30);
        for (line, want) in [
            ("cache_root = \"relative\"", "cache_root must be an absolute"),
            ("cache_root = \"/\"", "cache_root must be an absolute"),
            ("cache_root = \"/srv/a b\"", "cache_root must be an absolute"),
            ("cache_root = \"/srv/../etc\"", "cache_root must be an absolute"),
            ("cache_root = \"/srv/build/flow-scripts\"", "separate folders"),
            ("cache_root = \"/srv/build/flow-scripts/cache\"", "separate folders"),
            ("cache_root = \"/srv/build\"", "separate folders"),
            ("cache_root = \"/srv/c\"\ncache_keep_days = 0", "cache_keep_days"),
            ("cache_root = \"/srv/c\"\ncache_keep_days = 366", "cache_keep_days"),
        ] {
            assert!(scripts_err(&scripts(line)).contains(want), "{line}");
        }
    }

    #[test]
    fn the_ribs02_scripts_example_parses() {
        let text = format!("{URL}{}", include_str!("../../../deploy/ribs02/worker.scripts.toml"));
        let c = Config::parse(&text).unwrap();
        let s = c.scripts.as_ref().unwrap();
        assert!(s.enabled);
        assert_eq!(s.user, "flowscript");
        assert_eq!(s.work_root, Path::new("/srv/build/flow-scripts"));
        assert_eq!((s.memory_max.as_str(), s.cpu_quota.as_str(), s.tasks_max), ("4G", "200%", 1024));
        assert_eq!(s.shells.deno, Path::new("/usr/local/bin/deno"));
        assert_eq!(c.job_names(), ["flow.run", "flow.uses"]);
        // it also sits beside the site jobs
        let both = format!("{text}{}", include_str!("../../../deploy/ribs02/worker.site.toml"));
        assert_eq!(Config::parse(&both).unwrap().job_names(), ["site.build", "site.deploy", "flow.run", "flow.uses"]);
    }

    #[test]
    fn scripts_defaults() {
        let c = Config::parse(&scripts("")).unwrap();
        let s = c.scripts.unwrap();
        assert_eq!((s.memory_max.as_str(), s.cpu_quota.as_str(), s.tasks_max), ("4G", "200%", 1024));
        assert_eq!(s.shells.bash, Path::new("/usr/bin/bash"));
        assert_eq!(s.shells.lua, Path::new("/usr/bin/lua"));
    }

    #[test]
    fn scripts_off_by_default_and_disabled_advertises_nothing() {
        assert!(Config::parse(URL).unwrap().job_names().is_empty());
        let off = Config::parse(&format!("{URL}[scripts]\nenabled = false\n")).unwrap();
        assert!(off.job_names().is_empty());
        assert!(Config::parse(&format!("{URL}[scripts]\n")).unwrap().job_names().is_empty());
    }

    #[test]
    fn scripts_user_root_is_refused() {
        assert!(scripts_err(&scripts("").replace("flowscript", "root")).contains("root"));
        assert!(scripts_err(&scripts("").replace("\"flowscript\"", "\"0\"")).contains("root"));
        assert!(scripts_err(&scripts("").replace("user = \"flowscript\"\n", "")).contains("user is required"));
        // uid 0 under another name is caught when the user is resolved
        let c = Config::parse(&scripts("")).unwrap();
        let p = Passwd::parse("flowscript:x:0:0::/root:/bin/sh\n");
        assert!(c.resolve_users(&p).unwrap_err().to_string().contains("uid 0"));
        assert!(c.resolve_users(&Passwd::parse("")).unwrap_err().to_string().contains("not in /etc/passwd"));
        let ok = Passwd::parse("flowscript:x:1500:1500::/h:/bin/sh\n");
        assert_eq!(c.resolve_users(&ok).unwrap()["flowscript"].uid, 1500);
    }

    #[test]
    fn scripts_bad_values() {
        let e = |extra: &str| scripts_err(&scripts(extra));
        let wr = |to: &str| scripts_err(&scripts("").replace("/srv/build/flow-scripts", to));
        assert!(wr("relative").contains("work_root"));
        assert!(wr("/").contains("work_root"));
        assert!(wr("/srv/a b").contains("work_root"));
        assert!(wr("/srv/a,b").contains("work_root"));
        assert!(wr("/srv/../etc").contains("work_root"));
        assert!(scripts_err(&scripts("").replace("/opt/radiance-flow/radiance-flow", "radiance-flow")).contains("steps_bin"));
        assert!(e("memory_max = \"lots\"").contains("memory_max"));
        assert!(e("memory_max = \"\"").contains("memory_max"));
        assert!(e("cpu_quota = \"200\"").contains("cpu_quota"));
        assert!(e("cpu_quota = \"0%\"").contains("cpu_quota"));
        assert!(e("tasks_max = 0").contains("tasks_max"));
        assert!(e("bogus = 1").contains("unknown field"));
        assert!(e("[scripts.shells]\nbash = \"bash\"").contains("bash must be an absolute"));
        assert!(Config::parse(&scripts("memory_max = \"512M\"\ncpu_quota = \"50%\"\ntasks_max = 64")).is_ok());
        assert!(Config::parse(&scripts("memory_max = \"infinity\"")).is_ok());
    }

    #[test]
    fn scripts_names_are_reserved() {
        let job = "[[job]]\nname = \"flow.run\"\ncommand = [\"/bin/true\"]\nuser = \"u\"\n";
        assert!(scripts_err(&format!("{}{job}", scripts(""))).contains("reserved"));
        // fine while scripts are off
        assert!(Config::parse(&format!("{URL}{job}")).is_ok());
    }
}
