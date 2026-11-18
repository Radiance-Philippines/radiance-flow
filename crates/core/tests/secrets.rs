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

// ---- variable groups (#29) ----

/// A pull request pipeline `u` linking `groups`: the secret goes in a `uses` step's env (allowed there), the variable in `with`.
fn gpipe(groups: &str) -> String {
    format!(
        "name: u\ngroups: {groups}\non: {{ pull_request: {{ branches: [main] }} }}\nsteps:\n  c:\n    uses: checkout\n    env: {{ TOK: \"${{{{ secrets.tok }}}}\" }}\n    with: {{ repo: \"${{{{ source.repo }}}}\", sha: \"${{{{ source.sha }}}}\", note: \"${{{{ vars.LEVEL }}}}\" }}\n"
    )
}

async fn group(e: &Arc<Engine>, name: &str) {
    e.put_group(pb::PutGroupRequest { name: name.into(), description: format!("the {name} group") }, "owner").await.unwrap();
}

#[tokio::test]
async fn groups_are_created_edited_listed_and_only_a_group_that_exists_takes_values() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[]);
    // a value cannot go into a group that was never made
    let r = e.put_variable(pb::PutVariableRequest { scope: "group:smtp-hello".into(), name: "A".into(), value: "1".into() }, "owner").await;
    assert!(matches!(r, Err(Error::NotFound(ref m)) if m.contains("smtp-hello")), "{r:?}");
    let r = e.put_secret(pb::PutSecretRequest { scope: "group:smtp-hello".into(), name: "A".into(), value: "1".into() }, "owner").await;
    assert!(matches!(r, Err(Error::NotFound(_))), "{r:?}");
    // names are checked
    for bad in ["", "Smtp", "1a", "a_b", "a b", &"a".repeat(65)] {
        let r = e.put_group(pb::PutGroupRequest { name: bad.into(), description: String::new() }, "owner").await;
        assert!(matches!(r, Err(Error::Invalid(_))), "{bad}");
    }
    assert!(matches!(e.put_group(pb::PutGroupRequest { name: "a".into(), description: "x".repeat(501) }, "owner").await, Err(Error::Invalid(_))));
    assert!(matches!(e.put_variable(pb::PutVariableRequest { scope: "group:Bad".into(), name: "A".into(), value: "1".into() }, "owner").await, Err(Error::Invalid(_))));
    // create, then edit the description
    let g = e.put_group(pb::PutGroupRequest { name: "smtp-hello".into(), description: "  hello@ mail  ".into() }, "dran").await.unwrap();
    assert_eq!((g.name.as_str(), g.description.as_str(), g.created_by.as_str(), g.secrets, g.variables), ("smtp-hello", "hello@ mail", "dran", 0, 0));
    put_secret(&e, "group:smtp-hello", "SMTP_PASSWORD", PLAIN).await;
    put_var(&e, "group:smtp-hello", "SMTP_HOST", "smtp.example.com").await;
    put_var(&e, "group:smtp-hello", "SMTP_PORT", "465").await;
    let g2 = e.put_group(pb::PutGroupRequest { name: "smtp-hello".into(), description: "edited".into() }, "owner").await.unwrap();
    assert_eq!((g2.description.as_str(), g2.secrets, g2.variables, g2.created_by.as_str(), g2.updated_by.as_str()), ("edited", 1, 2, "dran", "owner"));
    group(&e, "other").await;
    // the list is paged and searchable, and carries no value
    let all = e.list_groups(pb::ListGroupsRequest::default()).await.unwrap();
    assert_eq!(all.groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["other", "smtp-hello"]);
    assert_eq!(all.page.unwrap().total, 2);
    let p1 = e.list_groups(pb::ListGroupsRequest { page: Some(pb::Page { size: 1, after: String::new() }), ..Default::default() }).await.unwrap();
    assert_eq!((p1.groups.len(), p1.page.as_ref().unwrap().next.as_str()), (1, "other"));
    let q = e.list_groups(pb::ListGroupsRequest { query: "EDIT".into(), ..Default::default() }).await.unwrap();
    assert_eq!(q.groups.len(), 1);
    assert!(!format!("{q:?}").contains(PLAIN));
    // the values are listed through the ordinary calls, with the group scope
    let l = e.list_secrets(pb::ListSecretsRequest { scope: "group:smtp-hello".into(), ..Default::default() }).await.unwrap();
    assert_eq!(l.secrets.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["SMTP_PASSWORD"]);
    // the scope list shows groups, also an empty one
    let sc = e.list_scopes().await.unwrap();
    let get = |s: &str| sc.scopes.iter().find(|x| x.scope == s).unwrap_or_else(|| panic!("{s} missing"));
    assert_eq!((get("group:smtp-hello").secrets, get("group:smtp-hello").variables, get("group:smtp-hello").exists), (1, 2, true));
    assert_eq!((get("group:other").secrets, get("group:other").exists), (0, true));
    // the audit log names the group and never a value
    e.store.write(|_| Ok(())).await.unwrap();
    let audit = e.audit_list(pb::AuditRequest::default()).await.unwrap();
    let actions: Vec<_> = audit.entries.iter().map(|a| (a.action.as_str(), a.target.as_str())).collect();
    for want in [("group.create", "smtp-hello"), ("group.update", "smtp-hello"), ("secret.create", "group:smtp-hello SMTP_PASSWORD")] {
        assert!(actions.contains(&want), "{want:?} not in {actions:?}");
    }
    assert!(!format!("{audit:?}").contains(PLAIN));
}

#[tokio::test]
async fn a_group_secret_is_sealed_under_group_name_aad_and_does_not_open_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[]);
    group(&e, "smtp-hello").await;
    put_secret(&e, "group:smtp-hello", "SMTP_PASSWORD", PLAIN).await;
    let (ct, nonce): (Vec<u8>, Vec<u8>) = e
        .store
        .read(|c| c.query_row("SELECT ciphertext, nonce FROM secrets WHERE scope = 'group:smtp-hello'", [], |r| Ok((r.get(0)?, r.get(1)?))))
        .await
        .unwrap();
    let k = SecretKey::from_bytes([1; 32]);
    assert_eq!(k.open("group:smtp-hello", "SMTP_PASSWORD", &ct, &nonce).unwrap(), PLAIN);
    assert!(k.open("pipeline:posv3-config", "SMTP_PASSWORD", &ct, &nonce).is_err());
    assert!(k.open("group:smtp-hello", "OTHER", &ct, &nonce).is_err());
}

#[tokio::test]
async fn precedence_pipeline_repo_then_groups_in_the_order_listed_then_org_then_flow_toml() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[("tok", "from-toml")]);
    let mut line = runner(&e, "t", &["default"], 16).await;
    group(&e, "first").await;
    group(&e, "second").await;
    put_var(&e, "org", "LEVEL", "org").await;
    let both = gpipe("[first, second]");
    let tok = |v: &serde_json::Value| v["env"]["TOK"].as_str().unwrap().to_string();
    let note = |v: &serde_json::Value| v["with"]["note"].as_str().map(str::to_string);

    start(&e, &both, 1).await;
    assert_eq!(tok(&payload_of(&e, &mut line).await), "from-toml");
    put_secret(&e, "org", "TOK", "from-org").await;
    start(&e, &both, 2).await;
    let p = payload_of(&e, &mut line).await;
    assert_eq!((tok(&p).as_str(), note(&p).as_deref()), ("from-org", Some("org")));
    // a linked group beats the organisation
    put_secret(&e, "group:second", "TOK", "from-second").await;
    put_var(&e, "group:second", "LEVEL", "second").await;
    start(&e, &both, 3).await;
    let p = payload_of(&e, &mut line).await;
    assert_eq!((tok(&p).as_str(), note(&p).as_deref()), ("from-second", Some("second")));
    // and the earlier listed group beats the later one
    put_secret(&e, "group:first", "TOK", "from-first").await;
    put_var(&e, "group:first", "LEVEL", "first").await;
    start(&e, &both, 4).await;
    let p = payload_of(&e, &mut line).await;
    assert_eq!((tok(&p).as_str(), note(&p).as_deref()), ("from-first", Some("first")));
    // the order in the YAML decides, not the names
    start(&e, &gpipe("[second, first]"), 5).await;
    assert_eq!(tok(&payload_of(&e, &mut line).await), "from-second");
    // a group the pipeline does not link is not read
    start(&e, &gpipe("[]"), 6).await;
    assert_eq!(tok(&payload_of(&e, &mut line).await), "from-org");
    // the repository beats the groups, the pipeline beats the repository
    put_secret(&e, "repo:acme/app", "TOK", "from-repo").await;
    start(&e, &both, 7).await;
    assert_eq!(tok(&payload_of(&e, &mut line).await), "from-repo");
    put_secret(&e, "pipeline:u", "TOK", "from-pipeline").await;
    start(&e, &both, 8).await;
    assert_eq!(tok(&payload_of(&e, &mut line).await), "from-pipeline");
    // deleting those falls back down the same ladder
    e.delete_secret("pipeline:u", "TOK", "owner").await.unwrap();
    e.delete_secret("repo:acme/app", "TOK", "owner").await.unwrap();
    start(&e, &both, 9).await;
    assert_eq!(tok(&payload_of(&e, &mut line).await), "from-first");
}

#[tokio::test]
async fn an_unknown_group_fails_the_run_with_a_clear_error_and_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[]);
    let mut line = runner(&e, "t", &["default"], 16).await;
    put_secret(&e, "org", "TOK", PLAIN).await;
    group(&e, "known").await;
    let id = start(&e, &gpipe("[known, smtp-hello]"), 1).await;
    let run = e.get_run(&id).await.unwrap();
    assert_eq!(RunState::try_from(run.state).unwrap(), RunState::Failed);
    let err = run.steps.iter().map(|s| s.error.clone()).collect::<String>();
    assert!(err.contains("unknown variable group smtp-hello") && !err.contains("group known") && !err.contains(PLAIN), "{err}");
    e.pump_now().await;
    assert!(line.assignments().is_empty(), "no job may start");
    // making the group fixes the next run
    group(&e, "smtp-hello").await;
    put_var(&e, "org", "LEVEL", "org").await;
    let ok = start(&e, &gpipe("[known, smtp-hello]"), 2).await;
    assert_ne!(RunState::try_from(e.get_run(&ok).await.unwrap().state).unwrap(), RunState::Failed);
}

#[tokio::test]
async fn pull_request_runs_refuse_a_group_secret_like_any_secret_but_allow_group_variables() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[]);
    let mut line = runner(&e, "t", &["default"], 16).await;
    group(&e, "smtp-hello").await;
    put_secret(&e, "group:smtp-hello", "TOK", PLAIN).await;
    put_var(&e, "group:smtp-hello", "LEVEL", "grouped").await;
    // a `run` step may not read a secret in a pull request, wherever it came from
    let y = "name: u\ngroups: [smtp-hello]\non: { pull_request: { branches: [main] } }\nsteps:\n  r:\n    run: echo hi\n    env: { T: \"${{ secrets.tok }}\" }\n";
    let id = start(&e, y, 1).await;
    let run = e.get_run(&id).await.unwrap();
    assert_eq!(RunState::try_from(run.state).unwrap(), RunState::Failed);
    let err = run.steps.iter().map(|s| s.error.clone()).collect::<String>();
    assert!(err.contains("secrets.tok is not allowed here") && !err.contains(PLAIN), "{err}");
    // a group variable is fine
    let v = "name: u\ngroups: [smtp-hello]\non: { pull_request: { branches: [main] } }\nsteps:\n  r:\n    run: echo hi\n    env: { LVL: \"${{ vars.LEVEL }}\" }\n";
    start(&e, v, 2).await;
    assert_eq!(payload_of(&e, &mut line).await["env"]["LVL"], "grouped");
}

#[tokio::test]
async fn a_group_secret_in_a_stored_job_spec_is_a_sentinel_and_the_value_only_reaches_the_runner() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[]);
    let mut line = runner(&e, "t", &["default"], 16).await;
    group(&e, "smtp-hello").await;
    put_secret(&e, "group:smtp-hello", "TOK", PLAIN).await;
    put_var(&e, "org", "LEVEL", "org").await;
    start(&e, &gpipe("[smtp-hello]"), 1).await;
    // what the runner is handed has the value
    assert_eq!(payload_of(&e, &mut line).await["env"]["TOK"], PLAIN);
    // what the database holds does not: the job's spec carries the sentinel for TOK, never the value
    let specs: Vec<Vec<u8>> = e.store.read(|c| c.prepare("SELECT spec FROM jobs")?.query_map([], |r| r.get(0))?.collect()).await.unwrap();
    assert_eq!(specs.len(), 1);
    let sentinel = radiance_flow_core::mask::sentinel("TOK");
    assert!(specs[0].windows(sentinel.len()).any(|w| w == sentinel.as_bytes()), "the stored spec has the sentinel");
    assert!(!specs[0].windows(PLAIN.len()).any(|w| w == PLAIN.as_bytes()), "the stored spec must not have the value");
    // the run's stored YAML snapshot never has it either
    let yamls: Vec<String> = e.store.read(|c| c.prepare("SELECT yaml FROM pipeline_runs")?.query_map([], |r| r.get(0))?.collect()).await.unwrap();
    assert!(yamls.iter().all(|y| !y.contains(PLAIN)));
}

#[tokio::test]
async fn deleting_a_group_is_refused_while_a_pipeline_links_it_and_names_the_pipelines() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), Some(1), &[]);
    group(&e, "smtp-hello").await;
    put_secret(&e, "group:smtp-hello", "TOK", PLAIN).await;
    for name in ["mailer", "alerts"] {
        let yaml = format!("name: {name}\ngroups: [smtp-hello]\nsteps:\n  r:\n    run: echo hi\n");
        e.put_pipeline(pb::PutPipelineRequest { yaml, ..Default::default() }, "owner").await.unwrap();
    }
    e.put_pipeline(pb::PutPipelineRequest { yaml: "name: other\nsteps:\n  r:\n    run: echo hi\n".into(), ..Default::default() }, "owner").await.unwrap();
    let g = e.list_groups(pb::ListGroupsRequest::default()).await.unwrap().groups.remove(0);
    assert_eq!(g.used_by, ["alerts", "mailer"]);
    let err = e.delete_group("smtp-hello", "owner").await.unwrap_err();
    assert!(matches!(err, Error::Precondition(_)), "{err:?}");
    let text = err.to_string();
    assert!(text.contains("alerts, mailer") && !text.contains(PLAIN), "{text}");
    // still there, with its value
    assert_eq!(e.list_secrets(pb::ListSecretsRequest { scope: "group:smtp-hello".into(), ..Default::default() }).await.unwrap().secrets.len(), 1);
    // unlink from both, then it goes, and its values with it
    for name in ["mailer", "alerts"] {
        let yaml = format!("name: {name}\nsteps:\n  r:\n    run: echo hi\n");
        e.put_pipeline(pb::PutPipelineRequest { yaml, ..Default::default() }, "owner").await.unwrap();
    }
    e.delete_group("smtp-hello", "owner").await.unwrap();
    assert!(e.list_groups(pb::ListGroupsRequest::default()).await.unwrap().groups.is_empty());
    let left: i64 = e.store.read(|c| c.query_row("SELECT COUNT(*) FROM secrets WHERE scope LIKE 'group:%'", [], |r| r.get(0))).await.unwrap();
    assert_eq!(left, 0);
    assert!(matches!(e.delete_group("smtp-hello", "owner").await, Err(Error::NotFound(_))));
    e.store.write(|_| Ok(())).await.unwrap();
    let audit = e.audit_list(pb::AuditRequest::default()).await.unwrap();
    assert!(audit.entries.iter().any(|a| a.action == "group.delete" && a.target == "smtp-hello"));
}

#[tokio::test]
async fn move_scope_re_encrypts_under_the_group_in_one_transaction_and_is_idempotent() {
    use radiance_flow_core::secrets::{Moved, move_scope_in_db};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("flow.sqlite");
    let key = SecretKey::from_bytes([1; 32]);
    {
        let e = open_with(dir.path(), Some(1), &[]);
        put_secret(&e, "pipeline:posv3-config", "SMTP_PASSWORD", PLAIN).await;
        for (n, v) in [("SMTP_HOST", "smtp.example.com"), ("SMTP_PORT", "465"), ("SMTP_CRYPTO", "ssl"), ("SMTP_USER", "hello"), ("SMTP_FROM", "hello@example.com")] {
            put_var(&e, "pipeline:posv3-config", n, v).await;
        }
        e.shutdown().await;
    }
    // no key: refused, and nothing changed (the transaction is rolled back)
    let err = move_scope_in_db(&db, None, "pipeline:posv3-config", "group:smtp-hello", "cli").unwrap_err();
    assert!(matches!(err, Error::Unavailable(_)), "{err:?}");
    // a wrong key: refused with no value in the message, nothing changed
    let err = move_scope_in_db(&db, Some(&SecretKey::from_bytes([9; 32])), "pipeline:posv3-config", "group:smtp-hello", "cli").unwrap_err();
    assert!(!err.to_string().contains(PLAIN), "{err}");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM secrets WHERE scope = 'pipeline:posv3-config'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1, "a failed move changes nothing");
    let groups: i64 = conn.query_row("SELECT COUNT(*) FROM variable_groups", [], |r| r.get(0)).unwrap();
    assert_eq!(groups, 0, "not even the group");
    drop(conn);
    // the real move
    let moved = move_scope_in_db(&db, Some(&key), "pipeline:posv3-config", "group:smtp-hello", "cli").unwrap();
    assert!(moved.group_created);
    assert_eq!(moved.secrets, ["SMTP_PASSWORD"]);
    assert_eq!(moved.variables, ["SMTP_CRYPTO", "SMTP_FROM", "SMTP_HOST", "SMTP_PORT", "SMTP_USER"]);
    assert!(moved.kept.is_empty());
    assert!(!format!("{moved:?}").contains(PLAIN));
    // the same again changes nothing
    let again = move_scope_in_db(&db, Some(&key), "pipeline:posv3-config", "group:smtp-hello", "cli").unwrap();
    assert_eq!(again, Moved::default());
    // the source is empty, the group has everything, the ciphertext opens only under the new AAD
    let conn = rusqlite::Connection::open(&db).unwrap();
    let left: i64 = conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM secrets WHERE scope = 'pipeline:posv3-config') + (SELECT COUNT(*) FROM variables WHERE scope = 'pipeline:posv3-config')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
    let (ct, nonce): (Vec<u8>, Vec<u8>) =
        conn.query_row("SELECT ciphertext, nonce FROM secrets WHERE scope = 'group:smtp-hello'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(key.open("group:smtp-hello", "SMTP_PASSWORD", &ct, &nonce).unwrap(), PLAIN);
    assert!(key.open("pipeline:posv3-config", "SMTP_PASSWORD", &ct, &nonce).is_err());
    let audit: Vec<(String, String)> = conn
        .prepare("SELECT action, target FROM audit")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(audit.iter().any(|(a, t)| a == "secret.move" && t == "pipeline:posv3-config -> group:smtp-hello SMTP_PASSWORD"), "{audit:?}");
    assert_eq!(audit.iter().filter(|(a, _)| a == "variable.move").count(), 5);
    assert!(audit.iter().any(|(a, t)| a == "group.create" && t == "smtp-hello"));
    assert!(!format!("{audit:?}").contains(PLAIN));
    drop(conn);
    // and a pipeline that links the group reads it
    let e = open_with(dir.path(), Some(1), &[]);
    let mut line = runner(&e, "t", &["default"], 16).await;
    let y = "name: u\ngroups: [smtp-hello]\non: { pull_request: { branches: [main] } }\nsteps:\n  c:\n    uses: checkout\n    env: { TOK: \"${{ secrets.smtp_password }}\" }\n    with: { repo: \"${{ source.repo }}\", sha: \"${{ source.sha }}\", host: \"${{ vars.smtp_host }}\" }\n";
    start(&e, y, 1).await;
    let p = payload_of(&e, &mut line).await;
    assert_eq!((p["env"]["TOK"].as_str(), p["with"]["host"].as_str()), (Some(PLAIN), Some("smtp.example.com")));
    // a name that already exists in the target is left alone (never overwritten)
    put_secret(&e, "pipeline:posv3-config", "SMTP_PASSWORD", "newer-value").await;
    e.shutdown().await;
    let kept = move_scope_in_db(&db, Some(&key), "pipeline:posv3-config", "group:smtp-hello", "cli").unwrap();
    assert!(kept.secrets.is_empty());
    assert_eq!(kept.kept, ["SMTP_PASSWORD"]);
    // the same scope, or a bad scope, is refused
    assert!(matches!(move_scope_in_db(&db, Some(&key), "org", "org", "cli"), Err(Error::Invalid(_))));
    assert!(matches!(move_scope_in_db(&db, Some(&key), "org", "team:x", "cli"), Err(Error::Invalid(_))));
}
