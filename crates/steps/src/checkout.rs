//! `checkout`: a shallow fetch of exactly one commit, a detached checkout, HEAD verified.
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
    git(ctx, &dir, &["fetch", "-q", "--depth", "1", "--no-tags", "--no-recurse-submodules", &url, sha], helper).await?;
    git(ctx, &dir, &["checkout", "-q", "--detach", "--force", sha], false).await?;
    let head = git(ctx, &dir, &["rev-parse", "HEAD"], false).await?;
    if head != sha {
        return Err(format!("HEAD is {head}, not {sha}"));
    }
    ctx.output(&[("sha", head)])
}
