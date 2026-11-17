//! Code quality (issue #23): what the quality steps report per pipeline run (tests, coverage, lint and type results,
//! security findings), kept per repository and commit, with the repo's own gate (a severity and an optional coverage
//! floor) applied to it.
//!
//! The tables are created with `IF NOT EXISTS` on every open, outside the numbered schema versions (like github.rs).
//! A step's report arrives in the step's outputs as `flow.quality` (see `radiance_flow_proto::quality_wire`); the
//! pipeline engine hands it to [`Engine::quality_ingest`] when the step is saved. Everything that arrives is untrusted
//! input: it is validated, capped and cleaned here, and secret values of the run are masked out of every string.
//!
//! Retention: 90 days of records, and the latest default-branch record of every repository and branch forever.
use std::collections::BTreeMap;
use std::sync::Arc;

use rusqlite::{OptionalExtension, params, params_from_iter};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::github::CheckAnnotation;
use crate::id::Id;
use crate::jobs::page_size;
use crate::mask::Masker;
use radiance_flow_proto::quality_wire;
use radiance_flow_proto::v1 as pb;

pub(crate) const TABLES: &str = r"
CREATE TABLE IF NOT EXISTS quality_runs (
  run_id BLOB PRIMARY KEY,
  repo TEXT NOT NULL COLLATE NOCASE,
  pipeline TEXT NOT NULL,
  sha TEXT NOT NULL,
  ref TEXT NOT NULL,
  pr INTEGER NOT NULL DEFAULT 0,
  is_default INTEGER NOT NULL DEFAULT 0,
  at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS quality_runs_repo ON quality_runs(repo, is_default, at);
CREATE INDEX IF NOT EXISTS quality_runs_pr ON quality_runs(repo, pr, at);
CREATE TABLE IF NOT EXISTS quality_parts (
  run_id BLOB NOT NULL,
  step TEXT NOT NULL,
  kind TEXT NOT NULL,
  tool TEXT NOT NULL,
  data TEXT NOT NULL,
  PRIMARY KEY (run_id, step)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS quality_findings (
  id INTEGER PRIMARY KEY,
  run_id BLOB NOT NULL,
  step TEXT NOT NULL,
  kind TEXT NOT NULL,
  tool TEXT NOT NULL,
  rule TEXT NOT NULL,
  severity TEXT NOT NULL,
  rank INTEGER NOT NULL,
  path TEXT NOT NULL,
  line INTEGER NOT NULL,
  message TEXT NOT NULL,
  fingerprint TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS quality_findings_run ON quality_findings(run_id, rank DESC);
CREATE INDEX IF NOT EXISTS quality_findings_fp ON quality_findings(run_id, fingerprint);
CREATE TABLE IF NOT EXISTS quality_files (
  run_id BLOB NOT NULL,
  step TEXT NOT NULL,
  path TEXT NOT NULL,
  lines_total INTEGER NOT NULL,
  lines_hit INTEGER NOT NULL,
  branches_total INTEGER NOT NULL,
  branches_hit INTEGER NOT NULL,
  PRIMARY KEY (run_id, step, path)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS quality_settings (
  repo TEXT PRIMARY KEY COLLATE NOCASE,
  fail_severity TEXT NOT NULL DEFAULT 'high',
  min_coverage REAL NOT NULL DEFAULT -1,
  updated_at INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS quality_annotated (
  run_id BLOB PRIMARY KEY,
  sent INTEGER NOT NULL
) WITHOUT ROWID;
";

/// Records are kept this long (the latest default-branch record of each repo and branch is kept for good).
const KEEP_MS: i64 = 90 * 86_400_000;
pub const MAX_FINDINGS: usize = 10_000;
pub const MAX_FILES: usize = 20_000;
/// Annotations Flow puts on one check run (each 50 is one update; GitHub's own limit per update is 50).
pub const MAX_ANNOTATIONS: usize = 500;
/// Annotations GitHub accepts in one update.
pub const ANNOTATION_BATCH: usize = 50;
const TREND_POINTS: usize = 60;
const SEVERITIES: [&str; 5] = ["critical", "high", "medium", "low", "info"];

pub const DEFAULT_FAIL_SEVERITY: &str = "high";

/// 4 critical .. 0 info; lint and test findings rank by their level.
fn rank(kind: &str, severity: &str) -> i64 {
    match (kind, severity) {
        (_, "critical") => 4,
        (_, "high") | ("lint", "error") | ("test", _) => 3,
        (_, "medium") | ("lint", "warning") => 2,
        (_, "low") => 1,
        _ => 0,
    }
}

fn threshold(sev: &str) -> Option<i64> {
    match sev {
        "critical" => Some(4),
        "high" => Some(3),
        "medium" => Some(2),
        "low" => Some(1),
        _ => None,
    }
}

/// The run a report belongs to, as the pipeline engine knows it.
#[derive(Debug, Clone)]
pub struct RunMeta {
    pub run: Id,
    pub repo: String,
    pub pipeline: String,
    pub sha: String,
    pub git_ref: String,
    pub at: i64,
}

/// The pull request number of a `refs/pull/<n>/head` source (0 otherwise).
pub fn pr_of(git_ref: &str) -> i64 {
    git_ref.strip_prefix("refs/pull/").and_then(|r| r.strip_suffix("/head")).and_then(|n| n.parse().ok()).unwrap_or(0)
}

fn clean(s: &str, max: usize) -> String {
    s.chars().map(|c| if c.is_control() && c != ' ' { ' ' } else { c }).take(max).collect::<String>().trim().to_owned()
}

/// A path inside the repository: no leading `./` or `/`, and none with a `..` part (that one is dropped: no file).
fn safe_path(p: &str) -> String {
    let p = p.trim_start_matches("./").trim_start_matches('/');
    if p.split('/').any(|c| c == "..") { String::new() } else { p.to_owned() }
}

fn valid_repo_name(s: &str) -> bool {
    let ok = |p: &str| !p.is_empty() && p.len() <= 100 && p != "." && p != ".." && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    matches!(s.split_once('/'), Some((o, n)) if ok(o) && ok(n))
}

fn nn(v: i64) -> i64 {
    v.max(0)
}

/// What a step's report becomes before it is stored: known kinds only, bounded numbers and strings, secret values of
/// the run masked out. Errors are plain sentences (they end up in the pipeline's log).
pub(crate) fn sanitize(mut p: pb::QualityPart, masker: &Masker) -> std::result::Result<pb::QualityPart, String> {
    if !matches!(p.kind.as_str(), "tests" | "coverage" | "lint" | "security") {
        return Err(format!("unknown quality kind '{}'", clean(&p.kind, 30)));
    }
    p.tool = masker.mask_str(&clean(&p.tool, 100));
    if let Some(t) = p.tests.as_mut() {
        (t.passed, t.failed, t.skipped, t.duration_ms) = (nn(t.passed), nn(t.failed), nn(t.skipped), nn(t.duration_ms));
    }
    if let Some(c) = p.coverage.as_mut() {
        c.format = clean(&c.format, 30);
        c.lines_total = nn(c.lines_total);
        c.lines_hit = nn(c.lines_hit).min(c.lines_total);
        c.branches_total = nn(c.branches_total);
        c.branches_hit = nn(c.branches_hit).min(c.branches_total);
        c.diff_total = nn(c.diff_total);
        c.diff_hit = nn(c.diff_hit).min(c.diff_total);
    }
    p.findings.truncate(MAX_FINDINGS);
    p.files.truncate(MAX_FILES);
    for f in &mut p.findings {
        if !matches!(f.kind.as_str(), "lint" | "security" | "test") {
            f.kind = p.kind.clone();
            if f.kind == "tests" {
                f.kind = "test".into();
            }
            if f.kind == "coverage" {
                f.kind = "lint".into();
            }
        }
        f.severity = clean(&f.severity, 20).to_ascii_lowercase();
        let ok = match f.kind.as_str() {
            "security" => SEVERITIES.contains(&f.severity.as_str()),
            "lint" => matches!(f.severity.as_str(), "error" | "warning" | "note"),
            _ => f.severity == "error",
        };
        if !ok {
            f.severity = match f.kind.as_str() {
                "security" => "info",
                "lint" => "warning",
                _ => "error",
            }
            .into();
        }
        f.tool = masker.mask_str(&clean(&f.tool, 100));
        f.rule = masker.mask_str(&clean(&f.rule, 200));
        f.path = safe_path(&masker.mask_str(&clean(&f.path, 500)));
        f.message = masker.mask_str(&clean(&f.message, 1000));
        f.line = nn(f.line).min(10_000_000);
        f.fingerprint = clean(&f.fingerprint, 200);
        if f.fingerprint.is_empty() {
            let d = ring::digest::digest(&ring::digest::SHA256, format!("{}|{}|{}|{}", f.tool, f.rule, f.path, f.line).as_bytes());
            f.fingerprint = hex::encode(&d.as_ref()[..12]);
        }
    }
    for f in &mut p.files {
        f.path = safe_path(&masker.mask_str(&clean(&f.path, 500)));
        f.lines_total = nn(f.lines_total);
        f.lines_hit = nn(f.lines_hit).min(f.lines_total);
        f.branches_total = nn(f.branches_total);
        f.branches_hit = nn(f.branches_hit).min(f.branches_total);
    }
    p.files.retain(|f| !f.path.is_empty());
    p.findings_dropped = nn(p.findings_dropped);
    p.files_dropped = nn(p.files_dropped);
    Ok(p)
}

/// The numbers of one or more runs added up.
#[derive(Debug, Clone, Default, PartialEq)]
struct Sum {
    has_tests: bool,
    passed: i64,
    failed: i64,
    skipped: i64,
    has_cov: bool,
    lines_total: i64,
    lines_hit: i64,
    br_total: i64,
    br_hit: i64,
    has_diff: bool,
    diff_total: i64,
    diff_hit: i64,
    has_lint: bool,
    lint_errors: i64,
    lint_warnings: i64,
    has_sec: bool,
    sev: [i64; 5],
    dropped: i64,
}

fn pct(hit: i64, total: i64) -> f64 {
    if total <= 0 { -1.0 } else { hit as f64 * 100.0 / total as f64 }
}

impl Sum {
    fn add_part(&mut self, p: &pb::QualityPart, counts: &Counts) {
        if let Some(t) = &p.tests {
            self.has_tests = true;
            (self.passed, self.failed, self.skipped) = (self.passed + t.passed, self.failed + t.failed, self.skipped + t.skipped);
        }
        if let Some(c) = &p.coverage {
            self.has_cov = true;
            self.lines_total += c.lines_total;
            self.lines_hit += c.lines_hit;
            self.br_total += c.branches_total;
            self.br_hit += c.branches_hit;
            if c.has_diff {
                self.has_diff = true;
                self.diff_total += c.diff_total;
                self.diff_hit += c.diff_hit;
            }
        }
        match p.kind.as_str() {
            "lint" => {
                self.has_lint = true;
                self.lint_errors += counts.lint_errors;
                self.lint_warnings += counts.lint_warnings;
            }
            "security" => {
                self.has_sec = true;
                for (a, b) in self.sev.iter_mut().zip(counts.sev) {
                    *a += b;
                }
            }
            _ => {}
        }
        self.dropped += p.findings_dropped;
    }

    fn lines_pct(&self) -> f64 {
        pct(self.lines_hit, self.lines_total)
    }
}

/// Finding counts of a part, kept in its `data` row (the findings themselves are rows of their own).
#[derive(Debug, Clone, Copy, Default)]
struct Counts {
    lint_errors: i64,
    lint_warnings: i64,
    sev: [i64; 5],
}

fn counts_of(p: &pb::QualityPart) -> Counts {
    let mut c = Counts::default();
    for f in &p.findings {
        match f.kind.as_str() {
            "lint" => {
                if f.severity == "error" {
                    c.lint_errors += 1;
                } else {
                    c.lint_warnings += 1;
                }
            }
            "security" => {
                if let Some(i) = SEVERITIES.iter().position(|s| *s == f.severity) {
                    c.sev[i] += 1;
                }
            }
            _ => {}
        }
    }
    c
}

/// What is kept of a part in `quality_parts.data`: the report without its findings and files, and their counts.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Stored {
    part: pb::QualityPart,
    lint_errors: i64,
    lint_warnings: i64,
    sev: [i64; 5],
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub fail_severity: String,
    pub min_coverage: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self { fail_severity: DEFAULT_FAIL_SEVERITY.into(), min_coverage: -1.0 }
    }
}

/// The gate: passed or failed, and why (`None` when the run reported nothing).
fn verdict(s: &Sum, g: &Settings) -> (&'static str, String) {
    if !(s.has_tests || s.has_cov || s.has_lint || s.has_sec) {
        return ("none", String::new());
    }
    let mut why: Vec<String> = Vec::new();
    if s.failed > 0 {
        why.push(format!("{} failing test{}", s.failed, if s.failed == 1 { "" } else { "s" }));
    }
    if let Some(t) = threshold(&g.fail_severity) {
        let n: i64 = (0..5).filter(|i| 4 - *i as i64 >= t).map(|i| s.sev[i]).sum();
        if n > 0 {
            why.push(format!("{n} finding{} at {} or above", if n == 1 { "" } else { "s" }, g.fail_severity));
        }
    }
    if g.min_coverage >= 0.0 && s.has_cov && s.lines_total > 0 && s.lines_pct() + 1e-9 < g.min_coverage {
        why.push(format!("line coverage {:.1}% is below {:.1}%", s.lines_pct(), g.min_coverage));
    }
    if why.is_empty() { ("passed", String::new()) } else { ("failed", why.join("; ")) }
}

fn to_summary(meta: &RunRef, s: &Sum, g: &Settings) -> pb::QualitySummary {
    let (v, reason) = verdict(s, g);
    pb::QualitySummary {
        run_id: meta.run_id.clone(),
        pipeline: meta.pipeline.clone(),
        sha: meta.sha.clone(),
        r#ref: meta.git_ref.clone(),
        pr: meta.pr,
        at: meta.at,
        has_tests: s.has_tests,
        tests_passed: s.passed,
        tests_failed: s.failed,
        tests_skipped: s.skipped,
        has_coverage: s.has_cov && s.lines_total > 0,
        lines_pct: pct(s.lines_hit, s.lines_total),
        branches_pct: pct(s.br_hit, s.br_total),
        diff_pct: if s.has_diff { pct(s.diff_hit, s.diff_total) } else { -1.0 },
        has_lint: s.has_lint,
        lint_errors: s.lint_errors,
        lint_warnings: s.lint_warnings,
        has_security: s.has_sec,
        critical: s.sev[0],
        high: s.sev[1],
        medium: s.sev[2],
        low: s.sev[3],
        info: s.sev[4],
        verdict: v.into(),
        verdict_reason: reason,
        dropped: s.dropped,
    }
}

#[derive(Debug, Clone, Default)]
struct RunRef {
    run_id: String,
    pipeline: String,
    sha: String,
    git_ref: String,
    pr: i64,
    at: i64,
}

struct RunRow {
    id: Id,
    r: RunRef,
}

fn run_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RunRow> {
    let blob: Vec<u8> = r.get(0)?;
    let id = Id::from_bytes(&blob).ok_or(rusqlite::Error::InvalidQuery)?;
    Ok(RunRow { id, r: RunRef { run_id: id.to_string(), pipeline: r.get(1)?, sha: r.get(2)?, git_ref: r.get(3)?, pr: r.get(4)?, at: r.get(5)? } })
}

const RUN_COLS: &str = "run_id, pipeline, sha, ref, pr, at";

fn sum_runs(c: &rusqlite::Connection, runs: &[RunRow]) -> rusqlite::Result<Sum> {
    let mut sum = Sum::default();
    let mut q = c.prepare_cached("SELECT data FROM quality_parts WHERE run_id = ?1 ORDER BY step")?;
    for r in runs {
        let rows = q.query_map([r.id.to_bytes()], |x| x.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for d in rows {
            if let Ok(s) = serde_json::from_str::<Stored>(&d) {
                sum.add_part(&s.part, &Counts { lint_errors: s.lint_errors, lint_warnings: s.lint_warnings, sev: s.sev });
            }
        }
    }
    Ok(sum)
}

fn settings_of(c: &rusqlite::Connection, repo: &str) -> rusqlite::Result<Settings> {
    Ok(c.query_row("SELECT fail_severity, min_coverage FROM quality_settings WHERE repo = ?1", [repo], |r| {
        Ok(Settings { fail_severity: r.get(0)?, min_coverage: r.get(1)? })
    })
    .optional()?
    .unwrap_or_default())
}

fn pb_settings(repo: &str, s: &Settings) -> pb::QualitySettings {
    pb::QualitySettings { full_name: repo.into(), fail_severity: s.fail_severity.clone(), min_coverage: s.min_coverage }
}

fn marks(n: usize) -> String {
    vec!["?"; n].join(",")
}

/// The newest default-branch run of each pipeline of a repo.
fn latest_default(c: &rusqlite::Connection, repo: &str) -> rusqlite::Result<Vec<RunRow>> {
    let mut s = c.prepare(&format!(
        "SELECT {RUN_COLS} FROM quality_runs q WHERE repo = ?1 AND is_default = 1
           AND at = (SELECT MAX(at) FROM quality_runs x WHERE x.repo = q.repo AND x.pipeline = q.pipeline AND x.is_default = 1)
         GROUP BY pipeline ORDER BY pipeline"
    ))?;
    s.query_map([repo], run_row)?.collect()
}

/// For each of `latest`, the run before it on another commit.
fn previous_of(c: &rusqlite::Connection, repo: &str, latest: &[RunRow]) -> rusqlite::Result<Vec<RunRow>> {
    let mut out = Vec::new();
    for l in latest {
        let r = c
            .query_row(
                &format!("SELECT {RUN_COLS} FROM quality_runs WHERE repo = ?1 AND pipeline = ?2 AND is_default = 1 AND at < ?3 AND sha != ?4 ORDER BY at DESC LIMIT 1"),
                params![repo, l.r.pipeline, l.r.at, l.r.sha],
                run_row,
            )
            .optional()?;
        out.extend(r);
    }
    Ok(out)
}

fn merge_ref(runs: &[RunRow]) -> RunRef {
    let newest = runs.iter().max_by_key(|r| r.r.at);
    let mut m = newest.map(|r| r.r.clone()).unwrap_or_default();
    m.pipeline = runs.iter().map(|r| r.r.pipeline.as_str()).collect::<Vec<_>>().join(", ");
    m.run_id = newest.map(|r| r.r.run_id.clone()).unwrap_or_default();
    m
}

fn blobs(runs: &[RunRow]) -> Vec<Vec<u8>> {
    runs.iter().map(|r| r.id.to_bytes().to_vec()).collect()
}

fn finding_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<pb::QualityFinding> {
    Ok(pb::QualityFinding {
        kind: r.get(0)?,
        tool: r.get(1)?,
        rule: r.get(2)?,
        severity: r.get(3)?,
        path: r.get(4)?,
        line: r.get(5)?,
        message: r.get(6)?,
        fingerprint: r.get(7)?,
    })
}

const FINDING_COLS: &str = "kind, tool, rule, severity, path, line, message, fingerprint";

fn file_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<pb::FileCoverage> {
    Ok(pb::FileCoverage { path: r.get(0)?, lines_total: r.get(1)?, lines_hit: r.get(2)?, branches_total: r.get(3)?, branches_hit: r.get(4)? })
}

/// The pull-request panel's run set: the runs of the newest commit of that PR, the newest per pipeline.
fn pr_runs(c: &rusqlite::Connection, repo: &str, number: i64) -> rusqlite::Result<Vec<RunRow>> {
    let sha: Option<String> = c.query_row("SELECT sha FROM quality_runs WHERE repo = ?1 AND pr = ?2 ORDER BY at DESC LIMIT 1", params![repo, number], |r| r.get(0)).optional()?;
    let Some(sha) = sha else { return Ok(Vec::new()) };
    let mut s = c.prepare(&format!(
        "SELECT {RUN_COLS} FROM quality_runs q WHERE repo = ?1 AND pr = ?2 AND sha = ?3
           AND at = (SELECT MAX(at) FROM quality_runs x WHERE x.repo = q.repo AND x.pr = q.pr AND x.sha = q.sha AND x.pipeline = q.pipeline)
         GROUP BY pipeline ORDER BY pipeline"
    ))?;
    s.query_map(params![repo, number, sha], run_row)?.collect()
}

/// What the check run of a pipeline run shows and decides.
#[derive(Debug, Clone)]
pub struct RunQuality {
    pub summary: pb::QualitySummary,
    pub failed: bool,
    pub reason: String,
    /// Markdown for the check run's summary: the table of numbers.
    pub markdown: String,
    /// Findings with a file and line, worst first, at most [`MAX_ANNOTATIONS`].
    pub annotations: Vec<CheckAnnotation>,
    pub omitted: i64,
}

fn level_of(kind: &str, severity: &str) -> &'static str {
    match (kind, severity) {
        (_, "critical" | "high") | ("lint", "error") | ("test", _) => "failure",
        (_, "medium") | ("lint", "warning") => "warning",
        _ => "notice",
    }
}

fn md(s: &str) -> String {
    s.replace(['|', '`', '\n', '\r'], " ").replace('<', "&lt;").replace('>', "&gt;")
}

fn fmt_pct(v: f64) -> String {
    if v < 0.0 { "-".into() } else { format!("{v:.1}%") }
}

/// The summary table of a check run (plain markdown built from numbers; no text of a report is put in it).
fn check_markdown(s: &pb::QualitySummary, g: &Settings, reason: &str) -> String {
    let mut t = String::from("### Code quality\n\n| | Result |\n| --- | --- |\n");
    if s.has_tests {
        t.push_str(&format!("| Tests | {} passed, {} failed, {} skipped |\n", s.tests_passed, s.tests_failed, s.tests_skipped));
    }
    if s.has_coverage {
        t.push_str(&format!("| Coverage | lines {}, branches {} |\n", fmt_pct(s.lines_pct), fmt_pct(s.branches_pct)));
        if s.diff_pct >= 0.0 {
            t.push_str(&format!("| Diff coverage | {} of the changed lines |\n", fmt_pct(s.diff_pct)));
        }
    }
    if s.has_lint {
        t.push_str(&format!("| Lint and types | {} errors, {} warnings |\n", s.lint_errors, s.lint_warnings));
    }
    if s.has_security {
        t.push_str(&format!(
            "| Security findings | {} critical, {} high, {} medium, {} low, {} info |\n",
            s.critical, s.high, s.medium, s.low, s.info
        ));
    }
    if s.dropped > 0 {
        t.push_str(&format!("| Not shown | {} more findings did not fit in the report |\n", s.dropped));
    }
    t.push_str(&format!(
        "\nGate: security findings at or above **{}**{}.\n",
        g.fail_severity,
        if g.min_coverage >= 0.0 { format!(", line coverage below **{:.1}%**", g.min_coverage) } else { String::new() }
    ));
    if !reason.is_empty() {
        t.push_str(&format!("\n**Failed:** {}.\n", md(reason)));
    }
    t
}

impl Engine {
    /// Stores one step's report for a run (replacing that step's earlier one), recomputes nothing else: the sums are
    /// read when asked. A bad report is refused with a plain sentence and nothing is stored.
    pub async fn quality_ingest(self: &Arc<Self>, meta: RunMeta, step: &str, encoded: &str) -> std::result::Result<(), String> {
        let part = quality_wire::decode(encoded)?;
        let masker = Masker::new(self.run_secret_values(meta.run).await.values());
        let part = sanitize(part, &masker)?;
        self.quality_store(meta, step, part).await.map_err(|e| e.to_string())
    }

    /// Stores an already clean report (tests call this one).
    pub async fn quality_store(self: &Arc<Self>, meta: RunMeta, step: &str, part: pb::QualityPart) -> Result<()> {
        let default = self.gh_get_repo(&meta.repo).await?.map(|r| r.default_branch).unwrap_or_default();
        let is_default = if default.is_empty() { matches!(meta.git_ref.as_str(), "refs/heads/main" | "refs/heads/master") } else { meta.git_ref == format!("refs/heads/{default}") };
        let pr = pr_of(&meta.git_ref);
        let step = clean(step, 200);
        let counts = counts_of(&part);
        let mut slim = part.clone();
        slim.findings.clear();
        slim.files.clear();
        let stored = serde_json::to_string(&Stored { part: slim, lint_errors: counts.lint_errors, lint_warnings: counts.lint_warnings, sev: counts.sev }).map_err(|e| Error::Internal(e.to_string()))?;
        let now = self.now();
        let cutoff = now - KEEP_MS;
        self.store
            .write(move |c| {
                let run = meta.run.to_bytes();
                c.execute(
                    "INSERT INTO quality_runs(run_id, repo, pipeline, sha, ref, pr, is_default, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(run_id) DO UPDATE SET at = excluded.at",
                    params![run, meta.repo, meta.pipeline, meta.sha, meta.git_ref, pr, is_default, meta.at],
                )?;
                c.execute("DELETE FROM quality_findings WHERE run_id = ?1 AND step = ?2", params![run, step])?;
                c.execute("DELETE FROM quality_files WHERE run_id = ?1 AND step = ?2", params![run, step])?;
                c.execute(
                    "INSERT INTO quality_parts(run_id, step, kind, tool, data) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(run_id, step) DO UPDATE SET kind = excluded.kind, tool = excluded.tool, data = excluded.data",
                    params![run, step, part.kind, part.tool, stored],
                )?;
                {
                    let mut ins = c.prepare_cached(
                        "INSERT INTO quality_findings(run_id, step, kind, tool, rule, severity, rank, path, line, message, fingerprint)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    )?;
                    for f in &part.findings {
                        ins.execute(params![run, step, f.kind, f.tool, f.rule, f.severity, rank(&f.kind, &f.severity), f.path, f.line, f.message, f.fingerprint])?;
                    }
                    let mut insf = c.prepare_cached(
                        "INSERT OR REPLACE INTO quality_files(run_id, step, path, lines_total, lines_hit, branches_total, branches_hit) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    )?;
                    for f in &part.files {
                        insf.execute(params![run, step, f.path, f.lines_total, f.lines_hit, f.branches_total, f.branches_hit])?;
                    }
                }
                prune(c, cutoff)
            })
            .await
    }

    pub async fn quality_settings(&self, repo: &str) -> Result<Settings> {
        let r = repo.to_owned();
        self.store.read(move |c| settings_of(c, &r)).await
    }

    pub async fn quality_put_settings(&self, s: pb::QualitySettings, who: &str) -> Result<pb::QualitySettings> {
        if !valid_repo_name(&s.full_name) {
            return Err(Error::Invalid("repository must be owner/name".into()));
        }
        if !(s.fail_severity == "none" || SEVERITIES[..4].contains(&s.fail_severity.as_str())) {
            return Err(Error::Invalid("fail_severity must be critical, high, medium, low or none".into()));
        }
        let min = if s.min_coverage.is_nan() || s.min_coverage < 0.0 { -1.0 } else { s.min_coverage };
        if min > 100.0 {
            return Err(Error::Invalid("min_coverage must be -1 (off) or 0 to 100".into()));
        }
        let (repo, sev, now) = (s.full_name.clone(), s.fail_severity.clone(), self.now());
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO quality_settings(repo, fail_severity, min_coverage, updated_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(repo) DO UPDATE SET fail_severity = excluded.fail_severity, min_coverage = excluded.min_coverage, updated_at = excluded.updated_at",
                    params![repo, sev, min, now],
                )
                .map(|_| ())
            })
            .await?;
        self.audit(who, "", "quality.settings", &s.full_name, &format!("fail_severity={} min_coverage={min}", s.fail_severity));
        Ok(pb::QualitySettings { full_name: s.full_name, fail_severity: s.fail_severity, min_coverage: min })
    }

    /// The default branch's status, the trend and the repo's gate.
    pub async fn quality_repo(&self, repo: &str) -> Result<pb::QualityRepo> {
        let r = repo.to_owned();
        let default = self.gh_get_repo(repo).await?.map(|x| x.default_branch).unwrap_or_default();
        let mut out = self
            .store
            .read(move |c| {
                let g = settings_of(c, &r)?;
                let latest = latest_default(c, &r)?;
                let latest = if latest.is_empty() { None } else { Some(to_summary(&merge_ref(&latest), &sum_runs(c, &latest)?, &g)) };
                // the trend: default-branch commits, runs of one commit added up, oldest first
                let mut s = c.prepare(&format!("SELECT {RUN_COLS} FROM quality_runs WHERE repo = ?1 AND is_default = 1 ORDER BY at DESC LIMIT 400"))?;
                let rows = s.query_map([&r], run_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
                let mut by_sha: Vec<(String, Vec<RunRow>)> = Vec::new();
                for row in rows {
                    match by_sha.iter_mut().find(|(sha, _)| *sha == row.r.sha) {
                        Some((_, v)) => v.push(row),
                        None => by_sha.push((row.r.sha.clone(), vec![row])),
                    }
                }
                by_sha.truncate(TREND_POINTS);
                let mut trend = Vec::new();
                for (_, runs) in by_sha.iter().rev() {
                    trend.push(to_summary(&merge_ref(runs), &sum_runs(c, runs)?, &g));
                }
                Ok(pb::QualityRepo { settings: Some(pb_settings(&r, &g)), latest, trend, default_branch: String::new() })
            })
            .await?;
        out.default_branch = default;
        Ok(out)
    }

    pub async fn quality_findings(&self, q: pb::ListFindingsRequest) -> Result<pb::ListFindingsResponse> {
        let size = page_size(q.page.as_ref());
        let offset: usize = q.page.as_ref().and_then(|p| p.after.parse().ok()).unwrap_or(0);
        self.store
            .read(move |c| {
                let latest = latest_default(c, &q.full_name)?;
                let previous = previous_of(c, &q.full_name, &latest)?;
                let mut tools = Vec::new();
                let all: Vec<Vec<u8>> = blobs(&latest).into_iter().chain(blobs(&previous)).collect();
                if !all.is_empty() {
                    let mut s = c.prepare(&format!("SELECT DISTINCT tool FROM quality_findings WHERE run_id IN ({}) ORDER BY tool", marks(all.len())))?;
                    tools = s.query_map(params_from_iter(all.iter()), |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
                }
                let want = match q.state.as_str() {
                    "fixed" => "fixed",
                    "all" => "all",
                    _ => "open",
                };
                // (sql source, params) for the open and the fixed sets
                let mut rows: Vec<pb::FindingRow> = Vec::new();
                let mut total: i64 = 0;
                let mut filters = String::new();
                let mut fparams: Vec<rusqlite::types::Value> = Vec::new();
                for (col, v) in [("tool", &q.tool), ("severity", &q.severity), ("kind", &q.kind)] {
                    if !v.is_empty() {
                        filters.push_str(&format!(" AND f.{col} = ?"));
                        fparams.push(v.clone().into());
                    }
                }
                let latest_in = marks(latest.len().max(1));
                let prev_in = marks(previous.len().max(1));
                let mut sets: Vec<(&str, String, Vec<rusqlite::types::Value>)> = Vec::new();
                if want != "fixed" && !latest.is_empty() {
                    let mut p: Vec<rusqlite::types::Value> = blobs(&latest).into_iter().map(Into::into).collect();
                    p.extend(fparams.iter().cloned());
                    sets.push(("open", format!("FROM quality_findings f WHERE f.run_id IN ({latest_in}){filters}"), p));
                }
                if want != "open" && !previous.is_empty() {
                    let mut p: Vec<rusqlite::types::Value> = blobs(&previous).into_iter().map(Into::into).collect();
                    p.extend(blobs(&latest).into_iter().map(Into::into));
                    p.extend(fparams.iter().cloned());
                    sets.push((
                        "fixed",
                        format!("FROM quality_findings f WHERE f.run_id IN ({prev_in}) AND f.fingerprint NOT IN (SELECT fingerprint FROM quality_findings WHERE run_id IN ({latest_in})){filters}"),
                        p,
                    ));
                }
                // open first, then fixed, as one list
                let mut skip = offset as i64;
                let mut take = size as i64;
                for (state, from, p) in &sets {
                    let n: i64 = c.query_row(&format!("SELECT COUNT(*) {from}"), params_from_iter(p.iter()), |r| r.get(0))?;
                    total += n;
                    if take > 0 && skip < n {
                        let mut s = c.prepare(&format!("SELECT f.kind, f.tool, f.rule, f.severity, f.path, f.line, f.message, f.fingerprint, f.run_id {from} ORDER BY f.rank DESC, f.path, f.line, f.id LIMIT {take} OFFSET {skip}"))?;
                        let got = s
                            .query_map(params_from_iter(p.iter()), |r| Ok((finding_row(r)?, r.get::<_, Vec<u8>>(8)?)))?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        take -= got.len() as i64;
                        skip = 0;
                        for (f, run) in got {
                            let sha = Id::from_bytes(&run).and_then(|i| latest.iter().chain(previous.iter()).find(|x| x.id == i)).map(|x| x.r.sha.clone()).unwrap_or_default();
                            rows.push(pb::FindingRow { finding: Some(f), state: (*state).into(), sha });
                        }
                    } else {
                        skip = (skip - n).max(0);
                    }
                }
                let end = offset + rows.len();
                let next = if (end as i64) < total { end.to_string() } else { String::new() };
                Ok(pb::ListFindingsResponse { findings: rows, page: Some(pb::PageInfo { next, total }), tools })
            })
            .await
    }

    pub async fn quality_coverage(&self, q: pb::ListCoverageRequest) -> Result<pb::ListCoverageResponse> {
        let size = page_size(q.page.as_ref());
        let offset: usize = q.page.as_ref().and_then(|p| p.after.parse().ok()).unwrap_or(0);
        self.store
            .read(move |c| {
                let latest = latest_default(c, &q.full_name)?;
                if latest.is_empty() {
                    return Ok(pb::ListCoverageResponse::default());
                }
                let pct = "CASE WHEN lines_total = 0 THEN 100.0 ELSE lines_hit * 100.0 / lines_total END";
                let bpct = "CASE WHEN branches_total = 0 THEN 101.0 ELSE branches_hit * 100.0 / branches_total END";
                let dir = if q.desc { "DESC" } else { "ASC" };
                let order = match q.sort.as_str() {
                    "path" => format!("path {dir}"),
                    "branches" => format!("{bpct} {dir}, path"),
                    _ => format!("{pct} {dir}, lines_total DESC, path"),
                };
                let ids = blobs(&latest);
                let inn = marks(ids.len());
                let total: i64 = c.query_row(&format!("SELECT COUNT(*) FROM quality_files WHERE run_id IN ({inn})"), params_from_iter(ids.iter()), |r| r.get(0))?;
                let mut s = c.prepare(&format!(
                    "SELECT path, lines_total, lines_hit, branches_total, branches_hit FROM quality_files WHERE run_id IN ({inn}) ORDER BY {order} LIMIT {size} OFFSET {offset}"
                ))?;
                let files = s.query_map(params_from_iter(ids.iter()), file_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
                let end = offset + files.len();
                let next = if (end as i64) < total { end.to_string() } else { String::new() };
                Ok(pb::ListCoverageResponse { files, page: Some(pb::PageInfo { next, total }), sha: merge_ref(&latest).sha })
            })
            .await
    }

    /// The pull request panel: the newest commit's numbers, the findings that are new against the default branch.
    pub async fn quality_pull(&self, q: pb::QualityPullRequest) -> Result<pb::QualityPull> {
        self.store
            .read(move |c| {
                let g = settings_of(c, &q.full_name)?;
                let runs = pr_runs(c, &q.full_name, q.number)?;
                if runs.is_empty() {
                    return Ok(pb::QualityPull { settings: Some(pb_settings(&q.full_name, &g)), ..Default::default() });
                }
                let base = latest_default(c, &q.full_name)?;
                let mut out = pb::QualityPull { settings: Some(pb_settings(&q.full_name, &g)), ..Default::default() };
                out.latest = Some(to_summary(&merge_ref(&runs), &sum_runs(c, &runs)?, &g));
                let mine = blobs(&runs);
                let mut p: Vec<rusqlite::types::Value> = mine.into_iter().map(Into::into).collect();
                let mut cond = String::new();
                if !base.is_empty() {
                    cond = format!(" AND f.fingerprint NOT IN (SELECT fingerprint FROM quality_findings WHERE run_id IN ({}))", marks(base.len()));
                    p.extend(blobs(&base).into_iter().map(Into::into));
                }
                let from = format!("FROM quality_findings f WHERE f.run_id IN ({}){cond}", marks(runs.len()));
                out.new_total = c.query_row(&format!("SELECT COUNT(*) {from}"), params_from_iter(p.iter()), |r| r.get(0))?;
                let mut s = c.prepare(&format!("SELECT {FINDING_COLS} {from} ORDER BY f.rank DESC, f.path, f.line, f.id LIMIT 100"))?;
                out.new_findings = s.query_map(params_from_iter(p.iter()), finding_row)?.collect::<rusqlite::Result<_>>()?;
                let ids = blobs(&runs);
                let mut s = c.prepare(&format!(
                    "SELECT path, lines_total, lines_hit, branches_total, branches_hit FROM quality_files WHERE run_id IN ({}) AND lines_total > 0
                     ORDER BY lines_hit * 1.0 / lines_total, lines_total DESC, path LIMIT 10",
                    marks(ids.len())
                ))?;
                out.worst_files = s.query_map(params_from_iter(ids.iter()), file_row)?.collect::<rusqlite::Result<_>>()?;
                Ok(out)
            })
            .await
    }

    /// What a run's check shows: the numbers of this run only, the gate's answer, the annotations. `None` when the
    /// run reported nothing.
    pub async fn quality_of_run(&self, run: Id, repo: &str) -> Result<Option<RunQuality>> {
        let repo = repo.to_owned();
        self.store
            .read(move |c| {
                let row = c.query_row(&format!("SELECT {RUN_COLS} FROM quality_runs WHERE run_id = ?1"), [run.to_bytes()], run_row).optional()?;
                let Some(row) = row else { return Ok(None) };
                let g = settings_of(c, &repo)?;
                let runs = [row];
                let sum = sum_runs(c, &runs)?;
                let summary = to_summary(&merge_ref(&runs), &sum, &g);
                if summary.verdict == "none" {
                    return Ok(None);
                }
                let failed = summary.verdict == "failed";
                let markdown = check_markdown(&summary, &g, &summary.verdict_reason);
                let mut s = c.prepare(&format!(
                    "SELECT {FINDING_COLS} FROM quality_findings WHERE run_id = ?1 AND path != '' AND line > 0 ORDER BY rank DESC, path, line, id LIMIT {}",
                    MAX_ANNOTATIONS + 1
                ))?;
                let mut found = s.query_map([run.to_bytes()], finding_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
                let withpos: i64 = c.query_row("SELECT COUNT(*) FROM quality_findings WHERE run_id = ?1 AND path != '' AND line > 0", [run.to_bytes()], |r| r.get(0))?;
                found.truncate(MAX_ANNOTATIONS);
                let omitted = (withpos - found.len() as i64).max(0);
                let annotations = found
                    .into_iter()
                    .map(|f| CheckAnnotation {
                        path: f.path.clone(),
                        line: f.line,
                        level: level_of(&f.kind, &f.severity),
                        title: format!("{} {}", f.tool, f.rule).trim().chars().take(255).collect(),
                        message: if f.message.is_empty() { format!("{} ({})", f.rule, f.severity) } else { format!("{} ({})", f.message, f.severity) },
                    })
                    .collect();
                Ok(Some(RunQuality { reason: summary.verdict_reason.clone(), summary, failed, markdown, annotations, omitted }))
            })
            .await
    }

    /// How many annotations of a run's check are already on GitHub.
    pub(crate) async fn quality_annotated(&self, run: Id) -> Result<usize> {
        self.store.read(move |c| Ok(c.query_row("SELECT sent FROM quality_annotated WHERE run_id = ?1", [run.to_bytes()], |r| r.get::<_, i64>(0)).optional()?.unwrap_or(0) as usize)).await
    }

    pub(crate) async fn quality_set_annotated(&self, run: Id, sent: usize) -> Result<()> {
        self.store
            .write(move |c| c.execute("INSERT OR REPLACE INTO quality_annotated(run_id, sent) VALUES (?1, ?2)", params![run.to_bytes(), sent as i64]).map(|_| ()))
            .await
    }

    /// Per-kind totals for tests: every record of a repo, newest first (used by tests only).
    pub async fn quality_record_count(&self) -> Result<i64> {
        self.store.read(|c| c.query_row("SELECT COUNT(*) FROM quality_runs", [], |r| r.get(0))).await
    }
}

/// Retention: records older than `cutoff` go, except the newest default-branch record of each repo and branch; then
/// the rows of records that are gone.
fn prune(c: &rusqlite::Connection, cutoff: i64) -> rusqlite::Result<()> {
    let old = c
        .prepare(
            "SELECT run_id FROM quality_runs q WHERE at < ?1 AND NOT (is_default = 1
               AND at = (SELECT MAX(at) FROM quality_runs x WHERE x.repo = q.repo AND x.ref = q.ref AND x.pipeline = q.pipeline AND x.is_default = 1))",
        )?
        .query_map([cutoff], |r| r.get::<_, Vec<u8>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in old {
        for t in ["quality_findings", "quality_files", "quality_parts", "quality_annotated", "quality_runs"] {
            c.execute(&format!("DELETE FROM {t} WHERE run_id = ?1"), [&id])?;
        }
    }
    Ok(())
}

/// Splits `flow.quality` out of a step's outputs. The rest of the outputs stay as they were.
pub(crate) fn take_report(outputs: &mut BTreeMap<String, String>) -> Option<String> {
    outputs.remove(quality_wire::OUTPUT_KEY)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn pull_numbers() {
        assert_eq!(pr_of("refs/pull/42/head"), 42);
        assert_eq!(pr_of("refs/heads/main"), 0);
        assert_eq!(pr_of("refs/pull/x/head"), 0);
    }

    #[test]
    fn gate() {
        let mut s = Sum { has_sec: true, ..Default::default() };
        s.sev[2] = 3;
        assert_eq!(verdict(&s, &Settings::default()).0, "passed");
        assert_eq!(verdict(&s, &Settings { fail_severity: "medium".into(), min_coverage: -1.0 }).0, "failed");
        s.sev[1] = 1;
        let (v, why) = verdict(&s, &Settings::default());
        assert_eq!((v, why.as_str()), ("failed", "1 finding at high or above"));
        assert_eq!(verdict(&s, &Settings { fail_severity: "none".into(), min_coverage: -1.0 }).0, "passed");
        let cov = Sum { has_cov: true, lines_total: 100, lines_hit: 70, ..Default::default() };
        assert_eq!(verdict(&cov, &Settings { fail_severity: "high".into(), min_coverage: 80.0 }).0, "failed");
        assert_eq!(verdict(&cov, &Settings { fail_severity: "high".into(), min_coverage: 70.0 }).0, "passed");
        assert_eq!(verdict(&Sum::default(), &Settings::default()).0, "none");
    }

    #[test]
    fn sanitizing_bounds_everything() {
        let m = Masker::new(["s3cr3t-value"]);
        let p = pb::QualityPart {
            kind: "security".into(),
            tool: "gitleaks".into(),
            findings: vec![pb::QualityFinding {
                kind: "weird".into(),
                tool: "t".into(),
                rule: "r".into(),
                severity: "SEVERE".into(),
                path: "/../etc/x\u{0}.rs".into(),
                line: -5,
                message: "has s3cr3t-value inside".into(),
                fingerprint: String::new(),
            }],
            coverage: Some(pb::CoverageTotals { lines_total: 10, lines_hit: 50, ..Default::default() }),
            ..Default::default()
        };
        let c = sanitize(p, &m).unwrap();
        let f = &c.findings[0];
        assert_eq!((f.kind.as_str(), f.severity.as_str(), f.line), ("security", "info", 0));
        assert!(!f.message.contains("s3cr3t-value"));
        assert!(!f.path.contains('\0') && !f.path.starts_with('/'));
        assert_eq!(f.fingerprint.len(), 24);
        assert_eq!(c.coverage.unwrap().lines_hit, 10);
        assert!(sanitize(pb::QualityPart { kind: "nope".into(), ..Default::default() }, &m).is_err());
    }
}
