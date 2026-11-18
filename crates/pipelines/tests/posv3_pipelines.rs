//! deploy/posv3-pipelines/.flow/*.yml (radiance-flow#26) are copied into radiance-pos as they are: they must parse and
//! validate with ribs02 as a machine label, and call the jobs of deploy/ribs02/worker.posv3-build.toml.
//!
//! The steps carry `github_token: read|write` (the GitHub App token, radiance-flow#28): which step has which level, and
//! that the steps that run repo code have none.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use radiance_flow_pipelines::{ValidateOptions, parse, validate};

const CI: &str = include_str!("../../../deploy/posv3-pipelines/.flow/ci.yml");
const RELEASE: &str = include_str!("../../../deploy/posv3-pipelines/.flow/release.yml");
const WORKER: &str = include_str!("../../../deploy/ribs02/worker.posv3-build.toml");

/// The level of `github_token:` in each step of `yaml`: (step id, level), in file order. Steps without it are absent.
fn token_levels(yaml: &str) -> Vec<(String, String)> {
    let mut step = String::new();
    let mut out = Vec::new();
    let mut in_steps = false;
    for line in yaml.lines().filter(|l| !l.trim_start().starts_with('#')) {
        if line.starts_with("steps:") {
            in_steps = true;
        } else if !line.starts_with(' ') && !line.is_empty() {
            in_steps = false;
        }
        if in_steps && line.starts_with("  ") && !line.starts_with("   ") && line.trim_end().ends_with(':') {
            step = line.trim().trim_end_matches(':').to_owned();
        }
        if in_steps && line.trim_start().starts_with("github_token:") {
            out.push((step.clone(), line.trim_start().trim_start_matches("github_token:").trim().to_owned()));
        }
    }
    out
}

fn load(yaml: &str) -> radiance_flow_pipelines::PipelineDef {
    let def = parse(yaml).unwrap_or_else(|e| panic!("parse: {e:?}"));
    // the parsed steps carry the same levels as the text says
    let parsed: Vec<(String, String)> = def.steps.iter().filter_map(|(id, s)| s.github_token.clone().map(|t| (id.clone(), t))).collect();
    let mut text = token_levels(yaml);
    text.sort();
    let mut parsed_sorted = parsed;
    parsed_sorted.sort();
    assert_eq!(parsed_sorted, text, "github_token levels as parsed");
    let opts = ValidateOptions { machine_labels: vec!["ribs02".into(), "store-vps".into(), "machine".into()] };
    let errs = validate(&def, &opts);
    assert!(errs.is_empty(), "validate: {errs:?}");
    def
}

/// `[[job]]` tables of the worker file as (name, user, github_token or "", has a github_token key).
fn worker_jobs() -> Vec<(String, String, String)> {
    let v: toml::Value = toml::from_str(WORKER).unwrap();
    v["job"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| {
            (
                j["name"].as_str().unwrap().to_owned(),
                j["user"].as_str().unwrap().to_owned(),
                j.get("github_token").and_then(toml::Value::as_str).unwrap_or("").to_owned(),
            )
        })
        .collect()
}

/// The typed params of a worker job: name -> (pattern, required).
fn worker_params(job: &str) -> std::collections::BTreeMap<String, (String, bool)> {
    let v: toml::Value = toml::from_str(WORKER).unwrap();
    let j = v["job"].as_array().unwrap().iter().find(|j| j["name"].as_str() == Some(job)).unwrap_or_else(|| panic!("no job {job}"));
    j["params"]
        .as_table()
        .unwrap()
        .iter()
        .map(|(k, p)| (k.clone(), (p["pattern"].as_str().unwrap().to_owned(), p["required"].as_bool().unwrap())))
        .collect()
}

#[test]
fn ci_pipeline_is_valid_and_runs_on_every_branch_push() {
    let def = load(CI);
    assert_eq!(def.name, "posv3-ci");
    assert!(def.on.matches_push("main"), "ci.yml ran on every push, main included");
    assert!(def.on.matches_push("refs/heads/feature/kits-v2"));
    // a pull request would fail every run: Flow refuses `job:` steps on PRs (docs/POSV3-CI.md)
    assert!(def.on.pull_request.is_none());
    let steps: Vec<&str> = def.steps.keys().map(String::as_str).collect();
    assert_eq!(steps, ["fetch", "ci"]);
    assert_eq!(def.steps["fetch"].job, "posv3.fetch-ci");
    assert_eq!(def.steps["ci"].job, "posv3.ci");
    assert_eq!(def.steps["ci"].needs, ["fetch"]);
    for s in def.steps.values() {
        assert_eq!(s.runs_on, ["ribs02"]);
        assert_eq!(s.with["sha"], "${{ source.sha }}");
        assert!(s.unique.as_deref().unwrap().ends_with("${{ source.sha }}"));
    }
    // read for the fetch, nothing at all for the step that runs the repo's code
    assert_eq!(token_levels(CI), [("fetch".to_owned(), "read".to_owned())]);
}

#[test]
fn release_pipeline_is_valid_and_runs_on_main_only() {
    let def = load(RELEASE);
    assert_eq!(def.name, "posv3-release");
    assert!(def.on.matches_push("main"));
    assert!(!def.on.matches_push("feature/x"));
    assert!(def.on.pull_request.is_none());
    let steps: Vec<&str> = def.steps.keys().map(String::as_str).collect();
    assert_eq!(steps, ["fetch", "build", "push"]);
    assert_eq!(def.steps["fetch"].job, "posv3.fetch-release");
    assert_eq!(def.steps["build"].job, "posv3.build");
    assert_eq!(def.steps["push"].job, "posv3.push");
    assert_eq!(def.steps["build"].needs, ["fetch"]);
    assert_eq!(def.steps["push"].needs, ["build"]);
    let mut uniques = std::collections::BTreeSet::new();
    for s in def.steps.values() {
        assert_eq!(s.runs_on, ["ribs02"]);
        assert_eq!(s.with["sha"], "${{ source.sha }}");
        assert!(uniques.insert(s.unique.clone().unwrap()), "unique is per step and sha");
    }
    // the version (radiance-flow#32): fetch works it out, build and push take it; fetch itself takes only the sha
    assert_eq!(def.steps["fetch"].with.keys().collect::<Vec<_>>(), ["sha"]);
    for id in ["build", "push"] {
        assert_eq!(def.steps[id].with["version"], "${{ steps.fetch.outputs.version }}", "{id} gets the version from fetch");
    }
    let params = worker_params("posv3.build");
    let (pattern, required) = &params["version"];
    assert!(!required, "version stays optional: a build without it is the old build");
    assert_eq!(pattern, r"^[0-9]{4}\.[0-9]{2}\.[0-9]{2}\.[0-9]{1,3}$");
    assert_eq!(worker_params("posv3.push")["version"], params["version"], "build and push declare the same version param");
    // the write token only for the push; none for the build, which runs the repo's code
    assert_eq!(token_levels(RELEASE), [("fetch".to_owned(), "read".to_owned()), ("push".to_owned(), "write".to_owned())]);
}

/// The pipelines and the worker agree: every job a step calls exists, the token level matches what the job may get,
/// and only the posv3git jobs (git and curl) have a token, never the posv3ci jobs that run repo code.
#[test]
fn pipelines_and_worker_jobs_agree() {
    let jobs = worker_jobs();
    let names: Vec<&str> = jobs.iter().map(|j| j.0.as_str()).collect();
    assert_eq!(names, ["posv3.fetch-ci", "posv3.ci", "posv3.fetch-release", "posv3.build", "posv3.push"]);
    let users: Vec<&str> = jobs.iter().map(|j| j.1.as_str()).collect();
    assert_eq!(users, ["posv3git", "posv3ci", "posv3git", "posv3ci", "posv3git"]);
    let levels: Vec<&str> = jobs.iter().map(|j| j.2.as_str()).collect();
    assert_eq!(levels, ["read", "", "read", "", "write"]);
    for yaml in [CI, RELEASE] {
        let def = load(yaml);
        let levels = token_levels(yaml);
        for (id, s) in &def.steps {
            let job = jobs.iter().find(|j| j.0 == s.job).unwrap_or_else(|| panic!("worker has no job {}", s.job));
            let asked = levels.iter().find(|l| &l.0 == id).map_or("", |l| l.1.as_str());
            assert_eq!(asked, job.2, "step {id}: the step asks for the level the job may get, no more");
            // every `with` key is a typed param of the job, and every required param is given
            let params = worker_params(&s.job);
            for k in s.with.keys() {
                assert!(params.contains_key(k), "step {id}: `with.{k}` is not a param of {}", s.job);
            }
            for (k, (_, required)) in &params {
                assert!(!required || s.with.contains_key(k), "step {id}: required param {k} of {} is not given", s.job);
            }
        }
    }
}
