//! deploy/posv3-pipelines/.flow/*.yml (radiance-flow#26) are copied into radiance-pos as they are: they must parse and
//! validate with ribs02 as a machine label, and call the jobs of deploy/ribs02/worker.posv3-build.toml.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use radiance_flow_pipelines::{ValidateOptions, parse, validate};

const CI: &str = include_str!("../../../deploy/posv3-pipelines/.flow/ci.yml");
const RELEASE: &str = include_str!("../../../deploy/posv3-pipelines/.flow/release.yml");
const WORKER: &str = include_str!("../../../deploy/ribs02/worker.posv3-build.toml");

fn load(yaml: &str) -> radiance_flow_pipelines::PipelineDef {
    let def = parse(yaml).unwrap_or_else(|e| panic!("parse: {e:?}"));
    let opts = ValidateOptions { machine_labels: vec!["ribs02".into(), "store-vps".into(), "machine".into()] };
    let errs = validate(&def, &opts);
    assert!(errs.is_empty(), "validate: {errs:?}");
    def
}

#[test]
fn ci_pipeline_is_valid_and_runs_on_every_branch_push() {
    let def = load(CI);
    assert_eq!(def.name, "posv3-ci");
    assert!(def.on.matches_push("main"), "ci.yml ran on every push, main included");
    assert!(def.on.matches_push("refs/heads/feature/kits-v2"));
    // a pull request would fail every run: Flow refuses `job:` steps on PRs (docs/POSV3-CI.md)
    assert!(def.on.pull_request.is_none());
    let step = &def.steps["ci"];
    assert_eq!(step.job, "posv3.ci");
    assert_eq!(step.runs_on, ["ribs02"]);
    assert_eq!(step.with["sha"], "${{ source.sha }}");
    assert!(WORKER.contains("name = \"posv3.ci\""));
}

#[test]
fn release_pipeline_is_valid_and_runs_on_main_only() {
    let def = load(RELEASE);
    assert_eq!(def.name, "posv3-release");
    assert!(def.on.matches_push("main"));
    assert!(!def.on.matches_push("feature/x"));
    assert!(def.on.pull_request.is_none());
    let step = &def.steps["release"];
    assert_eq!(step.job, "posv3.release");
    assert_eq!(step.runs_on, ["ribs02"]);
    assert_eq!(step.with["sha"], "${{ source.sha }}");
    assert_eq!(step.unique.as_deref(), Some("posv3-release-${{ source.sha }}"));
    assert!(WORKER.contains("name = \"posv3.release\""));
}
