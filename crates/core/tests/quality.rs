//! Code quality (#23) in the engine: reports stored per run, the repo's gate, the default-branch views, retention, and
//! the check run (summary, gate, annotations in batches of 50).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use parking_lot::Mutex;
use radiance_flow_core::pb;
use radiance_flow_core::quality::RunMeta;
use radiance_flow_core::{CheckFuture, CheckPoster, CheckRun, Engine, Id, ManualClock, PullRequest, SyncOutcome};
use radiance_flow_proto::quality_wire;

const REPO: &str = "Acme/app";

fn sha(n: u64) -> String {
    format!("{n:040x}")
}

fn finding(kind: &str, sev: &str, path: &str, line: i64, fp: &str) -> pb::QualityFinding {
    pb::QualityFinding { kind: kind.into(), tool: if kind == "lint" { "clippy" } else { "gitleaks" }.into(), rule: "r1".into(), severity: sev.into(), path: path.into(), line, message: format!("m {fp}"), fingerprint: fp.into() }
}

fn meta(n: u8, pipeline: &str, sha: &str, git_ref: &str, at: i64) -> RunMeta {
    RunMeta { run: Id::from_bytes(&[n; 16]).unwrap(), repo: REPO.into(), pipeline: pipeline.into(), sha: sha.into(), git_ref: git_ref.into(), at }
}

fn security(findings: Vec<pb::QualityFinding>) -> pb::QualityPart {
    pb::QualityPart { kind: "security".into(), tool: "gitleaks".into(), findings, ..Default::default() }
}

fn coverage(total: i64, hit: i64, files: Vec<(&str, i64, i64)>) -> pb::QualityPart {
    pb::QualityPart {
        kind: "coverage".into(),
        tool: "lcov".into(),
        coverage: Some(pb::CoverageTotals { format: "lcov".into(), lines_total: total, lines_hit: hit, ..Default::default() }),
        files: files.into_iter().map(|(p, t, h)| pb::FileCoverage { path: p.into(), lines_total: t, lines_hit: h, ..Default::default() }).collect(),
        ..Default::default()
    }
}

fn engine() -> (tempfile::TempDir, Arc<Engine>, Arc<ManualClock>) {
    let dir = tempfile::tempdir().unwrap();
    let c = Arc::new(ManualClock::new(T0));
    let e = open(dir.path(), &c);
    (dir, e, c)
}

#[tokio::test]
async fn reports_are_stored_per_run_and_the_default_branch_views_work() {
    let (_d, e, _c) = engine();
    e.gh_add_repos(1, vec![radiance_flow_core::RepoIn { full_name: REPO.into(), default_branch: "main".into() }]).await.unwrap();
    // two commits on main: the first had two findings and a test failure, the second fixed one and added another
    let (a, b) = (sha(1), sha(2));
    e.quality_store(meta(1, "ci", &a, "refs/heads/main", T0), "scan", security(vec![finding("security", "high", "a.rs", 3, "fp1"), finding("security", "low", "b.rs", 4, "fp2")])).await.unwrap();
    e.quality_store(meta(1, "ci", &a, "refs/heads/main", T0), "cov", coverage(100, 50, vec![("a.rs", 50, 25), ("b.rs", 50, 25)])).await.unwrap();
    e.quality_store(meta(2, "ci", &b, "refs/heads/main", T0 + 1000), "scan", security(vec![finding("security", "low", "b.rs", 4, "fp2"), finding("security", "critical", "c.rs", 9, "fp3")])).await.unwrap();
    e.quality_store(meta(2, "ci", &b, "refs/heads/main", T0 + 1000), "cov", coverage(100, 80, vec![("a.rs", 50, 50), ("b.rs", 50, 30)])).await.unwrap();
    // a feature branch run never counts as the default branch
    e.quality_store(meta(3, "ci", &sha(3), "refs/heads/feature", T0 + 2000), "scan", security(vec![finding("security", "critical", "z.rs", 1, "fpz")])).await.unwrap();

    let repo = e.quality_repo("acme/APP").await.unwrap();
    assert_eq!(repo.default_branch, "main");
    let latest = repo.latest.unwrap();
    assert_eq!((latest.sha.as_str(), latest.critical, latest.low, latest.high), (b.as_str(), 1, 1, 0));
    assert!((latest.lines_pct - 80.0).abs() < 1e-9);
    assert_eq!(latest.verdict, "failed", "a critical finding is above the default gate (high)");
    assert_eq!(repo.trend.len(), 2);
    assert!((repo.trend[0].lines_pct - 50.0).abs() < 1e-9 && (repo.trend[1].lines_pct - 80.0).abs() < 1e-9);
    assert_eq!(repo.settings.unwrap().fail_severity, "high");

    // findings: open = the latest commit's, fixed = in the commit before but gone now
    let list = |state: &str, tool: &str| {
        let e = Arc::clone(&e);
        let (state, tool) = (state.to_owned(), tool.to_owned());
        async move { e.quality_findings(pb::ListFindingsRequest { full_name: REPO.into(), state, tool, ..Default::default() }).await.unwrap() }
    };
    let open = list("", "").await;
    assert_eq!(open.findings.len(), 2);
    assert_eq!(open.findings[0].finding.as_ref().unwrap().severity, "critical", "worst first");
    assert!(open.findings.iter().all(|f| f.state == "open"));
    assert_eq!(open.tools, vec!["gitleaks"]);
    let fixed = list("fixed", "").await;
    assert_eq!(fixed.findings.len(), 1);
    assert_eq!(fixed.findings[0].finding.as_ref().unwrap().fingerprint, "fp1");
    assert_eq!(list("all", "").await.findings.len(), 3);
    assert_eq!(list("all", "nothing").await.findings.len(), 0);
    // paged: open first, then fixed
    let p1 = e.quality_findings(pb::ListFindingsRequest { full_name: REPO.into(), state: "all".into(), page: Some(pb::Page { size: 2, after: String::new() }), ..Default::default() }).await.unwrap();
    assert_eq!((p1.findings.len(), p1.page.as_ref().unwrap().next.as_str(), p1.page.as_ref().unwrap().total), (2, "2", 3));
    let p2 = e.quality_findings(pb::ListFindingsRequest { full_name: REPO.into(), state: "all".into(), page: Some(pb::Page { size: 2, after: "2".into() }), ..Default::default() }).await.unwrap();
    assert_eq!((p2.findings.len(), p2.findings[0].state.as_str(), p2.page.unwrap().next.as_str()), (1, "fixed", ""));

    // coverage per file, least covered first, then sorted by path descending
    let cov = e.quality_coverage(pb::ListCoverageRequest { full_name: REPO.into(), ..Default::default() }).await.unwrap();
    assert_eq!(cov.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["b.rs", "a.rs"]);
    let cov = e.quality_coverage(pb::ListCoverageRequest { full_name: REPO.into(), sort: "path".into(), desc: true, page: Some(pb::Page { size: 1, after: String::new() }) }).await.unwrap();
    assert_eq!((cov.files[0].path.as_str(), cov.page.unwrap().next.as_str()), ("b.rs", "1"));

    // a pull request panel: new findings are the ones the default branch does not have
    let pr = meta(4, "ci", &sha(4), "refs/pull/12/head", T0 + 3000);
    e.quality_store(pr.clone(), "scan", security(vec![finding("security", "low", "b.rs", 4, "fp2"), finding("security", "high", "new.rs", 2, "fpnew")])).await.unwrap();
    let panel = e.quality_pull(pb::QualityPullRequest { full_name: REPO.into(), number: 12 }).await.unwrap();
    assert_eq!((panel.new_total, panel.new_findings.len(), panel.new_findings[0].fingerprint.as_str()), (1, 1, "fpnew"));
    assert_eq!(panel.latest.unwrap().pr, 12);
    let none = e.quality_pull(pb::QualityPullRequest { full_name: REPO.into(), number: 99 }).await.unwrap();
    assert!(none.latest.is_none());

    // re-reporting a step replaces its rows
    e.quality_store(pr, "scan", security(vec![])).await.unwrap();
    assert_eq!(e.quality_pull(pb::QualityPullRequest { full_name: REPO.into(), number: 12 }).await.unwrap().new_total, 0);
}

#[tokio::test]
async fn settings_are_validated_and_change_the_verdict() {
    let (_d, e, _c) = engine();
    e.quality_store(meta(1, "ci", &sha(1), "refs/heads/main", T0), "scan", security(vec![finding("security", "medium", "a.rs", 1, "m1")])).await.unwrap();
    e.quality_store(meta(1, "ci", &sha(1), "refs/heads/main", T0), "cov", coverage(100, 60, vec![])).await.unwrap();
    assert_eq!(e.quality_repo(REPO).await.unwrap().latest.unwrap().verdict, "passed");
    let put = |sev: &str, min: f64| {
        let e = Arc::clone(&e);
        let sev = sev.to_owned();
        async move { e.quality_put_settings(pb::QualitySettings { full_name: REPO.into(), fail_severity: sev, min_coverage: min }, "owner").await }
    };
    assert_eq!(put("medium", -1.0).await.unwrap().fail_severity, "medium");
    assert_eq!(e.quality_repo(REPO).await.unwrap().latest.unwrap().verdict, "failed");
    put("none", 70.0).await.unwrap();
    let v = e.quality_repo(REPO).await.unwrap().latest.unwrap();
    assert_eq!(v.verdict, "failed");
    assert!(v.verdict_reason.contains("line coverage 60.0% is below 70.0%"), "{}", v.verdict_reason);
    put("none", 60.0).await.unwrap();
    assert_eq!(e.quality_repo(REPO).await.unwrap().latest.unwrap().verdict, "passed");
    assert!(put("severe", -1.0).await.is_err());
    assert!(put("high", 101.0).await.is_err());
    assert!(e.quality_put_settings(pb::QualitySettings { full_name: "nope".into(), fail_severity: "high".into(), min_coverage: -1.0 }, "o").await.is_err());
    assert!((put("high", f64::NAN).await.unwrap().min_coverage + 1.0).abs() < 1e-9);
}

#[tokio::test]
async fn retention_keeps_ninety_days_and_the_latest_default_branch_forever() {
    let (_d, e, c) = engine();
    let day = 86_400_000;
    // an old default-branch record, an old feature record, then (100 days later) a new feature record
    e.quality_store(meta(1, "ci", &sha(1), "refs/heads/main", T0), "s", security(vec![finding("security", "low", "a", 1, "x")])).await.unwrap();
    e.quality_store(meta(2, "ci", &sha(2), "refs/heads/dev", T0), "s", security(vec![])).await.unwrap();
    c.advance(100 * day);
    e.quality_store(meta(3, "ci", &sha(3), "refs/heads/dev", T0 + 100 * day), "s", security(vec![])).await.unwrap();
    // the old main record is the latest of its branch: kept; the old dev one is gone
    assert_eq!(e.quality_record_count().await.unwrap(), 2);
    assert_eq!(e.quality_repo(REPO).await.unwrap().latest.unwrap().sha, sha(1));
    // a newer main record replaces it as "latest"; the old one then goes at the next write
    e.quality_store(meta(4, "ci", &sha(4), "refs/heads/main", T0 + 100 * day), "s", security(vec![])).await.unwrap();
    assert_eq!(e.quality_record_count().await.unwrap(), 2);
    assert_eq!(e.quality_repo(REPO).await.unwrap().trend.len(), 1);
}

#[tokio::test]
async fn a_bad_or_hostile_report_is_refused_and_stores_nothing() {
    let (_d, e, _c) = engine();
    let m = meta(1, "ci", &sha(1), "refs/heads/main", T0);
    assert!(e.quality_ingest(m.clone(), "s", "garbage").await.is_err());
    assert!(e.quality_ingest(m.clone(), "s", "z1:AAAA").await.is_err());
    let bad_kind = quality_wire::encode(&pb::QualityPart { kind: "evil".into(), ..Default::default() }).unwrap();
    assert!(e.quality_ingest(m.clone(), "s", &bad_kind).await.unwrap_err().contains("unknown quality kind"));
    assert_eq!(e.quality_record_count().await.unwrap(), 0);
    // clean-up of strings: control characters and absolute paths
    let mut f = finding("security", "HIGH", "/../../etc/passwd\u{7}", 5, "");
    f.message = "line1\nline2 <script>alert(1)</script>".into();
    let ok = quality_wire::encode(&security(vec![f])).unwrap();
    e.quality_ingest(m, "s", &ok).await.unwrap();
    let row = &e.quality_findings(pb::ListFindingsRequest { full_name: REPO.into(), ..Default::default() }).await.unwrap().findings[0];
    let f = row.finding.as_ref().unwrap();
    assert_eq!((f.severity.as_str(), f.path.as_str()), ("high", ""));
    assert!(!f.message.contains('\n') && !f.fingerprint.is_empty());
}

#[derive(Default)]
struct Checks(Mutex<Vec<CheckRun>>);

impl CheckPoster for Checks {
    fn post<'a>(&'a self, c: &'a CheckRun) -> CheckFuture<'a> {
        Box::pin(async move {
            self.0.lock().push(c.clone());
            Ok(Some(77))
        })
    }
}

const PIPE: &str = "name: ci\non: { pull_request: { branches: [main] } }\nsteps:\n  scan:\n    run: echo hi\n    retries: 0\n";

#[tokio::test]
async fn the_check_run_shows_the_numbers_fails_on_the_gate_and_posts_annotations_in_batches_of_fifty() {
    let (_d, e, _c) = engine();
    let checks = Arc::new(Checks::default());
    e.set_check_poster(checks.clone());
    let mut line = runner(&e, "t", &["default"], 16).await;
    let pr = PullRequest { repo: REPO.into(), number: 5, base_branch: "main".into(), head_sha: sha(0xabc) };
    let mut out = e.sync_pull_request(&pr, vec![(".flow/ci.yml".into(), PIPE.into())], None, serde_json::json!({})).await.unwrap();
    let SyncOutcome::Started(run) = out.remove(0).1 else { panic!("not started") };
    e.pump_now().await;
    let a = line.assignments().remove(0);
    // the step reports 120 findings (one high) and test totals through its outputs
    let mut findings: Vec<_> = (0..119).map(|i| finding("security", "low", &format!("src/f{i}.rs"), i + 1, &format!("fp{i}"))).collect();
    findings.push(finding("security", "high", "src/secret.rs", 7, "fphigh"));
    let report = pb::QualityPart {
        kind: "security".into(),
        tool: "gitleaks".into(),
        findings,
        tests: None,
        ..Default::default()
    };
    let outputs = [(quality_wire::OUTPUT_KEY.to_string(), quality_wire::encode(&report).unwrap()), ("keep".to_string(), "me".to_string())].into_iter().collect();
    e.complete(&pb::CompleteRequest { job_id: a.job.as_ref().unwrap().id.clone(), lease: a.lease.clone(), ok: true, outputs, ..Default::default() }).await.unwrap();
    e.follow_ups_now().await;
    let id = Id::parse(&run).unwrap();
    for _ in 0..200 {
        // 1 queued + 1 in progress + 3 completing updates (50 + 50 + 20 annotations)
        if checks.0.lock().len() >= 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let posted = checks.0.lock().clone();
    let done: Vec<_> = posted.iter().filter(|c| c.status.as_str() == "completed").collect();
    assert_eq!(done.len(), 3, "{posted:#?}");
    assert_eq!(done.iter().map(|c| c.annotations.len()).collect::<Vec<_>>(), [50, 50, 20]);
    assert!(posted.iter().all(|c| c.annotations.len() <= 50));
    assert!(done.iter().all(|c| c.conclusion == Some("failure")), "the pipeline passed, the gate (high) did not");
    assert!(done[0].title.starts_with("Quality gate failed: 1 finding at high or above"), "{}", done[0].title);
    assert!(done[0].summary.contains("Security findings | 0 critical, 1 high, 0 medium, 119 low, 0 info"), "{}", done[0].summary);
    // the worst annotation comes first, as a failure
    assert_eq!((done[0].annotations[0].path.as_str(), done[0].annotations[0].level), ("src/secret.rs", "failure"));
    assert_eq!(done[2].check_id, Some(77));
    // the report is not left in the step's outputs
    let r = e.get_run(&run).await.unwrap();
    let step = &r.steps[0];
    assert_eq!(step.outputs.get("keep").map(String::as_str), Some("me"));
    assert!(!step.outputs.contains_key(quality_wire::OUTPUT_KEY));
    // a repeated report posts nothing more
    let n = checks.0.lock().len();
    assert!(e.report_status(id).await);
    assert_eq!(checks.0.lock().len(), n);

    // with the gate off, the same run passes
    e.quality_put_settings(pb::QualitySettings { full_name: REPO.into(), fail_severity: "none".into(), min_coverage: -1.0 }, "owner").await.unwrap();
    let q = e.quality_of_run(id, REPO).await.unwrap().unwrap();
    assert!(!q.failed);
    assert_eq!(q.annotations.len(), 120);
}
