#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
//! The Secrets service over Connect JSON and gRPC: staff (monitor) read names, only the admin scope changes, and no
//! response carries a secret's value.
use std::net::SocketAddr;
use std::sync::Arc;

use radiance_flow_core::{Config, Engine, SecretKey, pb, sha256_hex};
use radiance_flow_server::config::{AppsToml, FlowToml, TokenEntry};
use radiance_flow_server::{build, serve};
use tonic::metadata::MetadataValue;

const ADMIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const STAFF: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const APP: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const NEEDLE: &str = "needle-value-42";
const STORE: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

async fn start() -> (SocketAddr, tempfile::TempDir) {
    let (addr, dir, _) = start_engine().await;
    (addr, dir)
}

async fn start_engine() -> (SocketAddr, tempfile::TempDir, Arc<Engine>) {
    let dir = tempfile::tempdir().unwrap();
    let flow: FlowToml = toml::from_str(&format!("db = \"{}\"\n", dir.path().join("flow.sqlite").display())).unwrap();
    let t = |app: &str, tok: &str, scopes: &[&str]| TokenEntry {
        app: app.into(),
        name: app.into(),
        sha256: sha256_hex(tok),
        scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
        rate_per_min: 0,
    };
    let apps = AppsToml {
        token: vec![
            t("admin", ADMIN, &["admin"]),
            t("staff", STAFF, &["monitor"]),
            t("app", APP, &["dispatch:x*"]),
            // one secret, written in another case; and a glob, which must allow nothing
            t("store", STORE, &["dispatch:store*", "secret.put:group:store-admin/store_operator_token", "secret.put:group:loose/*"]),
        ],
        ticket: vec![],
    };
    let engine = Engine::open(Config { db: dir.path().join("flow.sqlite"), secret_key: Some(SecretKey::from_bytes([3; 32])), ..Config::default() }).unwrap();
    let built = build(flow, &apps, Arc::clone(&engine)).await.unwrap();
    engine.start();
    let router = serve::split(Some(serve::grpc_router(&built.app)), serve::http_router(built.app.clone(), built.compat.clone()));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router.into_make_service_with_connect_info::<SocketAddr>()).await });
    (addr, dir, engine)
}

async fn call(addr: SocketAddr, method: &str, token: &str, body: &str) -> (u16, String) {
    let r = reqwest::Client::new()
        .post(format!("http://{addr}/radiance.flow.v1.Secrets/{method}"))
        .bearer_auth(token)
        .header("Content-Type", "application/json")
        .header("x-flow-actor", "Dran")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_admin_changes_staff_read_names_and_values_never_come_back() {
    let (addr, _dir) = start().await;
    let put = format!(r#"{{"scope":"org","name":"deploy_key","value":"{NEEDLE}"}}"#);
    // an app token and staff may not change
    for token in [APP, STAFF] {
        assert_eq!(call(addr, "PutSecret", token, &put).await.0, 403);
        assert_eq!(call(addr, "DeleteSecret", token, r#"{"scope":"org","name":"DEPLOY_KEY"}"#).await.0, 403);
        assert_eq!(call(addr, "PutVariable", token, r#"{"scope":"org","name":"A","value":"1"}"#).await.0, 403);
        assert_eq!(call(addr, "DeleteVariable", token, r#"{"scope":"org","name":"A"}"#).await.0, 403);
    }
    assert_eq!(call(addr, "PutSecret", "nope", &put).await.0, 401);
    // an app token may not even read
    assert_eq!(call(addr, "ListSecrets", APP, r#"{"scope":"org"}"#).await.0, 403);
    // the admin saves; the answer has the name and no value
    let (st, body) = call(addr, "PutSecret", ADMIN, &put).await;
    assert_eq!(st, 200, "{body}");
    assert!(body.contains("DEPLOY_KEY") && body.contains("Dran") && !body.contains(NEEDLE), "{body}");
    assert_eq!(call(addr, "PutVariable", ADMIN, r#"{"scope":"org","name":"region","value":"manila"}"#).await.0, 200);
    // staff read names (and variables, which are not secret) but never a secret's value
    let (st, body) = call(addr, "ListSecrets", STAFF, r#"{"scope":"org"}"#).await;
    assert_eq!(st, 200);
    assert!(body.contains("DEPLOY_KEY") && body.contains("\"storeReady\":true") && !body.contains(NEEDLE), "{body}");
    let (st, body) = call(addr, "ListVariables", STAFF, r#"{"scope":"org"}"#).await;
    assert_eq!(st, 200);
    assert!(body.contains("manila"));
    // staff list the scopes with their counts (never a value); an app token may not
    let (st, body) = call(addr, "ListScopes", STAFF, "{}").await;
    assert_eq!(st, 200, "{body}");
    assert!(body.contains("\"scope\":\"org\"") && body.contains("\"secrets\":\"1\"") && !body.contains(NEEDLE), "{body}");
    assert_eq!(call(addr, "ListScopes", APP, "{}").await.0, 403);
    assert_eq!(call(addr, "ListScopes", "nope", "{}").await.0, 401);
    // a bad scope is a 400
    assert_eq!(call(addr, "ListSecrets", STAFF, r#"{"scope":"nope"}"#).await.0, 400);
    // the audit log names who and what, never the value
    let (_, audit) = {
        let r = reqwest::Client::new()
            .post(format!("http://{addr}/radiance.flow.v1.Admin/Audit"))
            .bearer_auth(ADMIN)
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        (r.status(), r.text().await.unwrap())
    };
    assert!(audit.contains("secret.create") && audit.contains("org DEPLOY_KEY") && !audit.contains(NEEDLE), "{audit}");
    assert_eq!(call(addr, "DeleteSecret", ADMIN, r#"{"scope":"org","name":"DEPLOY_KEY"}"#).await.0, 200);
    assert_eq!(call(addr, "DeleteSecret", ADMIN, r#"{"scope":"org","name":"DEPLOY_KEY"}"#).await.0, 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_is_admin_only_for_changes() {
    let (addr, _dir) = start().await;
    let ch = tonic::transport::Endpoint::from_shared(format!("http://{addr}")).unwrap().connect().await.unwrap();
    let mut c = pb::secrets_client::SecretsClient::new(ch);
    let with = |token: &str, req: pb::PutSecretRequest| {
        let mut r = tonic::Request::new(req);
        r.metadata_mut().insert("authorization", MetadataValue::try_from(format!("Bearer {token}")).unwrap());
        r
    };
    let req = || pb::PutSecretRequest { scope: "repo:Acme/App".into(), name: "T".into(), value: NEEDLE.into() };
    assert_eq!(c.put_secret(with(STAFF, req())).await.unwrap_err().code(), tonic::Code::PermissionDenied);
    let e = c.put_secret(with(ADMIN, req())).await.unwrap().into_inner();
    assert_eq!((e.scope.as_str(), e.name.as_str()), ("repo:acme/app", "T"));
}

/// GitHub's check and status links open the run page in the web app (the first `[web]` host), not the API's
/// public address (found 2026-11-18: links went to live.radianceph.com:8443/runs/…, which answers 404).
#[test]
fn status_links_point_at_the_web_app() {
    let with_web: FlowToml = toml::from_str(
        "db = \"/x/flow.sqlite\"\npublic_url = \"https://live.example:8443\"\n[web]\ndir = \"/x/web\"\nhosts = [\"flow.example\"]\nhandoff_secret_file = \"/x/handoff\"\n",
    )
    .unwrap();
    let c = with_web.engine_config().unwrap();
    assert_eq!(c.web_url, "https://flow.example");
    assert_eq!(c.public_url, "https://live.example:8443");
    let without: FlowToml = toml::from_str("db = \"/x/flow.sqlite\"\npublic_url = \"https://live.example:8443\"\n").unwrap();
    assert_eq!(without.engine_config().unwrap().web_url, "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn groups_staff_read_only_the_admin_changes_and_a_linked_group_cannot_be_deleted() {
    let (addr, _dir) = start().await;
    let put = r#"{"name":"smtp-hello","description":"hello mail"}"#;
    for token in [APP, STAFF] {
        assert_eq!(call(addr, "PutGroup", token, put).await.0, 403);
        assert_eq!(call(addr, "DeleteGroup", token, r#"{"name":"smtp-hello"}"#).await.0, 403);
    }
    assert_eq!(call(addr, "PutGroup", "nope", put).await.0, 401);
    assert_eq!(call(addr, "ListGroups", APP, "{}").await.0, 403);
    // a bad name is a 400; a value into a group that is not there is a 404
    assert_eq!(call(addr, "PutGroup", ADMIN, r#"{"name":"Bad_Name"}"#).await.0, 400);
    assert_eq!(call(addr, "PutSecret", ADMIN, &format!(r#"{{"scope":"group:smtp-hello","name":"A","value":"{NEEDLE}"}}"#)).await.0, 404);
    let (st, body) = call(addr, "PutGroup", ADMIN, put).await;
    assert_eq!(st, 200, "{body}");
    assert!(body.contains("smtp-hello") && body.contains("hello mail"), "{body}");
    assert_eq!(call(addr, "PutSecret", ADMIN, &format!(r#"{{"scope":"group:smtp-hello","name":"smtp_password","value":"{NEEDLE}"}}"#)).await.0, 200);
    assert_eq!(call(addr, "PutVariable", ADMIN, r#"{"scope":"group:smtp-hello","name":"smtp_host","value":"smtp.example.com"}"#).await.0, 200);
    // staff read the group with its counts, never a value
    let (st, body) = call(addr, "ListGroups", STAFF, "{}").await;
    assert_eq!(st, 200, "{body}");
    assert!(body.contains("smtp-hello") && body.contains("\"secrets\":\"1\"") && body.contains("\"variables\":\"1\"") && !body.contains(NEEDLE), "{body}");
    let (st, body) = call(addr, "ListSecrets", STAFF, r#"{"scope":"group:smtp-hello"}"#).await;
    assert_eq!(st, 200);
    assert!(body.contains("SMTP_PASSWORD") && !body.contains(NEEDLE), "{body}");
    // a pipeline that links it blocks the delete, and the answer names the pipeline
    let yaml = "name: mailer\\ngroups: [smtp-hello]\\nsteps:\\n  r:\\n    run: echo hi\\n";
    let r = reqwest::Client::new()
        .post(format!("http://{addr}/radiance.flow.v1.Pipelines/Put"))
        .bearer_auth(ADMIN)
        .header("Content-Type", "application/json")
        .body(format!(r#"{{"yaml":"{yaml}"}}"#))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200, "{}", r.text().await.unwrap());
    let (st, body) = call(addr, "ListGroups", STAFF, "{}").await;
    assert!(st == 200 && body.contains("\"usedBy\":[\"mailer\"]"), "{body}");
    let (st, body) = call(addr, "DeleteGroup", ADMIN, r#"{"name":"smtp-hello"}"#).await;
    assert!(st >= 400 && body.contains("mailer"), "{st} {body}");
    // the audit log has the group, never a value
    let r = reqwest::Client::new()
        .post(format!("http://{addr}/radiance.flow.v1.Admin/Audit"))
        .bearer_auth(ADMIN)
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    let audit = r.text().await.unwrap();
    assert!(audit.contains("group.create") && audit.contains("smtp-hello") && !audit.contains(NEEDLE), "{audit}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_put_scope_saves_exactly_one_secret_and_every_change_is_an_event_without_the_value() {
    let (addr, _dir, engine) = start_engine().await;
    for g in ["store-admin", "loose"] {
        assert_eq!(call(addr, "PutGroup", ADMIN, &format!(r#"{{"name":"{g}"}}"#)).await.0, 200);
    }
    // Store saves (and later replaces) its own token: no admin scope, and the answer has no value
    let put = format!(r#"{{"scope":"group:store-admin","name":"STORE_OPERATOR_TOKEN","value":"{NEEDLE}"}}"#);
    for _ in 0..2 {
        let (st, body) = call(addr, "PutSecret", STORE, &put).await;
        assert_eq!(st, 200, "{body}");
        assert!(body.contains("STORE_OPERATOR_TOKEN") && body.contains("store:store") && !body.contains(NEEDLE), "{body}");
    }
    // ...and nothing else: another name, another scope, the glob, a delete, a variable, reading names
    for (scope, name) in [("group:store-admin", "OTHER"), ("org", "STORE_OPERATOR_TOKEN"), ("group:loose", "ANY"), ("group:store-admin2", "STORE_OPERATOR_TOKEN")] {
        let body = format!(r#"{{"scope":"{scope}","name":"{name}","value":"x"}}"#);
        assert_eq!(call(addr, "PutSecret", STORE, &body).await.0, 403, "{scope} {name}");
    }
    assert_eq!(call(addr, "PutSecret", STORE, r#"{"scope":"bad scope","name":"STORE_OPERATOR_TOKEN","value":"x"}"#).await.0, 403);
    assert_eq!(call(addr, "DeleteSecret", STORE, r#"{"scope":"group:store-admin","name":"STORE_OPERATOR_TOKEN"}"#).await.0, 403);
    assert_eq!(call(addr, "PutVariable", STORE, r#"{"scope":"group:store-admin","name":"STORE_OPERATOR_TOKEN","value":"x"}"#).await.0, 403);
    assert_eq!(call(addr, "ListSecrets", STORE, r#"{"scope":"group:store-admin"}"#).await.0, 403);
    // the admin's own changes are events too
    assert_eq!(call(addr, "PutVariable", ADMIN, r#"{"scope":"group:store-admin","name":"STORE_URL","value":"https://store"}"#).await.0, 200);
    assert_eq!(call(addr, "DeleteSecret", ADMIN, r#"{"scope":"group:store-admin","name":"STORE_OPERATOR_TOKEN"}"#).await.0, 200);
    let evs = engine.read_events("flow.secrets", "group:store-admin", 0, 50).await.unwrap();
    let kinds: Vec<&str> = evs.iter().map(|e| e.r#type.as_str()).collect();
    assert_eq!(kinds, ["secret.put", "secret.put", "variable.put", "secret.delete"]);
    for e in &evs {
        let text = String::from_utf8(e.payload.clone()).unwrap();
        assert!(!text.contains(NEEDLE) && !text.contains("https://store"), "{text}");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["scope"], "group:store-admin");
        assert_eq!(e.app, "flow");
    }
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&evs[0].payload).unwrap()["by"], "store:store");
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&evs[0].payload).unwrap()["name"], "STORE_OPERATOR_TOKEN");
}
