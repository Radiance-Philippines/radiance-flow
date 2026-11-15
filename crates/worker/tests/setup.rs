#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod common;

use std::os::unix::fs::PermissionsExt;

use common::{State, serve};
use radiance_flow_worker::{Config, setup_with_code};

#[tokio::test]
async fn setup_registers_and_writes_the_token_and_a_skeleton() {
    let tmp = tempfile::tempdir().unwrap();
    let state = State::new();
    let url = serve(&state, &tmp.path().join("flow.sock"));
    let dir = tmp.path().join("etc/radiance-flow");

    setup_with_code(&url, "ribs02", &dir, "  good-code \n").await.unwrap();

    let reg = state.registered.lock()[0].clone();
    assert_eq!(reg.code, "good-code");
    assert_eq!(reg.host, "ribs02");
    assert!(!reg.version.is_empty());
    assert!(reg.job_names.is_empty());
    let token = dir.join("worker.token");
    assert_eq!(std::fs::read_to_string(&token).unwrap(), "frt_secret_token\n");
    assert_eq!(std::fs::metadata(&token).unwrap().permissions().mode() & 0o777, 0o600);
    // the skeleton is a valid worker.toml pointing at that token
    let text = std::fs::read_to_string(dir.join("worker.toml")).unwrap();
    let cfg = Config::parse(&text).unwrap();
    assert_eq!(cfg.token_file, token);
    assert_eq!(cfg.url, url);
    // the code never reaches the config
    assert!(!text.contains("good-code"));
}

#[tokio::test]
async fn setup_keeps_an_existing_worker_toml_and_sends_its_job_names() {
    let tmp = tempfile::tempdir().unwrap();
    let state = State::new();
    let url = serve(&state, &tmp.path().join("flow.sock"));
    let dir = tmp.path().join("cfg");
    std::fs::create_dir_all(&dir).unwrap();
    let mine = "url = \"http://h:1\"\ntoken_file = \"/t\"\n[[job]]\nname = \"ribs.backup\"\ncommand = [\"/bin/true\"]\nuser = \"radmin\"\n";
    std::fs::write(dir.join("worker.toml"), mine).unwrap();

    setup_with_code(&url, "", &dir, "good-code").await.unwrap();

    assert_eq!(std::fs::read_to_string(dir.join("worker.toml")).unwrap(), mine);
    let reg = state.registered.lock()[0].clone();
    assert_eq!(reg.job_names, vec!["ribs.backup"]);
    assert!(!reg.host.is_empty(), "the host name defaults to the machine's");
}

#[tokio::test]
async fn a_refused_code_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let state = State::new();
    let url = serve(&state, &tmp.path().join("flow.sock"));
    let dir = tmp.path().join("cfg");
    let e = setup_with_code(&url, "x", &dir, "wrong").await.unwrap_err();
    assert!(e.to_string().contains("registration refused"), "{e}");
    assert!(!dir.exists());
    assert!(setup_with_code(&url, "x", &dir, "  ").await.is_err());
}
