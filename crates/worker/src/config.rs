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
        let mut seen = std::collections::HashSet::new();
        for job in &mut self.jobs {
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

    pub fn job_names(&self) -> Vec<String> {
        self.jobs.iter().map(|j| j.name.clone()).collect()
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

    /// deploy/ribs02/worker.site.toml is appended to ribs02's worker.toml as is: it must stay valid.
    #[test]
    fn the_ribs02_site_jobs_parse() {
        let text = format!("url = \"http://100.115.18.3:50052\"\ntoken_file = \"/etc/radiance-flow/worker.token\"\n{}", include_str!("../../../deploy/ribs02/worker.site.toml"));
        let c = Config::parse(&text).unwrap();
        let names: Vec<&str> = c.jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, ["site.build", "site.deploy"]);
        assert!(c.jobs.iter().all(|j| j.user == "ghrunner" && j.command[0] == "/opt/radiance-flow/flow-site"));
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
}
