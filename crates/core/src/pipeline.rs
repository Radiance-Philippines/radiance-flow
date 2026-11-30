//! Running pipelines: the run's state lives in `pipeline_runs` / `pipeline_steps`; after every change (a step's job
//! finished, an approval, a re-run) `advance` reconciles the running steps with their jobs, asks the planner
//! (crates/pipelines) what is next and applies it: new step rows, jobs dispatched with a request id per step and
//! generation (so a crash between dispatch and the step update never makes a second job), approvals, skips, the end.
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use radiance_flow_pipelines::{self as pl, Action, RunState, StepRun, StepState};
use radiance_flow_proto::v1::{self as pb, JobSpec, JobState, PipelineSource, RunState as PbRun};
use rusqlite::{OptionalExtension, params};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::jobs::{NewJob, id_col, page_size};

mod status;
pub use status::{CommitStatus, PostFuture, StatusPoster, StatusState};

fn step_to_pb(s: StepState) -> i32 {
    (match s {
        StepState::Waiting => pb::StepState::Waiting,
        StepState::Running => pb::StepState::Running,
        StepState::WaitingApproval => pb::StepState::WaitingApproval,
        StepState::Succeeded => pb::StepState::Succeeded,
        StepState::Failed => pb::StepState::Failed,
        StepState::Skipped => pb::StepState::Skipped,
        StepState::Cancelled => pb::StepState::Cancelled,
    }) as i32
}

fn step_from_pb(s: i32) -> StepState {
    match pb::StepState::try_from(s).unwrap_or(pb::StepState::Waiting) {
        pb::StepState::Running => StepState::Running,
        pb::StepState::WaitingApproval => StepState::WaitingApproval,
        pb::StepState::Succeeded => StepState::Succeeded,
        pb::StepState::Failed => StepState::Failed,
        pb::StepState::Skipped => StepState::Skipped,
        pb::StepState::Cancelled => StepState::Cancelled,
        _ => StepState::Waiting,
    }
}

fn errors_text(errs: &[pl::Error]) -> Vec<String> {
    errs.iter().map(ToString::to_string).collect()
}

/// A run as stored.
struct RunRow {
    pipeline: String,
    number: i64,
    state: i32,
    params: BTreeMap<String, String>,
    params_hash: String,
    trigger: String,
    trigger_body: String,
    created_at: i64,
    finished_at: i64,
    started_by: String,
    sha: String,
    src_repo: String,
    src_ref: String,
    yaml: String,
    outputs: BTreeMap<String, String>,
    cancelled: bool,
}

struct StepRow {
    run: StepRun,
    ord: i64,
    job_id: Option<Id>,
    approved_by: String,
    started_at: i64,
    finished_at: i64,
    generation: i64,
    runner: String,
    needs: Vec<String>,
    continue_on_error: bool,
}

fn load_run(c: &rusqlite::Connection, id: Id) -> rusqlite::Result<Option<(RunRow, Vec<StepRow>)>> {
    let run = c
        .query_row(
            "SELECT pipeline, number, state, params, params_hash, trigger, trigger_body, created_at, finished_at, started_by,
                    sha, yaml, outputs, cancelled, src_repo, src_ref FROM pipeline_runs WHERE id = ?1",
            [id.to_bytes()],
            |r| {
                Ok(RunRow {
                    pipeline: r.get(0)?,
                    number: r.get(1)?,
                    state: r.get(2)?,
                    params: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                    params_hash: r.get(4)?,
                    trigger: r.get(5)?,
                    trigger_body: r.get(6)?,
                    created_at: r.get(7)?,
                    finished_at: r.get(8)?,
                    started_by: r.get(9)?,
                    sha: r.get(10)?,
                    yaml: r.get(11)?,
                    outputs: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or_default(),
                    cancelled: r.get::<_, i64>(13)? != 0,
                    src_repo: r.get(14)?,
                    src_ref: r.get(15)?,
                })
            },
        )
        .optional()?;
    let Some(run) = run else { return Ok(None) };
    let mut s = c.prepare(
        "SELECT key, step, ord, matrix, state, job_id, outputs, untrusted, approved, approved_by, error,
                skipped_upstream_failed, started_at, finished_at, gen,
                COALESCE((SELECT runner FROM jobs WHERE jobs.id = pipeline_steps.job_id), '')
         FROM pipeline_steps WHERE run_id = ?1 ORDER BY ord, key",
    )?;
    let steps = s
        .query_map([id.to_bytes()], |r| {
            let err: String = r.get(10)?;
            Ok(StepRow {
                run: StepRun {
                    key: r.get(0)?,
                    step: r.get(1)?,
                    matrix: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                    state: step_from_pb(r.get(4)?),
                    outputs: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
                    untrusted_outputs: r.get::<_, i64>(7)? != 0,
                    approved: r.get::<_, i64>(8)? != 0,
                    error: if err.is_empty() { None } else { Some(err) },
                    skipped_upstream_failed: r.get::<_, i64>(11)? != 0,
                },
                ord: r.get(2)?,
                job_id: r.get::<_, Option<Vec<u8>>>(5)?.and_then(|b| Id::from_bytes(&b)),
                approved_by: r.get(9)?,
                started_at: r.get(12)?,
                finished_at: r.get(13)?,
                generation: r.get(14)?,
                runner: r.get(15)?,
                needs: Vec::new(),
                continue_on_error: false,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some((run, steps)))
}

/// The trigger kind of a pre-merge CI run: its YAML is a pull request's, not yet merged, so it is untrusted.
pub(crate) const PR_TRIGGER: &str = "pull_request";

/// What a new run is made from: the pipeline's YAML and where that YAML was loaded from.
struct RunSeed {
    name: String,
    yaml: String,
    sha: String,
    src_repo: String,
    src_ref: String,
    /// The run comes from a YAML snapshot that is not (or not only) the saved definition: a pull request, or a push
    /// to a branch other than the default. Its pipeline may not be saved, so numbering falls back to its runs.
    snapshot: bool,
}

/// A pull request event, as `sync_pull_request` needs it.
#[derive(Debug, Clone)]
pub struct PullRequest {
    /// The BASE repo, `owner/name`.
    pub repo: String,
    pub number: u64,
    /// The pull request's base branch (`main`).
    pub base_branch: String,
    /// The head commit (40 hex): its `.flow/*.yml` is what runs.
    pub head_sha: String,
}

/// What `sync_repo` did with one `.flow/*.yml` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome {
    /// Loaded; its `on.push` does not ask for this branch.
    NotTriggered,
    /// Loaded and started: the run id.
    Started(String),
    /// Loaded; the push matched but a path filter skipped it (the reason). Not a failure.
    Skipped(String),
    /// Could not be loaded or started.
    Failed(String),
}

/// GitHub lists at most this many commits in a push body.
const GITHUB_COMMIT_CAP: usize = 20;

/// The files a push changed (union of `added`, `modified`, `removed` of its commits), or `None` when the body cannot
/// be trusted to list them all: no `commits`, none listed, a capped or `size`-mismatched list, a forced push or a
/// newly created branch.
pub(crate) fn changed_files(body: &serde_json::Value) -> Option<Vec<String>> {
    let flag = |k: &str| body.get(k).and_then(serde_json::Value::as_bool).unwrap_or(false);
    if flag("forced") || flag("created") {
        return None;
    }
    let commits = body.get("commits")?.as_array()?;
    let size = body.get("size").and_then(serde_json::Value::as_u64);
    let cap = u64::try_from(GITHUB_COMMIT_CAP).unwrap_or(u64::MAX);
    if commits.is_empty() || commits.len() > GITHUB_COMMIT_CAP || size.is_some_and(|s| s > cap) {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for commit in commits {
        for key in ["added", "modified", "removed"] {
            for f in commit.get(key)?.as_array()? {
                let f = f.as_str()?;
                if !out.iter().any(|o| o == f) {
                    out.push(f.to_owned());
                }
            }
        }
    }
    Some(out)
}

/// The base commit and base branch a pull request run compares with (`source.base_sha`, `source.base_ref`), read from
/// the stored event body. Both empty for any other trigger or a body without them; `Source::checked` validates them.
pub(crate) fn pr_base(trigger: &str, body: &serde_json::Value) -> (String, String) {
    if trigger != PR_TRIGGER {
        return (String::new(), String::new());
    }
    let text = |p: &str| body.pointer(p).and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
    (text("/pull_request/base/sha"), text("/pull_request/base/ref"))
}

impl Engine {
    /// Expands the templates, parses and validates. Returns the plain definition and what the expansion made
    /// (its YAML is what a run keeps, so a run never fetches a template again).
    async fn validate_yaml(&self, yaml: &str) -> std::result::Result<(pl::PipelineDef, pl::Expanded), Vec<String>> {
        self.validate_yaml_with(yaml, true).await
    }

    async fn validate_yaml_with(&self, yaml: &str, fetch: bool) -> std::result::Result<(pl::PipelineDef, pl::Expanded), Vec<String>> {
        let expanded = if fetch { self.expand_yaml(yaml).await? } else { self.expand_yaml_cached(yaml).await? };
        let def = pl::parse(&expanded.yaml).map_err(|e| errors_text(&e))?;
        let errs = pl::validate(&def, &pl::ValidateOptions { machine_labels: self.cfg.machine_labels.clone() });
        if errs.is_empty() { Ok((def, expanded)) } else { Err(errors_text(&errs)) }
    }

    fn pipeline_proto(def: Option<&pl::PipelineDef>, base: pb::Pipeline) -> pb::Pipeline {
        let Some(d) = def else { return base };
        pb::Pipeline {
            description: d.description.clone(),
            params: d
                .params
                .iter()
                .map(|(n, p)| pb::ParamSpec {
                    name: n.clone(),
                    r#type: p.kind.to_string(),
                    default: p.default.clone().unwrap_or_default(),
                    choices: p.choices.clone(),
                    required: p.required,
                    pattern: p.pattern.clone().unwrap_or_default(),
                    description: p.description.clone(),
                })
                .collect(),
            steps: d.steps.keys().cloned().collect(),
            ..base
        }
    }

    /// Checks a pipeline. `fetch: false` (a caller who only monitors) never makes Flow read a template repository: what
    /// is not cached already is reported as not loaded.
    pub async fn validate_pipeline(&self, yaml: &str, fetch: bool) -> pb::ValidateResponse {
        match self.validate_yaml_with(yaml, fetch).await {
            Ok((def, expanded)) => pb::ValidateResponse {
                ok: true,
                errors: Vec::new(),
                parsed: Some(Self::pipeline_proto(Some(&def), pb::Pipeline { name: def.name.clone(), yaml: yaml.into(), ..Default::default() })),
                warnings: expanded.warnings,
            },
            Err(errors) => pb::ValidateResponse { ok: false, errors, parsed: None, warnings: Vec::new() },
        }
    }

    /// Saves a pipeline (its YAML is checked first). A repo pipeline's online edit is committed to the repo by the
    /// server before this is called, with the new commit's sha.
    pub async fn put_pipeline(self: &Arc<Self>, req: pb::PutPipelineRequest, actor: &str) -> Result<pb::Pipeline> {
        let (def, _) = self.validate_yaml(&req.yaml).await.map_err(|e| Error::Invalid(e.join("; ")))?;
        let source = if req.source == PipelineSource::Repo as i32 { PipelineSource::Repo } else { PipelineSource::Flow };
        if source == PipelineSource::Repo && (req.repo.is_empty() || req.path.is_empty()) {
            return Err(Error::Invalid("a repo pipeline needs its repo and path".into()));
        }
        let name = def.name.clone();
        let n2 = name.clone();
        let existing = self
            .store
            .read(move |c| c.query_row("SELECT source, repo FROM pipelines WHERE name = ?1", [n2], |r| Ok((r.get::<_, i32>(0)?, r.get::<_, String>(1)?))).optional())
            .await?;
        if let Some((src, repo)) = existing
            && (src != source as i32 || repo != req.repo)
        {
            return Err(Error::AlreadyExists(format!("pipeline {name} already comes from {}", if repo.is_empty() { "Flow".to_string() } else { repo })));
        }
        let now = self.now();
        let (y, r, p, s, rf, a) = (req.yaml.clone(), req.repo.clone(), req.path.clone(), req.sha.clone(), req.r#ref.clone(), actor.to_string());
        let n3 = name.clone();
        let src = source as i32;
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO pipelines(name, source, repo, path, sha, ref, yaml, updated_at, updated_by)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(name) DO UPDATE SET source = excluded.source, repo = excluded.repo, path = excluded.path,
                       sha = excluded.sha, ref = excluded.ref, yaml = excluded.yaml, updated_at = excluded.updated_at,
                       updated_by = excluded.updated_by",
                    params![n3, src, r, p, s, rf, y, now, a],
                )
                .map(|_| ())
            })
            .await?;
        self.audit(actor, "", "pipeline.put", &name, &req.sha);
        self.get_pipeline(&name).await
    }

    pub async fn get_pipeline(self: &Arc<Self>, name: &str) -> Result<pb::Pipeline> {
        let n = name.to_string();
        let p = self
            .store
            .read(move |c| c.query_row(&format!("SELECT {PIPE_COLS} FROM pipelines WHERE name = ?1"), [n], pipe_from_row).optional())
            .await?
            .ok_or_else(|| Error::NotFound(format!("pipeline {name}")))?;
        let def = pl::parse(&p.yaml).ok();
        Ok(Self::pipeline_proto(def.as_ref(), p))
    }

    pub async fn list_pipelines(self: &Arc<Self>, req: pb::ListPipelinesRequest) -> Result<pb::ListPipelinesResponse> {
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().map(|p| p.after.clone()).unwrap_or_default();
        let search = format!("%{}%", crate::jobs::like_escape(&req.search));
        let mut out = self
            .store
            .read(move |c| {
                let mut s = c.prepare(&format!(
                    "SELECT {PIPE_COLS} FROM pipelines WHERE name > ?1 AND name LIKE ?2 ESCAPE '\\' ORDER BY name LIMIT ?3"
                ))?;
                s.query_map(params![after, search, size as i64 + 1], pipe_from_row)?.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await?;
        let next = if out.len() > size {
            out.truncate(size);
            out.last().map(|p| p.name.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        let pipelines = out
            .into_iter()
            .map(|p| {
                let def = pl::parse(&p.yaml).ok();
                Self::pipeline_proto(def.as_ref(), p)
            })
            .collect();
        Ok(pb::ListPipelinesResponse { pipelines, page: Some(pb::PageInfo { next, total: -1 }) })
    }

    pub async fn delete_pipeline(self: &Arc<Self>, name: &str, actor: &str) -> Result<()> {
        let n = name.to_string();
        let gone = self.store.write(move |c| c.execute("DELETE FROM pipelines WHERE name = ?1", [n])).await?;
        if gone == 0 {
            return Err(Error::NotFound(format!("pipeline {name}")));
        }
        self.audit(actor, "", "pipeline.delete", name, "");
        Ok(())
    }

    /// Handles a push to a repo: the `.flow/*.yml` at the pushed commit, then the pipelines whose `on.push` matches
    /// the branch run. A pipeline's saved definition (yaml, sha, ref) comes from the repo's DEFAULT branch only: a push
    /// there saves it, then runs it. A push to any other branch never saves: a matching pipeline runs from the pushed
    /// YAML snapshot, so a later manual run still uses the default branch's definition.
    pub async fn sync_repo(
        self: &Arc<Self>,
        repo: &str,
        git_ref: &str,
        sha: &str,
        files: Vec<(String, String)>,
        body: serde_json::Value,
    ) -> Result<Vec<(String, SyncOutcome)>> {
        let default_ref = self.default_ref(repo, &body).await;
        let on_default = git_ref == default_ref;
        let mut out = Vec::new();
        let changed = changed_files(&body);
        for (path, yaml) in files {
            if !on_default {
                let outcome = self.sync_branch_file(repo, git_ref, sha, &yaml, changed.as_deref(), &body).await;
                out.push((path, outcome));
                continue;
            }
            let req = pb::PutPipelineRequest {
                yaml: yaml.clone(),
                source: PipelineSource::Repo as i32,
                repo: repo.into(),
                path: path.clone(),
                sha: sha.into(),
                r#ref: git_ref.into(),
                ..Default::default()
            };
            match self.put_pipeline(req, "github").await {
                Ok(p) => {
                    let def = pl::parse(&yaml).ok();
                    let on_branch = def.as_ref().is_some_and(|d| d.on.matches_push(git_ref));
                    let verdict = def.as_ref().map_or(pl::PathVerdict::Run, |d| d.on.path_verdict(changed.as_deref()));
                    if on_branch && verdict != pl::PathVerdict::Run {
                        let why = verdict.skip_reason().unwrap_or("skipped: path filter");
                        out.push((path, SyncOutcome::Skipped(why.to_owned())));
                    } else if on_branch {
                        match self
                            .start_run(&p.name, BTreeMap::new(), &format!("repo:{sha}"), body.clone(), "github", Some(format!("push-{sha}-{}", p.name)))
                            .await
                        {
                            Ok(run) => out.push((path, SyncOutcome::Started(run.id))),
                            Err(e) => out.push((path, SyncOutcome::Failed(e.to_string()))),
                        }
                    } else {
                        out.push((path, SyncOutcome::NotTriggered));
                    }
                }
                Err(e) => out.push((path, SyncOutcome::Failed(e.to_string()))),
            }
        }
        Ok(out)
    }

    /// The full ref of the repo's default branch: what Flow knows of the repo, else the push event's own
    /// `repository.default_branch`, else `refs/heads/main` (logged once).
    async fn default_ref(self: &Arc<Self>, repo: &str, body: &serde_json::Value) -> String {
        let known = self.gh_get_repo(repo).await.ok().flatten().map(|r| r.default_branch).filter(|b| !b.is_empty());
        let branch = known.or_else(|| body.pointer("/repository/default_branch").and_then(|v| v.as_str()).filter(|b| !b.is_empty()).map(str::to_owned));
        match branch {
            Some(b) => format!("refs/heads/{b}"),
            None => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("repo {repo}: default branch unknown, treating refs/heads/main as the default"));
                "refs/heads/main".to_owned()
            }
        }
    }

    /// One `.flow/*.yml` pushed to a non-default branch: runs from its own YAML when `on.push` asks for the branch,
    /// and is never saved.
    async fn sync_branch_file(
        self: &Arc<Self>,
        repo: &str,
        git_ref: &str,
        sha: &str,
        yaml: &str,
        changed: Option<&[String]>,
        body: &serde_json::Value,
    ) -> SyncOutcome {
        let def = match self.validate_yaml(yaml).await {
            Ok((d, _)) => d,
            Err(e) => return SyncOutcome::Failed(e.join("; ")),
        };
        if !def.on.matches_push(git_ref) {
            return SyncOutcome::NotTriggered;
        }
        let verdict = def.on.path_verdict(changed);
        if verdict != pl::PathVerdict::Run {
            return SyncOutcome::Skipped(verdict.skip_reason().unwrap_or("skipped: path filter").to_owned());
        }
        if let Err(e) = self.ensure_own_pipeline(&def.name, repo).await {
            return SyncOutcome::Failed(e.to_string());
        }
        let seed = RunSeed { name: def.name.clone(), yaml: yaml.to_owned(), sha: sha.to_owned(), src_repo: repo.to_owned(), src_ref: git_ref.to_owned(), snapshot: true };
        let request_id = Some(format!("push-{sha}-{}", def.name));
        match self.create_run(seed, BTreeMap::new(), &format!("repo:{sha}"), body.clone(), "github", request_id).await {
            Ok(run) => SyncOutcome::Started(run.id),
            Err(e) => SyncOutcome::Failed(e.to_string()),
        }
    }

    /// A saved pipeline of this name must be the repo's own: a snapshot run never shows up under another's name.
    async fn ensure_own_pipeline(self: &Arc<Self>, name: &str, repo: &str) -> Result<()> {
        let n = name.to_string();
        let saved = self
            .store
            .read(move |c| c.query_row("SELECT source, repo FROM pipelines WHERE name = ?1", [n], |r| Ok((r.get::<_, i32>(0)?, r.get::<_, String>(1)?))).optional())
            .await?;
        if let Some((src, saved_repo)) = saved
            && (src != PipelineSource::Repo as i32 || !saved_repo.eq_ignore_ascii_case(repo))
        {
            return Err(Error::Invalid(format!("pipeline {name} is not a pipeline of {repo}")));
        }
        Ok(())
    }

    /// Pre-merge CI: runs the pipelines of a pull request's head commit whose `on.pull_request` asks for its base
    /// branch. `files` are the `.flow/*.yml` read at the head sha, `changed` the PR's changed paths (`None` when the
    /// list is not complete: the path filters then let it run). The saved pipeline definitions are never touched: each
    /// run carries its own YAML snapshot and is marked untrusted (see docs/STEPS.md section 5).
    pub async fn sync_pull_request(
        self: &Arc<Self>,
        pr: &PullRequest,
        files: Vec<(String, String)>,
        changed: Option<Vec<String>>,
        body: serde_json::Value,
    ) -> Result<Vec<(String, SyncOutcome)>> {
        let sha_ok = pr.head_sha.len() == 40 && pr.head_sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !sha_ok || pr.number == 0 || pr.number > 999_999_999 || pr.base_branch.is_empty() {
            return Err(Error::Invalid("pull request: number, base branch or head sha".into()));
        }
        let src_ref = format!("refs/pull/{}/head", pr.number);
        let mut out = Vec::new();
        for (path, yaml) in files {
            let def = match self.validate_yaml(&yaml).await {
                Ok((d, _)) => d,
                Err(e) => {
                    out.push((path, SyncOutcome::Failed(e.join("; "))));
                    continue;
                }
            };
            if !def.on.matches_pull_request(&pr.base_branch) {
                out.push((path, SyncOutcome::NotTriggered));
                continue;
            }
            let verdict = def.on.pull_request_path_verdict(changed.as_deref());
            if let Some(why) = verdict.skip_reason() {
                out.push((path, SyncOutcome::Skipped(why.to_owned())));
                continue;
            }
            match self.start_pr_run(pr, &src_ref, &def.name, yaml, body.clone()).await {
                Ok(run) => out.push((path, SyncOutcome::Started(run.id))),
                Err(e) => out.push((path, SyncOutcome::Failed(e.to_string()))),
            }
        }
        Ok(out)
    }

    async fn start_pr_run(self: &Arc<Self>, pr: &PullRequest, src_ref: &str, name: &str, yaml: String, body: serde_json::Value) -> Result<pb::PipelineRun> {
        self.ensure_own_pipeline(name, &pr.repo).await?;
        let seed = RunSeed { name: name.to_string(), yaml, sha: pr.head_sha.clone(), src_repo: pr.repo.clone(), src_ref: src_ref.to_string(), snapshot: true };
        let request_id = Some(format!("pr-{}-{}-{name}", pr.number, pr.head_sha));
        self.create_run(seed, BTreeMap::new(), PR_TRIGGER, body, "github", request_id).await
    }

    pub async fn run_pipeline(self: &Arc<Self>, req: pb::RunPipelineRequest, actor: &str, trigger: &str) -> Result<pb::PipelineRun> {
        let params = req.params.into_iter().collect();
        let rid = if req.request_id.is_empty() { None } else { Some(req.request_id) };
        let run = self.start_run(&req.pipeline, params, trigger, serde_json::json!({}), actor, rid).await?;
        self.audit(actor, "", "pipeline.run", &req.pipeline, &run.id);
        Ok(run)
    }

    /// Starts a run: parameters resolved and hashed, the YAML kept with the run (a later edit never changes a running
    /// run), then the first steps go out.
    pub async fn start_run(
        self: &Arc<Self>,
        name: &str,
        given: BTreeMap<String, String>,
        trigger: &str,
        body: serde_json::Value,
        started_by: &str,
        request_id: Option<String>,
    ) -> Result<pb::PipelineRun> {
        let n = name.to_string();
        // The stored definition's own repo/ref/sha: for a push run that is the pushed commit (sync_repo has just stored
        // it), for a manual or API run the last synced one. A DB pipeline has none of them.
        let (yaml, sha, src_repo, src_ref) = self
            .store
            .read(move |c| {
                c.query_row("SELECT yaml, sha, repo, ref FROM pipelines WHERE name = ?1", [n], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
                })
                .optional()
            })
            .await?
            .ok_or_else(|| Error::NotFound(format!("pipeline {name}")))?;
        let seed = RunSeed { name: name.to_string(), yaml, sha, src_repo, src_ref, snapshot: false };
        self.create_run(seed, given, trigger, body, started_by, request_id).await
    }

    /// Creates the run row for `seed` (its YAML is validated first), then advances it.
    async fn create_run(
        self: &Arc<Self>,
        seed: RunSeed,
        given: BTreeMap<String, String>,
        trigger: &str,
        body: serde_json::Value,
        started_by: &str,
        request_id: Option<String>,
    ) -> Result<pb::PipelineRun> {
        let RunSeed { name, yaml, sha, src_repo, src_ref, snapshot } = seed;
        let name = name.as_str();
        let pull_request = trigger == PR_TRIGGER;
        // the run keeps the expanded YAML: a template is read once, when the run starts
        let (def, expanded) = self.validate_yaml(&yaml).await.map_err(|e| Error::Invalid(e.join("; ")))?;
        let yaml = expanded.yaml;
        let params = pl::resolve_params(&def, &given).map_err(|e| Error::Invalid(errors_text(&e).join("; ")))?;
        let hash = pl::params_hash(&params);
        let now = self.now();
        let id = self.ids.next(now);
        let mut body_text = serde_json::to_string(&body).unwrap_or_else(|_| "{}".into());
        if body_text.len() > 1024 * 1024 {
            body_text = "{}".into();
        }
        let (n, t, by, pj) = (name.to_string(), trigger.to_string(), started_by.to_string(), serde_json::to_string(&params).unwrap_or_default());
        let rid = request_id.clone();
        let made = self
            .store
            .write(move |c| {
                if let Some(r) = &rid
                    && let Some(b) = c
                        .query_row("SELECT id FROM pipeline_runs WHERE pipeline = ?1 AND request_id = ?2", params![n, r], |row| row.get::<_, Vec<u8>>(0))
                        .optional()?
                {
                    return Ok(Id::from_bytes(&b).map(|i| (i, false)));
                }
                let counter = |c: &rusqlite::Connection| {
                    c.query_row(
                        "UPDATE pipelines SET next_number = next_number + 1 WHERE name = ?1 RETURNING next_number - 1",
                        [&n],
                        |r| r.get::<_, i64>(0),
                    )
                };
                let number: i64 = if snapshot {
                    // a pull request or a branch push may run a pipeline that is not saved (and is never saved for it): count from its runs
                    match counter(c).optional()? {
                        Some(x) => x,
                        None => c.query_row("SELECT COALESCE(MAX(number), 0) + 1 FROM pipeline_runs WHERE pipeline = ?1", [&n], |r| r.get(0))?,
                    }
                } else {
                    counter(c)?
                };
                c.execute(
                    "INSERT INTO pipeline_runs(id, pipeline, number, state, params, params_hash, trigger, trigger_body, created_at,
                       started_by, sha, yaml, request_id, src_repo, src_ref)
                     VALUES (?1, ?2, ?3, 2, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![id.to_bytes(), n, number, pj, hash, t, body_text, now, by, sha, yaml, rid, src_repo, src_ref],
                )?;
                Ok(Some((id, true)))
            })
            .await?;
        let (rid, fresh) = made.ok_or_else(|| Error::Internal("run".into()))?;
        if fresh {
            self.emit("flow.runs", "started", serde_json::json!({"id": rid.to_string(), "pipeline": name}));
            self.advance_run(rid).await?;
            if pull_request || trigger.starts_with("repo:") {
                self.spawn_status(rid);
            }
        }
        self.get_run(&rid.to_string()).await
    }

    /// The secrets a run's steps may render: Flow's own, plus `github_app`, a GitHub App token for the run's repo cut
    /// down to that repo alone with `contents: read` (never the full installation token: the App's contents permission is
    /// write, and a branch push can render this into a `run:` env), or the personal `github` secret when the App does not
    /// cover it. `github` itself becomes that read token only when no personal one is configured, so a pipeline that
    /// creates releases with the personal token keeps working until it is moved over on purpose.
    ///
    /// `groups` are the variable groups the pipeline links (`groups:` in its YAML); the third answer lists the ones that
    /// do not exist, in the order the pipeline names them.
    async fn run_secrets(self: &Arc<Self>, pipeline: &str, repo: &str, groups: &[String]) -> (BTreeMap<String, String>, BTreeMap<String, String>, Vec<String>) {
        let crate::secrets::Resolved { mut secrets, vars, missing } = self.resolve_scoped(pipeline, repo, groups).await;
        let personal = secrets.get("github").cloned();
        let token = match (self.repo_tokens(), repo.is_empty()) {
            (Some(t), false) => t.token(repo).await,
            _ => None,
        };
        match (token, personal) {
            (Some(t), p) => {
                if p.is_none() {
                    secrets.insert("github".into(), t.clone());
                }
                secrets.insert("github_app".into(), t);
            }
            (None, Some(p)) => {
                secrets.insert("github_app".into(), p);
            }
            (None, None) => {}
        }
        (secrets, vars, missing)
    }

    /// The secret values in effect for a run (by name), looked up when its job goes out: the store, flow.toml and the
    /// GitHub token. Empty when the run is gone.
    pub(crate) async fn run_secret_values(self: &Arc<Self>, run: Id) -> BTreeMap<String, String> {
        let row = self
            .store
            .read(move |c| {
                c.query_row("SELECT pipeline, src_repo, yaml FROM pipeline_runs WHERE id = ?1", [run.to_bytes()], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                })
                .optional()
            })
            .await
            .ok()
            .flatten();
        match row {
            Some((pipeline, repo, yaml)) => {
                let groups = pl::parse(&yaml).map(|d| d.groups).unwrap_or_default();
                self.run_secrets(&pipeline, &repo, &groups).await.0
            }
            None => BTreeMap::new(),
        }
    }

    pub(crate) async fn advance_run_logged(self: &Arc<Self>, run: Id) {
        if let Err(e) = self.advance_run(run).await {
            tracing::warn!("pipeline run {run}: {e}");
        }
    }

    pub(crate) async fn resume_runs(self: &Arc<Self>) {
        self.refan().await;
        // leases that survived a restart get their secret masks back before anything else happens
        self.arm_recovered().await;
        let runs = self
            .store
            .read(|c| {
                let mut s = c.prepare("SELECT id FROM pipeline_runs WHERE state IN (1, 2, 3)")?;
                s.query_map([], |r| id_col(r, 0))?.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap_or_default();
        for r in runs {
            self.advance_run_logged(r).await;
        }
        self.sweep_statuses().await;
    }

    pub(crate) async fn run_is_active(self: &Arc<Self>, run: Id) -> bool {
        self.store
            .read(move |c| c.query_row("SELECT state FROM pipeline_runs WHERE id = ?1", [run.to_bytes()], |r| r.get::<_, i32>(0)).optional())
            .await
            .ok()
            .flatten()
            .is_some_and(|s| matches!(PbRun::try_from(s), Ok(PbRun::Queued | PbRun::Running | PbRun::WaitingApproval)))
    }

    /// Reconciles the run with its jobs, plans, and applies the plan. One advance per run at a time.
    pub(crate) async fn advance_run(self: &Arc<Self>, run: Id) -> Result<()> {
        let lock = Arc::clone(self.run_locks.lock().entry(run).or_default());
        let _guard = lock.lock().await;
        let loaded = self.store.read(move |c| load_run(c, run)).await?;
        let Some((row, mut steps)) = loaded else { return Ok(()) };
        if matches!(PbRun::try_from(row.state), Ok(PbRun::Succeeded | PbRun::Failed | PbRun::Cancelled)) {
            return Ok(());
        }
        let def = pl::parse(&row.yaml).map_err(|e| Error::Invalid(errors_text(&e).join("; ")))?;
        let now = self.now();
        // 1. running steps whose jobs ended
        let mut changed: HashMap<String, bool> = HashMap::new();
        let live: Vec<(usize, Id)> = steps
            .iter()
            .enumerate()
            .filter(|(_, s)| s.run.state == StepState::Running)
            .filter_map(|(i, s)| s.job_id.map(|j| (i, j)))
            .filter(|(_, j)| !self.st.lock().jobs.contains_key(j))
            .collect();
        if !live.is_empty() {
            let ids: Vec<Id> = live.iter().map(|(_, j)| *j).collect();
            let found = self
                .store
                .read(move |c| {
                    let mut s = c.prepare(
                        "SELECT state, outputs, last_error, finished_at,
                                (SELECT runner_kind FROM attempts WHERE job_id = jobs.id ORDER BY number DESC LIMIT 1)
                         FROM jobs WHERE id = ?1",
                    )?;
                    let mut out = Vec::new();
                    for id in &ids {
                        out.push(
                            s.query_row([id.to_bytes()], |r| {
                                Ok((
                                    r.get::<_, i32>(0)?,
                                    r.get::<_, Option<Vec<u8>>>(1)?,
                                    r.get::<_, String>(2)?,
                                    r.get::<_, i64>(3)?,
                                    r.get::<_, Option<i32>>(4)?,
                                ))
                            })
                            .optional()?,
                        );
                    }
                    Ok(out)
                })
                .await?;
            for ((i, _), f) in live.into_iter().zip(found) {
                let s = &mut steps[i];
                if let Some((state, outputs, err, fin, kind)) = f { match JobState::try_from(state) {
                    Ok(JobState::Completed) => {
                        s.run.state = StepState::Succeeded;
                        s.run.outputs = outputs.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
                        s.run.untrusted_outputs = kind == Some(pb::RunnerKind::Https as i32);
                        s.finished_at = fin;
                    }
                    Ok(JobState::Failed) => {
                        s.run.state = StepState::Failed;
                        s.run.error = Some(err);
                        s.finished_at = fin;
                    }
                    Ok(JobState::Cancelled) => {
                        s.run.state = StepState::Cancelled;
                        s.run.error = Some(if err.is_empty() { "cancelled".into() } else { err });
                        s.finished_at = fin;
                    }
                    _ => continue,
                } } else {
                    s.run.state = StepState::Failed;
                    s.run.error = Some("the step's job was deleted".into());
                    s.finished_at = now;
                }
                changed.insert(s.run.key.clone(), true);
            }
        }
        // 2. plan
        let trigger_body: serde_json::Value = serde_json::from_str(&row.trigger_body).unwrap_or(serde_json::Value::Null);
        let (base_sha, base_ref) = pr_base(&row.trigger, &trigger_body);
        let (source, bad) = pl::Source { repo: row.src_repo.clone(), git_ref: row.src_ref.clone(), sha: row.sha.clone(), base_sha, base_ref }.checked();
        for b in bad {
            tracing::warn!("pipeline run {run}: {b}");
        }
        let (secrets, vars, missing_groups) = self.run_secrets(&row.pipeline, &row.src_repo, &def.groups).await;
        // the default branch decides whether a `github_token: write` step may run; looked up only when one exists
        let default_branch = if !row.src_repo.is_empty() && def.steps.values().any(|s| s.github_token.as_deref() == Some("write")) {
            self.gh_get_repo(&row.src_repo).await.ok().flatten().map(|r| r.default_branch).unwrap_or_default()
        } else {
            String::new()
        };
        let mut state = RunState {
            run_id: run.to_string(),
            number: row.number,
            params: row.params.clone(),
            trigger: serde_json::json!({"kind": row.trigger, "body": trigger_body, "sha": row.sha}),
            source,
            steps: steps.iter().map(|s| s.run.clone()).collect(),
            cancelled: row.cancelled,
            untrusted_source: row.trigger == PR_TRIGGER,
            vars,
            default_branch,
        };
        // the planner renders placeholders, not secret values: a job spec is stored in the database, a secret never is
        // (the value is put in when the job goes to a runner, see `Engine::arm_picks`)
        let shadow: BTreeMap<String, String> = secrets.keys().map(|k| (k.clone(), crate::mask::sentinel(k))).collect();
        let mut actions = pl::plan(&def, &state, &shadow);
        if !missing_groups.is_empty() {
            // a linked variable group does not exist: no step may start; each one that was about to fails with the reason
            let why = missing_groups.iter().map(|g| format!("unknown variable group {g}")).collect::<Vec<_>>().join("; ");
            actions = fail_dispatches(&def, &state, &shadow, actions, &why);
        }
        let step_index: HashMap<&str, usize> = def.steps.keys().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
        let mut new_rows: Vec<StepRow> = Vec::new();
        let mut dispatch: Vec<(String, NewJob)> = Vec::new();
        let mut finish: Option<(bool, BTreeMap<String, String>)> = None;
        let mut approvals = Vec::new();
        for a in &actions {
            pl::apply_action(&mut state, a);
            match a {
                Action::Expand { step, children } => {
                    let base = step_index.get(step.as_str()).copied().unwrap_or(0) as i64 * 1000;
                    for (i, (key, matrix)) in children.iter().enumerate() {
                        if steps.iter().any(|s| &s.run.key == key) || new_rows.iter().any(|s| &s.run.key == key) {
                            continue;
                        }
                        new_rows.push(StepRow {
                            run: StepRun { key: key.clone(), step: step.clone(), matrix: matrix.clone(), ..StepRun::default() },
                            ord: base + i as i64,
                            job_id: None,
                            approved_by: String::new(),
                            started_at: 0,
                            finished_at: 0,
                            generation: 0,
                            runner: String::new(),
                            needs: Vec::new(),
                            continue_on_error: false,
                        });
                    }
                }
                Action::Dispatch { key, job } => {
                    let generation = steps.iter().chain(new_rows.iter()).find(|s| &s.run.key == key).map_or(0, |s| s.generation);
                    let mut tags = vec![format!("pipeline:{}", row.pipeline), format!("run:{}", row.number)];
                    if job.tainted {
                        tags.push("tainted".into());
                    }
                    let spec = JobSpec {
                        name: job.name.clone(),
                        queue: job.queue.clone(),
                        payload: job.payload.as_ref().map(|v| serde_json::to_vec(v).unwrap_or_default()).unwrap_or_default(),
                        content_type: "application/json".into(),
                        tags,
                        priority: job.priority,
                        max_attempts: job.max_attempts.unwrap_or(0),
                        timeout_s: job.timeout_s.unwrap_or(0),
                        unique_key: job.unique_key.clone().unwrap_or_default(),
                        runs_on: job.runs_on.clone(),
                        heavy: job.heavy,
                        params: job.params.clone().into_iter().collect(),
                        // only the request (repository and level) is stored; the token is made when the job is leased
                        github_token: job.github_token.as_ref().map(|t| t.level.clone()).unwrap_or_default(),
                        github_token_repo: job.github_token.as_ref().map(|t| t.repo.clone()).unwrap_or_default(),
                        ..Default::default()
                    };
                    dispatch.push((
                        key.clone(),
                        NewJob {
                            spec,
                            app: "flow".into(),
                            request_id: Some(format!("run-{run}-{key}-{generation}")),
                            run: Some(run),
                            step: Some(key.clone()),
                            ..Default::default()
                        },
                    ));
                }
                Action::AwaitApproval { key } => approvals.push(key.clone()),
                Action::Finish { succeeded, outputs } => {
                    finish = Some((*succeeded, outputs.iter().map(|(k, v)| (k.clone(), crate::mask::scrub_sentinels(v))).collect()));
                }
                Action::Skip { .. } | Action::FailStep { .. } => {}
            }
        }
        // 3. jobs first (idempotent by request id), then the rows
        let mut job_of: HashMap<String, Id> = HashMap::new();
        if !dispatch.is_empty() {
            let keys: Vec<String> = dispatch.iter().map(|(k, _)| k.clone()).collect();
            let made = self.dispatch_many(dispatch.into_iter().map(|(_, j)| j).collect()).await;
            match made {
                Ok(made) => {
                    for (k, (j, _)) in keys.into_iter().zip(made) {
                        if let Some(id) = Id::parse(&j.id) {
                            job_of.insert(k, id);
                        }
                    }
                }
                Err(e) => {
                    // a step whose job cannot be made fails (bad spec from the template)
                    for k in keys {
                        if let Some(s) = state.steps.iter_mut().find(|s| s.key == k) {
                            s.state = StepState::Failed;
                            s.error = Some(e.to_string());
                        }
                    }
                }
            }
        }
        let mut writes: Vec<(String, String, i64, String, i32, Option<[u8; 16]>, String, bool, bool, String, bool, i64, i64, i64, bool)> = Vec::new();
        let mut reports: Vec<(String, String)> = Vec::new();
        let mut kept_files: Vec<(String, String)> = Vec::new();
        for s in &state.steps {
            let old = steps.iter().find(|o| o.run.key == s.key);
            let fresh = new_rows.iter().find(|o| o.run.key == s.key);
            let Some(base) = old.or(fresh) else { continue };
            let is_new = old.is_none();
            if !is_new && old.is_some_and(|o| o.run == *s) && !changed.contains_key(&s.key) {
                continue;
            }
            // code quality reports travel in the step's outputs: they are stored apart and kept out of the outputs
            let mut kept_outputs = s.outputs.clone();
            if let Some(report) = crate::quality::take_report(&mut kept_outputs) {
                reports.push((s.key.clone(), report));
            }
            // the same for the `.html` artifacts a step kept on its runner: only metadata is stored
            // (any step may print the key, so it is always taken out; only an `uses: upload-artifact` step's list is kept)
            let upload = def.steps.get(&s.step).is_some_and(|d| d.uses.as_deref() == Some("upload-artifact"));
            if let Some(list) = crate::artifacts::take(&mut kept_outputs)
                && upload
            {
                kept_files.push((s.key.clone(), list));
            }
            let job = job_of.get(&s.key).copied().or(base.job_id);
            let started = if s.state == StepState::Running && base.started_at == 0 { now } else { base.started_at };
            let finished = if s.state.is_terminal() && base.finished_at == 0 { now } else { base.finished_at };
            writes.push((
                s.key.clone(),
                s.step.clone(),
                base.ord,
                serde_json::to_string(&s.matrix).unwrap_or_default(),
                step_to_pb(s.state),
                job.map(Id::to_bytes),
                serde_json::to_string(&kept_outputs).unwrap_or_default(),
                s.untrusted_outputs,
                s.approved,
                s.error.clone().unwrap_or_default(),
                s.skipped_upstream_failed,
                started,
                finished,
                base.generation,
                is_new,
            ));
        }
        for (key, list) in kept_files {
            match self.artifacts_ingest(run, &row.pipeline, row.number, &key, &list).await {
                Ok(n) => tracing::info!("run {run} step {key}: {n} artifact(s) kept"),
                Err(e) => tracing::warn!("run {run} step {key}: artifacts refused: {e}"),
            }
        }
        for (key, report) in reports {
            if row.src_repo.is_empty() {
                continue;
            }
            let meta = crate::quality::RunMeta { run, repo: row.src_repo.clone(), pipeline: row.pipeline.clone(), sha: row.sha.clone(), git_ref: row.src_ref.clone(), at: now };
            if let Err(e) = self.quality_ingest(meta, &key, &report).await {
                tracing::warn!("run {run} step {key}: quality report refused: {e}");
            }
        }
        let run_state = if let Some((ok, _)) = &finish {
            if row.cancelled {
                PbRun::Cancelled
            } else if *ok {
                PbRun::Succeeded
            } else {
                PbRun::Failed
            }
        } else if state.steps.iter().any(|s| s.state == StepState::WaitingApproval)
            && !state.steps.iter().any(|s| s.state == StepState::Running)
        {
            PbRun::WaitingApproval
        } else {
            PbRun::Running
        };
        let outputs = finish.as_ref().map(|(_, o)| serde_json::to_string(o).unwrap_or_default());
        let cancelled = row.cancelled;
        let rs = run_state as i32;
        self.store
            .write(move |c| {
                let mut ins = c.prepare_cached(
                    "INSERT INTO pipeline_steps(run_id, key, step, ord, matrix, state, job_id, outputs, untrusted, approved, error,
                       skipped_upstream_failed, started_at, finished_at, gen)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                     ON CONFLICT(run_id, key) DO UPDATE SET state = excluded.state, job_id = excluded.job_id,
                       outputs = excluded.outputs, untrusted = excluded.untrusted, approved = excluded.approved,
                       error = excluded.error, skipped_upstream_failed = excluded.skipped_upstream_failed,
                       started_at = excluded.started_at, finished_at = excluded.finished_at",
                )?;
                for w in &writes {
                    ins.execute(params![run.to_bytes(), w.0, w.1, w.2, w.3, w.4, w.5, w.6, w.7, w.8, w.9, w.10, w.11, w.12, w.13])?;
                }
                if cancelled && outputs.is_some() {
                    c.execute(
                        "UPDATE pipeline_steps SET state = 7, finished_at = ?2 WHERE run_id = ?1 AND state IN (1, 3)",
                        params![run.to_bytes(), now],
                    )?;
                }
                match &outputs {
                    Some(o) => c.execute(
                        "UPDATE pipeline_runs SET state = ?2, outputs = ?3, finished_at = ?4 WHERE id = ?1",
                        params![run.to_bytes(), rs, o, now],
                    )?,
                    None => c.execute("UPDATE pipeline_runs SET state = ?2 WHERE id = ?1", params![run.to_bytes(), rs])?,
                };
                Ok(())
            })
            .await?;
        for k in approvals {
            self.raise_alert("approval.waiting", &format!("{}#{} {k}", row.pipeline, row.number), &format!("pipeline {} run {} waits for approval of {k}", row.pipeline, row.number)).await;
        }
        if let Some((ok, outputs)) = finish {
            let kind = if cancelled { "pipeline.cancelled" } else if ok { "pipeline.succeeded" } else { "pipeline.failed" };
            self.emit("flow.runs", kind, serde_json::json!({"id": run.to_string(), "pipeline": row.pipeline, "number": row.number}));
            self.outbound_event(kind, serde_json::json!({"id": run.to_string(), "pipeline": row.pipeline, "number": row.number, "outputs": outputs}));
            let _ = self.notices.send(crate::engine::Notice::ScheduleDone(run));
            self.run_locks.lock().remove(&run);
            if row.trigger == PR_TRIGGER || row.trigger.starts_with("repo:") {
                self.spawn_status(run);
            }
        } else {
            self.emit("flow.runs", "changed", serde_json::json!({"id": run.to_string(), "pipeline": row.pipeline}));
        }
        let _ = (&row.created_at, &row.finished_at, &row.started_by, &row.outputs, &row.params_hash);
        Ok(())
    }

    pub async fn get_run(self: &Arc<Self>, id: &str) -> Result<pb::PipelineRun> {
        let rid = Id::parse(id).ok_or_else(|| Error::Invalid("run id".into()))?;
        let (row, steps) = self.store.read(move |c| load_run(c, rid)).await?.ok_or_else(|| Error::NotFound(format!("run {id}")))?;
        let def = pl::parse(&row.yaml).ok();
        Ok(run_proto(rid, &row, &steps, def.as_ref()))
    }

    pub async fn list_runs(self: &Arc<Self>, req: pb::ListRunsRequest) -> Result<pb::ListRunsResponse> {
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().and_then(|p| Id::parse(&p.after)).unwrap_or(Id(u128::MAX));
        let (pipe, state) = (req.pipeline.clone(), req.state);
        let ids = self
            .store
            .read(move |c| {
                let mut s = c.prepare(
                    "SELECT id FROM pipeline_runs WHERE id < ?1 AND (?2 = '' OR pipeline = ?2) AND (?3 = 0 OR state = ?3)
                     ORDER BY id DESC LIMIT ?4",
                )?;
                s.query_map(params![after.to_bytes(), pipe, state, size as i64 + 1], |r| id_col(r, 0))?.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await?;
        let mut runs = Vec::new();
        for id in ids.iter().take(size) {
            runs.push(self.get_run(&id.to_string()).await?);
        }
        let next = if ids.len() > size { runs.last().map(|r| r.id.clone()).unwrap_or_default() } else { String::new() };
        Ok(pb::ListRunsResponse { runs, page: Some(pb::PageInfo { next, total: -1 }) })
    }

    /// The owner's approval (or rejection) of a waiting step, tied to the run's parameters' hash.
    pub async fn approve(self: &Arc<Self>, req: pb::ApproveRequest, actor: &str) -> Result<pb::PipelineRun> {
        let rid = Id::parse(&req.run_id).ok_or_else(|| Error::Invalid("run id".into()))?;
        let (row, steps) = self.store.read(move |c| load_run(c, rid)).await?.ok_or_else(|| Error::NotFound("run".into()))?;
        if req.params_hash != row.params_hash {
            return Err(Error::Precondition("the run's parameters changed: this approval does not apply".into()));
        }
        let step = steps.iter().find(|s| s.run.key == req.step).ok_or_else(|| Error::NotFound(format!("step {}", req.step)))?;
        if step.run.state != StepState::WaitingApproval {
            return Err(Error::Precondition("the step is not waiting for approval".into()));
        }
        let now = self.now();
        let (key, who, reject) = (req.step.clone(), actor.to_string(), req.reject);
        self.store
            .write(move |c| {
                if reject {
                    c.execute(
                        "UPDATE pipeline_steps SET state = 5, error = 'rejected by ' || ?3, approved_by = ?3, finished_at = ?4
                         WHERE run_id = ?1 AND key = ?2",
                        params![rid.to_bytes(), key, who, now],
                    )?;
                } else {
                    c.execute(
                        "UPDATE pipeline_steps SET state = 1, approved = 1, approved_by = ?3 WHERE run_id = ?1 AND key = ?2",
                        params![rid.to_bytes(), key, who],
                    )?;
                }
                c.execute("UPDATE pipeline_runs SET state = 2 WHERE id = ?1", [rid.to_bytes()])?;
                Ok(())
            })
            .await?;
        self.close_alert_for("approval.waiting", &format!("{}#{} {}", row.pipeline, row.number, req.step)).await;
        self.audit(actor, "", if reject { "pipeline.reject" } else { "pipeline.approve" }, &format!("{} #{}", row.pipeline, row.number), &req.step);
        self.advance_run(rid).await?;
        self.get_run(&req.run_id).await
    }

    /// Runs the failed, cancelled and skipped-after-failure steps again; passed steps keep their outputs.
    pub async fn rerun_failed(self: &Arc<Self>, id: &str, actor: &str) -> Result<pb::PipelineRun> {
        let rid = Id::parse(id).ok_or_else(|| Error::Invalid("run id".into()))?;
        let (row, steps) = self.store.read(move |c| load_run(c, rid)).await?.ok_or_else(|| Error::NotFound("run".into()))?;
        if !matches!(PbRun::try_from(row.state), Ok(PbRun::Failed | PbRun::Cancelled)) {
            return Err(Error::Precondition("only a failed or cancelled run can be re-run".into()));
        }
        let state = RunState {
            run_id: id.into(),
            number: row.number,
            params: row.params.clone(),
            trigger: serde_json::Value::Null,
            source: pl::Source::default(),
            steps: steps.iter().map(|s| s.run.clone()).collect(),
            cancelled: row.cancelled,
            untrusted_source: row.trigger == PR_TRIGGER,
            vars: BTreeMap::new(),
            default_branch: String::new(),
        };
        let next = pl::rerun_failed(&state);
        let resets: Vec<(String, i64)> = next
            .steps
            .iter()
            .filter(|s| steps.iter().find(|o| o.run.key == s.key).is_some_and(|o| o.run != **s))
            .map(|s| (s.key.clone(), steps.iter().find(|o| o.run.key == s.key).map_or(0, |o| o.generation) + 1))
            .collect();
        self.store
            .write(move |c| {
                for (k, g) in &resets {
                    c.execute(
                        "UPDATE pipeline_steps SET state = 1, job_id = NULL, outputs = '{}', error = '', approved = 0,
                           approved_by = '', skipped_upstream_failed = 0, untrusted = 0, started_at = 0, finished_at = 0, gen = ?3
                         WHERE run_id = ?1 AND key = ?2",
                        params![rid.to_bytes(), k, g],
                    )?;
                }
                c.execute("UPDATE pipeline_runs SET state = 2, finished_at = 0, cancelled = 0 WHERE id = ?1", [rid.to_bytes()])?;
                Ok(())
            })
            .await?;
        self.audit(actor, "", "pipeline.rerun_failed", &format!("{} #{}", row.pipeline, row.number), "");
        self.advance_run(rid).await?;
        self.get_run(id).await
    }

    pub async fn cancel_run(self: &Arc<Self>, id: &str, actor: &str) -> Result<pb::PipelineRun> {
        let rid = Id::parse(id).ok_or_else(|| Error::Invalid("run id".into()))?;
        let (row, steps) = self.store.read(move |c| load_run(c, rid)).await?.ok_or_else(|| Error::NotFound("run".into()))?;
        self.store
            .write(move |c| c.execute("UPDATE pipeline_runs SET cancelled = 1 WHERE id = ?1", [rid.to_bytes()]).map(|_| ()))
            .await?;
        for s in steps.iter().filter(|s| s.run.state == StepState::Running) {
            if let Some(j) = s.job_id {
                let _ = self.cancel_job(&j.to_string(), actor).await;
            }
        }
        self.audit(actor, "", "pipeline.cancel", &format!("{} #{}", row.pipeline, row.number), "");
        self.advance_run(rid).await?;
        self.get_run(id).await
    }
}

fn run_proto(id: Id, row: &RunRow, steps: &[StepRow], def: Option<&pl::PipelineDef>) -> pb::PipelineRun {
    pb::PipelineRun {
        id: id.to_string(),
        pipeline: row.pipeline.clone(),
        number: row.number,
        state: row.state,
        params: row.params.clone().into_iter().collect(),
        params_hash: row.params_hash.clone(),
        trigger: row.trigger.clone(),
        trigger_body: row.trigger_body.clone(),
        steps: steps
            .iter()
            .map(|s| {
                let d = def.and_then(|d| d.steps.get(&s.run.step));
                pb::StepRun {
                    key: s.run.key.clone(),
                    step: s.run.step.clone(),
                    matrix: s.run.matrix.clone().into_iter().collect(),
                    state: step_to_pb(s.run.state),
                    job_id: s.job_id.map(|j| j.to_string()).unwrap_or_default(),
                    outputs: s.run.outputs.clone().into_iter().collect(),
                    started_at: s.started_at,
                    finished_at: s.finished_at,
                    error: s.run.error.clone().unwrap_or_default(),
                    continue_on_error: d.is_some_and(|d| d.continue_on_error) || s.continue_on_error,
                    needs: d.map_or_else(|| s.needs.clone(), |d| d.needs.clone()),
                    approved_by: s.approved_by.clone(),
                    runner: s.runner.clone(),
                    template: d.and_then(|d| d.from_template.clone()).unwrap_or_default(),
                }
            })
            .collect(),
        created_at: row.created_at,
        finished_at: row.finished_at,
        started_by: row.started_by.clone(),
        sha: row.sha.clone(),
        outputs: row.outputs.clone().into_iter().collect(),
    }
}

const PIPE_COLS: &str = "name, yaml, source, repo, path, sha, ref, updated_at, updated_by";

fn pipe_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<pb::Pipeline> {
    Ok(pb::Pipeline {
        name: r.get(0)?,
        yaml: r.get(1)?,
        source: r.get(2)?,
        repo: r.get(3)?,
        path: r.get(4)?,
        sha: r.get(5)?,
        r#ref: r.get(6)?,
        updated_at: r.get(7)?,
        updated_by: r.get(8)?,
        ..Default::default()
    })
}

/// Replaces every step the plan would start (or hold for approval) by a failure with `why`, then plans again from there
/// until nothing more is due, so the run ends `Failed` (the rest are skipped as upstream failed) in this one advance.
fn fail_dispatches(def: &pl::PipelineDef, state: &RunState, shadow: &BTreeMap<String, String>, first: Vec<Action>, why: &str) -> Vec<Action> {
    let mut scratch = state.clone();
    let mut all = Vec::new();
    let mut next = first;
    for _ in 0..64 {
        let mut fresh = false;
        for a in next {
            let a = match a {
                Action::Dispatch { key, .. } | Action::AwaitApproval { key } => {
                    fresh = true;
                    Action::FailStep { key, error: why.to_string() }
                }
                // a step that cannot find a secret or variable most likely reads it from the missing group: say that
                Action::FailStep { key, error } if error.contains("unknown secret") || error.contains("unknown variable") => {
                    Action::FailStep { key, error: why.to_string() }
                }
                other => other,
            };
            pl::apply_action(&mut scratch, &a);
            all.push(a);
        }
        if !fresh {
            break;
        }
        next = pl::plan(def, &scratch, shadow);
    }
    all
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::changed_files;
    use serde_json::json;

    fn commit(a: &[&str], m: &[&str], r: &[&str]) -> serde_json::Value {
        json!({"added": a, "modified": m, "removed": r})
    }

    #[test]
    fn changed_files_is_the_union() {
        let body = json!({"commits": [commit(&["a"], &["b"], &[]), commit(&[], &["b"], &["c"])], "size": 2});
        assert_eq!(changed_files(&body).unwrap(), ["a", "b", "c"]);
    }

    #[test]
    fn changed_files_refuses_an_untrusted_list() {
        let one = commit(&["a"], &[], &[]);
        assert!(changed_files(&json!({})).is_none());
        assert!(changed_files(&json!({"commits": [], "size": 3})).is_none());
        assert!(changed_files(&json!({"commits": [], "size": 0})).is_none());
        assert!(changed_files(&json!({"commits": [one.clone()], "size": 25})).is_none());
        assert!(changed_files(&json!({"commits": vec![one.clone(); 21]})).is_none());
        assert!(changed_files(&json!({"commits": [one.clone()], "forced": true})).is_none());
        assert!(changed_files(&json!({"commits": [one.clone()], "created": true})).is_none());
        assert!(changed_files(&json!({"commits": [{"added": ["a"]}]})).is_none());
        assert!(changed_files(&json!({"commits": vec![one; 20], "forced": false, "created": false})).is_some());
    }
}
