//! `POST /hooks/github-app`: the GitHub App's one webhook for every repository it is installed on (issue #22).
//!
//! The signature is checked first (`X-Hub-Signature-256` over the raw body with the App's webhook secret), then the
//! delivery id is spent (`X-GitHub-Delivery`, once). `installation` and `installation_repositories` keep the installed
//! repo list; `push` and `pull_request` do exactly what a per-repo hook does for `.flow` pipelines (the same code).
//! Other events only note that the webhook is alive. The old per-repo hooks keep working beside it.
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use radiance_flow_core::{Error, Installation, RepoIn};

use crate::ghapp::Account;
use crate::hooks::{Hooks, MAX_HOOK_BODY, eq, header, hex_hmac, pr_event, reply};

fn text<'a>(v: &'a serde_json::Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(serde_json::Value::as_str).unwrap_or("")
}

fn repos_of(v: &serde_json::Value, key: &str) -> Vec<RepoIn> {
    v.get(key)
        .and_then(serde_json::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|r| r.get("full_name").and_then(serde_json::Value::as_str))
                .map(|n| RepoIn { full_name: n.to_owned(), default_branch: String::new() })
                .collect()
        })
        .unwrap_or_default()
}

impl Hooks {
    pub async fn handle_app(&self, headers: &HeaderMap, body: &Bytes) -> Response {
        let Some(app) = self.github.as_ref().and_then(|g| g.app()) else {
            return reply(StatusCode::NOT_FOUND, serde_json::json!({"ok": false}));
        };
        let Some(creds) = app.creds() else {
            return reply(StatusCode::NOT_FOUND, serde_json::json!({"ok": false}));
        };
        if body.len() > MAX_HOOK_BODY {
            return reply(StatusCode::PAYLOAD_TOO_LARGE, serde_json::json!({"ok": false}));
        }
        let want = format!("sha256={}", hex_hmac(creds.webhook_secret(), &[body]));
        if !eq(header(headers, "x-hub-signature-256"), &want) {
            return reply(StatusCode::UNAUTHORIZED, serde_json::json!({"ok": false, "error": "signature"}));
        }
        let event = header(headers, "x-github-event").to_owned();
        if event == "ping" {
            return reply(StatusCode::OK, serde_json::json!({"ok": true, "pong": true}));
        }
        let delivery = header(headers, "x-github-delivery");
        if delivery.is_empty() || delivery.len() > 100 {
            return reply(StatusCode::BAD_REQUEST, serde_json::json!({"ok": false, "error": "X-GitHub-Delivery"}));
        }
        match self.engine.gh_delivery_once(delivery).await {
            Ok(true) => {}
            Ok(false) => return reply(StatusCode::CONFLICT, serde_json::json!({"ok": false, "error": "replay"})),
            Err(e) => {
                tracing::warn!("github-app delivery {delivery}: {e}");
                return reply(StatusCode::INTERNAL_SERVER_ERROR, serde_json::json!({"ok": false}));
            }
        }
        let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(body) else {
            return reply(StatusCode::BAD_REQUEST, serde_json::json!({"ok": false, "error": "JSON"}));
        };
        let repo = text(&parsed, "/repository/full_name").to_owned();
        if !repo.is_empty() {
            let _ = self.engine.gh_touch_repo(&repo, &event).await;
            // the repo's default branch rides along on every repository event
            let default = text(&parsed, "/repository/default_branch");
            if !default.is_empty()
                && let Some(inst) = parsed.pointer("/installation/id").and_then(serde_json::Value::as_i64)
            {
                let _ = self.engine.gh_add_repos(inst, vec![RepoIn { full_name: repo.clone(), default_branch: default.to_owned() }]).await;
            }
        }
        let done = match event.as_str() {
            "installation" => self.app_installation(&parsed).await.map(|()| String::new()),
            "installation_repositories" => self.app_installation_repos(&parsed).await.map(|()| String::new()),
            "push" if !repo.is_empty() => self.repo_push(&repo, &parsed).await,
            "pull_request" if !repo.is_empty() => match pr_event(&parsed, &repo) {
                Ok(pr) => self.repo_pull_request(&pr, &parsed).await,
                Err(why) => {
                    tracing::info!("github-app {delivery}: ignored: {why}");
                    return reply(StatusCode::OK, serde_json::json!({"ok": true, "ignored": why}));
                }
            },
            other => {
                return reply(StatusCode::OK, serde_json::json!({"ok": true, "ignored": format!("event {other:?} is only noted")}));
            }
        };
        match done {
            Ok(r) if r.is_empty() => reply(StatusCode::OK, serde_json::json!({"ok": true})),
            Ok(r) => reply(StatusCode::ACCEPTED, serde_json::json!({"ok": true, "ref": r})),
            Err(e) => {
                tracing::warn!("github-app {delivery} ({event}): {e}");
                let code = if matches!(e, Error::Invalid(_)) { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::SERVICE_UNAVAILABLE };
                reply(code, serde_json::json!({"ok": false, "error": e.to_string()}))
            }
        }
    }

    fn installation_of(parsed: &serde_json::Value) -> Option<Installation> {
        let i = parsed.get("installation")?;
        let account: Account = serde_json::from_value(i.get("account").cloned().unwrap_or_default()).unwrap_or_default();
        Some(Installation {
            id: i.get("id")?.as_i64()?,
            account: account.login,
            account_type: account.kind,
            repo_selection: i.get("repository_selection").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            suspended: i.get("suspended_at").is_some_and(|s| !s.is_null()),
        })
    }

    async fn app_installation(&self, parsed: &serde_json::Value) -> Result<(), Error> {
        let inst = Self::installation_of(parsed).ok_or_else(|| Error::Invalid("installation missing".into()))?;
        let id = inst.id;
        match text(parsed, "/action") {
            "deleted" => self.engine.gh_remove_installation(id).await?,
            "suspend" => self.engine.gh_put_installation(Installation { suspended: true, ..inst }).await?,
            _ => {
                self.engine.gh_put_installation(Installation { suspended: false, ..inst }).await?;
                self.engine.gh_add_repos(id, repos_of(parsed, "repositories")).await?;
            }
        }
        if let Some(app) = self.github.as_ref().and_then(|g| g.app()) {
            app.forget_missing();
        }
        Ok(())
    }

    async fn app_installation_repos(&self, parsed: &serde_json::Value) -> Result<(), Error> {
        let inst = Self::installation_of(parsed).ok_or_else(|| Error::Invalid("installation missing".into()))?;
        let id = inst.id;
        self.engine.gh_put_installation(inst).await?;
        self.engine.gh_add_repos(id, repos_of(parsed, "repositories_added")).await?;
        let gone = repos_of(parsed, "repositories_removed").into_iter().map(|r| r.full_name).collect();
        self.engine.gh_remove_repos(id, gone).await?;
        if let Some(app) = self.github.as_ref().and_then(|g| g.app()) {
            app.forget_missing();
        }
        Ok(())
    }
}
