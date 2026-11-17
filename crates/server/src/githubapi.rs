//! The `Github` service (proto/radiance/flow/v1/github.proto): what the Repositories page asks. Looking needs the
//! monitor scope (staff may look), re-reading from GitHub needs admin (the owner). No secret passes through here.
use radiance_flow_core::pb;
use radiance_flow_core::{Error, Repo, Result};

use crate::api::Api;
use crate::auth::Principal;

fn summary(r: Repo, pipelines: i32, last_run_state: String, last_run_at: i64) -> pb::RepoSummary {
    pb::RepoSummary {
        full_name: r.full_name,
        installation_id: r.installation_id,
        account: r.account,
        default_branch: r.default_branch,
        pipelines,
        flow_files: r.flow_files as i32,
        last_event_at: r.last_event_at,
        last_event: r.last_event,
        last_run_state,
        last_run_at,
    }
}

fn rate_limit(r: radiance_flow_ghclient::RateLimit) -> pb::RateLimit {
    pb::RateLimit {
        credential: r.label,
        limit: r.limit,
        remaining: r.remaining,
        reset_at: r.reset,
        resource: r.resource,
        updated_at: r.updated_at_ms,
        blocked_until: r.blocked_until,
    }
}

fn active(state: &str) -> bool {
    matches!(state, "RUN_STATE_QUEUED" | "RUN_STATE_RUNNING" | "RUN_STATE_WAITING_APPROVAL")
}

/// Flow's check state of a commit from its runs (newest first): running while any pipeline's latest run is going,
/// failed when one failed or was cancelled, passed when all passed, none when Flow has no run on it.
fn check_state(runs: &[pb::RepoRun]) -> &'static str {
    let mut seen: Vec<&str> = Vec::new();
    let mut latest: Vec<&pb::RepoRun> = Vec::new();
    for r in runs {
        if !seen.contains(&r.pipeline.as_str()) {
            seen.push(&r.pipeline);
            latest.push(r);
        }
    }
    if latest.is_empty() {
        "none"
    } else if latest.iter().any(|r| active(&r.state)) {
        "running"
    } else if latest.iter().any(|r| r.state != "RUN_STATE_SUCCEEDED") {
        "failed"
    } else {
        "passed"
    }
}

impl Api {
    pub async fn github_get_app(&self, p: &Principal, _: pb::Empty) -> Result<pb::GithubApp> {
        p.require_monitor()?;
        let (installations, repos, last_event_at, last_event) = self.engine.gh_counts().await?;
        let personal_token = self.github.as_ref().is_some_and(crate::github::GitHub::has_personal_token);
        let mut out = pb::GithubApp {
            installations,
            repos,
            last_event_at,
            last_event,
            personal_token,
            connect_url: "/github/app/connect".into(),
            rate_limits: self.github.as_ref().map(crate::github::GitHub::rate_limits).unwrap_or_default().into_iter().map(rate_limit).collect(),
            ..Default::default()
        };
        if let Some(app) = self.github.as_ref().and_then(|g| g.app()) {
            out.org.clone_from(&app.org);
            out.webhook_url = app.webhook_url();
            if let Some(c) = app.creds() {
                out.configured = true;
                out.app_id = c.info.app_id;
                out.slug.clone_from(&c.info.slug);
                out.name.clone_from(&c.info.name);
                out.html_url.clone_from(&c.info.html_url);
                out.created_at = c.info.created_at;
                out.install_url = app.install_url(&c.info.slug);
                out.settings_url = app.settings_url(&c.info.slug);
            }
        }
        Ok(out)
    }

    pub async fn github_list_repos(&self, p: &Principal, r: pb::ListReposRequest) -> Result<pb::ListReposResponse> {
        p.require_monitor()?;
        let (rows, next) = self.engine.gh_list_repos(&r.search, r.page.as_ref()).await?;
        let stats = self.engine.gh_repo_stats(rows.iter().map(|x| x.full_name.clone()).collect()).await?;
        let repos = rows.into_iter().zip(stats).map(|(row, (n, state, at))| summary(row, n, state, at)).collect();
        Ok(pb::ListReposResponse { repos, page: Some(pb::PageInfo { next, total: -1 }) })
    }

    pub async fn github_get_repo(&self, p: &Principal, r: pb::RepoRef) -> Result<pb::RepoDetail> {
        p.require_monitor()?;
        let repo = self.engine.gh_get_repo(&r.full_name).await?.ok_or_else(|| Error::NotFound(format!("repository {}", r.full_name)))?;
        let name = repo.full_name.clone();
        let default = repo.default_branch.clone();
        let mut out = pb::RepoDetail { html_url: format!("https://github.com/{name}"), ..Default::default() };
        let mut heads = Vec::new();
        let mut pulls = Vec::new();
        let mut flow_files = repo.flow_files;
        if let Some(gh) = &self.github {
            match gh.open_pulls(&name).await {
                Ok(list) => {
                    heads = list.iter().map(|x| x.head_sha.clone()).collect();
                    pulls = list;
                }
                Err(e) => out.pulls_error = e.to_string(),
            }
            if default.is_empty() {
                out.flow_error = "The default branch is not known yet: press Refresh.".into();
            } else {
                match gh.flow_paths(&name, &default).await {
                    Ok(paths) => {
                        flow_files = paths.len() as i64;
                        let _ = self.engine.gh_set_flow_files(&name, flow_files).await;
                        out.flow_paths = paths;
                    }
                    Err(e) => out.flow_error = e.to_string(),
                }
            }
        } else {
            out.pulls_error = "GitHub is not configured on this Flow.".into();
        }
        let (pipelines, runs, pr_runs) = self.engine.gh_repo_activity(&name, heads).await?;
        let on_default = format!("refs/heads/{default}");
        let mut shown: Vec<pb::RepoRun> = if default.is_empty() { Vec::new() } else { runs.iter().filter(|x| x.r#ref == on_default).cloned().collect() };
        if shown.is_empty() {
            shown = runs.clone();
        }
        shown.truncate(10);
        out.pulls = pulls
            .into_iter()
            .map(|x| {
                let theirs: Vec<pb::RepoRun> = pr_runs.iter().filter(|r| r.sha == x.head_sha).cloned().collect();
                pb::RepoPull { number: x.number, title: x.title, author: x.author, url: x.url, check_state: check_state(&theirs).into(), head_sha: x.head_sha, runs: theirs }
            })
            .collect();
        let last = runs.first();
        let mut repo = repo;
        repo.flow_files = flow_files;
        out.repo = Some(summary(repo, pipelines.len() as i32, last.map(|l| l.state.clone()).unwrap_or_default(), last.map_or(0, |l| l.created_at)));
        out.pipelines = pipelines;
        out.runs = shown;
        Ok(out)
    }

    /// Re-reads the installations and their repositories from GitHub, then learns which repos have a `.flow` folder.
    pub async fn github_refresh(&self, p: &Principal, _: pb::Empty) -> Result<pb::RefreshResponse> {
        p.require_admin()?;
        let gh = self.github.as_ref().ok_or_else(|| Error::Unavailable("GitHub is not configured".into()))?;
        let app = gh.app().ok_or_else(|| Error::Precondition("no GitHub App is connected".into()))?;
        let (installations, repos) = app.sync().await?;
        let (rows, _) = self.engine.gh_list_repos("", Some(&pb::Page { size: 500, after: String::new() })).await?;
        for r in rows.into_iter().filter(|r| r.flow_files < 0 && !r.default_branch.is_empty()).take(50) {
            match gh.flow_paths_fresh(&r.full_name, &r.default_branch).await {
                Ok(paths) => {
                    let _ = self.engine.gh_set_flow_files(&r.full_name, paths.len() as i64).await;
                }
                Err(e) => tracing::warn!("repo {}: reading .flow: {e}", r.full_name),
            }
        }
        self.engine.audit(&p.who(), "", "github.refresh", "", "");
        Ok(pb::RefreshResponse { installations: installations as i32, repos: repos as i32 })
    }
}
