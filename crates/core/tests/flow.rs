#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
mod common;

use std::sync::Arc;

use common::*;
use radiance_flow_core::pb::{self, JobState};
use radiance_flow_core::{Error, ManualClock, SyncOutcome};

fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(T0))
}

fn sched(name: &str, cron: &str) -> pb::Schedule {
    pb::Schedule {
        name: name.into(),
        cron: cron.into(),
        target: Some(pb::schedule::Target::Job(spec(&format!("demo.{name}")))),
        enabled: true,
        ..Default::default()
    }
}

/// 2026-11-17 02:00 in Manila = 2026-11-16 18:00 UTC.
const NEXT_2AM: i64 = 1_763_316_000_000;

#[tokio::test]
async fn a_schedule_fires_in_manila_time_and_skips_while_its_job_is_live() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let s = e.put_schedule(sched("backup", "0 2 * * *"), "owner").await.unwrap();
    assert_eq!(s.next_at, NEXT_2AM);
    assert!(!s.human.is_empty());
    c.set(NEXT_2AM - 1);
    e.tick().await;
    assert_eq!(e.get_schedule("backup").unwrap().last_status, "");
    c.set(NEXT_2AM);
    e.tick().await;
    let s = e.get_schedule("backup").unwrap();
    assert_eq!(s.last_status, "dispatched");
    assert_eq!(s.next_at, NEXT_2AM + 86_400_000);
    let job = s.last_ref.clone();
    assert_eq!(state(&e, &job).await, JobState::Pending);
    // the next day its job is still pending (no runner): skipped
    c.set(NEXT_2AM + 86_400_000);
    e.tick().await;
    assert_eq!(e.get_schedule("backup").unwrap().last_status, "skipped-overlap");
    let h = e.schedule_history(pb::HistoryRequest { name: "backup".into(), page: None }).await.unwrap();
    let outcomes: Vec<&str> = h.fires.iter().map(|f| f.outcome.as_str()).collect();
    assert_eq!(outcomes, ["skipped-overlap", "dispatched"]);
    assert_eq!(h.fires[1].state, "pending");
}

#[tokio::test]
async fn a_scheduler_that_falls_behind_shows_in_its_lateness() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    e.put_schedule(sched("backup", "0 2 * * *"), "owner").await.unwrap();
    assert_eq!(e.schedules_late_ms(NEXT_2AM - 1), 0);
    // no tick for 3 minutes past its time: the watchdog sees it late
    assert_eq!(e.schedules_late_ms(NEXT_2AM + 180_000), 180_000);
    c.set(NEXT_2AM + 180_000);
    e.tick().await;
    assert_eq!(e.schedules_late_ms(NEXT_2AM + 180_000), 0);
    // a disabled schedule never counts
    e.set_schedule_enabled("backup", false, "owner").await.unwrap();
    assert_eq!(e.schedules_late_ms(NEXT_2AM + 3 * 86_400_000), 0);
}

#[tokio::test]
async fn a_missed_run_catches_up_only_within_its_window() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    {
        let e = open(dir.path(), &c);
        let mut a = sched("within", "0 2 * * *");
        a.catch_up = pb::CatchUp::Once as i32;
        a.catch_up_window_s = 3600;
        e.put_schedule(a, "owner").await.unwrap();
        let mut b = sched("outside", "0 2 * * *");
        b.catch_up = pb::CatchUp::Once as i32;
        b.catch_up_window_s = 600;
        e.put_schedule(b, "owner").await.unwrap();
        e.put_schedule(sched("never", "0 2 * * *"), "owner").await.unwrap();
        e.shutdown().await;
    }
    // Flow was down over 02:00; it comes back at 02:30
    c.set(NEXT_2AM + 30 * 60_000);
    let e = open(dir.path(), &c);
    e.tick().await;
    assert_eq!(e.get_schedule("within").unwrap().last_status, "caught-up");
    assert_eq!(e.get_schedule("outside").unwrap().last_status, "missed");
    assert_eq!(e.get_schedule("never").unwrap().last_status, "missed");
    let alerts = e.alerts(pb::AlertsRequest { open_only: true, ..Default::default() }).await.unwrap();
    assert_eq!(alerts.alerts.iter().filter(|a| a.kind == "schedule.missed").count(), 2);
    // the next run is tomorrow, not now
    assert_eq!(e.get_schedule("outside").unwrap().next_at, NEXT_2AM + 86_400_000);
}

const PIPE: &str = r#"
name: ship
params:
  target: { type: choice, choices: [demo, shops], default: demo }
steps:
  build:
    job: ci.build
  deploy:
    needs: [build]
    job: ci.deploy
    with:
      sha: "${{ steps.build.outputs.sha }}"
      target: "${{ params.target }}"
    retries: 0
    approval: true
outputs:
  sha: "${{ steps.build.outputs.sha }}"
"#;

#[tokio::test]
async fn a_pipeline_passes_outputs_waits_for_approval_and_reruns_only_what_failed() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut watch = e.subscribe_watch();
    let mut line = runner(&e, "t", &["default"], 4).await;
    let v = e.validate_pipeline("name: x\nsteps:\n  a:\n    job: a\n    needs: [b]\n", true).await;
    assert!(!v.ok && !v.errors.is_empty());
    e.put_pipeline(pb::PutPipelineRequest { yaml: PIPE.into(), ..Default::default() }, "owner").await.unwrap();
    let run = e.run_pipeline(pb::RunPipelineRequest { pipeline: "ship".into(), ..Default::default() }, "owner", "manual").await.unwrap();
    assert_eq!(run.number, 1);
    assert_eq!(run.params.get("target").map(String::as_str), Some("demo"));
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a.len(), 1);
    let build = &a[0];
    assert_eq!(build.job.as_ref().unwrap().spec.as_ref().unwrap().name, "ci.build");
    e.complete(&pb::CompleteRequest {
        job_id: build.job.as_ref().unwrap().id.clone(),
        lease: build.lease.clone(),
        ok: true,
        outputs: [("sha".to_string(), "abc123".to_string())].into(),
        ..Default::default()
    })
    .await
    .unwrap();
    e.follow_ups_now().await;
    let r = e.get_run(&run.id).await.unwrap();
    assert_eq!(r.state, pb::RunState::WaitingApproval as i32);
    let built = r.steps.iter().find(|s| s.key == "build").unwrap();
    assert_eq!(built.runner, "t", "the step shows the runner of its job");
    let mut kinds = Vec::new();
    while let Ok(w) = watch.try_recv() {
        kinds.push((w.topic, w.kind));
    }
    assert!(kinds.iter().any(|(t, k)| t == "flow.runs" && k == "started"), "{kinds:?}");
    assert!(kinds.iter().any(|(t, k)| t == "flow.runs" && k == "changed"), "a step change reaches the run view: {kinds:?}");
    // an approval with another parameter hash does not apply
    let wrong = e.approve(pb::ApproveRequest { run_id: run.id.clone(), step: "deploy".into(), params_hash: "x".into(), reject: false }, "owner").await;
    assert!(matches!(wrong, Err(Error::Precondition(_))));
    e.approve(pb::ApproveRequest { run_id: run.id.clone(), step: "deploy".into(), params_hash: r.params_hash.clone(), reject: false }, "owner")
        .await
        .unwrap();
    e.pump_now().await;
    let d = line.assignments().remove(0);
    let ds = d.job.as_ref().unwrap().spec.clone().unwrap();
    assert_eq!(ds.name, "ci.deploy");
    assert_eq!(ds.params.get("sha").map(String::as_str), Some("abc123"));
    assert_eq!(ds.params.get("target").map(String::as_str), Some("demo"));
    complete(&e, &d, false).await;
    e.follow_ups_now().await;
    let r = e.get_run(&run.id).await.unwrap();
    assert_eq!(r.state, pb::RunState::Failed as i32);
    // re-run failed: build keeps its outputs, deploy runs again (and asks for approval again)
    e.rerun_failed(&run.id, "owner").await.unwrap();
    let r = e.get_run(&run.id).await.unwrap();
    assert_eq!(r.state, pb::RunState::WaitingApproval as i32);
    e.approve(pb::ApproveRequest { run_id: run.id.clone(), step: "deploy".into(), params_hash: r.params_hash.clone(), reject: false }, "owner")
        .await
        .unwrap();
    e.pump_now().await;
    let d2 = line.assignments();
    assert_eq!(d2.len(), 1, "only deploy runs again");
    assert_eq!(d2[0].job.as_ref().unwrap().spec.as_ref().unwrap().name, "ci.deploy");
    complete(&e, &d2[0], true).await;
    e.follow_ups_now().await;
    let r = e.get_run(&run.id).await.unwrap();
    assert_eq!(r.state, pb::RunState::Succeeded as i32);
    assert_eq!(r.outputs.get("sha").map(String::as_str), Some("abc123"));
}

#[tokio::test]
async fn a_pipeline_run_survives_a_crash_without_doubling_its_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let run_id = {
        let e = open(dir.path(), &c);
        e.put_pipeline(pb::PutPipelineRequest { yaml: PIPE.into(), ..Default::default() }, "owner").await.unwrap();
        e.run_pipeline(pb::RunPipelineRequest { pipeline: "ship".into(), ..Default::default() }, "owner", "manual").await.unwrap().id
    };
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    // a restart re-plans every active run; the step's job is found again by its request id
    e.start();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    e.pump_now().await;
    let jobs = e
        .list_jobs(pb::ListJobsRequest { pipeline_run: run_id.clone(), ..Default::default() })
        .await
        .unwrap()
        .jobs;
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    let _ = line.assignments();
}

const SRC_PIPE: &str = r#"
name: build-it
on: { push: { branches: [main] } }
steps:
  build:
    job: ci.build
    with:
      repo: "${{ source.repo }}"
      ref: "${{ source.ref }}"
      sha: "${{ source.sha }}"
      pushed: "${{ trigger.sha }}"
"#;

const SHA1: &str = "0123456789abcdef0123456789abcdef01234567";
const SHA2: &str = "fedcba9876543210fedcba9876543210fedcba98";

async fn build_params(e: &Arc<radiance_flow_core::Engine>, line: &mut Line) -> std::collections::HashMap<String, String> {
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a.len(), 1);
    let params = a[0].job.as_ref().unwrap().spec.as_ref().unwrap().params.clone();
    complete(e, &a[0], true).await;
    e.follow_ups_now().await;
    params
}

fn manual(name: &str) -> pb::RunPipelineRequest {
    pb::RunPipelineRequest { pipeline: name.into(), ..Default::default() }
}

#[tokio::test]
async fn source_renders_for_a_push_run_and_a_manual_run_of_a_repo_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    let files = || vec![(".flow/build.yml".to_string(), SRC_PIPE.to_string())];
    // a push run: source is the pushed commit
    let out = e.sync_repo("Acme/app", "refs/heads/main", SHA1, files(), serde_json::json!({"after": "evil"})).await.unwrap();
    assert!(matches!(out[0].1, SyncOutcome::Started(_)), "{:?}", out[0].1);
    let p = build_params(&e, &mut line).await;
    assert_eq!(p.get("repo").map(String::as_str), Some("Acme/app"));
    assert_eq!(p.get("ref").map(String::as_str), Some("refs/heads/main"));
    assert_eq!(p.get("sha").map(String::as_str), Some(SHA1));
    // a manual run: the stored definition's commit (the last synced one)
    e.run_pipeline(manual("build-it"), "owner", "manual").await.unwrap();
    let p = build_params(&e, &mut line).await;
    assert_eq!(p.get("repo").map(String::as_str), Some("Acme/app"));
    assert_eq!(p.get("ref").map(String::as_str), Some("refs/heads/main"));
    assert_eq!(p.get("sha").map(String::as_str), Some(SHA1));
    // a later push moves the definition on; the next manual run follows it
    e.sync_repo("Acme/app", "refs/heads/main", SHA2, files(), serde_json::json!({})).await.unwrap();
    assert_eq!(build_params(&e, &mut line).await.get("sha").map(String::as_str), Some(SHA2));
    e.run_pipeline(manual("build-it"), "owner", "manual").await.unwrap();
    assert_eq!(build_params(&e, &mut line).await.get("sha").map(String::as_str), Some(SHA2));
}

#[tokio::test]
async fn source_is_empty_for_a_db_pipeline_and_a_malformed_one_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    e.put_pipeline(pb::PutPipelineRequest { yaml: SRC_PIPE.into(), ..Default::default() }, "owner").await.unwrap();
    e.run_pipeline(manual("build-it"), "owner", "manual").await.unwrap();
    let p = build_params(&e, &mut line).await;
    for k in ["repo", "ref", "sha"] {
        assert_eq!(p.get(k).map(String::as_str), Some(""), "{k}");
    }
    // a repo pipeline whose stored sha / ref are malformed renders them empty
    let req = pb::PutPipelineRequest {
        yaml: SRC_PIPE.replace("build-it", "build-repo"),
        source: pb::PipelineSource::Repo as i32,
        repo: "Acme/app".into(),
        path: ".flow/build.yml".into(),
        sha: "not-a-sha".into(),
        r#ref: "refs/tags/v1".into(),
        ..Default::default()
    };
    e.put_pipeline(req, "github").await.unwrap();
    e.run_pipeline(manual("build-repo"), "owner", "manual").await.unwrap();
    let p = build_params(&e, &mut line).await;
    assert_eq!(p.get("repo").map(String::as_str), Some("Acme/app"));
    assert_eq!(p.get("ref").map(String::as_str), Some(""));
    assert_eq!(p.get("sha").map(String::as_str), Some(""));
}

const REPO_PIPE: &str = "name: site\non:\n  push: { branches: [main], paths_ignore: [\"admin/**\"] }\nsteps:\n  build: { job: ci.build }\n";

fn push_body(files: &[&str], size: u64) -> serde_json::Value {
    serde_json::json!({
        "ref": "refs/heads/main",
        "size": size,
        "commits": [{ "added": [], "modified": files, "removed": [] }],
    })
}

async fn sync(e: &Arc<radiance_flow_core::Engine>, sha: &str, body: serde_json::Value) -> SyncOutcome {
    let files = vec![(".flow/site.yml".to_string(), REPO_PIPE.to_string())];
    let mut out = e.sync_repo("org/site", "refs/heads/main", sha, files, body).await.unwrap();
    assert_eq!(out.len(), 1);
    out.remove(0).1
}

#[tokio::test]
async fn a_push_that_only_touches_ignored_paths_skips_the_repo_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);

    let skipped = sync(&e, "aaa1", push_body(&["admin/x/y.ts", "admin/z.ts"], 1)).await;
    let SyncOutcome::Skipped(why) = skipped else { panic!("{skipped:?}") };
    assert!(why.contains("paths_ignore"), "{why}");
    let runs = e.list_runs(pb::ListRunsRequest { pipeline: "site".into(), ..Default::default() }).await.unwrap().runs;
    assert!(runs.is_empty());

    let started = sync(&e, "aaa2", push_body(&["admin/x.ts", "app/x.tsx"], 1)).await;
    assert!(matches!(started, SyncOutcome::Started(_)), "{started:?}");
}

#[tokio::test]
async fn an_incomplete_changed_file_list_runs_the_repo_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    // GitHub lists at most 20 commits: size 25 means the files below are not everything.
    let started = sync(&e, "bbb1", push_body(&["admin/x.ts"], 25)).await;
    assert!(matches!(started, SyncOutcome::Started(_)), "{started:?}");
    let forced = serde_json::json!({"ref": "refs/heads/main", "forced": true, "commits": [{"added": [], "modified": ["admin/a"], "removed": []}]});
    let started = sync(&e, "bbb2", forced).await;
    assert!(matches!(started, SyncOutcome::Started(_)), "{started:?}");
}
