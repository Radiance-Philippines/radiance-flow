//! A pipeline's saved definition (yaml, sha, ref) comes from the repo's default branch only (radiance-flow#33): a push
//! to another branch runs its own YAML snapshot and never saves it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
mod common;

use std::sync::Arc;

use common::*;
use radiance_flow_core::pb;
use radiance_flow_core::{Engine, ManualClock, SyncOutcome};

const SHA_MAIN: &str = "0123456789abcdef0123456789abcdef01234567";
const SHA_FEAT: &str = "fedcba9876543210fedcba9876543210fedcba98";
const SHA_FEAT2: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MAIN: &str = "refs/heads/main";
const FEAT: &str = "refs/heads/feature/x";

/// Runs on every branch; the `v1` / `v2` marker tells the saved YAML from a branch's.
fn ci(marker: &str) -> String {
    format!("name: ci\non:\n  push: {{ branches: [\"*\"] }}\nsteps:\n  t:\n    run: echo {marker}\n    retries: 0\n")
}

/// Runs on main only.
fn release(marker: &str) -> String {
    format!("name: rel\non:\n  push: {{ branches: [main] }}\nsteps:\n  t:\n    run: echo {marker}\n    retries: 0\n")
}

fn engine() -> (Arc<Engine>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let c = Arc::new(ManualClock::new(T0));
    let e = open(dir.path(), &c);
    (e, dir)
}

async fn push(e: &Arc<Engine>, repo: &str, git_ref: &str, sha: &str, files: &[(&str, String)]) -> Vec<(String, SyncOutcome)> {
    let files = files.iter().map(|(p, y)| ((*p).to_string(), y.clone())).collect();
    e.sync_repo(repo, git_ref, sha, files, serde_json::json!({})).await.unwrap()
}

async fn runs(e: &Arc<Engine>, name: &str) -> Vec<pb::PipelineRun> {
    e.list_runs(pb::ListRunsRequest { pipeline: name.into(), ..Default::default() }).await.unwrap().runs
}

fn manual(name: &str) -> pb::RunPipelineRequest {
    pb::RunPipelineRequest { pipeline: name.into(), ..Default::default() }
}

#[tokio::test]
async fn a_branch_push_runs_a_star_pipeline_but_leaves_the_stored_definition_alone() {
    let (e, _d) = engine();
    push(&e, "Acme/app", MAIN, SHA_MAIN, &[(".flow/ci.yml", ci("v1"))]).await;
    let before = e.get_pipeline("ci").await.unwrap();
    assert_eq!((before.sha.as_str(), before.r#ref.as_str()), (SHA_MAIN, MAIN));

    let out = push(&e, "Acme/app", FEAT, SHA_FEAT, &[(".flow/ci.yml", ci("v2"))]).await;
    assert!(matches!(out[0].1, SyncOutcome::Started(_)), "{:?}", out[0].1);

    let after = e.get_pipeline("ci").await.unwrap();
    assert_eq!((after.yaml.as_str(), after.sha.as_str(), after.r#ref.as_str()), (before.yaml.as_str(), SHA_MAIN, MAIN));
    let all = runs(&e, "ci").await;
    assert_eq!(all.len(), 2);
    let branch_run = all.iter().find(|r| r.sha == SHA_FEAT).expect("the branch run");
    assert_eq!(branch_run.trigger, format!("repo:{SHA_FEAT}"));
    assert_ne!(branch_run.number, all.iter().find(|r| r.sha == SHA_MAIN).unwrap().number);
}

#[tokio::test]
async fn a_branch_push_of_a_pipeline_nobody_saved_still_runs_and_numbers() {
    let (e, _d) = engine();
    let out = push(&e, "Acme/app", FEAT, SHA_FEAT, &[(".flow/ci.yml", ci("v1"))]).await;
    assert!(matches!(out[0].1, SyncOutcome::Started(_)), "{:?}", out[0].1);
    let out = push(&e, "Acme/app", FEAT, SHA_FEAT2, &[(".flow/ci.yml", ci("v1"))]).await;
    assert!(matches!(out[0].1, SyncOutcome::Started(_)), "{:?}", out[0].1);
    let mut numbers: Vec<i64> = runs(&e, "ci").await.iter().map(|r| r.number).collect();
    numbers.sort_unstable();
    assert_eq!(numbers, vec![1, 2]);
    assert!(e.get_pipeline("ci").await.is_err(), "nothing is saved from a branch");
}

#[tokio::test]
async fn a_branch_push_of_a_main_only_pipeline_neither_runs_nor_saves() {
    let (e, _d) = engine();
    push(&e, "Acme/app", MAIN, SHA_MAIN, &[(".flow/rel.yml", release("v1"))]).await;
    let before = e.get_pipeline("rel").await.unwrap();
    let runs_before = runs(&e, "rel").await.len();

    let out = push(&e, "Acme/app", FEAT, SHA_FEAT, &[(".flow/rel.yml", release("v2"))]).await;
    assert_eq!(out[0].1, SyncOutcome::NotTriggered);

    let after = e.get_pipeline("rel").await.unwrap();
    assert_eq!((after.yaml, after.sha, after.r#ref), (before.yaml, before.sha, before.r#ref));
    assert_eq!(runs(&e, "rel").await.len(), runs_before);
}

#[tokio::test]
async fn a_default_branch_push_saves_and_runs_as_before() {
    let (e, _d) = engine();
    let out = push(&e, "Acme/app", MAIN, SHA_MAIN, &[(".flow/ci.yml", ci("v1"))]).await;
    assert!(matches!(out[0].1, SyncOutcome::Started(_)), "{:?}", out[0].1);
    let p = e.get_pipeline("ci").await.unwrap();
    assert_eq!((p.sha.as_str(), p.r#ref.as_str(), p.repo.as_str()), (SHA_MAIN, MAIN, "Acme/app"));
    assert!(p.yaml.contains("v1"));
    let out = push(&e, "Acme/app", MAIN, SHA_FEAT, &[(".flow/ci.yml", ci("v2"))]).await;
    assert!(matches!(out[0].1, SyncOutcome::Started(_)));
    let p = e.get_pipeline("ci").await.unwrap();
    assert_eq!(p.sha, SHA_FEAT);
    assert!(p.yaml.contains("v2"));
}

#[tokio::test]
async fn the_repos_own_default_branch_decides_not_main() {
    let (e, _d) = engine();
    e.gh_add_repos(1, vec![radiance_flow_core::RepoIn { full_name: "Acme/app".into(), default_branch: "trunk".into() }]).await.unwrap();
    push(&e, "Acme/app", "refs/heads/trunk", SHA_MAIN, &[(".flow/ci.yml", ci("v1"))]).await;
    assert_eq!(e.get_pipeline("ci").await.unwrap().sha, SHA_MAIN);
    // main is now an ordinary branch there
    push(&e, "Acme/app", MAIN, SHA_FEAT, &[(".flow/ci.yml", ci("v2"))]).await;
    assert_eq!(e.get_pipeline("ci").await.unwrap().sha, SHA_MAIN);
}

#[tokio::test]
async fn a_manual_run_after_a_branch_push_uses_the_default_branch_sha_and_ref() {
    let (e, _d) = engine();
    push(&e, "Acme/app", MAIN, SHA_MAIN, &[(".flow/ci.yml", ci("v1"))]).await;
    push(&e, "Acme/app", FEAT, SHA_FEAT, &[(".flow/ci.yml", ci("v2"))]).await;
    let run = e.run_pipeline(manual("ci"), "owner", "manual").await.unwrap();
    assert_eq!(run.sha, SHA_MAIN);
    let p = e.get_pipeline("ci").await.unwrap();
    assert_eq!(p.r#ref, MAIN);
    assert!(p.yaml.contains("v1"));
}

#[tokio::test]
async fn a_redelivered_branch_push_is_the_same_run() {
    let (e, _d) = engine();
    let a = push(&e, "Acme/app", FEAT, SHA_FEAT, &[(".flow/ci.yml", ci("v1"))]).await;
    let b = push(&e, "Acme/app", FEAT, SHA_FEAT, &[(".flow/ci.yml", ci("v1"))]).await;
    let (SyncOutcome::Started(x), SyncOutcome::Started(y)) = (&a[0].1, &b[0].1) else { panic!("{a:?} {b:?}") };
    assert_eq!(x, y);
    assert_eq!(runs(&e, "ci").await.len(), 1);
}

#[tokio::test]
async fn a_same_name_pipeline_from_another_repo_is_refused_on_a_branch_push() {
    let (e, _d) = engine();
    push(&e, "Acme/app", MAIN, SHA_MAIN, &[(".flow/ci.yml", ci("v1"))]).await;
    let out = push(&e, "Other/repo", FEAT, SHA_FEAT, &[(".flow/ci.yml", ci("v2"))]).await;
    let SyncOutcome::Failed(why) = &out[0].1 else { panic!("{out:?}") };
    assert!(why.contains("not a pipeline of Other/repo"), "{why}");
    assert_eq!(runs(&e, "ci").await.len(), 1);
    assert_eq!(e.get_pipeline("ci").await.unwrap().repo, "Acme/app");
}

#[tokio::test]
async fn an_invalid_yaml_on_a_branch_fails_that_file_only() {
    let (e, _d) = engine();
    let out = push(&e, "Acme/app", FEAT, SHA_FEAT, &[(".flow/bad.yml", "name: bad\nsteps: {}\nnope".into()), (".flow/ci.yml", ci("v1"))]).await;
    assert!(matches!(out[0].1, SyncOutcome::Failed(_)), "{:?}", out[0].1);
    assert!(matches!(out[1].1, SyncOutcome::Started(_)), "{:?}", out[1].1);
}
