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
const READER: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
const EXACT: &str = "1111111111111111111111111111111111111111111111111111111111111111";

async fn start() -> (SocketAddr, tempfile::TempDir) {
    let (addr, dir, _) = start_engine().await;
    (addr, dir)
}

async fn start_engine() -> (SocketAddr, tempfile::TempDir, Arc<Engine>) {
    start_guarded(serve::unix_guard).await
}

/// As `start_engine`, with the router wrapped the way a listener is (`serve::public_guard` for the public one).
async fn start_guarded(wrap: fn(axum::Router) -> axum::Router) -> (SocketAddr, tempfile::TempDir, Arc<Engine>) {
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
            t("reader", READER, &["secret.get:group/headscale-oidc/*"]),
            t("exact", EXACT, &["secret.get:org/deploy_key"]),
            t("store", STORE, &["dispatch:store*", "secret.put:group:store-admin/store_operator_token", "secret.put:group:loose/*"]),
        ],
        ticket: vec![],
    };
    let engine = Engine::open(Config { db: dir.path().join("flow.sqlite"), secret_key: Some(SecretKey::from_bytes([3; 32])), ..Config::default() }).unwrap();
    let built = build(flow, &apps, Arc::clone(&engine)).await.unwrap();
    engine.start();
    let router = wrap(serve::split(Some(serve::grpc_router(&built.app)), serve::http_router(built.app.clone(), built.compat.clone())));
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

// ---- Secrets by path (radiance-flow#41) --------------------------------------------------------------------------

const HP: &str = "group/headscale-oidc/HEADPLANE_OIDC_SECRET";
const HS: &str = "group/headscale-oidc/HEADSCALE_OIDC_SECRET";

async fn rest(addr: SocketAddr, path: &str, token: &str) -> (u16, String) {
    let r = reqwest::Client::new().get(format!("http://{addr}/v1/secrets/{path}")).bearer_auth(token).send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

async fn audit(addr: SocketAddr, want: &str) -> String {
    for _ in 0..40 {
        let r = reqwest::Client::new()
            .post(format!("http://{addr}/radiance.flow.v1.Admin/Audit"))
            .bearer_auth(ADMIN)
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        let text = r.text().await.unwrap();
        if text.contains(want) {
            return text;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the audit log never had {want}");
}

/// The groups, four secrets, and a variable that must never be read through a path.
async fn seed(addr: SocketAddr) {
    for g in ["headscale-oidc", "other"] {
        assert_eq!(call(addr, "PutGroup", ADMIN, &format!(r#"{{"name":"{g}"}}"#)).await.0, 200);
    }
    for (scope, name, value) in [
        ("group:headscale-oidc", "HEADPLANE_OIDC_SECRET", NEEDLE),
        ("group:headscale-oidc", "HEADSCALE_OIDC_SECRET", "second-value-77"),
        ("group:other", "HEADPLANE_OIDC_SECRET", "other-value-88"),
        ("org", "DEPLOY_KEY", "deploy-value-99"),
    ] {
        let b = format!(r#"{{"scope":"{scope}","name":"{name}","value":"{value}"}}"#);
        assert_eq!(call(addr, "PutSecret", ADMIN, &b).await.0, 200);
    }
    assert_eq!(call(addr, "PutVariable", ADMIN, r#"{"scope":"group:headscale-oidc","name":"PLAIN","value":"plain"}"#).await.0, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_reads_exactly_the_paths_its_secret_get_scope_names() {
    let (addr, _dir, _e) = start_engine().await;
    seed(addr).await;
    // allowed path (prefix glob): the value, version and times, as plain JSON
    let (st, body) = rest(addr, HP, READER).await;
    assert_eq!(st, 200, "{body}");
    let j: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!((j["path"].as_str(), j["value"].as_str()), (Some(HP), Some(NEEDLE)));
    assert!(j["version"].as_i64().unwrap() > 0 && j["updated_at"].as_i64().unwrap() > 0, "{body}");
    // the second name under the same prefix, and the name in lower case (names compare in capitals)
    assert!(rest(addr, HS, READER).await.1.contains("second-value-77"));
    let (st, body) = rest(addr, "group/headscale-oidc/headplane_oidc_secret", READER).await;
    assert!(st == 200 && body.contains(HP), "{body}");
    // a wrong path: another group with the same name, another scope, the org
    for path in ["group/other/HEADPLANE_OIDC_SECRET", "org/DEPLOY_KEY", "group/headscale-oidc-x/A", "repo/acme/app/T"] {
        let (st, body) = rest(addr, path, READER).await;
        assert_eq!(st, 403, "{path}: {body}");
        assert!(!body.contains("other-value-88") && !body.contains("deploy-value-99"), "{body}");
    }
    // 403 also for a path that does not exist (a probe learns nothing); 404 only inside the allowed prefix
    assert_eq!(rest(addr, "group/nope/A", READER).await.0, 403);
    assert_eq!(rest(addr, "group/headscale-oidc/MISSING", READER).await.0, 404);
    // an exact scope reads that one path (any case) and nothing near it
    assert!(rest(addr, "org/deploy_key", EXACT).await.1.contains("deploy-value-99"));
    assert_eq!(rest(addr, "org/DEPLOY_KEY2", EXACT).await.0, 403);
    assert_eq!(rest(addr, HP, EXACT).await.0, 403);
    // admin does NOT imply it, nor does monitor, nor an app token without the scope
    for token in [ADMIN, STAFF, APP, STORE] {
        let (st, body) = rest(addr, HP, token).await;
        assert_eq!(st, 403, "{body}");
        assert!(!body.contains(NEEDLE));
    }
    // no token / an unknown token
    assert_eq!(rest(addr, HP, "nope").await.0, 401);
    assert_eq!(reqwest::Client::new().get(format!("http://{addr}/v1/secrets/{HP}")).send().await.unwrap().status().as_u16(), 401);
    // malformed paths are 400, never guessed
    for path in ["group/headscale-oidc", "group//A", "nope/x/A", "group/headscale-oidc/1BAD", "group/headscale-oidc/A/B"] {
        assert_eq!(rest(addr, path, READER).await.0, 400, "{path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn names_are_listed_by_prefix_without_values_and_only_the_readable_ones() {
    let (addr, _dir, _e) = start_engine().await;
    seed(addr).await;
    let (st, body) = rest(addr, "group/headscale-oidc/", READER).await;
    assert_eq!(st, 200, "{body}");
    let j: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(j["prefix"], "group/headscale-oidc/");
    assert_eq!(j["names"], serde_json::json!(["HEADPLANE_OIDC_SECRET", "HEADSCALE_OIDC_SECRET"]), "{body}");
    assert_eq!(j["paths"], serde_json::json!([HP, HS]));
    assert!(!body.contains(NEEDLE) && !body.contains("second-value-77") && !body.contains("PLAIN"), "{body}");
    // a token only sees the names its scopes allow: the exact one gets its one name in the org, nothing elsewhere
    let (st, body) = rest(addr, "org/", EXACT).await;
    assert!(st == 200 && body.contains(r#""names":["DEPLOY_KEY"]"#), "{body}");
    let (st, body) = rest(addr, "group/headscale-oidc/", EXACT).await;
    assert!(st == 200 && body.contains(r#""names":[]"#), "{body}");
    // admin and staff, with no secret.get, may not list either; a bad prefix is a 400
    for token in [ADMIN, STAFF, APP] {
        assert_eq!(rest(addr, "group/headscale-oidc/", token).await.0, 403);
    }
    assert_eq!(rest(addr, "group/", READER).await.0, 400);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rpc_answers_the_same_over_connect_json_and_grpc() {
    let (addr, _dir, _e) = start_engine().await;
    seed(addr).await;
    let body = format!(r#"{{"path":"{HP}"}}"#);
    let (st, text) = call(addr, "GetSecretValue", READER, &body).await;
    assert!(st == 200 && text.contains(NEEDLE) && text.contains(HP), "{text}");
    assert_eq!(call(addr, "GetSecretValue", ADMIN, &body).await.0, 403);
    assert_eq!(call(addr, "GetSecretValue", READER, r#"{"path":"group/other/HEADPLANE_OIDC_SECRET"}"#).await.0, 403);
    assert_eq!(call(addr, "GetSecretValue", READER, r#"{"path":"nope"}"#).await.0, 400);
    let (st, text) = call(addr, "ListSecretNames", READER, r#"{"prefix":"group/headscale-oidc/"}"#).await;
    assert!(st == 200 && text.contains("HEADSCALE_OIDC_SECRET") && !text.contains(NEEDLE), "{text}");
    // gRPC
    let ch = tonic::transport::Endpoint::from_shared(format!("http://{addr}")).unwrap().connect().await.unwrap();
    let mut c = pb::secrets_client::SecretsClient::new(ch);
    let with = |token: &str| {
        let mut r = tonic::Request::new(pb::GetSecretValueRequest { path: HP.into() });
        r.metadata_mut().insert("authorization", MetadataValue::try_from(format!("Bearer {token}")).unwrap());
        r
    };
    let v = c.get_secret_value(with(READER)).await.unwrap().into_inner();
    assert_eq!((v.path.as_str(), v.value.as_str()), (HP, NEEDLE));
    assert!(v.version > 0);
    assert_eq!(c.get_secret_value(with(ADMIN)).await.unwrap_err().code(), tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_public_listener_answers_404_to_every_way_of_reading_a_secret() {
    let (addr, _dir, _e) = start_guarded(serve::public_guard).await;
    // saving and listing still work there; reading a value does not, even with the right token
    assert_eq!(call(addr, "PutGroup", ADMIN, r#"{"name":"headscale-oidc"}"#).await.0, 200);
    let put = format!(r#"{{"scope":"group:headscale-oidc","name":"HEADPLANE_OIDC_SECRET","value":"{NEEDLE}"}}"#);
    assert_eq!(call(addr, "PutSecret", ADMIN, &put).await.0, 200);
    assert_eq!(call(addr, "ListSecrets", STAFF, r#"{"scope":"group:headscale-oidc"}"#).await.0, 200);
    for (path, body) in [("Secrets/GetSecretValue", format!(r#"{{"path":"{HP}"}}"#)), ("Secrets/ListSecretNames", r#"{"prefix":"group/headscale-oidc/"}"#.into())] {
        for prefix in ["radiance.flow.v1.", ""] {
            let r = reqwest::Client::new()
                .post(format!("http://{addr}/{prefix}{path}"))
                .bearer_auth(READER)
                .header("Content-Type", "application/json")
                .body(body.clone())
                .send()
                .await
                .unwrap();
            assert_eq!(r.status().as_u16(), 404, "{prefix}{path}");
            assert!(!r.text().await.unwrap().contains(NEEDLE));
        }
    }
    for p in [HP, "group/headscale-oidc/", "x"] {
        let (st, body) = rest(addr, p, READER).await;
        assert_eq!((st, body.contains(NEEDLE)), (404, false), "{p}");
    }
    // and over gRPC
    let ch = tonic::transport::Endpoint::from_shared(format!("http://{addr}")).unwrap().connect().await.unwrap();
    let mut r = tonic::Request::new(pb::GetSecretValueRequest { path: HP.into() });
    r.metadata_mut().insert("authorization", MetadataValue::try_from(format!("Bearer {READER}")).unwrap());
    assert!(pb::secrets_client::SecretsClient::new(ch).get_secret_value(r).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mesh_listener_answers_the_mesh_and_this_machine_only() {
    use std::net::IpAddr;
    let on = |s: &str| serve::on_mesh(s.parse::<IpAddr>().unwrap());
    assert!(on("100.64.0.1") && on("100.115.18.3") && on("100.127.255.254") && on("fd7a:115c:a1e0::1") && on("::ffff:100.64.0.2"));
    // loopback is NOT the mesh: a proxy on this machine looks like 127.0.0.1 whoever it forwards for
    assert!(!on("127.0.0.1") && !on("::1") && !on("::ffff:127.0.0.1"));
    assert!(!on("100.63.255.255") && !on("100.128.0.1") && !on("8.8.8.8") && !on("192.168.1.5") && !on("2001:db8::1") && !on("::ffff:8.8.8.8"));
    // a request from loopback through the mesh listener (what a local proxy of public traffic is) is refused
    let (addr, _dir, _e) = start_guarded(serve::mesh_guard).await;
    seed(addr).await;
    assert_eq!(rest(addr, HP, READER).await.0, 404);
    assert_eq!(call(addr, "GetSecretValue", READER, &format!(r#"{{"path":"{HP}"}}"#)).await.0, 404);
    // ...while ordinary calls on it still work
    assert_eq!(call(addr, "ListSecrets", STAFF, r#"{"scope":"org"}"#).await.0, 200);
}

/// The guards in isolation, with the caller's address put in by hand: the mesh address is answered, loopback and the
/// internet are not on the mesh listener, nobody on the public one, and the unix socket (no address) always.
#[tokio::test]
async fn the_guards_decide_by_listener_and_address() {
    use tower::ServiceExt;
    let stub = || axum::Router::new().fallback(|| async { "inner" });
    let status = |g: fn(axum::Router) -> axum::Router, peer: Option<&str>, path: &str| {
        let router = g(stub());
        let mut req = axum::http::Request::builder().uri(path).body(axum::body::Body::empty()).unwrap();
        if let Some(p) = peer {
            req.extensions_mut().insert(axum::extract::ConnectInfo(format!("{p}:5555").parse::<SocketAddr>().unwrap()));
        }
        async move { router.oneshot(req).await.unwrap().status().as_u16() }
    };
    let rest_path = format!("/v1/secrets/{HP}");
    let rpc = "/radiance.flow.v1.Secrets/GetSecretValue";
    for path in [rest_path.as_str(), rpc] {
        assert_eq!(status(serve::mesh_guard, Some("100.64.0.5"), path).await, 200, "mesh {path}");
        assert_eq!(status(serve::mesh_guard, Some("127.0.0.1"), path).await, 404, "loopback {path}");
        assert_eq!(status(serve::mesh_guard, Some("8.8.8.8"), path).await, 404, "internet {path}");
        assert_eq!(status(serve::mesh_guard, None, path).await, 404, "no address {path}");
        assert_eq!(status(serve::public_guard, Some("100.64.0.5"), path).await, 404, "public {path}");
        assert_eq!(status(serve::public_guard, Some("127.0.0.1"), path).await, 404, "public proxy {path}");
        assert_eq!(status(serve::unix_guard, None, path).await, 200, "unix {path}");
    }
    // everything else is untouched on every listener
    for g in [serve::public_guard, serve::mesh_guard, serve::unix_guard] {
        assert_eq!(status(g, Some("8.8.8.8"), "/radiance.flow.v1.Secrets/ListSecrets").await, 200);
        assert_eq!(status(g, Some("8.8.8.8"), "/_flow/health").await, 200);
    }
}

/// Every spelling of the read that the router could still dispatch, or that a proxy might normalise into one.
#[tokio::test]
async fn odd_spellings_of_a_secret_read_never_get_past_the_public_guard() {
    use tower::ServiceExt;
    let shapes = [
        "/radiance.flow.v1.Secrets/GetSecretValue",
        "/Secrets/GetSecretValue",
        "/radiance.flow.v1.radiance.flow.v1.Secrets/GetSecretValue",
        "/radiance.flow.v1.radiance.flow.v1.radiance.flow.v1.Secrets/ListSecretNames",
        "//Secrets/GetSecretValue",
        "///radiance.flow.v1.Secrets/GetSecretValue",
        "/radiance.flow.v1.Secrets%2FGetSecretValue",
        "/radiance.flow.v1.Secrets%2fListSecretNames",
        "/radiance.flow.v1.Secrets%252FGetSecretValue",
        "/%53ecrets/GetSecretValue",
        "/radiance.flow.v1.SECRETS/GETSECRETVALUE",
        "/radiance.flow.v1.secrets/getsecretvalue",
        "/radiance.flow.v1.Secrets%5CGetSecretValue",
        "/v1/secrets",
        "/v1/secrets/",
        "/v1/secrets/group/headscale-oidc/",
        "/v1//secrets/x",
        "/v1%2Fsecrets/x",
        "/%76%31/secrets/x",
        "/V1/SECRETS/x",
    ];
    for path in shapes {
        assert!(serve::is_secret_read(path), "{path} must count as a secret read");
        let router = serve::public_guard(axum::Router::new().fallback(|| async { "inner" }));
        let req = axum::http::Request::builder().uri(path).body(axum::body::Body::empty()).unwrap();
        assert_eq!(router.oneshot(req).await.unwrap().status().as_u16(), 404, "{path}");
    }
    for path in ["/radiance.flow.v1.Secrets/ListSecrets", "/radiance.flow.v1.Secrets/PutSecret", "/_flow/health", "/ws", "/hooks/abc", "/v1/other"] {
        assert!(!serve::is_secret_read(path), "{path} is not a secret read");
    }
    // the router itself and the guard agree on the method: one function names it
    assert_eq!(radiance_flow_server::connect::method_name("//radiance.flow.v1.radiance.flow.v1.Secrets/GetSecretValue"), "Secrets/GetSecretValue");
}

/// A request that somehow got past the path guard on a listener that may not read secrets is still refused inside
/// the API (it checks which listener carried the request, not the path).
fn force_public(inner: axum::Router) -> axum::Router {
    use tower::ServiceExt;
    axum::Router::new().fallback_service(tower::service_fn(move |req: axum::http::Request<axum::body::Body>| {
        let inner = inner.clone();
        async move { Ok::<_, std::convert::Infallible>(serve::REACH.scope(serve::Reach::Public, inner.oneshot(req)).await.unwrap()) }
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_api_refuses_a_read_that_came_in_on_the_wrong_listener() {
    let (addr, _dir, _e) = start_guarded(force_public).await;
    seed(addr).await;
    // no path guard here, but the request is marked public: every way of asking is refused with the right token
    let (st, body) = rest(addr, HP, READER).await;
    assert_eq!((st, body.contains(NEEDLE)), (404, false));
    assert_eq!(rest(addr, "group/headscale-oidc/", READER).await.0, 404);
    let (st, body) = call(addr, "GetSecretValue", READER, &format!(r#"{{"path":"{HP}"}}"#)).await;
    assert_eq!((st, body.contains(NEEDLE)), (404, false));
    assert_eq!(call(addr, "ListSecretNames", READER, r#"{"prefix":"group/headscale-oidc/"}"#).await.0, 404);
    let ch = tonic::transport::Endpoint::from_shared(format!("http://{addr}")).unwrap().connect().await.unwrap();
    let mut r = tonic::Request::new(pb::GetSecretValueRequest { path: HP.into() });
    r.metadata_mut().insert("authorization", MetadataValue::try_from(format!("Bearer {READER}")).unwrap());
    assert_eq!(pb::secrets_client::SecretsClient::new(ch).get_secret_value(r).await.unwrap_err().code(), tonic::Code::NotFound);
    // an unmarked request (no listener wrapper at all) is refused too: unset means no
    let (addr2, _d2, _e2) = start_guarded(|r| r).await;
    seed(addr2).await;
    assert_eq!(rest(addr2, HP, READER).await.0, 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_read_is_audited_with_path_token_and_address_and_never_the_value() {
    let (addr, _dir, _e) = start_engine().await;
    seed(addr).await;
    assert_eq!(rest(addr, HP, READER).await.0, 200);
    assert_eq!(rest(addr, "group/headscale-oidc/", READER).await.0, 200);
    assert_eq!(rest(addr, "group/other/HEADPLANE_OIDC_SECRET", READER).await.0, 403);
    audit(addr, "secret.read.denied").await;
    audit(addr, "secret.list").await;
    let log = audit(addr, "\"secret.read\"").await;
    assert!(log.contains(HP) && log.contains("reader:reader") && log.contains("127.0.0.1"), "{log}");
    assert!(log.contains("group/other/HEADPLANE_OIDC_SECRET"), "the refused read is audited too: {log}");
    for value in [NEEDLE, "second-value-77", "other-value-88", "deploy-value-99"] {
        assert!(!log.contains(value), "a value reached the audit log: {value}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_that_reads_too_often_is_slowed_down() {
    let (addr, _dir, _e) = start_engine().await;
    seed(addr).await;
    let mut last = 0;
    for _ in 0..70 {
        last = rest(addr, HP, READER).await.0;
        if last != 200 {
            break;
        }
    }
    assert_eq!(last, 429);
    // another token has its own bucket
    assert_eq!(rest(addr, "org/DEPLOY_KEY", EXACT).await.0, 200);
}

#[derive(Clone, Default)]
struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
    type Writer = Sink;
    fn make_writer(&'a self) -> Sink {
        self.clone()
    }
}

/// Everything tracing printed while secrets were saved, read, refused and listed holds no value (this test owns the
/// process-wide subscriber in this file).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn values_never_reach_the_logs() {
    let sink = Sink::default();
    tracing::subscriber::set_global_default(tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(sink.clone()).finish()).unwrap();
    let (addr, _dir, _e) = start_engine().await;
    seed(addr).await;
    for (path, token) in [(HP, READER), (HS, READER), (HP, ADMIN), ("group/headscale-oidc/MISSING", READER), ("group/headscale-oidc/", READER), ("nope", READER)] {
        rest(addr, path, token).await;
    }
    call(addr, "GetSecretValue", READER, &format!(r#"{{"path":"{HP}"}}"#)).await;
    audit(addr, "secret.read").await;
    let logged = String::from_utf8_lossy(&sink.0.lock().unwrap()).to_string();
    for value in [NEEDLE, "second-value-77", "other-value-88", "deploy-value-99"] {
        assert!(!logged.contains(value), "a value reached the tracing output: {value}");
    }
}
