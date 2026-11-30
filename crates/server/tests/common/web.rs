#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
//! Flow's web host wired to the fake IdP, and the two steps a browser takes.
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use super::{CLIENT_ID, CLIENT_SECRET, Idp};

pub struct Web {
    pub base: String,
    pub port: u16,
    pub engine: Arc<radiance_flow_core::Engine>,
    pub dir: tempfile::TempDir,
    pub http: reqwest::Client,
}

/// Starts Flow with `[web]` + `[web.oidc]` (an old `handoff_secret_file` and `admin_url` are left in on purpose: the
/// config must still parse).
pub async fn web(idp: &Idp, owners: &[&str], staff: &[&str]) -> Web {
    use radiance_flow_core::{Config, Engine};
    use radiance_flow_server::config::{AppsToml, FlowToml};
    let dir = tempfile::tempdir().unwrap();
    let dist = dir.path().join("dist");
    std::fs::create_dir_all(dist.join("assets")).unwrap();
    std::fs::write(dist.join("index.html"), "<!doctype html><title>Flow</title>").unwrap();
    std::fs::write(dist.join("assets/app.js"), "console.log(1)").unwrap();
    std::fs::write(dir.path().join("oidc-secret"), format!("{CLIENT_SECRET}\n")).unwrap();
    std::fs::write(dir.path().join("live-secret"), "live-secret-live-secret-live-secret-42").unwrap();
    let list = |v: &[&str]| v.iter().map(|x| format!("\"{x}\"")).collect::<Vec<_>>().join(", ");
    let flow: FlowToml = toml::from_str(&format!(
        "db = \"{db}\"\n[compat]\nsecret_file = \"{live}\"\n[web]\ndir = \"{dist}\"\nhosts = [\"localhost\"]\n\
         handoff_secret_file = \"/old/handoff-ignored\"\nadmin_url = \"https://admin.example.test\"\n\
         [web.oidc]\nissuer = \"{issuer}\"\nclient_id = \"{CLIENT_ID}\"\nclient_secret_file = \"{secret}\"\n\
         redirect_uri = \"http://localhost/auth/callback\"\nowners = [{o}]\nstaff = [{s}]\n",
        db = dir.path().join("flow.sqlite").display(),
        live = dir.path().join("live-secret").display(),
        dist = dist.display(),
        issuer = idp.issuer,
        secret = dir.path().join("oidc-secret").display(),
        o = list(owners),
        s = list(staff),
    ))
    .unwrap();
    let apps = AppsToml::default();
    let engine = Engine::open(Config { db: dir.path().join("flow.sqlite"), ..Config::default() }).unwrap();
    let built = radiance_flow_server::build(flow, &apps, Arc::clone(&engine)).await.unwrap();
    engine.start();
    let web = built.app.web.clone().map(|w| (w, radiance_flow_server::serve::web_router(built.app.clone())));
    let router = radiance_flow_server::serve::split_web(None, radiance_flow_server::serve::http_router(built.app.clone(), built.compat.clone()), web);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, router.into_make_service_with_connect_info::<SocketAddr>()).await });
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    Web { base: format!("http://localhost:{port}"), port, engine, dir, http }
}

/// What a browser gets from `/auth/signin`: the address of Radiance ID and the cookie holding the state.
pub struct Begin {
    pub state: String,
    pub nonce: String,
    pub challenge: String,
    pub cookie: String,
    pub location: reqwest::Url,
}

pub async fn begin(w: &Web) -> Begin {
    let r = w.http.get(format!("{}/auth/signin", w.base)).send().await.unwrap();
    assert_eq!(r.status(), 303);
    let location = reqwest::Url::parse(r.headers()["location"].to_str().unwrap()).unwrap();
    let cookie = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let q: HashMap<String, String> = location.query_pairs().into_owned().collect();
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["client_id"], CLIENT_ID);
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["redirect_uri"], "http://localhost/auth/callback");
    assert!(q["scope"].contains("openid"));
    Begin { state: q["state"].clone(), nonce: q["nonce"].clone(), challenge: q["code_challenge"].clone(), cookie, location }
}

/// The browser comes back to Flow with a code.
pub async fn callback(w: &Web, query: &str, cookie: &str) -> reqwest::Response {
    w.http.get(format!("{}/auth/callback?{query}", w.base)).header("cookie", cookie).send().await.unwrap()
}

pub fn has_session(r: &reqwest::Response) -> bool {
    r.headers().get_all("set-cookie").iter().any(|v| v.to_str().is_ok_and(|v| v.starts_with("flow_session=") && !v.starts_with("flow_session=;")))
}

/// The session cookie a successful callback set (`flow_session=<token>`).
pub fn session_cookie(r: &reqwest::Response) -> String {
    r.headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("flow_session=") && !v.starts_with("flow_session=;"))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

/// Signs `who` in end to end; returns the session cookie.
pub async fn sign_in(w: &Web, idp: &Idp, who: &super::Who) -> String {
    let b = begin(w).await;
    let code = idp.approve(&b.nonce, &b.challenge, who);
    let r = callback(w, &format!("code={code}&state={}", b.state), &b.cookie).await;
    assert_eq!(r.status(), 303, "{:?}", r.text().await);
    session_cookie(&r)
}
