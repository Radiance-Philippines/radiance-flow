//! Secrets and variables in the engine: encrypted at rest, scoped (pipeline > repository > organisation > flow.toml),
//! never in a list, the audit log or an error, and pull-request runs keep their rules.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
mod common;

use std::path::Path;
use std::sync::Arc;

use common::*;
use radiance_flow_core::pb::{self, RunState};
use radiance_flow_core::{Config, Engine, Error, ManualClock, PullRequest, SecretKey, SyncOutcome};

const PLAIN: &str = "plain-text-needle-9f3a";

fn pr(sha: &str) -> PullRequest {
    PullRequest { repo: "Acme/App".into(), number: 7, base_branch: "main".into(), head_sha: sha.into() }
}

fn sha(n: u32) -> String {
    format!("{n:040x}")
}

fn open_with(dir: &Path, key: Option<u8>, toml: &[(&str, &str)]) -> Arc<Engine> {
    let cfg = Config {
        secret_key: key.map(|b| SecretKey::from_bytes([b; 32])),
        secrets: toml.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect(),
        ..cfg(dir)
    };
    Engine::open_with_clock(cfg, Arc::new(ManualClock::new(T0)) as Arc<dyn radiance_flow_core::Clock>).unwrap()
}

/// A pull request pipeline named `u`: a `uses` step with the secret in its env (allowed there) and the variable in `with`,
/// and a `run` step with the variable in its env.
const PIPE: &str = "name: u\non: { pull_request: { branches: [main] } }\nsteps:\n  c:\n    uses: checkout\n    env: { TOK: \"${{ secrets.tok }}\" }\n    with: { repo: \"${{ source.repo }}\", sha: \"${{ source.sha }}\" }\n";
const RUN_PIPE: &str = "name: u\non: { pull_request: { branches: [main] } }\nsteps:\n  r:\n    run: echo hi\n    env: { LVL: \"${{ vars.LEVEL }}\" }\n";

async fn start(e: &Arc<Engine>, yaml: &str, n: u32) -> String {
    let files = vec![(".flow/u.yml".to_string(), yaml.to_string())];
    let mut out = e.sync_pull_request(&PullRequest { number: u64::from(n), ..pr(&sha(n)) }, files, None, serde_json::json!({"action": "opened"})).await.unwrap();
    let SyncOutcome::Started(id) = out.remove(0).1 else { panic!("not started") };
    id
}

async fn payload_of(e: &Arc<Engine>, line: &mut Line) -> serde_json::Value {
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a.len(), 1);
    serde_json::from_slice(&a[0].job.as_ref().unwrap().spec.as_ref().unwrap().payload).unwrap()
}

async fn put_secret(e: &Arc<Engine>, scope: &str, name: &str, value: &str) {
    e.put_secret(pb::PutSecretRequest { scope: scope.into(), name: name.into(), value: value.into() }, "owner").await.unwrap();
}

async fn put_var(e: &Arc<Engine>, scope: &str, name: &str, value: &str) {
    e.put_variable(pb::PutVariableRequest { scope: scope.into(), name: name.into(), value: value.into() }, "owner").await.unwrap();
}

#[tokio::test]
async fn pipeline_beats_repository_beats_org_beats_flow_toml() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[("tok", "from-toml")]);
    let mut line = runner(&e, "t", &["default"], 16).await;

    // flow.toml alone (the deprecated last fallback)
    start(&e, PIPE, 1).await;
    assert_eq!(payload_of(&e, &mut line).await["env"]["TOK"], "from-toml");
    put_secret(&e, "org", "TOK", "from-org").await;
    start(&e, PIPE, 2).await;
    assert_eq!(payload_of(&e, &mut line).await["env"]["TOK"], "from-org");
    // the repository scope is the run's repository, matched without regard to case
    put_secret(&e, "repo:acme/app", "tok", "from-repo").await;
    put_secret(&e, "repo:other/app", "TOK", "from-another-repo").await;
    start(&e, PIPE, 3).await;
    assert_eq!(payload_of(&e, &mut line).await["env"]["TOK"], "from-repo");
    put_secret(&e, "pipeline:u", "TOK", "from-pipeline").await;
    start(&e, PIPE, 4).await;
    assert_eq!(payload_of(&e, &mut line).await["env"]["TOK"], "from-pipeline");
    // deleting the pipeline's value falls back to the repository's
    e.delete_secret("pipeline:u", "TOK", "owner").await.unwrap();
    start(&e, PIPE, 5).await;
    assert_eq!(payload_of(&e, &mut line).await["env"]["TOK"], "from-repo");
}

#[tokio::test]
async fn variables_resolve_the_same_way_and_are_allowed_on_pull_requests() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), None, &[]);
    let mut line = runner(&e, "t", &["default"], 16).await;
    put_var(&e, "org", "LEVEL", "org").await;
    start(&e, RUN_PIPE, 1).await;
    assert_eq!(payload_of(&e, &mut line).await["env"]["LVL"], "org");
    put_var(&e, "repo:acme/app", "level", "repo").await;
    start(&e, RUN_PIPE, 2).await;
    assert_eq!(payload_of(&e, &mut line).await["env"]["LVL"], "repo");
    put_var(&e, "pipeline:u", "LEVEL", "pipeline").await;
    start(&e, RUN_PIPE, 3).await;
    assert_eq!(payload_of(&e, &mut line).await["env"]["LVL"], "pipeline");
}

#[tokio::test]
async fn a_pull_request_run_still_refuses_a_secret_outside_a_uses_env() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[]);
    put_secret(&e, "org", "TOK", PLAIN).await;
    let y = "name: u\non: { pull_request: { branches: [main] } }\nsteps:\n  r:\n    run: echo hi\n    env: { T: \"${{ secrets.tok }}\" }\n";
    let id = start(&e, y, 1).await;
    let run = e.get_run(&id).await.unwrap();
    assert_eq!(RunState::try_from(run.state).unwrap(), RunState::Failed);
    let err = run.steps.iter().map(|s| s.error.clone()).collect::<String>();
    assert!(err.contains("secrets.tok is not allowed here"), "{err}");
    assert!(!err.contains(PLAIN));
}

#[tokio::test]
async fn without_a_key_secrets_are_refused_and_variables_still_work() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), None, &[]);
    assert!(!e.secrets_ready());
    let err = e.put_secret(pb::PutSecretRequest { scope: "org".into(), name: "TOK".into(), value: PLAIN.into() }, "owner").await.unwrap_err();
    assert!(matches!(err, Error::Unavailable(_)), "{err:?}");
    assert!(err.to_string().contains("key_file") && !err.to_string().contains(PLAIN));
    put_var(&e, "org", "LEVEL", "ok").await;
    let l = e.list_variables(pb::ListVariablesRequest { scope: "org".into(), ..Default::default() }).await.unwrap();
    assert_eq!(l.variables.len(), 1);
    assert!(!e.list_secrets(pb::ListSecretsRequest { scope: "org".into(), ..Default::default() }).await.unwrap().store_ready);
}

#[tokio::test]
async fn a_saved_secret_is_not_available_under_another_key_and_the_error_has_no_value() {
    let dir = tempfile::tempdir().unwrap();
    {
        let e = open_with(dir.path(), Some(1), &[]);
        put_secret(&e, "org", "TOK", PLAIN).await;
    }
    for key in [None, Some(2)] {
        let e = open_with(dir.path(), key, &[]);
        let y = "name: u\non: { pull_request: { branches: [main] } }\nsteps:\n  c:\n    uses: checkout\n    env: { T: \"${{ secrets.tok }}\" }\n";
        let id = start(&e, y, 1).await;
        let run = e.get_run(&id).await.unwrap();
        assert_eq!(RunState::try_from(run.state).unwrap(), RunState::Failed);
        let all = format!("{run:?}");
        assert!(all.contains("unknown secret") && !all.contains(PLAIN), "{all}");
    }
}

#[tokio::test]
async fn the_value_is_nowhere_but_the_encrypted_row_and_the_job_that_uses_it() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[]);
    put_secret(&e, "org", "TOK", PLAIN).await;
    put_secret(&e, "org", "TOK", PLAIN).await; // a replace
    let l = e.list_secrets(pb::ListSecretsRequest { scope: "org".into(), ..Default::default() }).await.unwrap();
    assert_eq!(l.secrets.len(), 1);
    assert!(l.store_ready);
    assert_eq!((l.secrets[0].name.as_str(), l.secrets[0].updated_by.as_str()), ("TOK", "owner"));
    assert!(!format!("{l:?}").contains(PLAIN));
    // a barrier so the audit writes have landed
    e.store.write(|_| Ok(())).await.unwrap();
    let audit = e.audit_list(pb::AuditRequest::default()).await.unwrap();
    let actions: Vec<_> = audit.entries.iter().map(|a| (a.action.as_str(), a.target.as_str())).collect();
    assert!(actions.contains(&("secret.create", "org TOK")) && actions.contains(&("secret.replace", "org TOK")), "{actions:?}");
    assert!(!format!("{audit:?}").contains(PLAIN));
    // at rest: not in the database files
    for f in std::fs::read_dir(dir.path()).unwrap() {
        let bytes = std::fs::read(f.unwrap().path()).unwrap();
        assert!(!bytes.windows(PLAIN.len()).any(|w| w == PLAIN.as_bytes()));
    }
    // the same value again is a different ciphertext
    let rows: Vec<Vec<u8>> = e.store.read(|c| c.prepare("SELECT ciphertext FROM secrets")?.query_map([], |r| r.get(0))?.collect()).await.unwrap();
    assert_eq!(rows.len(), 1);
    put_secret(&e, "pipeline:p", "TOK", PLAIN).await;
    let rows2: Vec<Vec<u8>> = e.store.read(|c| c.prepare("SELECT ciphertext FROM secrets")?.query_map([], |r| r.get(0))?.collect()).await.unwrap();
    assert_eq!(rows2.len(), 2);
    assert_ne!(rows2[0], rows2[1]);
}

#[tokio::test]
async fn names_are_case_insensitive_validated_and_listed_in_pages() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[]);
    put_secret(&e, "org", "tok", "a").await;
    put_secret(&e, "org", "TOK", "b").await;
    assert_eq!(e.list_secrets(pb::ListSecretsRequest { scope: "org".into(), ..Default::default() }).await.unwrap().secrets.len(), 1);
    for bad in ["1A", "A-B", "", &"A".repeat(65)] {
        let r = e.put_secret(pb::PutSecretRequest { scope: "org".into(), name: bad.into(), value: "v".into() }, "o").await;
        assert!(matches!(r, Err(Error::Invalid(_))), "{bad}");
    }
    assert!(matches!(e.put_secret(pb::PutSecretRequest { scope: "team:x".into(), name: "A".into(), value: "v".into() }, "o").await, Err(Error::Invalid(_))));
    assert!(matches!(e.put_secret(pb::PutSecretRequest { scope: "org".into(), name: "A".into(), value: String::new() }, "o").await, Err(Error::Invalid(_))));
    for n in ["A1", "A2", "A3", "B1"] {
        put_var(&e, "org", n, "v").await;
    }
    let p1 = e.list_variables(pb::ListVariablesRequest { scope: "org".into(), query: "a".into(), page: Some(pb::Page { size: 2, after: String::new() }) }).await.unwrap();
    assert_eq!(p1.variables.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["A1", "A2"]);
    let info = p1.page.unwrap();
    assert_eq!(info.total, 3);
    assert!(!info.next.is_empty());
    let p2 = e.list_variables(pb::ListVariablesRequest { scope: "org".into(), query: "a".into(), page: Some(pb::Page { size: 2, after: info.next }) }).await.unwrap();
    assert_eq!(p2.variables.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["A3"]);
    assert!(p2.page.unwrap().next.is_empty());
    assert!(matches!(e.delete_variable("org", "NOPE", "o").await, Err(Error::NotFound(_))));
    assert!(matches!(e.delete_secret("org", "NOPE", "o").await, Err(Error::NotFound(_))));
}

#[tokio::test]
async fn list_scopes_shows_every_scope_with_a_saved_value_even_when_its_pipeline_does_not_exist() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[]);
    // the empty store still offers the organisation
    let none = e.list_scopes().await.unwrap();
    assert_eq!(none.scopes.len(), 1);
    assert_eq!((none.scopes[0].scope.as_str(), none.scopes[0].exists, none.scopes[0].secrets, none.scopes[0].variables), ("org", true, 0, 0));
    assert!(none.store_ready);
    // the SMTP case of issue #36: values saved for a pipeline that was never created
    put_secret(&e, "pipeline:posv3-config", "SMTP_PASSWORD", PLAIN).await;
    for (n, v) in [("SMTP_HOST", "smtp.example.com"), ("SMTP_PORT", "465"), ("SMTP_CRYPTO", "ssl"), ("SMTP_USER", "hello"), ("SMTP_FROM", "hello@example.com")] {
        put_var(&e, "pipeline:posv3-config", n, v).await;
    }
    put_var(&e, "org", "REGION", "manila").await;
    put_secret(&e, "repo:ghost/app", "TOK", "x").await;
    // a saved repo pipeline: it exists, and so does its repository
    e.put_pipeline(
        pb::PutPipelineRequest {
            yaml: "name: u\nsteps:\n  r:\n    run: echo hi\n".into(),
            source: pb::PipelineSource::Repo as i32,
            repo: "Acme/App".into(),
            path: ".flow/u.yml".into(),
            ..Default::default()
        },
        "owner",
    )
    .await
    .unwrap();
    put_var(&e, "pipeline:u", "LEVEL", "1").await;
    put_var(&e, "repo:acme/app", "A", "1").await;
    let l = e.list_scopes().await.unwrap();
    let get = |s: &str| l.scopes.iter().find(|x| x.scope == s).unwrap_or_else(|| panic!("{s} missing: {:?}", l.scopes));
    let smtp = get("pipeline:posv3-config");
    assert_eq!((smtp.secrets, smtp.variables, smtp.exists), (1, 5, false));
    assert_eq!((get("org").secrets, get("org").variables, get("org").exists), (0, 1, true));
    assert_eq!((get("pipeline:u").variables, get("pipeline:u").exists), (1, true));
    assert_eq!((get("repo:acme/app").variables, get("repo:acme/app").exists), (1, true));
    // a repository nothing in Flow knows about is marked, not hidden
    assert_eq!((get("repo:ghost/app").secrets, get("repo:ghost/app").exists), (1, false));
    // sorted by scope, and the response never carries a value
    let names: Vec<_> = l.scopes.iter().map(|s| s.scope.clone()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
    assert!(!format!("{l:?}").contains(PLAIN));
}
