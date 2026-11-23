//! Artifacts in the pipeline engine: only an `uses: upload-artifact` step's list is stored, and only once the worker has
//! rewritten it (a key that is this run's, no workspace path). Any other step's `flow.artifacts` is dropped.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
mod common;

use std::sync::Arc;

use common::*;
use radiance_flow_core::pb;
use radiance_flow_core::{Engine, Id, ManualClock, PullRequest, SyncOutcome};
use radiance_flow_proto::artifact_wire::{self as aw, Entry};

const REPO: &str = "Acme/app";
const PIPE: &str = "name: ci\non: { pull_request: { branches: [main] } }\nsteps:\n  scan:\n    run: echo hi\n    retries: 0\n  up:\n    uses: upload-artifact\n    with: { files: evidence.html }\n    retries: 0\n";

fn engine() -> (tempfile::TempDir, Arc<Engine>, Arc<ManualClock>) {
    let dir = tempfile::tempdir().unwrap();
    let c = Arc::new(ManualClock::new(T0));
    let e = open(dir.path(), &c);
    (dir, e, c)
}

fn entry(name: &str, path: &str, key: &str) -> Entry {
    Entry { name: name.into(), path: path.into(), size: 10, sha256: "a".repeat(64), key: key.into() }
}

/// Runs the pipeline once; `scan_says` and `up_says` are what the two steps print as `flow.artifacts`.
async fn run_with(scan_says: impl Fn(i64) -> Vec<Entry>, up_says: impl Fn(i64) -> Vec<Entry>) -> (Arc<Engine>, Id, pb::PipelineRun, tempfile::TempDir) {
    let (d, e, _c) = engine();
    let mut line = runner(&e, "t", &["default"], 16).await;
    let pr = PullRequest { repo: REPO.into(), number: 5, base_branch: "main".into(), head_sha: format!("{:040x}", 7u64) };
    let mut out = e.sync_pull_request(&pr, vec![(".flow/ci.yml".into(), PIPE.into())], None, serde_json::json!({})).await.unwrap();
    let SyncOutcome::Started(run) = out.remove(0).1 else { panic!("not started") };
    e.pump_now().await;
    let number = e.get_run(&run).await.unwrap().number;
    for a in line.assignments() {
        let name = a.job.as_ref().unwrap().spec.as_ref().unwrap().name.clone();
        let says = if name == "flow.uses" { up_says(number) } else { scan_says(number) };
        let outputs = [(aw::OUTPUT_KEY.to_string(), aw::encode(&says).unwrap()), ("keep".to_string(), "me".to_string())].into_iter().collect();
        e.complete(&pb::CompleteRequest { job_id: a.job.as_ref().unwrap().id.clone(), lease: a.lease.clone(), ok: true, outputs, ..Default::default() }).await.unwrap();
    }
    e.follow_ups_now().await;
    let id = Id::parse(&run).unwrap();
    let r = e.get_run(&run).await.unwrap();
    (e, id, r, d)
}

#[tokio::test]
async fn only_an_upload_artifact_step_is_ingested_and_the_output_is_always_taken_out() {
    let key = |n: i64, name: &str| aw::key("ci", n, name);
    // the run step claims a perfectly valid-looking list; the upload step's list is the real one
    let (e, id, r, _d) = run_with(|n| vec![entry("fake", "", &key(n, "fake"))], |n| vec![entry("evidence", "", &key(n, "evidence"))]).await;
    let names: Vec<String> = e.artifacts_of(id).await.unwrap().into_iter().map(|a| a.name).collect();
    assert_eq!(names, ["evidence"], "the run step's list must not be stored");
    for s in &r.steps {
        assert_eq!(s.outputs.get("keep").map(String::as_str), Some("me"));
        assert!(!s.outputs.contains_key(aw::OUTPUT_KEY), "{} still shows flow.artifacts", s.key);
    }
}

#[tokio::test]
async fn a_list_the_worker_did_not_rewrite_is_refused() {
    // the step's own list: workspace path, no key (what a step prints before the worker stored the files)
    let (e, id, _r, _d) = run_with(|_| vec![], |_| vec![entry("evidence", "evidence.html", "")]).await;
    assert!(e.artifacts_of(id).await.unwrap().is_empty());
    // a key of another run or pipeline, or one that still carries a path
    let (e, id, _r, _d) = run_with(|_| vec![], |n| vec![entry("evidence", "", &aw::key("other", n, "evidence"))]).await;
    assert!(e.artifacts_of(id).await.unwrap().is_empty());
    let (e, id, _r, _d) = run_with(|_| vec![], |n| vec![entry("evidence", "evidence.html", &aw::key("ci", n, "evidence"))]).await;
    assert!(e.artifacts_of(id).await.unwrap().is_empty());
}
