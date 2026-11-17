//! Repo pipelines on GitHub: `.flow/*.yml` read at a pushed commit, and the admin's online edit committed back
//! (owner, 2026-11-16: "1 + online viewer/editor", "Mag-commit pabalik sa repo"). The token is a fine-grained token
//! limited to the repos that carry `.flow/` (contents: read and write).
//!
//! Which credential a call uses (issue #22): the GitHub App's installation token when the App covers the repo,
//! otherwise the personal token (`github_token_file`), otherwise the call fails and says so.
// response shapes are declared next to the one call that reads them
#![allow(clippy::items_after_statements)]
use std::sync::Arc;

use base64::Engine as _;
use radiance_flow_core::{CheckFuture, CheckPoster, CheckRun, CommitStatus, Error, PostFuture, RepoTokens, Result, StatusPoster, TokenFuture};
use serde::Deserialize;

use crate::ghapp::GhApp;

const API: &str = "https://api.github.com";
/// A pull request's file list is read 100 at a time, at most this many pages (GitHub itself stops at 3000 files).
const MAX_PR_PAGES: usize = 30;
const PR_PAGE: usize = 100;
/// Waits before each retry of a status post (a failure of the network, a 5xx or a 429).
const STATUS_RETRY_MS: [u64; 3] = [1_000, 4_000, 16_000];
const MAX_FILES: usize = 20;
const MAX_FILE: usize = 256 * 1024;

#[derive(Clone)]
pub struct GitHub {
    http: reqwest::Client,
    /// The personal token, when `github_token_file` is set.
    token: Option<String>,
    app: Option<Arc<GhApp>>,
    api: String,
    retry_ms: Vec<u64>,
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

impl GitHub {
    pub fn new(token: String) -> Result<Self> {
        Self::build(Some(token), None)
    }

    /// A client with a personal token, a GitHub App, both or neither.
    pub fn build(token: Option<String>, app: Option<Arc<GhApp>>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent("radiance-flow")
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| Error::Internal(format!("http client: {e}")))?;
        Ok(GitHub { http, token, app, api: API.into(), retry_ms: STATUS_RETRY_MS.to_vec() })
    }

    #[doc(hidden)]
    pub fn with_app(mut self, app: Arc<GhApp>) -> Self {
        self.app = Some(app);
        self
    }

    pub fn app(&self) -> Option<&Arc<GhApp>> {
        self.app.as_ref()
    }

    pub fn has_personal_token(&self) -> bool {
        self.token.is_some()
    }

    /// The credentials to try for `repo`, best first: the App's installation token, then the personal token. A
    /// failure to get the App's token (GitHub down) is logged and the personal token is used when there is one.
    async fn tokens_for(&self, repo: &str) -> Result<Vec<(String, bool)>> {
        let mut out = Vec::new();
        let mut app_err = None;
        if let Some(app) = &self.app {
            match app.token_for_repo(repo).await {
                Ok(Some(t)) => out.push((t, true)),
                Ok(None) => {}
                Err(e) => app_err = Some(e),
            }
        }
        if let Some(t) = &self.token {
            out.push((t.clone(), false));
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
    async fn token_for(&self, repo: &str) -> Result<String> {
        Ok(self.tokens_for(repo).await?.remove(0).0)
    }

    /// The App's installation token for `repo` only (steps use it; never the personal token).
    pub async fn app_token(&self, repo: &str) -> Option<String> {
        self.app.as_ref()?.token_for_repo(repo).await.ok().flatten()
    }

    #[doc(hidden)]
    pub fn with_api(mut self, api: &str) -> Self {
        self.api = api.trim_end_matches('/').to_string();
        self
    }

    /// The waits between the tries of a status post (tests use short ones).
    #[doc(hidden)]
    pub fn with_retry_delays(mut self, ms: &[u64]) -> Self {
        self.retry_ms = ms.to_vec();
        self
    }

    fn get(&self, url: &str, token: &str) -> reqwest::RequestBuilder {
        self.http.get(url).bearer_auth(token).header("X-GitHub-Api-Version", "2022-11-28")
    }

    /// The `.flow/*.yml` files of a repo at a commit.
    pub async fn flow_files(&self, repo: &str, sha: &str) -> Result<Vec<(String, String)>> {
        if !valid_repo(repo) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) || sha.len() < 7 {
            return Err(Error::Invalid("repo or sha".into()));
        }
        let token = self.token_for(repo).await?;
        let url = format!("{}/repos/{repo}/contents/.flow?ref={sha}", self.api);
        let res = self.get(&url, &token).header("Accept", "application/vnd.github+json").send().await.map_err(net)?;
        if res.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !res.status().is_success() {
            return Err(Error::Unavailable(format!("GitHub {}: listing .flow", res.status())));
        }
        let entries: Vec<Entry> = res.json().await.map_err(net)?;
        let mut out = Vec::new();
        for e in entries.into_iter().filter(|e| e.kind == "file" && valid_path(&e.path)).take(MAX_FILES) {
            if e.size > MAX_FILE {
                continue;
            }
            let url = format!("{}/repos/{repo}/contents/{}?ref={sha}", self.api, e.path);
            let res = self.get(&url, &token).header("Accept", "application/vnd.github.raw+json").send().await.map_err(net)?;
            if !res.status().is_success() {
                return Err(Error::Unavailable(format!("GitHub {}: {}", res.status(), e.name)));
            }
            let text = res.text().await.map_err(net)?;
            out.push((e.path, text));
        }
        Ok(out)
    }

    /// The files a pull request changes (renames list the old path too), read from the pulls files API, 100 a page.
    /// `Ok(None)`: the list is not complete (the page limit was hit), so a path filter cannot be trusted. `Err`: the
    /// API failed. A caller treats both as "run".
    pub async fn pull_files(&self, repo: &str, number: u64) -> Result<Option<Vec<String>>> {
        if !valid_repo(repo) || number == 0 {
            return Err(Error::Invalid("repo or pull request number".into()));
        }
        let token = self.token_for(repo).await?;
        let mut out = Vec::new();
        for page in 1..=MAX_PR_PAGES {
            let url = format!("{}/repos/{repo}/pulls/{number}/files?per_page={PR_PAGE}&page={page}", self.api);
            let res = self.get(&url, &token).header("Accept", "application/vnd.github+json").send().await.map_err(net)?;
            if !res.status().is_success() {
                return Err(Error::Unavailable(format!("GitHub {}: listing the files of pull request {number}", res.status())));
            }
            let files: Vec<PrFile> = res.json().await.map_err(net)?;
            let n = files.len();
            for f in files {
                out.extend(f.previous_filename);
                out.push(f.filename);
            }
            if n < PR_PAGE {
                return Ok(Some(out));
            }
        }
        Ok(None)
    }

    /// One JSON call that retries: a failure of the network, a 5xx or a 429 is tried again after each of the retry
    /// delays; any other refusal is final, except that a 401, 403 or 404 on the App's token moves on to the personal
    /// token when there is one (the App may lack a permission the personal token has). `what` names the call.
    async fn send_json(&self, method: reqwest::Method, url: &str, tokens: &[(String, bool)], body: &serde_json::Value, what: &str) -> Result<reqwest::Response> {
        let mut last = String::new();
        for (i, (token, _)) in tokens.iter().enumerate() {
            let more = i + 1 < tokens.len();
            for attempt in 0..=self.retry_ms.len() {
                if attempt > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(self.retry_ms[attempt - 1])).await;
                }
                let sent = self
                    .http
                    .request(method.clone(), url)
                    .bearer_auth(token)
                    .header("X-GitHub-Api-Version", "2022-11-28")
                    .header("Accept", "application/vnd.github+json")
                    .json(body)
                    .send()
                    .await;
                match sent {
                    Ok(res) if res.status().is_success() => return Ok(res),
                    Ok(res) => {
                        let s = res.status();
                        let t = res.text().await.unwrap_or_default();
                        last = format!("GitHub {s}: {what} refused: {}", t.chars().take(200).collect::<String>());
                        if s.is_server_error() || s == reqwest::StatusCode::TOO_MANY_REQUESTS {
                            continue;
                        }
                        if more && matches!(s.as_u16(), 401 | 403 | 404) {
                            break;
                        }
                        return Err(Error::Unavailable(last));
                    }
                    Err(e) => last = format!("GitHub: {}", e.without_url()),
                }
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
        let tokens = self.tokens_for(&status.repo).await?;
        let mut body = serde_json::json!({
            "state": status.state.as_str(),
            "context": status.context,
            "description": status.description.chars().take(140).collect::<String>(),
        });
        if !status.target_url.is_empty() {
            body["target_url"] = serde_json::Value::String(status.target_url.clone());
        }
        self.send_json(reqwest::Method::POST, &url, &tokens, &body, "status").await.map(|_| ())
    }

    /// Creates or updates a Check Run through the GitHub App. `Ok(None)`: no App covers the repo (nothing was sent).
    /// A check run is the App's alone: the personal token cannot make one.
    pub async fn post_check(&self, check: &CheckRun) -> Result<Option<i64>> {
        if !valid_repo(&check.repo) || check.sha.len() != 40 || !check.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Invalid("repo or sha".into()));
        }
        let Some(token) = self.app_token(&check.repo).await else { return Ok(None) };
        let mut body = serde_json::json!({
            "status": check.status.as_str(),
            "output": {
                "title": check.title.chars().take(255).collect::<String>(),
                "summary": check.summary.chars().take(60_000).collect::<String>(),
            },
        });
        if !check.details_url.is_empty() {
            body["details_url"] = serde_json::Value::String(check.details_url.clone());
        }
        if let Some(c) = check.conclusion {
            body["conclusion"] = serde_json::Value::String(c.into());
        }
        let (method, url) = match check.check_id {
            Some(id) => (reqwest::Method::PATCH, format!("{}/repos/{}/check-runs/{id}", self.api, check.repo)),
            None => {
                body["name"] = serde_json::Value::String(check.name.clone());
                body["head_sha"] = serde_json::Value::String(check.sha.clone());
                body["external_id"] = serde_json::Value::String(check.external_id.clone());
                (reqwest::Method::POST, format!("{}/repos/{}/check-runs", self.api, check.repo))
            }
        };
        #[derive(Deserialize)]
        struct Made {
            id: i64,
        }
        let res = self.send_json(method, &url, &[(token, true)], &body, "check run").await?;
        Ok(Some(res.json::<Made>().await.map_err(net)?.id))
    }

    /// The paths of the `.flow/*.yml` files at a branch or commit (one call; a missing folder is no paths).
    pub async fn flow_paths(&self, repo: &str, git_ref: &str) -> Result<Vec<String>> {
        let ok_ref = !git_ref.is_empty() && git_ref.len() <= 200 && !git_ref.contains("..") && git_ref.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b));
        if !valid_repo(repo) || !ok_ref {
            return Err(Error::Invalid("repo or ref".into()));
        }
        let token = self.token_for(repo).await?;
        let url = format!("{}/repos/{repo}/contents/.flow?ref={git_ref}", self.api);
        let res = self.get(&url, &token).header("Accept", "application/vnd.github+json").send().await.map_err(net)?;
        if res.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !res.status().is_success() {
            return Err(Error::Unavailable(format!("GitHub {}: listing .flow", res.status())));
        }
        let entries: Vec<Entry> = res.json().await.map_err(net)?;
        Ok(entries.into_iter().filter(|e| e.kind == "file" && valid_path(&e.path)).map(|e| e.path).collect())
    }

    /// The open pull requests of a repo, newest first (at most 20).
    pub async fn open_pulls(&self, repo: &str) -> Result<Vec<OpenPull>> {
        if !valid_repo(repo) {
            return Err(Error::Invalid("repo".into()));
        }
        let token = self.token_for(repo).await?;
        let url = format!("{}/repos/{repo}/pulls?state=open&sort=created&direction=desc&per_page=20", self.api);
        let res = self.get(&url, &token).header("Accept", "application/vnd.github+json").send().await.map_err(net)?;
        if !res.status().is_success() {
            return Err(Error::Unavailable(format!("GitHub {}: listing the open pull requests", res.status())));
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
        let pulls: Vec<P> = res.json().await.map_err(net)?;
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
        let tokens = self.tokens_for(repo).await?;
        let url = format!("{}/repos/{repo}/contents/{path}", self.api);
        let mut last = Error::Unavailable("no token".into());
        for (i, (token, _)) in tokens.iter().enumerate() {
            let current = self.get(&format!("{url}?ref={branch}"), token).header("Accept", "application/vnd.github+json").send().await.map_err(net)?;
            let sha = if current.status().is_success() { Some(current.json::<FileMeta>().await.map_err(net)?.sha) } else { None };
            let mut body = serde_json::json!({
                "message": message,
                "content": base64::engine::general_purpose::STANDARD.encode(content),
                "branch": branch,
            });
            if let Some(s) = sha {
                body["sha"] = serde_json::Value::String(s);
            }
            let res = self
                .http
                .put(&url)
                .bearer_auth(token)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("Accept", "application/vnd.github+json")
                .json(&body)
                .send()
                .await
                .map_err(net)?;
            if res.status().is_success() {
                return Ok(res.json::<PutResult>().await.map_err(net)?.commit.sha);
            }
            let s = res.status();
            let t = res.text().await.unwrap_or_default();
            last = Error::Unavailable(format!("GitHub {s}: commit refused: {}", t.chars().take(200).collect::<String>()));
            if !(i + 1 < tokens.len() && matches!(s.as_u16(), 401 | 403 | 404)) {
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
}

fn net(e: reqwest::Error) -> Error {
    Error::Unavailable(format!("GitHub: {}", e.without_url()))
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
