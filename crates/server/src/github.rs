//! Repo pipelines on GitHub: `.flow/*.yml` read at a pushed commit, and the admin's online edit committed back
//! (owner, 2026-11-16: "1 + online viewer/editor", "Mag-commit pabalik sa repo"). The token is a fine-grained token
//! limited to the repos that carry `.flow/` (contents: read and write).
use base64::Engine as _;
use radiance_flow_core::{CommitStatus, Error, PostFuture, Result, StatusPoster};
use serde::Deserialize;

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
    token: String,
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
        let http = reqwest::Client::builder()
            .user_agent("radiance-flow")
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| Error::Internal(format!("http client: {e}")))?;
        Ok(GitHub { http, token, api: API.into(), retry_ms: STATUS_RETRY_MS.to_vec() })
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

    fn get(&self, url: &str) -> reqwest::RequestBuilder {
        self.http.get(url).bearer_auth(&self.token).header("X-GitHub-Api-Version", "2022-11-28")
    }

    /// The `.flow/*.yml` files of a repo at a commit.
    pub async fn flow_files(&self, repo: &str, sha: &str) -> Result<Vec<(String, String)>> {
        if !valid_repo(repo) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) || sha.len() < 7 {
            return Err(Error::Invalid("repo or sha".into()));
        }
        let url = format!("{}/repos/{repo}/contents/.flow?ref={sha}", self.api);
        let res = self.get(&url).header("Accept", "application/vnd.github+json").send().await.map_err(net)?;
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
            let res = self.get(&url).header("Accept", "application/vnd.github.raw+json").send().await.map_err(net)?;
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
        let mut out = Vec::new();
        for page in 1..=MAX_PR_PAGES {
            let url = format!("{}/repos/{repo}/pulls/{number}/files?per_page={PR_PAGE}&page={page}", self.api);
            let res = self.get(&url).header("Accept", "application/vnd.github+json").send().await.map_err(net)?;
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

    /// Posts a commit status. A failure of the network, a 5xx or a 429 is tried again after each of the retry delays;
    /// any other refusal (a missing token permission, an unknown commit) is final.
    pub async fn post_status(&self, status: &CommitStatus) -> Result<()> {
        if !valid_repo(&status.repo) || status.sha.len() != 40 || !status.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Invalid("repo or sha".into()));
        }
        let url = format!("{}/repos/{}/statuses/{}", self.api, status.repo, status.sha);
        let mut body = serde_json::json!({
            "state": status.state.as_str(),
            "context": status.context,
            "description": status.description.chars().take(140).collect::<String>(),
        });
        if !status.target_url.is_empty() {
            body["target_url"] = serde_json::Value::String(status.target_url.clone());
        }
        let mut last = String::new();
        for attempt in 0..=self.retry_ms.len() {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(self.retry_ms[attempt - 1])).await;
            }
            let sent = self
                .http
                .post(&url)
                .bearer_auth(&self.token)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("Accept", "application/vnd.github+json")
                .json(&body)
                .send()
                .await;
            match sent {
                Ok(res) if res.status().is_success() => return Ok(()),
                Ok(res) => {
                    let s = res.status();
                    let t = res.text().await.unwrap_or_default();
                    last = format!("GitHub {s}: status refused: {}", t.chars().take(200).collect::<String>());
                    if !(s.is_server_error() || s == reqwest::StatusCode::TOO_MANY_REQUESTS) {
                        return Err(Error::Unavailable(last));
                    }
                }
                Err(e) => last = format!("GitHub: {e}"),
            }
        }
        Err(Error::Unavailable(last))
    }

    /// Commits a pipeline file to a branch; returns the new commit's sha.
    pub async fn commit_file(&self, repo: &str, path: &str, branch: &str, content: &[u8], message: &str) -> Result<String> {
        if !valid_repo(repo) || !valid_path(path) || branch.is_empty() || branch.contains("..") {
            return Err(Error::Invalid("repo, path (.flow/*.yml) or branch".into()));
        }
        let url = format!("{}/repos/{repo}/contents/{path}", self.api);
        let current = self.get(&format!("{url}?ref={branch}")).header("Accept", "application/vnd.github+json").send().await.map_err(net)?;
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
            .bearer_auth(&self.token)
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("Accept", "application/vnd.github+json")
            .json(&body)
            .send()
            .await
            .map_err(net)?;
        if !res.status().is_success() {
            let s = res.status();
            let t = res.text().await.unwrap_or_default();
            return Err(Error::Unavailable(format!("GitHub {s}: commit refused: {}", t.chars().take(200).collect::<String>())));
        }
        Ok(res.json::<PutResult>().await.map_err(net)?.commit.sha)
    }
}

impl StatusPoster for GitHub {
    fn post<'a>(&'a self, status: &'a CommitStatus) -> PostFuture<'a> {
        Box::pin(async move { self.post_status(status).await.map_err(|e| e.to_string()) })
    }
}

fn net(e: reqwest::Error) -> Error {
    Error::Unavailable(format!("GitHub: {e}"))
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
