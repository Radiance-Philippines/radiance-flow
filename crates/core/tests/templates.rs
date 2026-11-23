//! Pipeline templates in the engine: fetched at a pinned sha through the fetcher, cached by sha, kept expanded in the
//! run (so the run page shows every step and where it came from), and refused clearly when they cannot be read.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use radiance_flow_core::pb;
use radiance_flow_core::{Config, Engine, ManualClock, PullRequest, SyncOutcome, TemplateFetcher, TemplateFuture};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const TAG_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const TEMPLATE: &str = r#"
parameters:
  cmd: { type: string, default: "cargo test" }
steps:
  build:
    run: cargo build
  test:
    needs: [build]
    env: { CMD: "${{ parameters.cmd }}" }
    run: echo "$CMD"
"#;

const PIPE: &str = r#"
name: tpl-ci
on: { pull_request: { branches: [main] } }
resources:
  repositories:
    - { repository: du, ref: v1.0.0 }
steps:
  rust:
    template: rust.yml@du
    parameters: { cmd: "cargo test --all" }
  done:
    needs: [rust]
    run: echo done
"#;

#[derive(Default)]
struct Fake {
    resolves: AtomicUsize,
    reads: AtomicUsize,
    files: HashMap<String, String>,
}

impl TemplateFetcher for Fake {
    fn resolve<'a>(&'a self, repo: &'a str, git_ref: &'a str) -> TemplateFuture<'a> {
        self.resolves.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            assert_eq!(repo, "Radiance-Philippines/du");
            if git_ref == "v1.0.0" { Ok(TAG_SHA.to_owned()) } else { Err("no such ref".to_owned()) }
        })
    }

    fn file<'a>(&'a self, _repo: &'a str, sha: &'a str, path: &'a str) -> TemplateFuture<'a> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            assert_eq!(sha, TAG_SHA, "files are read at the resolved commit");
            self.files.get(path).cloned().ok_or_else(|| "404".to_owned())
        })
    }
}

fn setup(dir: &std::path::Path) -> (Arc<Engine>, Arc<Fake>) {
    let c = Arc::new(ManualClock::new(T0));
    let cfg = Config { template_repos: vec!["Radiance-Philippines/du".into()], ..cfg(dir) };
    let e = Engine::open_with_clock(cfg, c as Arc<dyn radiance_flow_core::Clock>).unwrap();
    let f = Arc::new(Fake { files: HashMap::from([("rust.yml".to_owned(), TEMPLATE.to_owned())]), ..Default::default() });
    e.set_template_fetcher(Arc::clone(&f) as Arc<dyn TemplateFetcher>);
    (e, f)
}

fn pr() -> PullRequest {
    PullRequest { repo: "Radiance-Philippines/app".into(), number: 3, base_branch: "main".into(), head_sha: HEAD.into() }
}

#[tokio::test]
async fn a_run_keeps_the_expanded_steps_and_says_where_each_came_from() {
    let dir = tempfile::tempdir().unwrap();
    let (e, f) = setup(dir.path());
    let mut out = e.sync_pull_request(&pr(), vec![(".flow/ci.yml".into(), PIPE.into())], None, serde_json::json!({})).await.unwrap();
    let SyncOutcome::Started(id) = out.remove(0).1 else { panic!("not started") };
    let run = e.get_run(&id).await.unwrap();
    let keys: Vec<&str> = run.steps.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["rust_build", "rust_test", "done"]);
    let by = |k: &str| run.steps.iter().find(|s| s.key == k).unwrap();
    assert!(by("rust_build").template.starts_with("rust.yml@du (aaaaaaa)"), "{}", by("rust_build").template);
    assert!(by("rust_test").template.starts_with("rust.yml@du"));
    assert_eq!(by("done").template, "", "a step written in the pipeline has no template");
    assert_eq!(by("rust_test").needs, ["rust_build"]);
    assert_eq!(by("done").needs, ["rust_build", "rust_test"]);
    // the stored run YAML is the expanded one: it never reads the template again
    let reads = f.reads.load(Ordering::SeqCst);
    e.pump_now().await;
    e.get_run(&id).await.unwrap();
    assert_eq!(f.reads.load(Ordering::SeqCst), reads);
}

#[tokio::test]
async fn files_are_cached_by_sha_and_a_tag_is_looked_up_once_in_a_while() {
    let dir = tempfile::tempdir().unwrap();
    let (e, f) = setup(dir.path());
    for _ in 0..3 {
        let v = e.validate_pipeline(PIPE, true).await;
        assert!(v.ok, "{:?}", v.errors);
    }
    assert_eq!(f.resolves.load(Ordering::SeqCst), 1);
    assert_eq!(f.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_floating_branch_is_a_warning_when_allowed_and_an_error_when_not() {
    let dir = tempfile::tempdir().unwrap();
    let (e, _) = setup(dir.path());
    let main = PIPE.replace("ref: v1.0.0 }", "ref: main }");
    let v = e.validate_pipeline(&main, true).await;
    assert!(!v.ok && v.errors.join(" ").contains("moving branch"), "{:?}", v.errors);
    let main = PIPE.replace("ref: v1.0.0 }", "ref: main, allow_floating: true }");
    // main is not a tag the fake knows: the lookup fails with a readable reason once floating is allowed
    let v = e.validate_pipeline(&main, true).await;
    assert!(!v.ok && v.errors.join(" ").contains("cannot resolve"), "{:?}", v.errors);
}

#[tokio::test]
async fn unreadable_templates_and_a_missing_fetcher_are_refused_in_words() {
    let dir = tempfile::tempdir().unwrap();
    let (e, _) = setup(dir.path());
    let v = e.validate_pipeline(&PIPE.replace("rust.yml@du", "absent.yml@du"), true).await;
    assert!(!v.ok && v.errors.join(" ").contains("cannot read Radiance-Philippines/du/absent.yml"), "{:?}", v.errors);
    let outside = PIPE.replace("{ repository: du, ref: v1.0.0 }", "{ repository: du, name: Other/du, ref: v1.0.0 }");
    let v = e.validate_pipeline(&outside, true).await;
    assert!(!v.ok && v.errors.join(" ").contains("outside Radiance-Philippines"), "{:?}", v.errors);

    let dir2 = tempfile::tempdir().unwrap();
    let c = Arc::new(ManualClock::new(T0));
    let bare = Engine::open_with_clock(Config { template_repos: vec!["Radiance-Philippines/du".into()], ..cfg(dir2.path()) }, c as Arc<dyn radiance_flow_core::Clock>).unwrap();
    let v = bare.validate_pipeline(PIPE, true).await;
    assert!(!v.ok && v.errors.join(" ").contains("templates are not available"), "{:?}", v.errors);
    // a pipeline without templates does not need a fetcher
    assert!(bare.validate_pipeline("name: x\nsteps:\n  a:\n    run: echo\n", true).await.ok);
    let _ = pb::Pipeline::default();
}

#[tokio::test]
async fn only_listed_repositories_are_read_and_nothing_is_fetched_for_a_monitor() {
    let dir = tempfile::tempdir().unwrap();
    let (e, f) = setup(dir.path());
    // another repository of the organisation, not on the list: refused before any fetch
    let other = PIPE.replace("{ repository: du, ref: v1.0.0 }", "{ repository: du, name: Radiance-Philippines/secrets-repo, ref: v1.0.0 }");
    let v = e.validate_pipeline(&other, true).await;
    assert!(!v.ok && v.errors.join(" ").contains("not on this Flow's template list"), "{:?}", v.errors);
    assert_eq!(f.resolves.load(Ordering::SeqCst) + f.reads.load(Ordering::SeqCst), 0);
    // a monitor (fetch: false) reads nothing and is told so
    let v = e.validate_pipeline(PIPE, false).await;
    assert!(!v.ok && v.errors.join(" ").contains("has not been loaded yet"), "{:?}", v.errors);
    assert_eq!(f.resolves.load(Ordering::SeqCst) + f.reads.load(Ordering::SeqCst), 0);
    // once an admin's call has loaded it, the monitor's check passes from the cache, still without a fetch
    assert!(e.validate_pipeline(PIPE, true).await.ok);
    let calls = f.resolves.load(Ordering::SeqCst) + f.reads.load(Ordering::SeqCst);
    assert!(e.validate_pipeline(PIPE, false).await.ok);
    assert_eq!(f.resolves.load(Ordering::SeqCst) + f.reads.load(Ordering::SeqCst), calls);
}

struct Bad;
impl TemplateFetcher for Bad {
    fn resolve<'a>(&'a self, _: &'a str, _: &'a str) -> TemplateFuture<'a> {
        Box::pin(async { Ok(TAG_SHA.to_owned()) })
    }
    fn file<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str) -> TemplateFuture<'a> {
        Box::pin(async { Ok("steps: [ {unclosed: SUPERSECRETCONTENT".to_owned()) })
    }
}

#[tokio::test]
async fn a_broken_template_never_has_its_text_in_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let (e, _) = setup(dir.path());
    e.set_template_fetcher(Arc::new(Bad));
    let v = e.validate_pipeline(PIPE, true).await;
    assert!(!v.ok);
    let text = v.errors.join(" ");
    assert!(text.contains("not valid YAML") && !text.contains("SUPERSECRETCONTENT"), "{text}");
}
