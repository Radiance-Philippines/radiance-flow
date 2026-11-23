//! The compiled common steps (docs/STEPS.md §3): `radiance-flow step <name>`.
//!
//! Inputs come from `FLOW_WITH_<KEY>` variables, secrets from the environment (`GITHUB_TOKEN`), outputs are
//! `key=value` lines appended to `$FLOW_OUTPUT`. Every input is validated before anything is touched.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

mod archive;
mod artifact;
mod checkout;
mod glob;
mod http;
mod quality;
mod release;

pub use glob::expand as expand_glob;

/// The names `radiance-flow step` accepts.
pub const STEPS: [&str; 12] = [
    "checkout", "tar", "sha256", "release", "http", "wait-http", "test-report", "coverage", "scan-secrets", "scan-deps", "sast", "upload-artifact",
];

/// Everything a step reads: its variables, its working directory and where its outputs go.
pub struct Ctx {
    pub vars: HashMap<String, String>,
    pub cwd: PathBuf,
    /// Pause between `wait-http` polls (3 s; tests shorten it).
    pub poll_interval: Duration,
}

impl Ctx {
    /// The real process: its environment and current directory.
    pub fn from_process() -> Result<Self, String> {
        let vars = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
        let cwd = std::env::current_dir().map_err(|e| format!("cannot read the working directory: {e}"))?;
        Ok(Self { vars, cwd, poll_interval: Duration::from_secs(3) })
    }

    /// An input (`FLOW_WITH_<KEY>`); empty counts as unset.
    pub fn with(&self, key: &str) -> Option<&str> {
        self.env(&format!("FLOW_WITH_{}", key.to_ascii_uppercase().replace('-', "_")))
    }

    pub fn env(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str).filter(|v| !v.is_empty())
    }

    fn required(&self, key: &str) -> Result<&str, String> {
        self.with(key).ok_or_else(|| format!("missing input '{key}'"))
    }

    /// A relative path that stays inside the working directory, resolved against it.
    pub fn resolve(&self, what: &str, rel: &str) -> Result<PathBuf, String> {
        safe_rel(what, rel)?;
        Ok(self.cwd.join(rel))
    }

    /// Appends `key=value` lines to `$FLOW_OUTPUT` (stdout when it is not set).
    pub fn output(&self, pairs: &[(&str, String)]) -> Result<(), String> {
        let mut text = String::new();
        for (k, v) in pairs {
            if v.contains(['\n', '\r']) {
                return Err(format!("output '{k}' holds a line break"));
            }
            text.push_str(&format!("{k}={v}\n"));
        }
        match self.env("FLOW_OUTPUT") {
            Some(path) => {
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).map_err(|e| format!("cannot write FLOW_OUTPUT: {e}"))?;
                f.write_all(text.as_bytes()).map_err(|e| format!("cannot write FLOW_OUTPUT: {e}"))
            }
            None => {
                print!("{text}");
                Ok(())
            }
        }
    }
}

/// Runs one step with the process environment. The error is one plain line.
pub async fn run_process(name: &str) -> Result<(), String> {
    run(&Ctx::from_process()?, name).await
}

pub async fn run(ctx: &Ctx, name: &str) -> Result<(), String> {
    match name {
        "checkout" => checkout::run(ctx).await,
        "tar" => archive::tar(ctx).await,
        "sha256" => archive::sha256(ctx).await,
        "release" => release::run(ctx).await,
        "http" => http::request(ctx).await,
        "wait-http" => http::wait(ctx).await,
        "test-report" => quality::junit::run(ctx).await,
        "coverage" => quality::cover::run(ctx).await,
        "scan-secrets" => quality::tools::scan_secrets(ctx).await,
        "scan-deps" => quality::tools::scan_deps(ctx).await,
        "sast" => quality::tools::sast(ctx).await,
        "upload-artifact" => artifact::run(ctx).await,
        other => Err(format!("unknown step '{other}' (known: {})", STEPS.join(", "))),
    }
}

fn part_ok(p: &str) -> bool {
    !p.is_empty() && p.len() <= 100 && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// `owner/name`, each part `[A-Za-z0-9._-]` and at most 100 characters (and not `.` or `..`).
pub fn valid_repo(s: &str) -> bool {
    matches!(s.split_once('/'), Some((o, n)) if part_ok(o) && part_ok(n) && !matches!(o, "." | "..") && !matches!(n, "." | ".."))
}

/// 40 lowercase hex characters.
pub fn valid_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `^[A-Za-z0-9._-]{1,100}$`
pub fn valid_tag(s: &str) -> bool {
    part_ok(s)
}

/// http or https with a host.
pub fn valid_url(s: &str) -> bool {
    reqwest::Url::parse(s).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
}

/// Not absolute, no `..`, no NUL: stays under the working directory.
pub fn safe_rel(what: &str, p: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("{what} '{p}' {why}"));
    if p.is_empty() || p.contains('\0') {
        return bad("is empty or has a NUL");
    }
    if p.starts_with(['/', '\\']) || p.as_bytes().get(1) == Some(&b':') || Path::new(p).is_absolute() {
        return bad("must be relative to the working directory");
    }
    if p.split(['/', '\\']).any(|c| c == "..") || Path::new(p).components().any(|c| matches!(c, Component::ParentDir | Component::Prefix(_) | Component::RootDir)) {
        return bad("must stay inside the working directory");
    }
    Ok(())
}

pub(crate) fn token(ctx: &Ctx) -> Result<&str, String> {
    ctx.env("GITHUB_TOKEN").ok_or_else(|| "GITHUB_TOKEN is not set".to_string())
}

pub(crate) fn github_api(ctx: &Ctx) -> Result<String, String> {
    let base = ctx.env("FLOW_GITHUB_API").unwrap_or("https://api.github.com");
    if !valid_url(base) {
        return Err("FLOW_GITHUB_API is not an http(s) url".into());
    }
    Ok(base.trim_end_matches('/').to_string())
}
