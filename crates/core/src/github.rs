//! GitHub bookkeeping for the GitHub App (issue #22): the installations and the repositories they cover, the one-time
//! state of the App manifest flow, webhook deliveries seen once, and the Check Run each pipeline run keeps on GitHub.
//! The App's keys and secrets are NOT here (the server keeps them in files).
//!
//! The tables are created with `IF NOT EXISTS` on every open, outside the numbered schema versions, so this module
//! never competes with another change for a version number.
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};

use crate::engine::Engine;
use crate::error::Result;
use crate::id::Id;
use crate::jobs::{like_escape, page_size};
use radiance_flow_proto::v1 as pb;

pub(crate) const TABLES: &str = r"
CREATE TABLE IF NOT EXISTS gh_installations (
  id INTEGER PRIMARY KEY,
  account TEXT NOT NULL DEFAULT '',
  account_type TEXT NOT NULL DEFAULT '',
  repo_selection TEXT NOT NULL DEFAULT '',
  suspended INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS gh_repos (
  full_name TEXT PRIMARY KEY COLLATE NOCASE,
  installation_id INTEGER NOT NULL,
  default_branch TEXT NOT NULL DEFAULT '',
  flow_files INTEGER NOT NULL DEFAULT -1,
  last_event TEXT NOT NULL DEFAULT '',
  last_event_at INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS gh_repos_installation ON gh_repos(installation_id);
CREATE TABLE IF NOT EXISTS gh_deliveries (
  delivery TEXT PRIMARY KEY,
  at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS gh_states (
  state_hash TEXT PRIMARY KEY,
  expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS gh_check_runs (
  run_id BLOB PRIMARY KEY,
  repo TEXT NOT NULL,
  sha TEXT NOT NULL,
  check_id INTEGER NOT NULL,
  status TEXT NOT NULL
) WITHOUT ROWID;
";

/// Deliveries are remembered this long (GitHub redelivers within hours, not weeks).
const DELIVERY_KEEP_MS: i64 = 14 * 86_400_000;

pub type CheckFuture<'a> = Pin<Box<dyn Future<Output = std::result::Result<Option<i64>, String>> + Send + 'a>>;
pub type TokenFuture<'a> = Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>>;
/// Why a job token could not be made: the plain-words reason (it names the repository), and whether trying again
/// later can help (a network error, GitHub 5xx, 429 or a rate limit) or not (no App, repo not covered, 401, 403, 404, 422).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedError {
    pub message: String,
    pub retry: bool,
}

impl ScopedError {
    pub fn permanent(message: impl Into<String>) -> Self {
        Self { message: message.into(), retry: false }
    }

    pub fn transient(message: impl Into<String>) -> Self {
        Self { message: message.into(), retry: true }
    }
}

/// A cut-down token, or why there is none.
pub type ScopedFuture<'a> = Pin<Box<dyn Future<Output = std::result::Result<String, ScopedError>> + Send + 'a>>;

/// Where a Check Run goes (the server's GitHub client).
pub trait CheckPoster: Send + Sync {
    /// Creates (`check.check_id` is `None`) or updates the Check Run. `Ok(None)`: the GitHub App does not cover this
    /// repo, so nothing was posted and the caller falls back to commit statuses. `Ok(Some(id))`: GitHub's check run id.
    fn post<'a>(&'a self, check: &'a CheckRun) -> CheckFuture<'a>;
}

/// Tokens the App makes for a repo. `token` is what the steps (`uses: checkout`) read through `secrets.github_app`:
/// cut down to that repo with `contents: read`, never the full installation token. `None`: the App does not cover the repo.
pub trait RepoTokens: Send + Sync {
    fn token<'a>(&'a self, repo: &'a str) -> TokenFuture<'a>;

    /// A short-lived token for one job, cut down to `repo` and to `contents` at `level` (`read` or `write`): what a
    /// `github_token` step gets (docs/STEPS.md §8). `Err` is the reason there is none, ready to show.
    fn scoped<'a>(&'a self, repo: &'a str, level: &'a str) -> ScopedFuture<'a> {
        let _ = level;
        Box::pin(async move { Err(ScopedError::permanent(format!("no GitHub App installation covers {repo}"))) })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckStatus {
    Queued,
    InProgress,
    Completed,
}

impl CheckStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => Self::Queued,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            _ => return None,
        })
    }
}

/// One Check Run to create or update: one per pipeline run, named `flow/<pipeline>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRun {
    pub repo: String,
    pub sha: String,
    pub name: String,
    pub status: CheckStatus,
    /// `success`, `failure` or `cancelled`, when completed.
    pub conclusion: Option<&'static str>,
    pub title: String,
    pub summary: String,
    pub details_url: String,
    /// The Flow run's id.
    pub external_id: String,
    pub check_id: Option<i64>,
    /// Annotations to add with this update (at most 50: GitHub's limit per update).
    pub annotations: Vec<CheckAnnotation>,
}

/// One annotation on a file line of a check run (a finding of the code quality steps).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckAnnotation {
    pub path: String,
    pub line: i64,
    /// `notice`, `warning` or `failure`.
    pub level: &'static str,
    pub title: String,
    pub message: String,
}

/// The two hooks the server plugs in (both empty until a GitHub client is configured).
#[derive(Default)]
pub struct Wiring {
    pub(crate) checks: Mutex<Option<Arc<dyn CheckPoster>>>,
    pub(crate) tokens: Mutex<Option<Arc<dyn RepoTokens>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub id: i64,
    pub account: String,
    pub account_type: String,
    pub repo_selection: String,
    pub suspended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoIn {
    pub full_name: String,
    pub default_branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub full_name: String,
    pub installation_id: i64,
    pub account: String,
    pub default_branch: String,
    pub flow_files: i64,
    pub last_event: String,
    pub last_event_at: i64,
}

fn repo_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Repo> {
    Ok(Repo {
        full_name: r.get(0)?,
        installation_id: r.get(1)?,
        default_branch: r.get(2)?,
        flow_files: r.get(3)?,
        last_event: r.get(4)?,
        last_event_at: r.get(5)?,
        account: r.get(6)?,
    })
}

const REPO_COLS: &str = "r.full_name, r.installation_id, r.default_branch, r.flow_files, r.last_event, r.last_event_at,
    COALESCE((SELECT account FROM gh_installations i WHERE i.id = r.installation_id), '')";

fn run_state_name(n: i32) -> String {
    pb::RunState::try_from(n).map_or_else(|_| "RUN_STATE_UNSPECIFIED".to_owned(), |s| s.as_str_name().to_owned())
}

fn run_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<pb::RepoRun> {
    Ok(pb::RepoRun {
        id: Id::from_bytes(&r.get::<_, Vec<u8>>(0)?).map(|i| i.to_string()).unwrap_or_default(),
        pipeline: r.get(1)?,
        number: r.get(2)?,
        state: run_state_name(r.get(3)?),
        trigger: r.get(4)?,
        sha: r.get(5)?,
        r#ref: r.get(6)?,
        created_at: r.get(7)?,
        finished_at: r.get(8)?,
    })
}

const RUN_COLS: &str = "id, pipeline, number, state, trigger, sha, src_ref, created_at, finished_at";

impl Engine {
    pub fn set_check_poster(&self, p: Arc<dyn CheckPoster>) {
        *self.gh.checks.lock() = Some(p);
    }

    pub fn set_repo_tokens(&self, p: Arc<dyn RepoTokens>) {
        *self.gh.tokens.lock() = Some(p);
    }

    pub(crate) fn check_poster(&self) -> Option<Arc<dyn CheckPoster>> {
        self.gh.checks.lock().clone()
    }

    pub(crate) fn repo_tokens(&self) -> Option<Arc<dyn RepoTokens>> {
        self.gh.tokens.lock().clone()
    }

    // ---- installations and repositories ----------------------------------------------------------------------

    pub async fn gh_put_installation(&self, i: Installation) -> Result<()> {
        let now = self.now();
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO gh_installations(id, account, account_type, repo_selection, suspended, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(id) DO UPDATE SET account = excluded.account, account_type = excluded.account_type,
                       repo_selection = excluded.repo_selection, suspended = excluded.suspended, updated_at = excluded.updated_at",
                    params![i.id, i.account, i.account_type, i.repo_selection, i.suspended, now],
                )
                .map(|_| ())
            })
            .await
    }

    /// The App was uninstalled: the installation and every repo it covered go.
    pub async fn gh_remove_installation(&self, id: i64) -> Result<()> {
        self.store
            .write(move |c| {
                c.execute("DELETE FROM gh_repos WHERE installation_id = ?1", [id])?;
                c.execute("DELETE FROM gh_installations WHERE id = ?1", [id]).map(|_| ())
            })
            .await
    }

    /// Adds repos to an installation (an existing one keeps its read state and only learns the installation and, when
    /// given, the default branch).
    pub async fn gh_add_repos(&self, installation: i64, repos: Vec<RepoIn>) -> Result<()> {
        let now = self.now();
        self.store
            .write(move |c| {
                for r in repos {
                    c.execute(
                        "INSERT INTO gh_repos(full_name, installation_id, default_branch, updated_at) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(full_name) DO UPDATE SET installation_id = excluded.installation_id, updated_at = excluded.updated_at,
                           default_branch = CASE WHEN excluded.default_branch = '' THEN gh_repos.default_branch ELSE excluded.default_branch END",
                        params![r.full_name, installation, r.default_branch, now],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn gh_remove_repos(&self, installation: i64, names: Vec<String>) -> Result<()> {
        self.store
            .write(move |c| {
                for n in names {
                    c.execute("DELETE FROM gh_repos WHERE full_name = ?1 AND installation_id = ?2", params![n, installation])?;
                }
                Ok(())
            })
            .await
    }

    /// Makes the installation's repos exactly `repos` (a full re-read from GitHub).
    pub async fn gh_set_repos(&self, installation: i64, repos: Vec<RepoIn>) -> Result<()> {
        let keep: Vec<String> = repos.iter().map(|r| r.full_name.to_ascii_lowercase()).collect();
        self.gh_add_repos(installation, repos).await?;
        self.store
            .write(move |c| {
                let have: Vec<String> = c
                    .prepare("SELECT full_name FROM gh_repos WHERE installation_id = ?1")?
                    .query_map([installation], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                for n in have.into_iter().filter(|n| !keep.contains(&n.to_ascii_lowercase())) {
                    c.execute("DELETE FROM gh_repos WHERE full_name = ?1", [n])?;
                }
                Ok(())
            })
            .await
    }

    /// Notes a delivery for a repo (shown as "last event at").
    pub async fn gh_touch_repo(&self, full_name: &str, event: &str) -> Result<()> {
        let (n, e, now) = (full_name.to_owned(), event.to_owned(), self.now());
        self.store
            .write(move |c| c.execute("UPDATE gh_repos SET last_event = ?2, last_event_at = ?3 WHERE full_name = ?1", params![n, e, now]).map(|_| ()))
            .await
    }

    pub async fn gh_set_flow_files(&self, full_name: &str, n: i64) -> Result<()> {
        let name = full_name.to_owned();
        self.store.write(move |c| c.execute("UPDATE gh_repos SET flow_files = ?2 WHERE full_name = ?1", params![name, n]).map(|_| ())).await
    }

    pub async fn gh_installation_of(&self, full_name: &str) -> Result<Option<i64>> {
        let n = full_name.to_owned();
        self.store
            .read(move |c| {
                c.query_row(
                    "SELECT installation_id FROM gh_repos r WHERE full_name = ?1
                       AND NOT COALESCE((SELECT suspended FROM gh_installations i WHERE i.id = r.installation_id), 0)",
                    [n],
                    |r| r.get(0),
                )
                .optional()
            })
            .await
    }

    pub async fn gh_installations(&self) -> Result<Vec<Installation>> {
        self.store
            .read(|c| {
                c.prepare("SELECT id, account, account_type, repo_selection, suspended FROM gh_installations ORDER BY id")?
                    .query_map([], |r| {
                        Ok(Installation { id: r.get(0)?, account: r.get(1)?, account_type: r.get(2)?, repo_selection: r.get(3)?, suspended: r.get(4)? })
                    })?
                    .collect()
            })
            .await
    }

    /// Installations, repos, and the newest delivery (time and event).
    pub async fn gh_counts(&self) -> Result<(i32, i32, i64, String)> {
        self.store
            .read(|c| {
                let i: i32 = c.query_row("SELECT COUNT(*) FROM gh_installations", [], |r| r.get(0))?;
                let n: i32 = c.query_row("SELECT COUNT(*) FROM gh_repos", [], |r| r.get(0))?;
                let last = c
                    .query_row("SELECT last_event_at, last_event FROM gh_repos ORDER BY last_event_at DESC LIMIT 1", [], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })
                    .optional()?
                    .unwrap_or_default();
                Ok((i, n, last.0, last.1))
            })
            .await
    }

    pub async fn gh_get_repo(&self, full_name: &str) -> Result<Option<Repo>> {
        let n = full_name.to_owned();
        self.store.read(move |c| c.query_row(&format!("SELECT {REPO_COLS} FROM gh_repos r WHERE r.full_name = ?1"), [n], repo_row).optional()).await
    }

    /// A page of the installed repos by name (the cursor is the last name), with a search on the name.
    pub async fn gh_list_repos(&self, search: &str, page: Option<&pb::Page>) -> Result<(Vec<Repo>, String)> {
        let size = page_size(page);
        let after = page.map(|p| p.after.clone()).unwrap_or_default();
        let like = format!("%{}%", like_escape(search));
        let mut rows = self
            .store
            .read(move |c| {
                c.prepare(&format!(
                    "SELECT {REPO_COLS} FROM gh_repos r WHERE r.full_name > ?1 AND r.full_name LIKE ?2 ESCAPE '\\' ORDER BY r.full_name LIMIT ?3"
                ))?
                .query_map(params![after, like, size as i64 + 1], repo_row)?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await?;
        let next = if rows.len() > size {
            rows.truncate(size);
            rows.last().map(|r| r.full_name.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        Ok((rows, next))
    }

    /// What the database knows about a repo: its saved pipelines, the newest push runs and, for the pull request head
    /// commits asked about, the pull request runs on them.
    pub async fn gh_repo_activity(&self, full_name: &str, heads: Vec<String>) -> Result<(Vec<pb::RepoPipeline>, Vec<pb::RepoRun>, Vec<pb::RepoRun>)> {
        let repo = full_name.to_owned();
        self.store
            .read(move |c| {
                let pipelines = c
                    .prepare("SELECT name, path, sha, ref, updated_at FROM pipelines WHERE repo = ?1 COLLATE NOCASE ORDER BY name")?
                    .query_map([&repo], |r| Ok(pb::RepoPipeline { name: r.get(0)?, path: r.get(1)?, sha: r.get(2)?, r#ref: r.get(3)?, updated_at: r.get(4)? }))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let runs = c
                    .prepare(&format!(
                        "SELECT {RUN_COLS} FROM pipeline_runs WHERE src_repo = ?1 COLLATE NOCASE AND trigger LIKE 'repo:%' ORDER BY id DESC LIMIT 50"
                    ))?
                    .query_map([&repo], run_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut pr_runs = Vec::new();
                for h in heads {
                    let mut s = c.prepare(&format!(
                        "SELECT {RUN_COLS} FROM pipeline_runs WHERE src_repo = ?1 COLLATE NOCASE AND trigger = 'pull_request' AND sha = ?2 ORDER BY id DESC LIMIT 10"
                    ))?;
                    pr_runs.extend(s.query_map(params![repo, h], run_row)?.collect::<rusqlite::Result<Vec<_>>>()?);
                }
                Ok((pipelines, runs, pr_runs))
            })
            .await
    }

    /// Per repo: its saved pipelines, and the state and time of its newest push run (for the list page).
    pub async fn gh_repo_stats(&self, names: Vec<String>) -> Result<Vec<(i32, String, i64)>> {
        self.store
            .read(move |c| {
                let mut out = Vec::new();
                for n in names {
                    let pipelines: i32 = c.query_row("SELECT COUNT(*) FROM pipelines WHERE repo = ?1 COLLATE NOCASE", [&n], |r| r.get(0))?;
                    let last = c
                        .query_row(
                            "SELECT state, created_at FROM pipeline_runs WHERE src_repo = ?1 COLLATE NOCASE AND trigger LIKE 'repo:%' ORDER BY id DESC LIMIT 1",
                            [&n],
                            |r| Ok((r.get::<_, i32>(0)?, r.get::<_, i64>(1)?)),
                        )
                        .optional()?;
                    out.push((pipelines, last.map(|l| run_state_name(l.0)).unwrap_or_default(), last.map_or(0, |l| l.1)));
                }
                Ok(out)
            })
            .await
    }

    // ---- webhook deliveries, manifest state ------------------------------------------------------------------

    /// `true` the first time a delivery id is seen, `false` for a replay.
    pub async fn gh_delivery_once(&self, delivery: &str) -> Result<bool> {
        let (d, now) = (delivery.to_owned(), self.now());
        self.store
            .write(move |c| {
                c.execute("DELETE FROM gh_deliveries WHERE at < ?1", [now - DELIVERY_KEEP_MS])?;
                Ok(c.execute("INSERT OR IGNORE INTO gh_deliveries(delivery, at) VALUES (?1, ?2)", params![d, now])? == 1)
            })
            .await
    }

    /// Remembers the SHA-256 of a manifest `state` for `ttl_ms`.
    pub async fn gh_state_new(&self, state_hash: &str, ttl_ms: i64) -> Result<()> {
        let (h, now) = (state_hash.to_owned(), self.now());
        self.store
            .write(move |c| {
                c.execute("DELETE FROM gh_states WHERE expires_at < ?1", [now])?;
                c.execute("INSERT OR REPLACE INTO gh_states(state_hash, expires_at) VALUES (?1, ?2)", params![h, now + ttl_ms]).map(|_| ())
            })
            .await
    }

    /// Spends a manifest state: `true` once, and only before it expires.
    pub async fn gh_state_take(&self, state_hash: &str) -> Result<bool> {
        let (h, now) = (state_hash.to_owned(), self.now());
        self.store.write(move |c| Ok(c.execute("DELETE FROM gh_states WHERE state_hash = ?1 AND expires_at >= ?2", params![h, now])? == 1)).await
    }

    // ---- check runs ------------------------------------------------------------------------------------------

    pub(crate) async fn gh_check_of(&self, run: Id) -> Result<Option<(i64, CheckStatus)>> {
        self.store
            .read(move |c| {
                c.query_row("SELECT check_id, status FROM gh_check_runs WHERE run_id = ?1", [run.to_bytes()], |r| {
                    Ok((r.get::<_, i64>(0)?, CheckStatus::parse(&r.get::<_, String>(1)?).unwrap_or(CheckStatus::Queued)))
                })
                .optional()
            })
            .await
    }

    pub(crate) async fn gh_check_put(&self, run: Id, repo: &str, sha: &str, check_id: i64, status: CheckStatus) -> Result<()> {
        let (r, s) = (repo.to_owned(), sha.to_owned());
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO gh_check_runs(run_id, repo, sha, check_id, status) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(run_id) DO UPDATE SET check_id = excluded.check_id, status = excluded.status",
                    params![run.to_bytes(), r, s, check_id, status.as_str()],
                )
                .map(|_| ())
            })
            .await
    }

    /// The check run id and status GitHub has for a run (tests and the detail page).
    pub async fn gh_check_state(&self, run: &str) -> Result<Option<(i64, String)>> {
        let Some(id) = Id::parse(run) else { return Ok(None) };
        Ok(self.gh_check_of(id).await?.map(|(i, s)| (i, s.as_str().to_owned())))
    }
}
