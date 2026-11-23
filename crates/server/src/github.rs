//! Repo pipelines on GitHub: `.flow/*.yml` read at a pushed commit, and the admin's online edit committed back
//! (owner, 2026-11-16: "1 + online viewer/editor", "Mag-commit pabalik sa repo"). The token is a fine-grained token
//! limited to the repos that carry `.flow/` (contents: read and write).
//!
//! Which credential a call uses (issue #22): the GitHub App's installation token when the App covers the repo,
//! otherwise the personal token (`github_token_file`), otherwise the call fails and says so.
//!
//! Every call goes through `radiance_flow_ghclient::GhClient` (issue #25): one queue per credential, GitHub's rate
//! limit rules, conditional requests, redirects and `Link` pagination. Nothing here talks to GitHub by itself.
// response shapes are declared next to the one call that reads them
#![allow(clippy::items_after_statements)]
use std::sync::Arc;

use base64::Engine as _;
use radiance_flow_core::{CheckFuture, CheckPoster, CheckRun, CommitStatus, Error, PostFuture, RepoTokens, Result, ScopedError, ScopedFuture, StatusPoster, TemplateFetcher, TemplateFuture, TokenFuture};
use radiance_flow_ghclient::{Cred, GhClient, Pacing, RateLimit, Req, Resp};
use serde::Deserialize;

use crate::ghapp::GhApp;

const API: &str = "https://api.github.com";
const RAW: &str = "application/vnd.github.raw+json";
/// A pull request's file list is read 100 at a time, at most this many pages (GitHub itself stops at 3000 files).
const MAX_PR_PAGES: usize = 30;
const PR_PAGE: usize = 100;
const MAX_FILES: usize = 20;
const MAX_FILE: usize = 256 * 1024;

#[derive(Clone)]
pub struct GitHub {
    /// Every call goes through it: one queue per credential, rate limits, conditional requests (issue #25).
    client: GhClient,
    /// The personal token, when `github_token_file` is set.
    token: Option<String>,
    app: Option<Arc<GhApp>>,
    api: String,
}

#[derive(Deserialize)]
struct PrFile {
    filename: String,
    #[serde(default)]
    previous_filename: Option<String>,
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    path: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    size: usize,
    /// The API URL of this entry (GitHub gives it; it is used as given when it is on the API host).
    #[serde(default)]
    url: String,
}

#[derive(Deserialize)]
struct FileMeta {
    sha: String,
}

#[derive(Deserialize)]
struct PutResult {
    commit: CommitRef,
}

#[derive(Deserialize)]
struct CommitRef {
    sha: String,
}

fn valid_repo(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let ok = |s: Option<&str>| s.is_some_and(|s| !s.is_empty() && !s.starts_with('.') && s.len() <= 100 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)));
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

fn valid_path(path: &str) -> bool {
    path.starts_with(".flow/")
        && (path.ends_with(".yml") || path.ends_with(".yaml"))
        && !path.contains("..")
        && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
}

const SHA_ACCEPT: &str = "application/vnd.github.sha";

impl GitHub {
    /// The commit a tag or branch of a template repository points at (40 hex digits).
    async fn template_sha(&self, repo: &str, git_ref: &str) -> Result<String> {
        if !valid_repo(repo) || git_ref.is_empty() || git_ref.len() > 100 || !git_ref.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)) || git_ref.contains("..") {
            return Err(Error::Invalid("template repo or ref".into()));
        }
        let cred = self.cred_for(repo).await?;
        let url = format!("{}/repos/{repo}/commits/{git_ref}", self.api);
        let res = self.call(&cred, Req::get(url).accept(SHA_ACCEPT)).await?;
        if !res.ok() {
            return Err(Error::Unavailable(format!("GitHub {}: no commit for {git_ref}", res.status)));
        }
        let sha = res.text().trim().to_ascii_lowercase();
        if sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) { Ok(sha) } else { Err(Error::Unavailable("GitHub gave no commit sha".into())) }
    }

    /// One template file at a commit.
    async fn template_file(&self, repo: &str, sha: &str, path: &str) -> Result<String> {
        let path_ok = !path.is_empty() && !path.contains("..") && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b));
        if !valid_repo(repo) || sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) || !path_ok {
            return Err(Error::Invalid("template repo, sha or path".into()));
        }
        let cred = self.cred_for(repo).await?;
        let url = format!("{}/repos/{repo}/contents/{path}", self.api);
        let res = self.call(&cred, Req::get(url).query("ref", sha).accept(RAW)).await?;
        if res.status == 404 {
            return Err(Error::Unavailable(format!("{path} is not in {repo} at {}", &sha[..7])));
        }
        if !res.ok() {
            return Err(Error::Unavailable(format!("GitHub {}: {path}", res.status)));
        }
        let text = res.text();
        if text.len() > MAX_FILE {
            return Err(Error::Invalid(format!("{path} is over {} KiB", MAX_FILE / 1024)));
        }
        Ok(text)
    }
}

impl TemplateFetcher for GitHub {
    fn resolve<'a>(&'a self, repo: &'a str, git_ref: &'a str) -> TemplateFuture<'a> {
        Box::pin(async move { self.template_sha(repo, git_ref).await.map_err(|e| e.to_string()) })
    }

    fn file<'a>(&'a self, repo: &'a str, sha: &'a str, path: &'a str) -> TemplateFuture<'a> {
        Box::pin(async move { self.template_file(repo, sha, path).await.map_err(|e| e.to_string()) })
    }
}

fn gh(e: radiance_flow_ghclient::Error) -> Error {
    Error::Unavailable(e.to_string())
}

fn refused(what: &str, res: &Resp) -> String {
    format!("GitHub {}: {what} refused: {}", res.status, res.message().chars().take(200).collect::<String>())
}

impl GitHub {
    pub fn new(token: String) -> Result<Self> {
        Self::build(Some(token), None)
    }

    /// A client with a personal token, a GitHub App, both or neither. The App's client is shared, so its calls and the
    /// repo calls queue together per credential.
    pub fn build(token: Option<String>, app: Option<Arc<GhApp>>) -> Result<Self> {
        let client = app.as_ref().map_or_else(GhClient::default, |a| a.client().clone());
        Ok(GitHub { client, token, app, api: API.into() })
    }

    #[doc(hidden)]
    pub fn with_app(mut self, app: Arc<GhApp>) -> Self {
        self.client = app.client().clone();
        self.app = Some(app);
        self
    }

    pub fn app(&self) -> Option<&Arc<GhApp>> {
        self.app.as_ref()
    }

    pub fn has_personal_token(&self) -> bool {
        self.token.is_some()
    }

    /// The rate limit each credential last saw, for the Repositories page.
    pub fn rate_limits(&self) -> Vec<RateLimit> {
        self.client.limits()
    }

    /// The credentials to try for `repo`, best first: the App's installation token, then the personal token. A
    /// failure to get the App's token (GitHub down) is logged and the personal token is used when there is one.
    async fn tokens_for(&self, repo: &str) -> Result<Vec<Cred>> {
        let mut out = Vec::new();
        let mut app_err = None;
        if let Some(app) = &self.app {
            match app.cred_for_repo(repo).await {
                Ok(Some(c)) => out.push(c),
                Ok(None) => {}
                Err(e) => app_err = Some(e),
            }
        }
        if let Some(t) = &self.token {
            out.push(Cred::new("personal", t.clone()));
        }
        if out.is_empty() {
            return Err(app_err.unwrap_or_else(|| Error::Unavailable(format!("no GitHub App installation or token covers {repo}"))));
        }
        if let Some(e) = app_err {
            tracing::warn!("GitHub App token for {repo}: {e}; using the personal token");
        }
        Ok(out)
    }

    /// The first credential for `repo`.
    async fn cred_for(&self, repo: &str) -> Result<Cred> {
        Ok(self.tokens_for(repo).await?.remove(0))
    }

    /// The App's token for `repo` that steps use: that repo alone, `contents: read` and `pull_requests: read` (never the full installation token,
    /// never the personal token).
    pub async fn app_token(&self, repo: &str) -> Option<String> {
        self.app.as_ref()?.step_token_for_repo(repo).await.ok().flatten()
    }

    #[doc(hidden)]
    pub fn with_api(mut self, api: &str) -> Self {
        self.api = api.trim_end_matches('/').to_string();
        self
    }

    /// Short waits for tests (retries and limit pauses in milliseconds, not GitHub's real ones). `ms.len()` is the
    /// number of retries after a 5xx and `ms[0]` the first wait.
    #[doc(hidden)]
    pub fn with_retry_delays(self, ms: &[u64]) -> Self {
        let mut p = Pacing::fast();
        p.server_retries = ms.len() as u32;
        p.backoff = std::time::Duration::from_millis(ms.first().copied().unwrap_or(1));
        self.client.set_pacing(p);
        self
    }

    /// Replaces the client's waits (tests).
    #[doc(hidden)]
    pub fn with_pacing(self, p: Pacing) -> Self {
        self.client.set_pacing(p);
        self
    }

    async fn call(&self, cred: &Cred, req: Req) -> Result<Resp> {
        self.client.send(cred, req).await.map_err(gh)
    }

    /// The `.flow/*.yml` files of a repo at a commit.
    pub async fn flow_files(&self, repo: &str, sha: &str) -> Result<Vec<(String, String)>> {
        if !valid_repo(repo) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) || sha.len() < 7 {
            return Err(Error::Invalid("repo or sha".into()));
        }
        let cred = self.cred_for(repo).await?;
        let url = format!("{}/repos/{repo}/contents/.flow", self.api);
        let res = self.call(&cred, Req::get(url).query("ref", sha)).await?;
        if res.status == 404 {
            return Ok(Vec::new());
        }
        if !res.ok() {
            return Err(Error::Unavailable(format!("GitHub {}: listing .flow", res.status)));
        }
        let entries: Vec<Entry> = res.json().map_err(gh)?;
        let mut out = Vec::new();
        for e in entries.into_iter().filter(|e| e.kind == "file" && valid_path(&e.path)).take(MAX_FILES) {
            if e.size > MAX_FILE {
                continue;
            }
            // GitHub's own URL for the file (it carries the ref); built from the path only when it gave none
            let req = if e.url.starts_with(&self.api) { Req::get(e.url.clone()) } else { Req::get(format!("{}/repos/{repo}/contents/{}", self.api, e.path)).query("ref", sha) };
            let res = self.call(&cred, req.accept(RAW)).await?;
            if !res.ok() {
                return Err(Error::Unavailable(format!("GitHub {}: {}", res.status, e.name)));
            }
            out.push((e.path, res.text()));
        }
        Ok(out)
    }

    /// The files a pull request changes (renames list the old path too), read from the pulls files API, 100 a page,
    /// by following the `Link` header. `Ok(None)`: the list is not complete (the page limit was hit), so a path filter
    /// cannot be trusted. `Err`: the API failed. A caller treats both as "run".
    pub async fn pull_files(&self, repo: &str, number: u64) -> Result<Option<Vec<String>>> {
        if !valid_repo(repo) || number == 0 {
            return Err(Error::Invalid("repo or pull request number".into()));
        }
        let cred = self.cred_for(repo).await?;
        let url = format!("{}/repos/{repo}/pulls/{number}/files", self.api);
        let pages = self.client.pages(&cred, Req::get(url).query("per_page", &PR_PAGE.to_string()), MAX_PR_PAGES).await.map_err(gh)?;
        let mut out = Vec::new();
        for res in &pages.items {
            if !res.ok() {
                return Err(Error::Unavailable(format!("GitHub {}: listing the files of pull request {number}", res.status)));
            }
            let files: Vec<PrFile> = res.json().map_err(gh)?;
            for f in files {
                out.extend(f.previous_filename);
                out.push(f.filename);
            }
        }
        Ok(if pages.more { None } else { Some(out) })
    }

    /// One JSON write: a 401, 403 or 404 on the App's credential moves on to the personal one when there is one (the
    /// App may lack a permission the personal token has); any other refusal is final. Retries, limits and the
    /// one-second gap between writes are the client's (see `radiance_flow_ghclient`). `what` names the call.
    async fn send_json(&self, req: Req, creds: &[Cred], what: &str) -> Result<Resp> {
        let mut last = String::new();
        for (i, cred) in creds.iter().enumerate() {
            let res = self.client.send(cred, req.clone()).await.map_err(gh)?;
            if res.ok() {
                return Ok(res);
            }
            last = refused(what, &res);
            if !(i + 1 < creds.len() && matches!(res.status, 401 | 403 | 404)) {
                break;
            }
        }
        Err(Error::Unavailable(last))
    }

    /// Posts a commit status (see `send_json` for the retries).
    pub async fn post_status(&self, status: &CommitStatus) -> Result<()> {
        if !valid_repo(&status.repo) || status.sha.len() != 40 || !status.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Invalid("repo or sha".into()));
        }
        let url = format!("{}/repos/{}/statuses/{}", self.api, status.repo, status.sha);
        let creds = self.tokens_for(&status.repo).await?;
        let mut body = serde_json::json!({
            "state": status.state.as_str(),
            "context": status.context,
            "description": status.description.chars().take(140).collect::<String>(),
        });
        if !status.target_url.is_empty() {
            body["target_url"] = serde_json::Value::String(status.target_url.clone());
        }
        self.send_json(Req::post(url).json(body), &creds, "status").await.map(|_| ())
    }

    /// Creates or updates a Check Run through the GitHub App. `Ok(None)`: no App covers the repo (nothing was sent).
    /// A check run is the App's alone: the personal token cannot make one.
    pub async fn post_check(&self, check: &CheckRun) -> Result<Option<i64>> {
        if !valid_repo(&check.repo) || check.sha.len() != 40 || !check.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Invalid("repo or sha".into()));
        }
        let Some(app) = &self.app else { return Ok(None) };
        let Some(cred) = app.cred_for_repo(&check.repo).await.ok().flatten() else { return Ok(None) };
        let mut body = serde_json::json!({
            "status": check.status.as_str(),
            "output": {
                "title": check.title.chars().take(255).collect::<String>(),
                "summary": check.summary.chars().take(60_000).collect::<String>(),
            },
        });
        if !check.annotations.is_empty() {
            // GitHub takes at most 50 annotations in one update; the caller sends them in batches
            body["output"]["annotations"] = serde_json::Value::Array(
                check
                    .annotations
                    .iter()
                    .take(50)
                    .map(|a| {
                        serde_json::json!({
                            "path": a.path,
                            "start_line": a.line.max(1),
                            "end_line": a.line.max(1),
                            "annotation_level": a.level,
                            "title": a.title.chars().take(255).collect::<String>(),
                            "message": a.message.chars().take(60_000).collect::<String>(),
                        })
                    })
                    .collect(),
            );
        }
        if !check.details_url.is_empty() {
            body["details_url"] = serde_json::Value::String(check.details_url.clone());
        }
        if let Some(c) = check.conclusion {
            body["conclusion"] = serde_json::Value::String(c.into());
        }
        let req = match check.check_id {
            Some(id) => Req::patch(format!("{}/repos/{}/check-runs/{id}", self.api, check.repo)),
            None => {
                body["name"] = serde_json::Value::String(check.name.clone());
                body["head_sha"] = serde_json::Value::String(check.sha.clone());
                body["external_id"] = serde_json::Value::String(check.external_id.clone());
                Req::post(format!("{}/repos/{}/check-runs", self.api, check.repo))
            }
        };
        #[derive(Deserialize)]
        struct Made {
            id: i64,
        }
        let res = self.send_json(req.json(body), &[cred], "check run").await?;
        Ok(Some(res.json::<Made>().map_err(gh)?.id))
    }

    /// The paths of the `.flow/*.yml` files at a branch or commit (one call; a missing folder is no paths).
    pub async fn flow_paths(&self, repo: &str, git_ref: &str) -> Result<Vec<String>> {
        self.flow_paths_with(repo, git_ref, false).await
    }

    /// Like `flow_paths`, for the admin's Refresh: a "not found" Flow saw a moment ago does not stand in the way.
    pub async fn flow_paths_fresh(&self, repo: &str, git_ref: &str) -> Result<Vec<String>> {
        self.flow_paths_with(repo, git_ref, true).await
    }

    async fn flow_paths_with(&self, repo: &str, git_ref: &str, fresh: bool) -> Result<Vec<String>> {
        let ok_ref = !git_ref.is_empty() && git_ref.len() <= 200 && !git_ref.contains("..") && git_ref.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b));
        if !valid_repo(repo) || !ok_ref {
            return Err(Error::Invalid("repo or ref".into()));
        }
        let cred = self.cred_for(repo).await?;
        let url = format!("{}/repos/{repo}/contents/.flow", self.api);
        let mut req = Req::get(url).query("ref", git_ref);
        if fresh {
            req = req.fresh();
        }
        let res = self.call(&cred, req).await?;
        if res.status == 404 {
            return Ok(Vec::new());
        }
        if !res.ok() {
            return Err(Error::Unavailable(format!("GitHub {}: listing .flow", res.status)));
        }
        let entries: Vec<Entry> = res.json().map_err(gh)?;
        Ok(entries.into_iter().filter(|e| e.kind == "file" && valid_path(&e.path)).map(|e| e.path).collect())
    }

    /// The open pull requests of a repo, newest first (at most 20).
    pub async fn open_pulls(&self, repo: &str) -> Result<Vec<OpenPull>> {
        if !valid_repo(repo) {
            return Err(Error::Invalid("repo".into()));
        }
        let cred = self.cred_for(repo).await?;
        let url = format!("{}/repos/{repo}/pulls", self.api);
        // the same parameters in the same order every time, so GitHub's validators keep matching
        let req = Req::get(url).query("state", "open").query("sort", "created").query("direction", "desc").query("per_page", "20");
        let res = self.call(&cred, req).await?;
        if !res.ok() {
            return Err(Error::Unavailable(format!("GitHub {}: listing the open pull requests", res.status)));
        }
        #[derive(Deserialize)]
        struct P {
            number: i64,
            #[serde(default)]
            title: String,
            #[serde(default)]
            html_url: String,
            #[serde(default)]
            user: Option<U>,
            head: H,
        }
        #[derive(Deserialize)]
        struct U {
            login: String,
        }
        #[derive(Deserialize)]
        struct H {
            sha: String,
        }
        let pulls: Vec<P> = res.json().map_err(gh)?;
        Ok(pulls
            .into_iter()
            .map(|p| OpenPull { number: p.number, title: p.title, url: p.html_url, author: p.user.map(|u| u.login).unwrap_or_default(), head_sha: p.head.sha })
            .collect())
    }

    /// Commits a pipeline file to a branch; returns the new commit's sha. The App's token goes first; the personal
    /// token takes over when the App is refused (it reads contents only until the owner lets it write).
    pub async fn commit_file(&self, repo: &str, path: &str, branch: &str, content: &[u8], message: &str) -> Result<String> {
        if !valid_repo(repo) || !valid_path(path) || branch.is_empty() || branch.contains("..") {
            return Err(Error::Invalid("repo, path (.flow/*.yml) or branch".into()));
        }
        let creds = self.tokens_for(repo).await?;
        let url = format!("{}/repos/{repo}/contents/{path}", self.api);
        let mut last = Error::Unavailable("no token".into());
        for (i, cred) in creds.iter().enumerate() {
            // the file's current sha, read fresh: a stale one would make GitHub refuse the update
            let current = self.call(cred, Req::get(url.clone()).query("ref", branch).accept("application/vnd.github+json").fresh()).await?;
            let sha = if current.ok() { Some(current.json::<FileMeta>().map_err(gh)?.sha) } else { None };
            let mut body = serde_json::json!({
                "message": message,
                "content": base64::engine::general_purpose::STANDARD.encode(content),
                "branch": branch,
            });
            if let Some(s) = sha {
                body["sha"] = serde_json::Value::String(s);
            }
            let res = self.call(cred, Req::put(url.clone()).json(body)).await?;
            if res.ok() {
                return Ok(res.json::<PutResult>().map_err(gh)?.commit.sha);
            }
            last = Error::Unavailable(refused("commit", &res));
            if !(i + 1 < creds.len() && matches!(res.status, 401 | 403 | 404)) {
                return Err(last);
            }
        }
        Err(last)
    }
}

/// An open pull request as the repo page lists it.
#[derive(Debug, Clone)]
pub struct OpenPull {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: String,
    pub head_sha: String,
}

impl StatusPoster for GitHub {
    fn post<'a>(&'a self, status: &'a CommitStatus) -> PostFuture<'a> {
        Box::pin(async move { self.post_status(status).await.map_err(|e| e.to_string()) })
    }
}

impl CheckPoster for GitHub {
    fn post<'a>(&'a self, check: &'a CheckRun) -> CheckFuture<'a> {
        Box::pin(async move { self.post_check(check).await.map_err(|e| e.to_string()) })
    }
}

/// What steps (`uses: checkout`) get as a token: the App's, when it covers the repo.
impl RepoTokens for GitHub {
    fn token<'a>(&'a self, repo: &'a str) -> TokenFuture<'a> {
        Box::pin(async move { self.app_token(repo).await })
    }

    fn scoped<'a>(&'a self, repo: &'a str, level: &'a str) -> ScopedFuture<'a> {
        Box::pin(async move {
            let none = || ScopedError::permanent(format!("no GitHub App installation covers {repo}"));
            let Some(app) = self.app.as_ref() else { return Err(none()) };
            match app.scoped_token_for_repo(repo, level).await {
                Ok(Some(t)) => Ok(t),
                Ok(None) => Err(none()),
                Err(e) => {
                    let message = format!("could not make a GitHub {level} token for {repo}: {e}");
                    // only what can pass (network, 5xx, 429, a rate limit) is retried
                    Err(if matches!(e, Error::Unavailable(_)) { ScopedError::transient(message) } else { ScopedError::permanent(message) })
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_repos() {
        assert!(valid_repo("Radiance-Philippines/radiance-pos"));
        assert!(!valid_repo("a/b/c") && !valid_repo("../x") && !valid_repo("a"));
        assert!(valid_path(".flow/deploy.yml"));
        assert!(!valid_path(".flow/../x.yml") && !valid_path("src/x.yml") && !valid_path(".flow/x.sh"));
    }
}
