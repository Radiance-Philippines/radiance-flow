//! Inbound webhooks: `POST /hooks/{id}` starts exactly one job or one pipeline, or (a repo hook) loads the repo's
//! `.flow/*.yml` at the pushed commit and runs the pipelines whose `on.push` matches. The rate limit is checked first,
//! then the signature over the raw body (GitHub `X-Hub-Signature-256`, Radiance `X-Radiance-Signature` over
//! "<timestamp>.<body>" within ±5 min, or a bearer secret); a repeated delivery id or nonce is refused.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;
use radiance_flow_core::{Engine, Error, NewJob, SyncOutcome, pb};
use ring::hmac;

use crate::github::GitHub;

pub const MAX_HOOK_BODY: usize = 1024 * 1024;

pub struct Hooks {
    pub engine: Arc<Engine>,
    pub github: Option<GitHub>,
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

fn reply(status: StatusCode, body: serde_json::Value) -> Response {
    (status, [(axum::http::header::CONTENT_TYPE, "application/json")], body.to_string()).into_response()
}

fn hex_hmac(secret: &str, parts: &[&[u8]]) -> String {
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

fn header<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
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
        for f in &hook.filters {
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
            Some(pb::hook::Target::Repo(repo)) => self.repo_push(repo, &parsed).await,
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
    async fn repo_push(&self, repo: &str, body: &serde_json::Value) -> Result<String, Error> {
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
}
