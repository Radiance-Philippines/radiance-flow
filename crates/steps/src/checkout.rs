//! `checkout`: a shallow fetch of exactly one commit, a detached checkout, HEAD verified. For change-aware CI the
//! step can also fetch the pull request's base commit (`base_sha`) and more history (`depth`), so that
//! `git diff <base>...HEAD` works.
//! git runs as an external program with argv. The token reaches it only through the environment and a credential
//! helper that reads it there: never argv, never a URL.
use std::path::Path;
use std::process::Stdio;

use tokio::process::Command;

use crate::{Ctx, valid_repo, valid_sha};

// runs inside git's own helper shell; `$GITHUB_TOKEN` is read from git's environment
const HELPER: &str = "!f() { echo username=x-access-token; echo \"password=$GITHUB_TOKEN\"; }; f";

async fn git(ctx: &Ctx, dir: &Path, args: &[&str], with_helper: bool) -> Result<String, String> {
    let mut cmd = Command::new("git");
    if with_helper {
        cmd.args(["-c", "credential.helper=", "-c", &format!("credential.helper={HELPER}")]);
    }
    cmd.arg("-C").arg(dir).args(args).stdin(Stdio::null()).env("GIT_TERMINAL_PROMPT", "0").env_remove("GITHUB_TOKEN");
    if let Some(t) = ctx.env("GITHUB_TOKEN") {
        cmd.env("GITHUB_TOKEN", t);
    }
    let out = cmd.output().await.map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
        return Err(format!("git {} failed: {line}", args.first().copied().unwrap_or("")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The most history `depth` may ask for.
const MAX_DEPTH: u32 = 10_000;
/// The depth when `base_sha` is given and `depth` is not: enough for a merge base of an ordinary pull request.
const DEFAULT_BASE_DEPTH: u32 = 100;

/// `depth`: how many commits of history to fetch. `None` is the whole history (`depth: 0`).
fn depth(ctx: &Ctx, with_base: bool) -> Result<Option<u32>, String> {
    let Some(d) = ctx.with("depth") else { return Ok(Some(if with_base { DEFAULT_BASE_DEPTH } else { 1 })) };
    let n: u32 = d.parse().map_err(|_| format!("depth '{d}' must be a number of commits (0 is the whole history)"))?;
    match n {
        0 => Ok(None),
        1..=MAX_DEPTH => Ok(Some(n)),
        _ => Err(format!("depth must be 0 (whole history) or 1..={MAX_DEPTH}")),
    }
}

pub async fn run(ctx: &Ctx) -> Result<(), String> {
    let repo = ctx.required("repo")?;
    let sha = ctx.required("sha")?;
    let path = ctx.with("path").unwrap_or(".");
    if !valid_repo(repo) {
        return Err(format!("repo '{repo}' is not owner/name"));
    }
    if !valid_sha(sha) {
        return Err("sha must be 40 lowercase hex characters".into());
    }
    // the pull request's base commit, as `${{ source.base_sha }}` gives it (empty on a push: then there is none)
    let base_sha = ctx.with("base_sha");
    if let Some(b) = base_sha
        && !valid_sha(b)
    {
        return Err("base_sha must be 40 lowercase hex characters".into());
    }
    let depth = depth(ctx, base_sha.is_some())?;
    let dir = ctx.resolve("path", path)?;
    let base = ctx.env("FLOW_GITHUB_GIT").unwrap_or("https://github.com");
    if !(base.starts_with("https://") || base.starts_with("http://") || base.starts_with("file://")) {
        return Err("FLOW_GITHUB_GIT must be an http(s) or file url".into());
    }
    let url = format!("{}/{repo}.git", base.trim_end_matches('/'));
    // only an https/http remote needs the token
    let helper = !base.starts_with("file://") && ctx.env("GITHUB_TOKEN").is_some();

    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create path '{path}': {e}"))?;
    if !dir.join(".git").exists() {
        git(ctx, &dir, &["init", "-q"], false).await?;
    }
    let fetch = fetch_args(&url, sha, base_sha, depth);
    let fetch: Vec<&str> = fetch.iter().map(String::as_str).collect();
    git(ctx, &dir, &fetch, helper).await?;
    git(ctx, &dir, &["checkout", "-q", "--detach", "--force", sha], false).await?;
    let head = git(ctx, &dir, &["rev-parse", "HEAD"], false).await?;
    if head != sha {
        return Err(format!("HEAD is {head}, not {sha}"));
    }
    if let Some(b) = base_sha {
        let spec = format!("{b}^{{commit}}");
        git(ctx, &dir, &["cat-file", "-e", &spec], false).await.map_err(|_| format!("base_sha {b} was not fetched"))?;
    }
    ctx.output(&[("sha", head)])
}

/// The `git fetch` argv: the commit, and the base commit when there is one, both to `depth`.
fn fetch_args(url: &str, sha: &str, base_sha: Option<&str>, depth: Option<u32>) -> Vec<String> {
    let mut a: Vec<String> = ["fetch", "-q"].map(String::from).into();
    if let Some(d) = depth {
        a.extend(["--depth".to_owned(), d.to_string()]);
    }
    a.extend(["--no-tags", "--no-recurse-submodules"].map(String::from));
    a.push(url.to_owned());
    a.push(sha.to_owned());
    if let Some(b) = base_sha
        && b != sha
    {
        a.push(b.to_owned());
    }
    a
}

#[cfg(test)]
mod tests {
    use super::fetch_args;

    #[test]
    fn fetch_argv_is_shallow_by_default_and_adds_the_base_only_when_given() {
        assert_eq!(fetch_args("u", "H", None, Some(1)), ["fetch", "-q", "--depth", "1", "--no-tags", "--no-recurse-submodules", "u", "H"]);
        assert_eq!(fetch_args("u", "H", Some("B"), Some(100)), ["fetch", "-q", "--depth", "100", "--no-tags", "--no-recurse-submodules", "u", "H", "B"]);
        assert_eq!(fetch_args("u", "H", Some("H"), None), ["fetch", "-q", "--no-tags", "--no-recurse-submodules", "u", "H"]);
    }
}
