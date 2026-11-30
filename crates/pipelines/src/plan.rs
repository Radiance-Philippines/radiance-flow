//! The planner: given a pipeline and the state of one run, say what happens next. Deterministic and pure.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::def::{MAX_MATRIX, MatrixSource, PipelineDef, StepDef, When};
use crate::template::{Acc, Ctx};

/// Upper bound on planner passes in one call; each pass changes the (virtual) state, so this is never reached.
const MAX_PASSES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StepState {
    #[default]
    Waiting,
    Running,
    WaitingApproval,
    Succeeded,
    Failed,
    Skipped,
    Cancelled,
}

impl StepState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Skipped | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StepRun {
    /// `deploy`, or `snapshot[shop=a]` for a matrix child.
    pub key: String,
    pub step: String,
    pub matrix: BTreeMap<String, String>,
    pub state: StepState,
    pub outputs: BTreeMap<String, String>,
    /// The outputs came from a runner the pipeline does not trust (a Hostinger HTTPS runner).
    pub untrusted_outputs: bool,
    pub approved: bool,
    pub error: Option<String>,
    pub skipped_upstream_failed: bool,
}

/// Where a repo pipeline's DEFINITION was loaded from (Flow fetched the YAML from GitHub at this commit, so these
/// values are trusted, unlike `trigger.*`). All empty for a pipeline that does not come from a repo.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Source {
    pub repo: String,
    pub git_ref: String,
    pub sha: String,
    /// A pull request run only: the base branch's commit the pull request is compared with (`source.base_sha`).
    #[serde(default)]
    pub base_sha: String,
    /// A pull request run only: the base branch's name, `main` (`source.base_ref`).
    #[serde(default)]
    pub base_ref: String,
}

fn is_name(s: &str, extra: &[char]) -> bool {
    s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
}

impl Source {
    /// The same source with every malformed part replaced by an empty string, and a note for each part dropped.
    /// A `sha` must be 40 lowercase hex digits, a `ref` `refs/heads/<name>` (`name` is 1-200 of `A-Za-z0-9._/-`) or
    /// `refs/pull/<n>/head` (`n` is 1-9 digits),
    /// a `repo` `owner/name` (`A-Za-z0-9._-`).
    #[must_use]
    pub fn checked(&self) -> (Source, Vec<String>) {
        let mut out = Source::default();
        let mut problems = Vec::new();
        let mut keep = |field: &str, value: &str, ok: bool, slot: &mut String| {
            if value.is_empty() {
            } else if ok {
                value.clone_into(slot);
            } else {
                problems.push(format!("source.{field} {value:?} is not valid and was dropped"));
            }
        };
        let sha_ok = self.sha.len() == 40 && self.sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        keep("sha", &self.sha, sha_ok, &mut out.sha);
        let branch_ok = self
            .git_ref
            .strip_prefix("refs/heads/")
            .is_some_and(|n| (1..=200).contains(&n.len()) && is_name(n, &['.', '_', '/', '-']));
        let pull_ok = self
            .git_ref
            .strip_prefix("refs/pull/")
            .and_then(|r| r.strip_suffix("/head"))
            .is_some_and(|n| (1..=9).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()));
        let ref_ok = branch_ok || pull_ok;
        keep("ref", &self.git_ref, ref_ok, &mut out.git_ref);
        let base_sha_ok = self.base_sha.len() == 40 && self.base_sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        keep("base_sha", &self.base_sha, base_sha_ok, &mut out.base_sha);
        let base_ref_ok = (1..=200).contains(&self.base_ref.len()) && is_name(&self.base_ref, &['.', '_', '/', '-']);
        keep("base_ref", &self.base_ref, base_ref_ok, &mut out.base_ref);
        let repo_ok = self.repo.split_once('/').is_some_and(|(o, n)| {
            !o.is_empty() && !n.is_empty() && self.repo.len() <= 200 && is_name(o, &['.', '_', '-']) && is_name(n, &['.', '_', '-'])
        });
        keep("repo", &self.repo, repo_ok, &mut out.repo);
        (out, problems)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RunState {
    pub run_id: String,
    pub number: i64,
    pub params: BTreeMap<String, String>,
    pub trigger: Value,
    /// Where the pipeline definition came from (`source.*`).
    pub source: Source,
    /// In creation order. A matrix step's children appear in matrix order; `steps.X.outputs.k` follows that order.
    pub steps: Vec<StepRun>,
    pub cancelled: bool,
    /// The run executes code that is not merged yet (a pull request's `.flow/*.yml`). The planner then dispatches only
    /// `run` / `uses` steps, never an approval, and renders `secrets.*` only into the `env` of a `uses` step.
    #[serde(default)]
    pub untrusted_source: bool,
    /// `vars.*`: the variables in effect for this run (pipeline, then repository, then organisation scope), keyed by
    /// upper-case name. Not secret.
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    /// The source repository's default branch (empty when Flow does not know it). A `github_token: write` step runs
    /// only on `refs/heads/<default_branch>`.
    #[serde(default)]
    pub default_branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedJob {
    pub name: String,
    pub queue: String,
    pub runs_on: Vec<String>,
    pub params: BTreeMap<String, String>,
    pub payload: Option<Value>,
    pub max_attempts: Option<i32>,
    pub timeout_s: Option<i32>,
    pub unique_key: Option<String>,
    pub heavy: bool,
    pub priority: i32,
    /// A trigger value or an untrusted step output went into this job.
    pub tainted: bool,
    /// The VALUES of the secrets that were rendered into this job, sorted. Mask them in logs. Do not log this struct.
    pub secrets_used: Vec<String>,
    /// The step asked for a GitHub token: the repository and the level. Only the request; the token is made when the
    /// job is leased.
    pub github_token: Option<GithubTokenRequest>,
}

/// A `github_token: read | write` step field, resolved against the run's source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubTokenRequest {
    /// `owner/name`.
    pub repo: String,
    /// `read` or `write`.
    pub level: String,
}

/// What a `github_token` step may have on this run, or why it may not.
fn github_token_request(st: &RunState, level: &str) -> Result<GithubTokenRequest, String> {
    if !matches!(level, "read" | "write") {
        return Err(format!("github_token: `{level}` must be read or write"));
    }
    if st.untrusted_source {
        return Err("github_token: not available on pull request runs".to_owned());
    }
    if st.source.repo.is_empty() {
        return Err("github_token needs a run from a repository".to_owned());
    }
    if level == "write" {
        let default = st.default_branch.as_str();
        if default.is_empty() {
            return Err("github_token: write needs the repository's default branch, which Flow does not know yet (refresh Repositories)".to_owned());
        }
        if st.source.git_ref != format!("refs/heads/{default}") {
            return Err(format!("github_token: write only on {default} runs"));
        }
    }
    Ok(GithubTokenRequest { repo: st.source.repo.clone(), level: level.to_owned() })
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Action {
    /// Create these `StepRun`s (state Waiting).
    Expand { step: String, children: Vec<(String, BTreeMap<String, String>)> },
    /// Create the job; the engine then sets the step Running.
    Dispatch { key: String, job: RenderedJob },
    /// Set the step `WaitingApproval`.
    AwaitApproval { key: String },
    Skip { key: String, upstream_failed: bool, reason: String },
    FailStep { key: String, error: String },
    /// The run is over.
    Finish { succeeded: bool, outputs: BTreeMap<String, String> },
}

/// Apply one action to a state the way the engine should. [`plan`] uses it on a scratch copy, and the tests'
/// simulator uses it as the engine.
pub fn apply_action(state: &mut RunState, action: &Action) {
    fn with(state: &mut RunState, key: &str, f: impl FnOnce(&mut StepRun)) {
        if let Some(r) = state.steps.iter_mut().find(|r| r.key == key) {
            f(r);
        }
    }
    match action {
        Action::Expand { step, children } => {
            for (key, matrix) in children {
                if !state.steps.iter().any(|r| &r.key == key) {
                    state.steps.push(StepRun {
                        key: key.clone(),
                        step: step.clone(),
                        matrix: matrix.clone(),
                        ..StepRun::default()
                    });
                }
            }
        }
        Action::Dispatch { key, .. } => with(state, key, |r| r.state = StepState::Running),
        Action::AwaitApproval { key } => with(state, key, |r| r.state = StepState::WaitingApproval),
        Action::Skip { key, upstream_failed, .. } => with(state, key, |r| {
            r.state = StepState::Skipped;
            r.skipped_upstream_failed = *upstream_failed;
        }),
        Action::FailStep { key, error } => with(state, key, |r| {
            r.state = StepState::Failed;
            r.error = Some(error.clone());
        }),
        Action::Finish { .. } => {}
    }
}

/// What should happen next. Call it after every change to the run. Apply the returned actions in order.
///
/// The planner works on a scratch copy and applies its own actions to it until nothing more is due, so one call
/// returns the whole cascade (expand, then dispatch, or a chain of skips). It never returns a second `Dispatch` for
/// a step that is already Running.
pub fn plan(def: &PipelineDef, state: &RunState, secrets: &BTreeMap<String, String>) -> Vec<Action> {
    if state.cancelled {
        if state.steps.iter().any(|r| r.state == StepState::Running) {
            return Vec::new();
        }
        return vec![finish(def, state, secrets, false)];
    }
    let mut st = state.clone();
    let mut out = Vec::new();
    for _ in 0..MAX_PASSES {
        let acts = pass(def, &st, secrets);
        if acts.is_empty() {
            break;
        }
        for a in &acts {
            apply_action(&mut st, a);
        }
        out.extend(acts);
    }
    if def.steps.keys().all(|id| st.steps.iter().any(|r| &r.step == id)) && st.steps.iter().all(|r| r.state.is_terminal()) {
        let succeeded = st.steps.iter().all(|r| match r.state {
            StepState::Failed => def.steps.get(&r.step).is_some_and(|s| s.continue_on_error),
            StepState::Cancelled => false,
            _ => true,
        });
        out.push(finish(def, &st, secrets, succeeded));
    }
    out
}

fn finish(def: &PipelineDef, st: &RunState, secrets: &BTreeMap<String, String>, succeeded: bool) -> Action {
    let matrix = BTreeMap::new();
    let mt = BTreeSet::new();
    let ctx = Ctx { def, state: st, secrets, matrix: &matrix, matrix_tainted: &mt };
    let outputs = def
        .outputs
        .iter()
        .map(|(k, t)| (k.clone(), ctx.render(t, &mut Acc::default()).unwrap_or_default()))
        .collect();
    Action::Finish { succeeded, outputs }
}

fn pass(def: &PipelineDef, st: &RunState, secrets: &BTreeMap<String, String>) -> Vec<Action> {
    let mut out = Vec::new();
    for (id, sd) in &def.steps {
        let runs: Vec<&StepRun> = st.steps.iter().filter(|r| &r.step == id).collect();
        if sd.matrix.is_empty() {
            match runs.first() {
                None => out.push(Action::Expand { step: id.clone(), children: vec![(id.clone(), BTreeMap::new())] }),
                Some(r) => out.extend(decide(def, st, secrets, sd, r)),
            }
        } else if runs.is_empty() {
            if needs_terminal(def, st, sd) {
                out.extend(expansion(def, st, secrets, id, sd, false));
            }
        } else if runs.iter().all(|r| r.matrix.is_empty() && r.state == StepState::Waiting) {
            // a placeholder left by an earlier skip or failure that was reset by `rerun_failed`
            if needs_terminal(def, st, sd) {
                out.extend(expansion(def, st, secrets, id, sd, true));
            }
        } else {
            for r in runs.iter().filter(|r| !r.matrix.is_empty()) {
                out.extend(decide(def, st, secrets, sd, r));
            }
        }
    }
    out
}

fn runs_of<'a>(st: &'a RunState, step: &'a str) -> impl Iterator<Item = &'a StepRun> {
    st.steps.iter().filter(move |r| r.step == step)
}

/// Every need has `StepRun`s and all of them are terminal.
fn needs_terminal(def: &PipelineDef, st: &RunState, sd: &StepDef) -> bool {
    sd.needs.iter().all(|n| {
        def.steps.contains_key(n) && {
            let mut any = false;
            let all = runs_of(st, n).all(|r| {
                any = true;
                r.state.is_terminal()
            });
            any && all
        }
    })
}

fn upstream_failed(def: &PipelineDef, st: &RunState, sd: &StepDef) -> bool {
    sd.needs.iter().any(|n| {
        let coe = def.steps.get(n).is_some_and(|s| s.continue_on_error);
        runs_of(st, n).any(|r| match r.state {
            StepState::Failed => !coe,
            StepState::Cancelled => true,
            StepState::Skipped => r.skipped_upstream_failed,
            _ => false,
        })
    })
}

fn runs_when(when: When, upstream_failed: bool) -> bool {
    match when {
        When::Success => !upstream_failed,
        When::Failure => upstream_failed,
        When::Always => true,
    }
}

fn skip_reason(when: When, upstream_failed: bool) -> String {
    format!(
        "when: {when} not met ({})",
        if upstream_failed { "an upstream step failed" } else { "no upstream step failed" }
    )
}

/// The decision for one `StepRun` of a step.
fn decide(
    def: &PipelineDef,
    st: &RunState,
    secrets: &BTreeMap<String, String>,
    sd: &StepDef,
    r: &StepRun,
) -> Option<Action> {
    match r.state {
        StepState::Waiting => {
            if !needs_terminal(def, st, sd) {
                return None;
            }
            let uf = upstream_failed(def, st, sd);
            if !runs_when(sd.when, uf) {
                return Some(Action::Skip { key: r.key.clone(), upstream_failed: uf, reason: skip_reason(sd.when, uf) });
            }
            if sd.approval && st.untrusted_source {
                return Some(Action::FailStep { key: r.key.clone(), error: "approvals don't run on pull requests".to_owned() });
            }
            if sd.approval && !r.approved {
                return Some(Action::AwaitApproval { key: r.key.clone() });
            }
            Some(dispatch(def, st, secrets, sd, r))
        }
        StepState::WaitingApproval if r.approved => Some(dispatch(def, st, secrets, sd, r)),
        _ => None,
    }
}

fn dispatch(def: &PipelineDef, st: &RunState, secrets: &BTreeMap<String, String>, sd: &StepDef, r: &StepRun) -> Action {
    match build_job(def, st, secrets, sd, r) {
        Ok(job) => Action::Dispatch { key: r.key.clone(), job },
        Err(error) => Action::FailStep { key: r.key.clone(), error },
    }
}

fn build_job(
    def: &PipelineDef,
    st: &RunState,
    secrets: &BTreeMap<String, String>,
    sd: &StepDef,
    r: &StepRun,
) -> Result<RenderedJob, String> {
    let github_token = match sd.github_token.as_deref() {
        None => None,
        Some(_) if sd.run.is_some() || sd.uses.is_some() => return Err("github_token only goes with a job step".to_owned()),
        Some(level) => Some(github_token_request(st, level)?),
    };
    if st.untrusted_source && sd.run.is_none() && sd.uses.is_none() {
        return Err("job steps don't run on pull requests".to_owned());
    }
    let mt = matrix_tainted(def, st, secrets, sd);
    let ctx = Ctx { def, state: st, secrets, matrix: &r.matrix, matrix_tainted: &mt };
    let mut acc = Acc::new(st);
    let mut params = BTreeMap::new();
    let mut name = sd.job.clone();
    let payload = if let Some(script) = &sd.run {
        name = "flow.run".to_owned();
        let env = render_map(&ctx, &mut acc, "env", &sd.env)?;
        Some(json!({
            "kind": "run",
            "shell": sd.shell.as_deref().unwrap_or("bash"),
            "script": script,
            "network": sd.network.unwrap_or(false),
            "env": env,
            "run_id": st.run_id,
            "repo": st.source.checked().0.repo,
            // a pull request runs untrusted code: the worker mounts the repo's cache read-only for it
            "cache_readonly": st.untrusted_source,
        }))
    } else if let Some(step) = &sd.uses {
        name = "flow.uses".to_owned();
        let with = render_map(&ctx, &mut acc, "with", &sd.with)?;
        // the one place a pull request's run may read a secret: the env of one of our compiled steps
        acc.deny_secrets = false;
        let env = render_map(&ctx, &mut acc, "env", &sd.env)?;
        acc.deny_secrets = st.untrusted_source;
        Some(json!({
            "kind": "uses",
            "step": step,
            "with": with,
            "network": sd.network.unwrap_or(false),
            "env": env,
            "run_id": st.run_id,
            "repo": st.source.checked().0.repo,
            // a pull request runs untrusted code: the worker mounts the repo's cache read-only for it
            "cache_readonly": st.untrusted_source,
            // where `upload-artifact` files go: <pipeline>/<run number>/ (the worker cleans the name)
            "pipeline": def.name,
            "run_number": st.number,
        }))
    } else {
        for (k, t) in &sd.with {
            params.insert(k.clone(), ctx.render(t, &mut acc).map_err(|e| format!("with.{k}: {e}"))?);
        }
        sd.payload
            .as_ref()
            .map(|p| ctx.render_value(p, &mut acc))
            .transpose()
            .map_err(|e| format!("payload: {e}"))?
    };
    let unique_key = sd.unique.as_ref().map(|u| ctx.render(u, &mut acc)).transpose().map_err(|e| format!("unique: {e}"))?;
    Ok(RenderedJob {
        name,
        queue: sd.queue.clone().unwrap_or_else(|| "default".to_owned()),
        runs_on: sd.runs_on.clone(),
        params,
        payload,
        max_attempts: sd.retries.map(|n| i32::try_from(n.saturating_add(1)).unwrap_or(i32::MAX)),
        timeout_s: sd.timeout.map(|t| i32::try_from(t).unwrap_or(i32::MAX)),
        unique_key,
        heavy: sd.heavy,
        priority: sd.priority.map_or(0, |p| i32::try_from(p).unwrap_or(0)),
        tainted: acc.tainted,
        secrets_used: acc.secrets.into_iter().collect(),
        github_token,
    })
}

/// Render a `with` / `env` map to a JSON object (keys in YAML order).
fn render_map(
    ctx: &Ctx<'_>,
    acc: &mut Acc,
    field: &str,
    map: &indexmap::IndexMap<String, String>,
) -> Result<serde_json::Map<String, Value>, String> {
    let mut out = serde_json::Map::new();
    for (k, t) in map {
        out.insert(k.clone(), Value::String(ctx.render(t, acc).map_err(|e| format!("{field}.{k}: {e}"))?));
    }
    Ok(out)
}

/// Matrix keys whose template reads a trigger or an untrusted output.
fn matrix_tainted(
    def: &PipelineDef,
    st: &RunState,
    secrets: &BTreeMap<String, String>,
    sd: &StepDef,
) -> BTreeSet<String> {
    let empty = BTreeMap::new();
    let none = BTreeSet::new();
    let ctx = Ctx { def, state: st, secrets, matrix: &empty, matrix_tainted: &none };
    let mut out = BTreeSet::new();
    for (k, src) in &sd.matrix {
        if let MatrixSource::Template(t) = src {
            let mut acc = Acc::new(st);
            let _ = ctx.render(t.trim(), &mut acc);
            if acc.tainted {
                out.insert(k.clone());
            }
        }
    }
    out
}

/// Decide a matrix step that has no children yet. `exists`: its placeholder `StepRun` (key = step id, no matrix) is
/// already in the state; otherwise a skip or failure creates it first.
fn expansion(
    def: &PipelineDef,
    st: &RunState,
    secrets: &BTreeMap<String, String>,
    id: &str,
    sd: &StepDef,
    exists: bool,
) -> Vec<Action> {
    let placeholder = |act: Action| -> Vec<Action> {
        if exists {
            vec![act]
        } else {
            vec![Action::Expand { step: id.to_owned(), children: vec![(id.to_owned(), BTreeMap::new())] }, act]
        }
    };
    let uf = upstream_failed(def, st, sd);
    if !runs_when(sd.when, uf) {
        return placeholder(Action::Skip { key: id.to_owned(), upstream_failed: uf, reason: skip_reason(sd.when, uf) });
    }
    match expand_matrix(def, st, secrets, id, sd) {
        Err(error) => placeholder(Action::FailStep { key: id.to_owned(), error }),
        Ok(children) if children.is_empty() => placeholder(Action::Skip {
            key: id.to_owned(),
            upstream_failed: false,
            reason: "empty matrix".to_owned(),
        }),
        Ok(children) => {
            let n = children.len();
            let mut v = vec![Action::Expand { step: id.to_owned(), children }];
            if exists {
                v.push(Action::Skip {
                    key: id.to_owned(),
                    upstream_failed: false,
                    reason: format!("expanded into {n} steps"),
                });
            }
            v
        }
    }
}

type Children = Vec<(String, BTreeMap<String, String>)>;

fn expand_matrix(
    def: &PipelineDef,
    st: &RunState,
    secrets: &BTreeMap<String, String>,
    id: &str,
    sd: &StepDef,
) -> Result<Children, String> {
    let empty = BTreeMap::new();
    let none = BTreeSet::new();
    let ctx = Ctx { def, state: st, secrets, matrix: &empty, matrix_tainted: &none };
    let mut dims: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (k, src) in &sd.matrix {
        let raw = match src {
            MatrixSource::Literal(l) => l.clone(),
            MatrixSource::Template(t) => {
                let text = ctx.render(t.trim(), &mut Acc::new(st)).map_err(|e| format!("matrix `{k}`: {e}"))?;
                json_array(&text).map_err(|e| format!("matrix `{k}`: {e}"))?
            }
        };
        let mut seen = BTreeSet::new();
        let uniq: Vec<String> = raw.into_iter().filter(|v| seen.insert(v.clone())).collect();
        dims.insert(k, uniq);
    }
    if dims.values().any(Vec::is_empty) {
        return Ok(Vec::new());
    }
    let total = dims.values().fold(1usize, |a, v| a.saturating_mul(v.len()));
    if total > MAX_MATRIX {
        return Err(format!("matrix expands to {total} steps, the most allowed is {MAX_MATRIX}"));
    }
    let keys: Vec<&str> = dims.keys().copied().collect();
    let mut idx = vec![0usize; keys.len()];
    let mut out = Vec::with_capacity(total);
    loop {
        let matrix: BTreeMap<String, String> =
            keys.iter().zip(&idx).map(|(k, &i)| ((*k).to_owned(), dims[k][i].clone())).collect();
        let pairs: Vec<String> = matrix.iter().map(|(k, v)| format!("{k}={v}")).collect();
        out.push((format!("{id}[{}]", pairs.join(",")), matrix));
        // odometer: the last key moves fastest
        let mut pos = keys.len();
        loop {
            if pos == 0 {
                return Ok(out);
            }
            pos -= 1;
            idx[pos] += 1;
            if idx[pos] < dims[keys[pos]].len() {
                break;
            }
            idx[pos] = 0;
        }
    }
}

fn json_array(text: &str) -> Result<Vec<String>, String> {
    let shown: String = text.chars().take(60).collect();
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(text.trim()) else {
        return Err(format!("`{shown}` is not a JSON array"));
    };
    items
        .into_iter()
        .map(|v| match v {
            Value::String(s) => Ok(s),
            Value::Null => Err(format!("`{shown}` has a null item")),
            other => Ok(other.to_string()),
        })
        .collect()
}

/// Reset what failed so the run can continue: Failed, Cancelled and Skipped-because-upstream-failed steps go back to
/// Waiting (matrix children one by one, each keeping its matrix). Their outputs, errors and approval are cleared.
/// Succeeded steps keep their outputs. `cancelled` is cleared too, or nothing could be dispatched.
pub fn rerun_failed(state: &RunState) -> RunState {
    let mut out = state.clone();
    out.cancelled = false;
    for r in &mut out.steps {
        let reset = matches!(r.state, StepState::Failed | StepState::Cancelled)
            || (r.state == StepState::Skipped && r.skipped_upstream_failed);
        if reset {
            r.state = StepState::Waiting;
            r.outputs.clear();
            r.error = None;
            r.approved = false;
            r.untrusted_outputs = false;
            r.skipped_upstream_failed = false;
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::def::parse;
    use crate::validate::{ValidateOptions, validate};

    pub(crate) fn def_of(yaml: &str) -> PipelineDef {
        let d = parse(yaml).unwrap();
        let e = validate(&d, &ValidateOptions { machine_labels: vec!["ribs02".into()] });
        assert!(e.is_empty(), "{e:?}");
        d
    }

    fn st(steps: Vec<StepRun>) -> RunState {
        RunState { run_id: "r".into(), number: 1, trigger: json!({"kind": "manual"}), steps, ..RunState::default() }
    }

    fn sr(key: &str, step: &str, state: StepState) -> StepRun {
        StepRun { key: key.into(), step: step.into(), state, ..StepRun::default() }
    }

    fn child(step: &str, k: &str, v: &str, state: StepState) -> StepRun {
        StepRun {
            key: format!("{step}[{k}={v}]"),
            step: step.into(),
            matrix: [(k.to_owned(), v.to_owned())].into(),
            state,
            ..StepRun::default()
        }
    }

    fn no_secrets() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn kinds(acts: &[Action]) -> Vec<String> {
        acts.iter()
            .map(|a| match a {
                Action::Expand { step, children } => format!("expand {step} x{}", children.len()),
                Action::Dispatch { key, .. } => format!("dispatch {key}"),
                Action::AwaitApproval { key } => format!("await {key}"),
                Action::Skip { key, upstream_failed, .. } => format!("skip {key} uf={upstream_failed}"),
                Action::FailStep { key, .. } => format!("fail {key}"),
                Action::Finish { succeeded, .. } => format!("finish {succeeded}"),
            })
            .collect()
    }

    #[test]
    fn first_call_creates_and_dispatches_roots() {
        let d = def_of("name: p\nsteps:\n  a: { job: ja }\n  b: { job: jb }\n  c: { job: jc, needs: [a, b] }\n");
        let acts = plan(&d, &st(vec![]), &no_secrets());
        assert_eq!(kinds(&acts), ["expand a x1", "expand b x1", "expand c x1", "dispatch a", "dispatch b"]);
    }

    #[test]
    fn rendered_job_fields() {
        let d = def_of(
            "name: p\nparams:\n  p: { default: pv }\nsteps:\n  a:\n    job: j.a\n    queue: q\n    runs_on: [pos]\n    with: { x: '${{ params.p }}-${{ secrets.tok }}', n: 5 }\n    payload: { t: '${{ trigger.kind }}', k: [1] }\n    retries: 3\n    timeout: 120\n    unique: 'u-${{ run.number }}'\n    heavy: true\n    priority: 4\n",
        );
        let mut s = st(vec![]);
        s.params.insert("p".into(), "pv".into());
        let secrets: BTreeMap<String, String> = [("tok".to_owned(), "S3".to_owned())].into();
        let acts = plan(&d, &s, &secrets);
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        assert_eq!(job.name, "j.a");
        assert_eq!(job.queue, "q");
        assert_eq!(job.runs_on, ["pos"]);
        assert_eq!(job.params["x"], "pv-S3");
        assert_eq!(job.params["n"], "5");
        assert_eq!(job.payload, Some(json!({"t": "manual", "k": [1]})));
        assert_eq!(job.max_attempts, Some(4));
        assert_eq!(job.timeout_s, Some(120));
        assert_eq!(job.unique_key.as_deref(), Some("u-1"));
        assert!(job.heavy);
        assert_eq!(job.priority, 4);
        assert!(job.tainted);
        assert_eq!(job.secrets_used, ["S3"]);
    }

    #[test]
    fn defaults_when_unset_and_untainted() {
        let d = def_of("name: p\nsteps:\n  a: { job: j }\n");
        let acts = plan(&d, &st(vec![]), &no_secrets());
        let Action::Dispatch { job, .. } = &acts[1] else { panic!() };
        assert_eq!(job.queue, "default");
        assert_eq!(job.max_attempts, None);
        assert_eq!(job.timeout_s, None);
        assert!(!job.tainted);
        assert!(job.secrets_used.is_empty());
    }

    #[test]
    fn taint_from_untrusted_output_only() {
        let d = def_of("name: p\nsteps:\n  a: { job: j }\n  b: { job: k, needs: [a], with: { v: '${{ steps.a.outputs.o }}' } }\n");
        for untrusted in [false, true] {
            let mut a = sr("a", "a", StepState::Succeeded);
            a.outputs.insert("o".into(), "1".into());
            a.untrusted_outputs = untrusted;
            let acts = plan(&d, &st(vec![a, sr("b", "b", StepState::Waiting)]), &no_secrets());
            let Action::Dispatch { job, .. } = &acts[0] else { panic!("{acts:?}") };
            assert_eq!(job.tainted, untrusted);
        }
    }

    /// `when` x the way the upstream step ended.
    #[test]
    fn when_table() {
        use StepState::{Cancelled, Failed, Skipped, Succeeded};
        // (label, state, continue_on_error, skipped_upstream_failed, upstream_failed)
        let ups: [(&str, StepState, bool, bool, bool); 7] = [
            ("succeeded", Succeeded, false, false, false),
            ("failed", Failed, false, false, true),
            ("failed+coe", Failed, true, false, false),
            ("cancelled", Cancelled, false, false, true),
            ("skipped(when)", Skipped, false, false, false),
            ("skipped(upstream)", Skipped, false, true, true),
            ("succeeded2", Succeeded, true, false, false),
        ];
        for when in ["success", "failure", "always"] {
            for (label, state, coe, sk_uf, uf) in ups {
                let d = def_of(&format!(
                    "name: p\nsteps:\n  up: {{ job: u, continue_on_error: {coe} }}\n  down: {{ job: d, needs: [up], when: {when} }}\n"
                ));
                let mut up = sr("up", "up", state);
                up.skipped_upstream_failed = sk_uf;
                let acts = plan(&d, &st(vec![up, sr("down", "down", StepState::Waiting)]), &no_secrets());
                let runs = match when {
                    "success" => !uf,
                    "failure" => uf,
                    _ => true,
                };
                let first = kinds(&acts).remove(0);
                if runs {
                    assert_eq!(first, "dispatch down", "when={when} up={label}");
                } else {
                    assert_eq!(first, format!("skip down uf={uf}"), "when={when} up={label}");
                }
            }
        }
    }

    #[test]
    fn waits_for_running_needs() {
        let d = def_of("name: p\nsteps:\n  a: { job: j }\n  b: { job: k, needs: [a] }\n");
        let acts = plan(&d, &st(vec![sr("a", "a", StepState::Running), sr("b", "b", StepState::Waiting)]), &no_secrets());
        assert!(acts.is_empty(), "{acts:?}");
    }

    #[test]
    fn continue_on_error_run_succeeds() {
        let d = def_of("name: p\nsteps:\n  a: { job: j, continue_on_error: true }\n  b: { job: k, needs: [a] }\n");
        let mut s = st(vec![sr("a", "a", StepState::Failed), sr("b", "b", StepState::Succeeded)]);
        assert_eq!(kinds(&plan(&d, &s, &no_secrets())), ["finish true"]);
        // without continue_on_error the run fails
        let d2 = def_of("name: p\nsteps:\n  a: { job: j }\n  b: { job: k, needs: [a], when: always }\n");
        s.steps[1].state = StepState::Succeeded;
        assert_eq!(kinds(&plan(&d2, &s, &no_secrets())), ["finish false"]);
    }

    #[test]
    fn approval_flow() {
        let d = def_of("name: p\nsteps:\n  a: { job: j }\n  deploy: { job: s.deploy, needs: [a], approval: true }\n");
        let mut s = st(vec![sr("a", "a", StepState::Succeeded), sr("deploy", "deploy", StepState::Waiting)]);
        let acts = plan(&d, &s, &no_secrets());
        assert_eq!(kinds(&acts), ["await deploy"]);
        for a in &acts {
            apply_action(&mut s, a);
        }
        assert_eq!(s.steps[1].state, StepState::WaitingApproval);
        assert!(plan(&d, &s, &no_secrets()).is_empty(), "nothing until approved");
        s.steps[1].approved = true;
        assert_eq!(kinds(&plan(&d, &s, &no_secrets())), ["dispatch deploy"]);
    }

    #[test]
    fn approval_skipped_when_when_fails() {
        let d = def_of("name: p\nsteps:\n  a: { job: j }\n  deploy: { job: s.deploy, needs: [a], approval: true }\n");
        let s = st(vec![sr("a", "a", StepState::Failed), sr("deploy", "deploy", StepState::Waiting)]);
        assert_eq!(kinds(&plan(&d, &s, &no_secrets())), ["skip deploy uf=true", "finish false"]);
    }

    #[test]
    fn idempotent_for_running_steps() {
        let d = def_of("name: p\nsteps:\n  a: { job: j }\n  b: { job: k }\n");
        let mut s = st(vec![]);
        let first = plan(&d, &s, &no_secrets());
        for a in &first {
            apply_action(&mut s, a);
        }
        assert!(plan(&d, &s, &no_secrets()).is_empty());
        // and the first call is stable too
        assert_eq!(first, plan(&d, &st(vec![]), &no_secrets()));
    }

    // ---- matrix ----

    fn matrix_def(matrix: &str) -> PipelineDef {
        def_of(&format!(
            "name: p\nparams:\n  p: {{ default: x }}\nsteps:\n  src: {{ job: s }}\n  m:\n    needs: [src]\n    job: m.job\n    matrix: {matrix}\n    with: {{ v: '${{{{ matrix.a }}}}' }}\n  after: {{ job: z, needs: [m] }}\n"
        ))
    }

    fn with_src(out: &str) -> RunState {
        let mut src = sr("src", "src", StepState::Succeeded);
        src.outputs.insert("list".into(), out.into());
        let mut s = st(vec![src]);
        s.params.insert("p".into(), "x".into());
        s
    }

    #[test]
    fn matrix_literal_expands_in_order_with_sorted_keys() {
        let d = def_of(
            "name: p\nsteps:\n  m:\n    job: j\n    matrix: { b: [1, 2], a: [x, y] }\n",
        );
        let acts = plan(&d, &st(vec![]), &no_secrets());
        let Action::Expand { children, .. } = &acts[0] else { panic!() };
        // the first expand is the placeholder-free expansion, since needs is empty
        let keys: Vec<&str> = children.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["m[a=x,b=1]", "m[a=x,b=2]", "m[a=y,b=1]", "m[a=y,b=2]"]);
        assert_eq!(kinds(&acts[1..]).len(), 4);
        assert!(kinds(&acts[1..]).iter().all(|k| k.starts_with("dispatch m[")));
    }

    #[test]
    fn matrix_dynamic_from_output() {
        let d = matrix_def("{ a: '${{ steps.src.outputs.list }}' }");
        let acts = plan(&d, &with_src(r#"["s1","s2",3]"#), &no_secrets());
        assert_eq!(
            kinds(&acts),
            ["expand m x3", "expand after x1", "dispatch m[a=s1]", "dispatch m[a=s2]", "dispatch m[a=3]"]
        );
        let Action::Dispatch { job, .. } = &acts[3] else { panic!() };
        assert_eq!(job.params["v"], "s2");
    }

    #[test]
    fn matrix_waits_for_needs() {
        let d = matrix_def("{ a: '${{ steps.src.outputs.list }}' }");
        let mut s = with_src("[]");
        s.steps[0].state = StepState::Running;
        assert_eq!(kinds(&plan(&d, &s, &no_secrets())), ["expand after x1"], "m is not expanded yet");
    }

    #[test]
    fn matrix_empty_is_skipped_not_failed_and_downstream_runs() {
        let d = matrix_def("{ a: '${{ steps.src.outputs.list }}' }");
        let acts = plan(&d, &with_src("[]"), &no_secrets());
        assert_eq!(kinds(&acts), ["expand m x1", "skip m uf=false", "expand after x1", "dispatch after"]);
        let mut s = with_src("[]");
        for a in &acts {
            apply_action(&mut s, a);
        }
        assert_eq!(s.steps[1].state, StepState::Skipped);
        assert!(!s.steps[1].skipped_upstream_failed);
    }

    #[test]
    fn matrix_empty_literal_list() {
        let d = def_of("name: p\nsteps:\n  m: { job: j, matrix: { a: [] } }\n");
        let acts = plan(&d, &st(vec![]), &no_secrets());
        assert_eq!(kinds(&acts), ["expand m x1", "skip m uf=false", "finish true"]);
    }

    #[test]
    fn matrix_not_an_array_fails_the_step() {
        let d = matrix_def("{ a: '${{ steps.src.outputs.list }}' }");
        for bad in ["{\"a\":1}", "nope", "\"str\"", "[\"a\",null]"] {
            let acts = plan(&d, &with_src(bad), &no_secrets());
            assert_eq!(kinds(&acts)[..2], ["expand m x1", "fail m"], "{bad}");
            let Action::FailStep { error, .. } = &acts[1] else { panic!() };
            assert!(error.contains("matrix `a`"), "{error}");
        }
        // a downstream default step is then skipped with upstream_failed
        let acts = plan(&d, &with_src("nope"), &no_secrets());
        assert_eq!(kinds(&acts), ["expand m x1", "fail m", "expand after x1", "skip after uf=true", "finish false"]);
    }

    #[test]
    fn matrix_product_and_cap() {
        let d = def_of("name: p\nsteps:\n  m: { job: j, matrix: { a: [1, 2, 3], b: [x, y] } }\n");
        let acts = plan(&d, &st(vec![]), &no_secrets());
        let Action::Expand { children, .. } = &acts[0] else { panic!() };
        assert_eq!(children.len(), 6);

        // 16 x 16 = 256 is allowed, a dynamic 257 is not
        let big: Vec<String> = (0..257).map(|i| format!("\"{i}\"")).collect();
        let d = matrix_def("{ a: '${{ steps.src.outputs.list }}' }");
        let acts = plan(&d, &with_src(&format!("[{}]", big.join(","))), &no_secrets());
        assert_eq!(kinds(&acts)[..2], ["expand m x1", "fail m"]);
        let Action::FailStep { error, .. } = &acts[1] else { panic!() };
        assert!(error.contains("257"), "{error}");

        let ok: Vec<String> = (0..256).map(|i| format!("\"{i}\"")).collect();
        let acts = plan(&d, &with_src(&format!("[{}]", ok.join(","))), &no_secrets());
        assert_eq!(kinds(&acts)[0], "expand m x256");
    }

    #[test]
    fn matrix_duplicates_collapse() {
        let d = matrix_def("{ a: '${{ steps.src.outputs.list }}' }");
        let acts = plan(&d, &with_src(r#"["a","a","b"]"#), &no_secrets());
        assert_eq!(kinds(&acts)[0], "expand m x2");
    }

    #[test]
    fn matrix_output_aggregates_to_json_array_in_matrix_order() {
        let d = def_of(
            "name: p\nsteps:\n  m: { job: j, matrix: { a: [x, y, z] } }\n  n: { job: k, needs: [m], with: { all: '${{ steps.m.outputs.r }}' } }\n",
        );
        let mut x = child("m", "a", "x", StepState::Succeeded);
        x.outputs.insert("r".into(), "1".into());
        let y = child("m", "a", "y", StepState::Failed);
        let mut z = child("m", "a", "z", StepState::Succeeded);
        z.outputs.insert("r".into(), "3".into());
        let mut s = st(vec![x, y, z, sr("n", "n", StepState::Waiting)]);
        // failed child: n (when: success) is skipped, so use a COE variant
        assert_eq!(kinds(&plan(&d, &s, &no_secrets()))[0], "skip n uf=true");
        let d = def_of(
            "name: p\nsteps:\n  m: { job: j, continue_on_error: true, matrix: { a: [x, y, z] } }\n  n: { job: k, needs: [m], with: { all: '${{ steps.m.outputs.r }}' } }\n",
        );
        let acts = plan(&d, &s, &no_secrets());
        let Action::Dispatch { job, .. } = &acts[0] else { panic!("{acts:?}") };
        assert_eq!(job.params["all"], r#"["1",null,"3"]"#);
        s.steps[2].untrusted_outputs = true;
        let acts = plan(&d, &s, &no_secrets());
        let Action::Dispatch { job, .. } = &acts[0] else { panic!() };
        assert!(job.tainted);
    }

    #[test]
    fn matrix_children_all_terminal_before_downstream() {
        let d = def_of(
            "name: p\nsteps:\n  m: { job: j, matrix: { a: [x, y] } }\n  n: { job: k, needs: [m] }\n",
        );
        let s = st(vec![
            child("m", "a", "x", StepState::Succeeded),
            child("m", "a", "y", StepState::Running),
            sr("n", "n", StepState::Waiting),
        ]);
        assert!(plan(&d, &s, &no_secrets()).is_empty());
    }

    #[test]
    fn matrix_tainted_by_trigger_template() {
        let d = def_of(
            "name: p\nsteps:\n  m:\n    job: j\n    matrix: { a: '${{ trigger.body.items }}' }\n    with: { v: '${{ matrix.a }}' }\n",
        );
        let mut s = st(vec![]);
        s.trigger = json!({"body": {"items": ["p", "q"]}});
        let acts = plan(&d, &s, &no_secrets());
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        assert!(job.tainted);
        assert_eq!(job.params["v"], "p");
    }

    // ---- cancel, finish, outputs ----

    #[test]
    fn cancelled_dispatches_nothing_and_finishes_once_idle() {
        let d = def_of("name: p\nsteps:\n  a: { job: j }\n  b: { job: k, needs: [a] }\n");
        let mut s = st(vec![sr("a", "a", StepState::Running), sr("b", "b", StepState::Waiting)]);
        s.cancelled = true;
        assert!(plan(&d, &s, &no_secrets()).is_empty(), "a is still running");
        s.steps[0].state = StepState::Succeeded;
        assert_eq!(kinds(&plan(&d, &s, &no_secrets())), ["finish false"]);
        // nothing started yet
        let mut s = st(vec![]);
        s.cancelled = true;
        assert_eq!(kinds(&plan(&d, &s, &no_secrets())), ["finish false"]);
    }

    #[test]
    fn finish_renders_outputs_with_failures_as_empty() {
        let d = def_of(
            "name: p\nsteps:\n  a: { job: j }\noutputs:\n  ok: '${{ steps.a.outputs.sha }}'\n  bad: '${{ steps.a.outputs.nope }}'\n  run: 'r${{ run.number }}'\n",
        );
        let mut a = sr("a", "a", StepState::Succeeded);
        a.outputs.insert("sha".into(), "abc".into());
        let acts = plan(&d, &st(vec![a]), &no_secrets());
        let Action::Finish { succeeded, outputs } = &acts[0] else { panic!() };
        assert!(succeeded);
        assert_eq!(outputs["ok"], "abc");
        assert_eq!(outputs["bad"], "");
        assert_eq!(outputs["run"], "r1");
    }

    #[test]
    fn render_error_fails_the_step() {
        let d = def_of("name: p\nsteps:\n  a: { job: j }\n  b: { job: k, needs: [a], with: { v: '${{ steps.a.outputs.nope }}' } }\n");
        let s = st(vec![sr("a", "a", StepState::Succeeded), sr("b", "b", StepState::Waiting)]);
        let acts = plan(&d, &s, &no_secrets());
        let Action::FailStep { error, .. } = &acts[0] else { panic!("{acts:?}") };
        assert!(error.contains("no output `nope`"), "{error}");
        // a missing output of a step that did not succeed is just empty
        let s = st(vec![sr("a", "a", StepState::Failed), sr("b", "b", StepState::Waiting)]);
        let d = def_of("name: p\nsteps:\n  a: { job: j }\n  b: { job: k, needs: [a], when: always, with: { v: '${{ steps.a.outputs.nope }}' } }\n");
        let acts = plan(&d, &s, &no_secrets());
        let Action::Dispatch { job, .. } = &acts[0] else { panic!() };
        assert_eq!(job.params["v"], "");
    }

    // ---- re-run failed ----

    #[test]
    fn rerun_failed_resets_only_what_failed() {
        let mut ok = sr("ok", "ok", StepState::Succeeded);
        ok.outputs.insert("k".into(), "v".into());
        let mut failed = sr("f", "f", StepState::Failed);
        failed.outputs.insert("x".into(), "y".into());
        failed.error = Some("boom".into());
        failed.approved = true;
        failed.untrusted_outputs = true;
        let mut skipped_up = sr("s1", "s1", StepState::Skipped);
        skipped_up.skipped_upstream_failed = true;
        let skipped_when = sr("s2", "s2", StepState::Skipped);
        let cancelled = sr("c", "c", StepState::Cancelled);
        let mut c_ok = child("m", "a", "x", StepState::Succeeded);
        c_ok.outputs.insert("r".into(), "1".into());
        let c_bad = child("m", "a", "y", StepState::Failed);
        let mut s = st(vec![ok, failed, skipped_up, skipped_when, cancelled, c_ok, c_bad]);
        s.cancelled = true;
        let r = rerun_failed(&s);
        assert!(!r.cancelled);
        let by = |k: &str| r.steps.iter().find(|x| x.key == k).unwrap();
        assert_eq!(by("ok").state, StepState::Succeeded);
        assert_eq!(by("ok").outputs["k"], "v");
        assert_eq!(by("f").state, StepState::Waiting);
        assert!(by("f").outputs.is_empty());
        assert_eq!(by("f").error, None);
        assert!(!by("f").approved);
        assert!(!by("f").untrusted_outputs);
        assert_eq!(by("s1").state, StepState::Waiting);
        assert!(!by("s1").skipped_upstream_failed);
        assert_eq!(by("s2").state, StepState::Skipped);
        assert_eq!(by("c").state, StepState::Waiting);
        assert_eq!(by("m[a=x]").state, StepState::Succeeded);
        assert_eq!(by("m[a=x]").outputs["r"], "1");
        assert_eq!(by("m[a=y]").state, StepState::Waiting);
        assert_eq!(by("m[a=y]").matrix["a"], "y");
    }

    #[test]
    fn rerun_failed_then_plan_redispatches_only_the_failed_child() {
        let d = def_of("name: p\nsteps:\n  m: { job: j, matrix: { a: [x, y] } }\n  n: { job: k, needs: [m] }\n");
        let s = st(vec![
            child("m", "a", "x", StepState::Succeeded),
            child("m", "a", "y", StepState::Failed),
            sr("n", "n", StepState::Skipped),
        ]);
        let mut s = s;
        s.steps[2].skipped_upstream_failed = true;
        let r = rerun_failed(&s);
        assert_eq!(kinds(&plan(&d, &r, &no_secrets())), ["dispatch m[a=y]"]);
    }

    #[test]
    fn rerun_failed_matrix_placeholder_is_reevaluated() {
        // the expansion failed (not an array); after the fix upstream, rerun expands it
        let d = matrix_def("{ a: '${{ steps.src.outputs.list }}' }");
        let mut s = with_src("nope");
        for _ in 0..3 {
            let acts = plan(&d, &s, &no_secrets());
            for a in &acts {
                apply_action(&mut s, a);
            }
        }
        assert_eq!(s.steps.iter().find(|r| r.key == "m").unwrap().state, StepState::Failed);
        let mut r = rerun_failed(&s);
        r.steps[0].outputs.insert("list".into(), r#"["q"]"#.into());
        let acts = plan(&d, &r, &no_secrets());
        assert_eq!(kinds(&acts)[..3], ["expand m x1", "skip m uf=false", "dispatch m[a=q]"]);
    }

    #[test]
    fn run_step_renders_flow_run() {
        let d = def_of(
            "name: p\nparams:\n  site: { default: x }\nsteps:\n  b:\n    run: |\n      npm ci\n    shell: deno\n    runs_on: [ribs02]\n    network: true\n    timeout: 90\n    env: { SITE: '${{ params.site }}', TOK: '${{ secrets.tok }}' }\n",
        );
        let mut s = st(vec![]);
        s.run_id = "01RUN".into();
        s.params.insert("site".into(), "radianceph".into());
        let secrets: BTreeMap<String, String> = [("tok".to_owned(), "S3".to_owned())].into();
        let acts = plan(&d, &s, &secrets);
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        assert_eq!(job.name, "flow.run");
        assert!(job.params.is_empty());
        assert_eq!(job.runs_on, ["ribs02"]);
        assert_eq!(job.timeout_s, Some(90));
        assert_eq!(
            job.payload,
            Some(json!({
                "kind": "run", "shell": "deno", "script": "npm ci\n", "network": true,
                "env": {"SITE": "radianceph", "TOK": "S3"}, "run_id": "01RUN", "repo": "", "cache_readonly": false
            }))
        );
        assert_eq!(job.secrets_used, ["S3"]);
        assert!(!job.tainted);
    }

    #[test]
    fn the_payload_marks_a_pull_request_run_cache_readonly_whatever_the_yaml_says() {
        let d = def_of("name: p\nsteps:\n  b:\n    run: echo hi\n    env: { CACHE_READONLY: 'false', FLOW_X: '0' }\n");
        for (untrusted, want) in [(true, true), (false, false)] {
            let mut s = st(vec![]);
            s.untrusted_source = untrusted;
            let acts = plan(&d, &s, &no_secrets());
            let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
            assert_eq!(job.payload.as_ref().unwrap()["cache_readonly"], json!(want));
        }
    }

    #[test]
    fn run_step_defaults_to_bash_without_network() {
        let d = def_of("name: p\nsteps:\n  b: { run: echo hi }\n");
        let mut s = st(vec![]);
        s.run_id = "R".into();
        let acts = plan(&d, &s, &no_secrets());
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        assert_eq!(
            job.payload,
            Some(json!({"kind": "run", "shell": "bash", "script": "echo hi", "network": false, "env": {}, "run_id": "R", "repo": "", "cache_readonly": false}))
        );
    }

    #[test]
    fn uses_step_renders_flow_uses() {
        let d = def_of(
            "name: p\nsteps:\n  c:\n    uses: checkout\n    queue: ribs\n    runs_on: [ribs02]\n    network: true\n    with: { repo: '${{ source.repo }}', sha: '${{ source.sha }}' }\n    env: { GITHUB_TOKEN: '${{ secrets.github }}' }\n",
        );
        let mut s = st(vec![]);
        s.run_id = "01RUN".into();
        s.source = Source { repo: "o/r".into(), git_ref: "refs/heads/main".into(), sha: "a".repeat(40), ..Source::default() };
        let secrets: BTreeMap<String, String> = [("github".to_owned(), "ghp_x".to_owned())].into();
        let acts = plan(&d, &s, &secrets);
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        assert_eq!(job.name, "flow.uses");
        assert_eq!(job.queue, "ribs");
        assert!(job.params.is_empty());
        assert_eq!(
            job.payload,
            Some(json!({
                "kind": "uses", "step": "checkout", "with": {"repo": "o/r", "sha": "a".repeat(40)},
                "network": true, "env": {"GITHUB_TOKEN": "ghp_x"}, "run_id": "01RUN", "repo": "o/r", "cache_readonly": false, "pipeline": "p", "run_number": s.number
            }))
        );
        assert_eq!(job.secrets_used, ["ghp_x"]);
    }

    #[test]
    fn store_secrets_are_found_by_upper_case_name_and_masked_and_vars_are_not() {
        let d = def_of(
            "name: p\nsteps:\n  c:\n    uses: checkout\n    env: { T: '${{ secrets.github }}', V: '${{ vars.region }}' }\n    with: { r: '${{ vars.REGION }}' }\n",
        );
        let mut s = st(vec![]);
        s.vars = [("REGION".to_owned(), "manila".to_owned())].into();
        // a store secret is keyed in upper case, flow.toml's keeps its case; the store wins
        let secrets: BTreeMap<String, String> =
            [("github".to_owned(), "from-toml".to_owned()), ("GITHUB".to_owned(), "from-store".to_owned())].into();
        let acts = plan(&d, &s, &secrets);
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        let p = job.payload.clone().unwrap();
        assert_eq!(p["env"]["T"], "from-store");
        assert_eq!((p["env"]["V"].as_str(), p["with"]["r"].as_str()), (Some("manila"), Some("manila")));
        // the secret is masked, the variable is not, and a variable does not taint
        assert_eq!(job.secrets_used, ["from-store"]);
        assert!(!job.tainted);
    }

    #[test]
    fn an_unknown_variable_fails_the_step_by_name() {
        let d = def_of("name: p\nsteps:\n  c:\n    run: echo\n    env: { V: '${{ vars.nope }}' }\n");
        let acts = plan(&d, &st(vec![]), &BTreeMap::new());
        assert!(failed_with(&acts).contains("unknown variable `nope`"), "{acts:?}");
    }

    // ---- pull request runs: unmerged code is untrusted ----

    #[test]
    fn variables_are_allowed_on_a_pull_request_run() {
        let d = def_of("name: p\nsteps:\n  c:\n    run: echo\n    env: { V: '${{ vars.region }}' }\n");
        let mut s = pr_state();
        s.vars = [("REGION".to_owned(), "manila".to_owned())].into();
        let acts = plan(&d, &s, &BTreeMap::new());
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        assert_eq!(job.payload.as_ref().unwrap()["env"]["V"], "manila");
    }

    fn pr_state() -> RunState {
        let mut s = st(vec![]);
        s.run_id = "01RUN".into();
        s.untrusted_source = true;
        s.source = Source { repo: "o/r".into(), git_ref: "refs/pull/7/head".into(), sha: "b".repeat(40), ..Source::default() };
        s
    }

    fn failed_with(acts: &[Action]) -> String {
        acts.iter()
            .find_map(|a| if let Action::FailStep { error, .. } = a { Some(error.clone()) } else { None })
            .unwrap_or_else(|| panic!("no FailStep in {acts:?}"))
    }

    #[test]
    fn pull_request_source_ref_is_accepted() {
        let ok = Source { repo: "o/r".into(), git_ref: "refs/pull/123456789/head".into(), sha: "a".repeat(40), ..Source::default() };
        let (c, bad) = ok.checked();
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(c.git_ref, "refs/pull/123456789/head");
        for r in ["refs/pull/1234567890/head", "refs/pull//head", "refs/pull/1/merge", "refs/pull/x1/head", "refs/pull/1/head/x"] {
            let (c, bad) = Source { git_ref: r.into(), ..Source::default() }.checked();
            assert!(c.git_ref.is_empty() && bad.len() == 1, "{r}");
        }
    }

    #[test]
    fn a_job_step_does_not_run_on_a_pull_request() {
        let d = def_of("name: p\nsteps:\n  d: { job: site.deploy, runs_on: [store-vps] }\n");
        assert_eq!(failed_with(&plan(&d, &pr_state(), &no_secrets())), "job steps don't run on pull requests");
        // the same pipeline on a trusted run dispatches
        assert!(plan(&d, &st(vec![]), &no_secrets()).iter().any(|a| matches!(a, Action::Dispatch { .. })));
    }

    fn main_state(git_ref: &str) -> RunState {
        let mut s = st(vec![]);
        s.run_id = "01RUN".into();
        s.source = Source { repo: "o/r".into(), git_ref: git_ref.into(), sha: "a".repeat(40), ..Source::default() };
        s.default_branch = "main".into();
        s
    }

    const TOKEN_JOB: &str = "name: p\nsteps:\n  d: { job: site.deploy, runs_on: [ribs02], github_token: LEVEL }\n";

    fn token_def(level: &str) -> PipelineDef {
        def_of(&TOKEN_JOB.replace("LEVEL", level))
    }

    #[test]
    fn github_token_is_refused_on_a_pull_request_run() {
        for level in ["read", "write"] {
            let acts = plan(&token_def(level), &pr_state(), &no_secrets());
            assert_eq!(failed_with(&acts), "github_token: not available on pull request runs", "{level}");
            assert!(!acts.iter().any(|a| matches!(a, Action::Dispatch { .. })));
        }
    }

    #[test]
    fn github_token_write_only_on_the_default_branch() {
        let d = token_def("write");
        let acts = plan(&d, &main_state("refs/heads/main"), &no_secrets());
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        assert_eq!(job.github_token, Some(GithubTokenRequest { repo: "o/r".into(), level: "write".into() }));
        let acts = plan(&d, &main_state("refs/heads/feature/x"), &no_secrets());
        assert_eq!(failed_with(&acts), "github_token: write only on main runs");
        // another default branch name
        let mut s = main_state("refs/heads/trunk");
        s.default_branch = "trunk".into();
        assert!(plan(&d, &s, &no_secrets()).iter().any(|a| matches!(a, Action::Dispatch { .. })));
        let mut s = main_state("refs/heads/main");
        s.default_branch = "trunk".into();
        assert_eq!(failed_with(&plan(&d, &s, &no_secrets())), "github_token: write only on trunk runs");
        // an unknown default branch never lets write through
        let mut s = main_state("refs/heads/main");
        s.default_branch.clear();
        assert!(failed_with(&plan(&d, &s, &no_secrets())).contains("default branch"));
    }

    #[test]
    fn github_token_read_works_off_the_default_branch_and_none_asks_for_nothing() {
        let acts = plan(&token_def("read"), &main_state("refs/heads/feature/x"), &no_secrets());
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        assert_eq!(job.github_token, Some(GithubTokenRequest { repo: "o/r".into(), level: "read".into() }));
        let d = def_of("name: p\nsteps:\n  d: { job: site.deploy }\n");
        let acts = plan(&d, &main_state("refs/heads/main"), &no_secrets());
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        assert_eq!(job.github_token, None);
    }

    #[test]
    fn github_token_needs_a_run_from_a_repository() {
        for level in ["read", "write"] {
            let acts = plan(&token_def(level), &st(vec![]), &no_secrets());
            assert_eq!(failed_with(&acts), "github_token needs a run from a repository");
        }
    }

    #[test]
    fn an_approval_does_not_run_on_a_pull_request() {
        let d = def_of("name: p\nsteps:\n  d: { run: echo hi, approval: true }\n");
        let acts = plan(&d, &pr_state(), &no_secrets());
        assert_eq!(failed_with(&acts), "approvals don't run on pull requests");
        assert!(!acts.iter().any(|a| matches!(a, Action::AwaitApproval { .. } | Action::Dispatch { .. })));
        let acts = plan(&d, &st(vec![]), &no_secrets());
        assert!(acts.iter().any(|a| matches!(a, Action::AwaitApproval { .. })));
    }

    #[test]
    fn a_secret_renders_only_in_the_env_of_a_uses_step_on_a_pull_request() {
        let secrets: BTreeMap<String, String> = [("github".to_owned(), "ghp_x".to_owned())].into();
        // uses env: allowed
        let d = def_of("name: p\nsteps:\n  c:\n    uses: checkout\n    env: { GITHUB_TOKEN: '${{ secrets.github }}' }\n");
        let acts = plan(&d, &pr_state(), &secrets);
        let Action::Dispatch { job, .. } = &acts[1] else { panic!("{acts:?}") };
        assert_eq!(job.secrets_used, ["ghp_x"]);
        // uses with: refused
        let d = def_of("name: p\nsteps:\n  c:\n    uses: http\n    with: { url: 'https://x/${{ secrets.github }}' }\n");
        assert!(failed_with(&plan(&d, &pr_state(), &secrets)).contains("secrets.github is not allowed here"));
        // a run step's env: refused
        let d = def_of("name: p\nsteps:\n  b:\n    run: echo hi\n    env: { T: '${{ secrets.github }}' }\n");
        assert!(failed_with(&plan(&d, &pr_state(), &secrets)).contains("secrets.github is not allowed here"));
        // the same run step is fine on a trusted run
        let acts = plan(&d, &st(vec![]), &secrets);
        assert!(acts.iter().any(|a| matches!(a, Action::Dispatch { .. })));
        // a matrix over a secret is refused as well
        let d = def_of("name: p\nsteps:\n  m:\n    run: echo hi\n    matrix: { s: '${{ secrets.github }}' }\n");
        assert!(failed_with(&plan(&d, &pr_state(), &secrets)).contains("not allowed here"));
    }
}
