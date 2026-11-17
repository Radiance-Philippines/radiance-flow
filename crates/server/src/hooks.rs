//! Inbound webhooks: `POST /hooks/{id}` starts exactly one job or one pipeline, or (a repo hook) loads the repo's
//! `.flow/*.yml` at the pushed commit and runs the pipelines whose `on.push` matches, or, for a GitHub `pull_request`
//! event, reads them at the PR's head commit and runs the ones whose `on.pull_request` matches (pre-merge CI). The rate limit is checked first,
//! then the signature over the raw body (GitHub `X-Hub-Signature-256`, Radiance `X-Radiance-Signature` over
//! "<timestamp>.<body>" within ±5 min, or a bearer secret); a repeated delivery id or nonce is refused.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;
use radiance_flow_core::{CommitStatus, Engine, Error, NewJob, PullRequest, StatusState, SyncOutcome, pb};
use ring::hmac;

use crate::github::GitHub;

pub const MAX_HOOK_BODY: usize = 1024 * 1024;

/// The pull request actions that start pre-merge CI (a draft waits for `ready_for_review`).
const PR_ACTIONS: [&str; 4] = ["opened", "synchronize", "reopened", "ready_for_review"];

/// A GitHub `pull_request` payload as a pull request to run, or why it is ignored: another action, a draft, a pull
/// request of another repo than the hook's, a fork (its code is not ours: refused), or a malformed one.
pub fn pr_event(body: &serde_json::Value, repo: &str) -> Result<PullRequest, String> {
    let text = |p: &str| body.pointer(p).and_then(serde_json::Value::as_str).unwrap_or("");
    let action = text("/action");
    if !PR_ACTIONS.contains(&action) {
        return Err(format!("action {action:?} is not one that runs CI"));
    }
    if body.pointer("/pull_request/draft").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err("draft pull request (waits for ready_for_review)".into());
    }
    let base = text("/pull_request/base/repo/full_name");
    if !base.eq_ignore_ascii_case(repo) {
        return Err(format!("pull request into {base:?}, hook is for {repo}"));
    }
    let head = text("/pull_request/head/repo/full_name");
    if !head.eq_ignore_ascii_case(base) {
        return Err(format!("fork pull request refused (head repo {head:?}, base repo {base:?})"));
    }
    let sha = text("/pull_request/head/sha");
    if sha.len() != 40 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err("head sha is not 40 hex digits".into());
    }
    let number = body.pointer("/pull_request/number").or_else(|| body.pointer("/number")).and_then(serde_json::Value::as_u64);
    let base_branch = text("/pull_request/base/ref");
    match number {
        Some(n) if n > 0 && !base_branch.is_empty() => {
            Ok(PullRequest { repo: repo.to_owned(), number: n, base_branch: base_branch.to_owned(), head_sha: sha.to_owned() })
        }
        _ => Err("pull request number or base branch missing".into()),
    }
}

pub struct Hooks {
    pub engine: Arc<Engine>,
    pub github: Option<GitHub>,
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

pub(crate) fn reply(status: StatusCode, body: serde_json::Value) -> Response {
    (status, [(axum::http::header::CONTENT_TYPE, "application/json")], body.to_string()).into_response()
}

pub(crate) fn hex_hmac(secret: &str, parts: &[&[u8]]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let mut ctx = hmac::Context::with_key(&key);
    for p in parts {
        ctx.update(p);
    }
    hex::encode(ctx.sign().as_ref())
}

/// Constant-time comparison of two signatures.
pub fn eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) fn header<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// A dotted path in the JSON body (`ref`, `repository.full_name`, `commits.0.id`) or `header:<name>`.
pub fn lookup(body: &serde_json::Value, headers: &HeaderMap, field: &str) -> Option<String> {
    if let Some(h) = field.strip_prefix("header:") {
        return headers.get(h).and_then(|v| v.to_str().ok()).map(str::to_string);
    }
    let mut v = body;
    for part in field.split('.') {
        v = match v {
            serde_json::Value::Object(m) => m.get(part)?,
            serde_json::Value::Array(a) => a.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    })
}

impl Hooks {
    pub fn new(engine: Arc<Engine>, github: Option<GitHub>) -> Self {
        Hooks { engine, github, buckets: Mutex::new(HashMap::new()) }
    }

    fn rate_ok(&self, id: &str, per_min: i32) -> bool {
        let cap = f64::from(per_min.max(1));
        let now = Instant::now();
        let mut b = self.buckets.lock();
        let e = b.entry(id.to_string()).or_insert((cap, now));
        e.0 = (e.0 + now.duration_since(e.1).as_secs_f64() * cap / 60.0).min(cap);
        e.1 = now;
        if e.0 < 1.0 {
            return false;
        }
        e.0 -= 1.0;
        true
    }

    pub async fn handle(&self, id: &str, headers: &HeaderMap, body: &Bytes) -> Response {
        // an unknown hook and a known one answer alike until the signature holds
        let Ok((hook, secret)) = self.engine.hook_with_secret(id).await else {
            return reply(StatusCode::NOT_FOUND, serde_json::json!({"ok": false}));
        };
        if !self.rate_ok(id, hook.rate_per_min) {
            let _ = self.engine.record_delivery(id, false, 429, "rate-limited", "", "").await;
            return reply(StatusCode::TOO_MANY_REQUESTS, serde_json::json!({"ok": false, "error": "rate limited"}));
        }
        if !hook.enabled {
            return reply(StatusCode::NOT_FOUND, serde_json::json!({"ok": false}));
        }
        if body.len() > MAX_HOOK_BODY {
            return reply(StatusCode::PAYLOAD_TOO_LARGE, serde_json::json!({"ok": false}));
        }
        let auth = pb::HookAuth::try_from(hook.auth).unwrap_or(pb::HookAuth::Github);
        let now_s = self.engine.now() / 1000;
        let (ok, delivery) = match auth {
            pb::HookAuth::Github | pb::HookAuth::Unspecified => {
                let sig = header(headers, "x-hub-signature-256");
                let want = format!("sha256={}", hex_hmac(&secret, &[body]));
                (eq(sig, &want), header(headers, "x-github-delivery").to_string())
            }
            pb::HookAuth::Radiance => {
                let ts = header(headers, "x-radiance-timestamp");
                let fresh = ts.parse::<i64>().is_ok_and(|t| (now_s - t).abs() <= 300);
                let sig = header(headers, "x-radiance-signature");
                let want = format!("sha256={}", hex_hmac(&secret, &[ts.as_bytes(), b".", body]));
                let nonce = header(headers, "x-radiance-nonce");
                (fresh && eq(sig, &want), if nonce.is_empty() { sig.to_string() } else { nonce.to_string() })
            }
            pb::HookAuth::Bearer => {
                let got = header(headers, "authorization").strip_prefix("Bearer ").unwrap_or("");
                (eq(got, &secret), header(headers, "x-request-id").to_string())
            }
        };
        if !ok {
            let _ = self.engine.record_delivery(id, false, 401, "refused:signature", "", "").await;
            return reply(StatusCode::UNAUTHORIZED, serde_json::json!({"ok": false, "error": "signature"}));
        }
        if header(headers, "x-github-event") == "ping" {
            let _ = self.engine.record_delivery(id, false, 200, "ping", "", &delivery).await;
            return reply(StatusCode::OK, serde_json::json!({"ok": true, "pong": true}));
        }
        let parsed: serde_json::Value = if body.is_empty() {
            serde_json::json!({})
        } else {
            match serde_json::from_slice(body) {
                Ok(v) => v,
                Err(_) => serde_json::Value::String(String::from_utf8_lossy(body).into_owned()),
            }
        };
        // A repo hook's filters are for pushes (`ref equals refs/heads/main`): a pull request payload has no top-level
        // `ref`, so they do not apply to it (see docs/STEPS.md section 5).
        let event = header(headers, "x-github-event").to_string();
        let repo_target = match &hook.target {
            Some(pb::hook::Target::Repo(r)) => Some(r.clone()),
            _ => None,
        };
        let filters_apply = repo_target.is_none() || event.is_empty() || event == "push";
        let mut pull_request: Option<PullRequest> = None;
        if let Some(repo) = &repo_target {
            let ignored = match event.as_str() {
                "" | "push" => None,
                "pull_request" => match pr_event(&parsed, repo) {
                    Ok(pr) => {
                        pull_request = Some(pr);
                        None
                    }
                    Err(why) => Some(why),
                },
                other => Some(format!("event {other:?} is not one a repo hook uses")),
            };
            if let Some(why) = ignored {
                tracing::info!("hook {id}: ignored: {why}");
                let _ = self.engine.record_delivery(id, false, 200, &format!("ignored:{}", why.chars().take(80).collect::<String>()), "", &delivery).await;
                return reply(StatusCode::OK, serde_json::json!({"ok": true, "ignored": why}));
            }
        }
        for f in hook.filters.iter().filter(|_| filters_apply) {
            let v = lookup(&parsed, headers, &f.field).unwrap_or_default();
            let pass = if f.equals.is_empty() { regex::Regex::new(&f.matches).is_ok_and(|r| r.is_match(&v)) } else { v == f.equals };
            if !pass {
                let _ = self.engine.record_delivery(id, false, 200, "filtered", "", &delivery).await;
                return reply(StatusCode::OK, serde_json::json!({"ok": true, "filtered": true}));
            }
        }
        // a replay is refused once its delivery id was recorded
        if !delivery.is_empty() {
            match self.engine.record_delivery(id, false, 202, "accepted", "", &delivery).await {
                Err(Error::AlreadyExists(_)) => return reply(StatusCode::CONFLICT, serde_json::json!({"ok": false, "error": "replay"})),
                Err(e) => tracing::warn!("hook {id}: {e}"),
                Ok(()) => {}
            }
        }
        let params: std::collections::BTreeMap<String, String> =
            hook.param_map.iter().filter_map(|(k, path)| lookup(&parsed, headers, path).map(|v| (k.clone(), v))).collect();
        let started = match &hook.target {
            Some(pb::hook::Target::Job(spec)) => {
                let mut spec = spec.clone();
                if spec.payload.is_empty() {
                    spec.payload = body.to_vec();
                    spec.content_type = "application/json".into();
                }
                spec.params.extend(params.clone());
                spec.tags.push(format!("hook:{id}"));
                let rid = if delivery.is_empty() { None } else { Some(format!("hook-{id}-{delivery}")) };
                self.engine
                    .dispatch_many(vec![NewJob { spec, app: "hook".into(), request_id: rid, ..Default::default() }])
                    .await
                    .map(|v| v.first().map(|(j, _)| j.id.clone()).unwrap_or_default())
            }
            Some(pb::hook::Target::Pipeline(name)) => self
                .engine
                .start_run(name, params, &format!("hook:{id}"), parsed.clone(), "hook", if delivery.is_empty() { None } else { Some(format!("hook-{delivery}")) })
                .await
                .map(|r| r.id),
            Some(pb::hook::Target::Repo(repo)) => match &pull_request {
                Some(pr) => self.repo_pull_request(pr, &parsed).await,
                None => self.repo_push(repo, &parsed).await,
            },
            None => Err(Error::Invalid("hook has no target".into())),
        };
        match started {
            Ok(r) => {
                let _ = self.engine.record_delivery(id, false, 202, "started", &r, "").await;
                reply(StatusCode::ACCEPTED, serde_json::json!({"ok": true, "ref": r}))
            }
            Err(e) => {
                let _ = self.engine.record_delivery(id, false, 422, &format!("refused:{e}"), "", "").await;
                reply(StatusCode::UNPROCESSABLE_ENTITY, serde_json::json!({"ok": false, "error": e.to_string()}))
            }
        }
    }

    /// A GitHub push for a repo hook: the pipelines in `.flow/` at the pushed commit, then the ones `on.push` asks.
    pub(crate) async fn repo_push(&self, repo: &str, body: &serde_json::Value) -> Result<String, Error> {
        let gh = self.github.as_ref().ok_or_else(|| Error::Unavailable("no GitHub token configured".into()))?;
        let full = body.pointer("/repository/full_name").and_then(|v| v.as_str()).unwrap_or("");
        if !full.eq_ignore_ascii_case(repo) {
            return Err(Error::Invalid(format!("push from {full}, hook is for {repo}")));
        }
        let git_ref = body.get("ref").and_then(|v| v.as_str()).unwrap_or("");
        let sha = body.get("after").and_then(|v| v.as_str()).unwrap_or("");
        if sha.chars().all(|c| c == '0') {
            return Ok(String::new()); // a deleted branch
        }
        let files = gh.flow_files(repo, sha).await?;
        // what the Repositories page shows as "no .flow folder yet": the default branch's last push says
        let default = body.pointer("/repository/default_branch").and_then(|v| v.as_str()).unwrap_or("");
        if default.is_empty() || git_ref == format!("refs/heads/{default}") {
            let _ = self.engine.gh_set_flow_files(repo, files.len() as i64).await;
        }
        let results = self.engine.sync_repo(repo, git_ref, sha, files, body.clone()).await?;
        let mut started = Vec::new();
        let mut failed = Vec::new();
        for (path, outcome) in results {
            match outcome {
                SyncOutcome::Started(id) => started.push(id),
                SyncOutcome::Skipped(why) => tracing::info!("repo {repo}@{sha}: {path} {why}"),
                SyncOutcome::Failed(e) => failed.push(format!("{path}: {e}")),
                SyncOutcome::NotTriggered => {}
            }
        }
        if !failed.is_empty() {
            tracing::warn!("repo {repo}@{sha}: {}", failed.join("; "));
        }
        Ok(started.join(","))
    }

    /// A GitHub pull request for a repo hook: the pipelines in `.flow/` at the head commit whose `on.pull_request` asks
    /// for the base branch run as untrusted pre-merge CI. The changed paths are only fetched when a pipeline filters
    /// on them, and a failed or incomplete list means "run".
    pub(crate) async fn repo_pull_request(&self, pr: &PullRequest, body: &serde_json::Value) -> Result<String, Error> {
        let gh = self.github.as_ref().ok_or_else(|| Error::Unavailable("no GitHub token configured".into()))?;
        let files = gh.flow_files(&pr.repo, &pr.head_sha).await?;
        let filters = files.iter().any(|(_, y)| {
            radiance_flow_pipelines::parse(y).ok().is_some_and(|d| {
                d.on.matches_pull_request(&pr.base_branch) && d.on.pull_request.as_ref().is_some_and(|p| !p.paths.is_empty() || !p.paths_ignore.is_empty())
            })
        });
        let changed = if filters {
            match gh.pull_files(&pr.repo, pr.number).await {
                Ok(list) => {
                    if list.is_none() {
                        tracing::warn!("repo {}#{}: too many changed files to list, running the pipelines", pr.repo, pr.number);
                    }
                    list
                }
                Err(e) => {
                    tracing::warn!("repo {}#{}: changed files unavailable ({e}), running the pipelines", pr.repo, pr.number);
                    None
                }
            }
        } else {
            None
        };
        let results = self.engine.sync_pull_request(pr, files, changed, body.clone()).await?;
        let mut started = Vec::new();
        for (path, outcome) in results {
            match outcome {
                SyncOutcome::Started(id) => started.push(id),
                SyncOutcome::Skipped(why) => tracing::info!("repo {}#{}: {path} {why}", pr.repo, pr.number),
                SyncOutcome::NotTriggered => {}
                SyncOutcome::Failed(e) => {
                    tracing::warn!("repo {}#{}: {path}: {e}", pr.repo, pr.number);
                    // the PR must not look green because its pipeline could not even start
                    let stem = path.rsplit('/').next().unwrap_or(&path).trim_end_matches(".yml").trim_end_matches(".yaml").to_owned();
                    let status = CommitStatus {
                        repo: pr.repo.clone(),
                        sha: pr.head_sha.clone(),
                        state: StatusState::Error,
                        context: format!("flow/{stem}"),
                        description: format!("Not started: {e}").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(140).collect(),
                        target_url: String::new(),
                    };
                    let gh = gh.clone();
                    tokio::spawn(async move {
                        if let Err(e) = gh.post_status(&status).await {
                            tracing::warn!("status for {}: {e}", status.context);
                        }
                    });
                }
            }
        }
        Ok(started.join(","))
    }
}
