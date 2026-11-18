//! Commit statuses for pre-merge CI. A pull request run reports `pending` when it starts and `success`, `failure` or
//! `error` when it ends, on the PR's head commit with the context `flow/<pipeline>`.
//!
//! Why it survives a restart and a GitHub outage: the run row keeps `status_posted` (0 nothing, 1 pending, 2 final).
//! Every report re-reads the run and posts only what is due, so it is safe to call from anywhere and twice; a
//! failed post never touches the run (it only leaves `status_posted` behind). Reports go out from where the run starts
//! and where `advance_run` finishes it, a failed one is tried again after 5 and 30 minutes, and `resume_runs` sweeps
//! every recent PR run whose status is behind at startup. The poster (the server's GitHub client) retries with
//! backoff on its own.
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use radiance_flow_proto::v1::RunState as PbRun;
use rusqlite::{OptionalExtension, params};

use super::PR_TRIGGER;
use crate::github::{CheckAnnotation, CheckPoster, CheckRun, CheckStatus};
use crate::quality::RunQuality;
use crate::engine::Engine;
use crate::id::Id;
use crate::jobs::id_col;

const DEFAULT_URL: &str = "https://flow.radianceph.com";
/// GitHub refuses a status description over 140 characters.
const MAX_DESCRIPTION: usize = 140;
/// Waits before the second and third round of a report that did not get through.
const RETRY_ROUNDS_MS: [u64; 2] = [300_000, 1_800_000];
/// A restart sweeps the PR runs created within this long.
const SWEEP_WINDOW_MS: i64 = 7 * 24 * 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusState {
    Pending,
    Success,
    Failure,
    Error,
}

impl StatusState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Error => "error",
        }
    }
}

/// One commit status to post on `repo` at `sha`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStatus {
    pub repo: String,
    pub sha: String,
    pub state: StatusState,
    pub context: String,
    pub description: String,
    pub target_url: String,
}

pub type PostFuture<'a> = Pin<Box<dyn Future<Output = std::result::Result<(), String>> + Send + 'a>>;

/// Where statuses go (the server's GitHub client). It retries on its own; an `Err` means it gave up.
pub trait StatusPoster: Send + Sync {
    fn post<'a>(&'a self, status: &'a CommitStatus) -> PostFuture<'a>;
}

fn short(text: &str) -> String {
    let one_line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= MAX_DESCRIPTION {
        return one_line;
    }
    let mut out: String = one_line.chars().take(MAX_DESCRIPTION - 3).collect();
    out.push_str("...");
    out
}

struct Row {
    pipeline: String,
    state: i32,
    trigger: String,
    sha: String,
    repo: String,
    posted: i64,
    created: i64,
    finished: i64,
    failed_step: Option<(String, String)>,
    /// (key, step state, error) in order, for a check run's summary.
    steps: Vec<(String, i32, String)>,
}

/// A pipeline run that reports to GitHub: a pull request's, or a push to a repo pipeline (`repo:<sha>`).
fn is_push(trigger: &str) -> bool {
    trigger.starts_with("repo:")
}

impl Engine {
    pub fn set_status_poster(&self, poster: Arc<dyn StatusPoster>) {
        *self.status_poster.lock() = Some(poster);
    }

    /// Reports the run's status in the background: now, and again after 5 and 30 minutes while it does not get through.
    pub(crate) fn spawn_status(self: &Arc<Self>, run: Id) {
        if self.status_poster.lock().is_none() && self.check_poster().is_none() {
            return;
        }
        let me = Arc::clone(self);
        tokio::spawn(async move {
            if me.report_status(run).await {
                return;
            }
            for wait in RETRY_ROUNDS_MS {
                tokio::time::sleep(Duration::from_millis(wait)).await;
                if me.is_stopping() || me.report_status(run).await {
                    return;
                }
            }
        });
    }

    /// Posts what is due for a pull request run: `pending` if nothing went out yet and the run is still going, the
    /// final status once it has ended. Returns false if a post did not get through (the run is untouched).
    pub async fn report_status(self: &Arc<Self>, run: Id) -> bool {
        let poster = self.status_poster.lock().clone();
        if poster.is_none() && self.check_poster().is_none() {
            return true;
        }
        // one report at a time, so the pending one can never land after the final one
        let _gate = self.status_gate.lock().await;
        let row = self
            .store
            .read(move |c| {
                let r = c
                    .query_row(
                        "SELECT pipeline, state, trigger, sha, src_repo, status_posted, created_at, finished_at
                         FROM pipeline_runs WHERE id = ?1",
                        [run.to_bytes()],
                        |r| {
                            Ok(Row {
                                pipeline: r.get(0)?,
                                state: r.get(1)?,
                                trigger: r.get(2)?,
                                sha: r.get(3)?,
                                repo: r.get(4)?,
                                posted: r.get(5)?,
                                created: r.get(6)?,
                                finished: r.get(7)?,
                                failed_step: None,
                                steps: Vec::new(),
                            })
                        },
                    )
                    .optional()?;
                let Some(mut r) = r else { return Ok(None) };
                r.failed_step = c
                    .query_row(
                        "SELECT key, error FROM pipeline_steps WHERE run_id = ?1 AND state = 5 ORDER BY ord, key LIMIT 1",
                        [run.to_bytes()],
                        |x| Ok((x.get::<_, String>(0)?, x.get::<_, String>(1)?)),
                    )
                    .optional()?;
                r.steps = c
                    .prepare("SELECT key, state, error FROM pipeline_steps WHERE run_id = ?1 ORDER BY ord, key LIMIT 100")?
                    .query_map([run.to_bytes()], |x| Ok((x.get::<_, String>(0)?, x.get::<_, i32>(1)?, x.get::<_, String>(2)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(Some(r))
            })
            .await;
        let row = match row {
            Ok(Some(r)) => r,
            Ok(None) => return true,
            Err(e) => {
                tracing::warn!("status of run {run}: {e}");
                return false;
            }
        };
        let push = is_push(&row.trigger);
        if (row.trigger != PR_TRIGGER && !push) || row.posted >= 2 || row.repo.is_empty() || row.sha.len() != 40 {
            return true;
        }
        // nothing posted to GitHub may carry a secret value of the run (a step's error text can quote one)
        let masker = crate::mask::Masker::new(self.run_secret_values(run).await.values());
        // the run page lives in the web app (flow.radianceph.com), not on the API's public address
        let base = [&self.cfg.web_url, &self.cfg.public_url]
            .into_iter()
            .find(|u| !u.is_empty())
            .map_or(DEFAULT_URL, |u| u.trim_end_matches('/'))
            .to_owned();
        // the GitHub App's Check Run, when it covers the repo
        if let Some(checks) = self.check_poster()
            && let Some(done) = self.report_check(&*checks, run, &row, &base, &masker).await
        {
            return done;
        }
        // no App for this repo: a pull request run keeps its commit status, a push run has none
        let Some(poster) = poster else { return true };
        if push {
            return true;
        }
        let gate = if row.state == PbRun::Succeeded as i32 { self.quality_of_run(run, &row.repo).await.ok().flatten().filter(|q| q.failed) } else { None };
        let (state, description, level) = match PbRun::try_from(row.state) {
            Ok(PbRun::Succeeded) if gate.is_some() => (StatusState::Failure, short(&format!("Quality gate failed: {}", gate.map(|q| q.reason).unwrap_or_default())), 2),
            Ok(PbRun::Succeeded) => {
                let secs = ((row.finished - row.created).max(0) + 500) / 1000;
                (StatusState::Success, format!("Passed in {secs} s"), 2)
            }
            Ok(PbRun::Failed) => {
                let why = row.failed_step.as_ref().map_or_else(
                    || "Failed".to_owned(),
                    |(k, e)| if e.is_empty() { format!("Failed at step {k}") } else { format!("Failed at step {k}: {e}") },
                );
                (StatusState::Failure, short(&why), 2)
            }
            Ok(PbRun::Cancelled) => (StatusState::Error, "The run was cancelled".to_owned(), 2),
            _ if row.posted == 0 => (StatusState::Pending, "Flow is running the pipeline".to_owned(), 1),
            _ => return true,
        };
        let status = CommitStatus {
            repo: row.repo,
            sha: row.sha,
            state,
            context: format!("flow/{}", row.pipeline),
            description: masker.mask_str(&description),
            target_url: format!("{base}/runs/{run}"),
        };
        if let Err(e) = poster.post(&status).await {
            tracing::warn!("status {} of run {run} not posted: {e}", state.as_str());
            return false;
        }
        let done = self
            .store
            .write(move |c| {
                c.execute("UPDATE pipeline_runs SET status_posted = ?2 WHERE id = ?1 AND status_posted < ?2", params![run.to_bytes(), level]).map(|_| ())
            })
            .await;
        if let Err(e) = done {
            tracing::warn!("status of run {run}: {e}");
            return false;
        }
        true
    }

    /// The Check Run of a run: created `queued`, moved to `in_progress`, then `completed` with a conclusion, each step
    /// of that ladder posted once (the table `gh_check_runs` remembers where it got to, so a retry or a restart never
    /// repeats one). `None`: the GitHub App does not cover the repo (nothing was posted). `Some(false)`: a post failed.
    async fn report_check(self: &Arc<Self>, checks: &dyn CheckPoster, run: Id, row: &Row, base: &str, masker: &crate::mask::Masker) -> Option<bool> {
        let (mut check_id, mut have) = match self.gh_check_of(run).await {
            Ok(Some((id, st))) => (Some(id), Some(st)),
            Ok(None) => (None, None),
            Err(e) => {
                tracing::warn!("check run of run {run}: {e}");
                return Some(false);
            }
        };
        let (want, mut conclusion) = match PbRun::try_from(row.state) {
            Ok(PbRun::Succeeded) => (CheckStatus::Completed, Some("success")),
            Ok(PbRun::Failed) => (CheckStatus::Completed, Some("failure")),
            Ok(PbRun::Cancelled) => (CheckStatus::Completed, Some("cancelled")),
            Ok(PbRun::Running) => (CheckStatus::InProgress, None),
            _ => (CheckStatus::Queued, None),
        };
        // code quality (issue #23): the numbers go in the summary, the gate can fail a run whose steps all passed
        let quality = if want == CheckStatus::Completed { self.quality_of_run(run, &row.repo).await.ok().flatten() } else { None };
        if quality.as_ref().is_some_and(|q| q.failed) && conclusion == Some("success") {
            conclusion = Some("failure");
        }
        let mut annotated = if quality.is_some() { self.quality_annotated(run).await.unwrap_or(0) } else { 0 };
        // the rungs still to climb, in order
        let mut ladder = Vec::new();
        if have.is_none() {
            ladder.push(CheckStatus::Queued);
        }
        if want >= CheckStatus::InProgress && have.is_none_or(|h| h < CheckStatus::InProgress) {
            ladder.push(CheckStatus::InProgress);
        }
        if want == CheckStatus::Completed {
            ladder.push(CheckStatus::Completed);
        }
        for status in ladder {
            let (title, summary) = check_text(row, status, conclusion, quality.as_ref());
            let (title, summary) = (masker.mask_str(&title), masker.mask_str(&summary));
            let batch = annotation_batch(quality.as_ref(), annotated, status, masker);
            let check = CheckRun {
                repo: row.repo.clone(),
                sha: row.sha.clone(),
                name: format!("flow/{}", row.pipeline),
                status,
                conclusion: if status == CheckStatus::Completed { conclusion } else { None },
                title,
                summary,
                details_url: format!("{base}/runs/{run}"),
                external_id: run.to_string(),
                check_id,
                annotations: batch.clone(),
            };
            match checks.post(&check).await {
                Ok(None) => return if have.is_none() { None } else { Some(true) },
                Ok(Some(id)) => {
                    check_id = Some(id);
                    have = Some(status);
                    if !batch.is_empty() {
                        annotated += batch.len();
                        if let Err(e) = self.quality_set_annotated(run, annotated).await {
                            tracing::warn!("check run of run {run}: {e}");
                            return Some(false);
                        }
                    }
                    if let Err(e) = self.gh_check_put(run, &row.repo, &row.sha, id, status).await {
                        tracing::warn!("check run of run {run}: {e}");
                        return Some(false);
                    }
                }
                Err(e) => {
                    tracing::warn!("check run {} of run {run} not posted: {e}", status.as_str());
                    return Some(false);
                }
            }
        }
        // the rest of the annotations: GitHub takes 50 per update, so each further 50 is one more (serial, paced) update
        if let (Some(q), Some(id)) = (quality.as_ref(), check_id) {
            let (title, summary) = check_text(row, CheckStatus::Completed, conclusion, quality.as_ref());
            let (title, summary) = (masker.mask_str(&title), masker.mask_str(&summary));
            while annotated < q.annotations.len() {
                let batch = annotation_batch(quality.as_ref(), annotated, CheckStatus::Completed, masker);
                let check = CheckRun {
                    repo: row.repo.clone(),
                    sha: row.sha.clone(),
                    name: format!("flow/{}", row.pipeline),
                    status: CheckStatus::Completed,
                    conclusion,
                    title: title.clone(),
                    summary: summary.clone(),
                    details_url: format!("{base}/runs/{run}"),
                    external_id: run.to_string(),
                    check_id: Some(id),
                    annotations: batch.clone(),
                };
                match checks.post(&check).await {
                    Ok(_) => {
                        annotated += batch.len();
                        if let Err(e) = self.quality_set_annotated(run, annotated).await {
                            tracing::warn!("check run of run {run}: {e}");
                            return Some(false);
                        }
                    }
                    Err(e) => {
                        tracing::warn!("annotations of run {run} not posted: {e}");
                        return Some(false);
                    }
                }
            }
        }
        let level = if want == CheckStatus::Completed { 2 } else { 1 };
        let done = self
            .store
            .write(move |c| c.execute("UPDATE pipeline_runs SET status_posted = ?2 WHERE id = ?1 AND status_posted < ?2", params![run.to_bytes(), level]).map(|_| ()))
            .await;
        if let Err(e) = done {
            tracing::warn!("status of run {run}: {e}");
            return Some(false);
        }
        Some(true)
    }

    /// Posts every status that is behind, for the pull request runs of the last week: after a restart, or by hand.
    pub async fn sweep_statuses(self: &Arc<Self>) {
        if self.status_poster.lock().is_none() && self.check_poster().is_none() {
            return;
        }
        let since = self.now() - SWEEP_WINDOW_MS;
        let runs = self
            .store
            .read(move |c| {
                let mut s = c.prepare(
                    "SELECT id FROM pipeline_runs
                     WHERE (trigger = 'pull_request' OR trigger LIKE 'repo:%') AND created_at > ?1
                       AND (status_posted = 0 OR (status_posted = 1 AND state IN (4, 5, 6)))
                     ORDER BY id",
                )?;
                s.query_map([since], |r| id_col(r, 0))?.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap_or_default();
        for r in runs {
            self.report_status(r).await;
        }
    }
}

fn step_word(state: i32) -> &'static str {
    match state {
        2 => "running",
        3 => "waiting for approval",
        4 => "passed",
        5 => "failed",
        6 => "skipped",
        7 => "cancelled",
        _ => "waiting",
    }
}

/// The next batch of annotations (at most GitHub's 50 per update): only the completing update carries them.
fn annotation_batch(q: Option<&RunQuality>, sent: usize, status: CheckStatus, masker: &crate::mask::Masker) -> Vec<CheckAnnotation> {
    let Some(q) = q.filter(|_| status == CheckStatus::Completed) else { return Vec::new() };
    q.annotations
        .iter()
        .skip(sent)
        .take(crate::quality::ANNOTATION_BATCH)
        .map(|a| CheckAnnotation { title: masker.mask_str(&a.title), message: masker.mask_str(&a.message), ..a.clone() })
        .collect()
}

/// A check run's output title and markdown summary (the steps and what each did), within GitHub's limits.
fn check_text(row: &Row, status: CheckStatus, conclusion: Option<&str>, quality: Option<&RunQuality>) -> (String, String) {
    let gate_failed = quality.filter(|q| q.failed && status == CheckStatus::Completed);
    let title = match (status, conclusion) {
        (CheckStatus::Completed, Some("failure")) if row.failed_step.is_none() && gate_failed.is_some() => {
            format!("Quality gate failed: {}", gate_failed.map(|q| q.reason.as_str()).unwrap_or_default())
        }
        (CheckStatus::Queued, _) => "Queued in Flow".to_owned(),
        (CheckStatus::InProgress, _) => "Flow is running the pipeline".to_owned(),
        (_, Some("success")) => format!("Passed in {} s", ((row.finished - row.created).max(0) + 500) / 1000),
        (_, Some("cancelled")) => "The run was cancelled".to_owned(),
        _ => row.failed_step.as_ref().map_or_else(
            || "Failed".to_owned(),
            |(k, _)| format!("Failed at step {k}"),
        ),
    };
    let mut summary = quality.map(|q| format!("{}\n", q.markdown)).unwrap_or_default();
    if status == CheckStatus::Completed && quality.is_some_and(|q| q.omitted > 0) {
        summary.push_str(&format!("{} more findings with a file and line are in Flow, not on this check.\n\n", quality.map_or(0, |q| q.omitted)));
    }
    summary.push_str(&format!("Pipeline `{}`\n\n| Step | Result |\n| --- | --- |\n", row.pipeline.replace('`', "")));
    if row.steps.is_empty() {
        summary.push_str("| (no steps yet) | |\n");
    }
    for (key, state, error) in &row.steps {
        let mut result = step_word(*state).to_owned();
        if !error.is_empty() {
            result.push_str(": ");
            result.push_str(&error.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect::<String>());
        }
        summary.push_str(&format!("| {} | {} |\n", key.replace('|', "/").replace('`', ""), result.replace('|', "/")));
    }
    (title.chars().take(255).collect(), summary.chars().take(60_000).collect())
}

#[cfg(test)]
mod tests {
    use super::short;

    #[test]
    fn a_description_is_one_line_of_at_most_140_characters() {
        assert_eq!(short("a\nb   c"), "a b c");
        let long = "x".repeat(300);
        let s = short(&long);
        assert_eq!(s.chars().count(), 140);
        assert!(s.ends_with("..."));
        assert_eq!(short(&"é".repeat(140)).chars().count(), 140);
    }
}
