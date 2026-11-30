#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
//! Flow's web sign-in with Radiance ID against a fake IdP (in-process discovery, JWKS and token endpoint).
mod common;

use common::web::{Web, begin, callback, has_session, session_cookie, sign_in, web};
use common::{Idp, Who};

async fn setup() -> (Idp, Web) {
    let idp = Idp::start().await;
    let w = web(&idp, &["dran@example.com"], &["ana@example.com"]).await;
    (idp, w)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_and_a_staff_sign_in_and_get_their_roles() {
    let (idp, w) = setup().await;
    // an unauthenticated page goes to Radiance ID (PKCE S256, state, nonce), not to the admin
    let r = w.http.get(format!("{}/jobs", w.base)).send().await.unwrap();
    assert_eq!(r.status(), 303);
    assert!(r.headers()["location"].to_str().unwrap().starts_with(&format!("{}/oauth/authorize?", idp.issuer)), "{:?}", r.headers()["location"]);
    // the sign-in screen itself is served without a session, and so are the files
    assert_eq!(w.http.get(format!("{}/signed-out", w.base)).send().await.unwrap().status(), 200);
    assert_eq!(w.http.get(format!("{}/assets/app.js", w.base)).send().await.unwrap().status(), 200);

    let owner = sign_in(&w, &idp, &Who::new("Dran@Example.com")).await;
    let me: serde_json::Value = w.http.get(format!("{}/auth/me", w.base)).header("cookie", &owner).send().await.unwrap().json().await.unwrap();
    assert_eq!((me["name"].as_str(), me["role"].as_str()), (Some("Juan"), Some("owner")));
    assert_eq!(w.http.get(format!("{}/runners", w.base)).header("cookie", &owner).send().await.unwrap().status(), 200);

    let staff = sign_in(&w, &idp, &Who::new("ana@example.com")).await;
    let me: serde_json::Value = w.http.get(format!("{}/auth/me", w.base)).header("cookie", &staff).send().await.unwrap().json().await.unwrap();
    assert_eq!(me["role"], "staff");

    // sign out clears the session; the answer carries no end-session address (Radiance ID has none)
    let r = w.http.post(format!("{}/auth/logout", w.base)).header("cookie", &owner).header("x-flow-csrf", "1").send().await.unwrap();
    assert_eq!(r.status(), 200);
    let v: serde_json::Value = r.json().await.unwrap();
    assert!(v["end_session_url"].is_null());
    assert_eq!(w.http.get(format!("{}/auth/me", w.base)).header("cookie", &owner).send().await.unwrap().status(), 401);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_old_handoff_is_gone() {
    let (_idp, w) = setup().await;
    let e = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 60) as i64;
    let body = serde_json::json!({"u": "7", "n": "Juan", "r": "owner", "e": e, "j": "nonce-owner-000000001"}).to_string();
    let t = radiance_flow_events::ticket::sign_ticket(&body, b"handoff-secret-handoff-secret-0123456789");
    let r = w.http.get(format!("{}/auth/handoff?t={t}", w.base)).send().await.unwrap();
    assert!(!has_session(&r), "no session from a handoff link");
    assert!(r.headers()["location"].to_str().unwrap().contains("/oauth/authorize"), "it is just an unknown page now");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_who_is_not_listed_gets_403_and_no_session() {
    let (idp, w) = setup().await;
    let b = begin(&w).await;
    let code = idp.approve(&b.nonce, &b.challenge, &Who::new("eve@example.com"));
    let r = callback(&w, &format!("code={code}&state={}", b.state), &b.cookie).await;
    assert_eq!(r.status(), 403);
    assert!(!has_session(&r));
    let html = r.text().await.unwrap();
    assert!(html.contains("Sign in with Radiance ID"), "a way to try another account");
    // an unverified email of a listed person is refused too, and so is an account with no email
    let mut unverified = Who::new("dran@example.com");
    unverified.verified = false;
    let b = begin(&w).await;
    let code = idp.approve(&b.nonce, &b.challenge, &unverified);
    assert_eq!(callback(&w, &format!("code={code}&state={}", b.state), &b.cookie).await.status(), 403);
    let mut none = Who::new("x@example.com");
    none.email = None;
    let b = begin(&w).await;
    let code = idp.approve(&b.nonce, &b.challenge, &none);
    assert_eq!(callback(&w, &format!("code={code}&state={}", b.state), &b.cookie).await.status(), 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_for_another_client_or_an_expired_one_is_refused() {
    let (idp, w) = setup().await;
    let mut wrong_aud = Who::new("dran@example.com");
    wrong_aud.aud = Some("some-other-client".into());
    let b = begin(&w).await;
    let code = idp.approve(&b.nonce, &b.challenge, &wrong_aud);
    let r = callback(&w, &format!("code={code}&state={}", b.state), &b.cookie).await;
    assert_eq!(r.status(), 400, "wrong audience");
    assert!(!has_session(&r));

    let mut expired = Who::new("dran@example.com");
    expired.exp_in_s = -3600;
    let b = begin(&w).await;
    let code = idp.approve(&b.nonce, &b.challenge, &expired);
    let r = callback(&w, &format!("code={code}&state={}", b.state), &b.cookie).await;
    assert_eq!(r.status(), 400, "expired token");
    assert!(!has_session(&r));

    // a token that answers another sign-in's nonce
    let b = begin(&w).await;
    let code = idp.approve("nonce-of-another-sign-in", &b.challenge, &Who::new("dran@example.com"));
    let r = callback(&w, &format!("code={code}&state={}", b.state), &b.cookie).await;
    assert_eq!(r.status(), 400, "wrong nonce");

    // a key id the key set does not list
    *idp.state.kid.lock() = "unlisted".into();
    let b = begin(&w).await;
    let code = idp.approve(&b.nonce, &b.challenge, &Who::new("dran@example.com"));
    assert_eq!(callback(&w, &format!("code={code}&state={}", b.state), &b.cookie).await.status(), 400, "unknown kid");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_key_in_the_set_is_found_by_its_kid() {
    let (idp, w) = setup().await;
    *idp.state.kid.lock() = "key-2".into();
    idp.state.listed_kids.lock().push("key-2".into());
    let c = sign_in(&w, &idp, &Who::new("dran@example.com")).await;
    assert_eq!(w.http.get(format!("{}/auth/me", w.base)).header("cookie", &c).send().await.unwrap().status(), 200);
    assert_eq!(*idp.state.jwks_hits.lock(), 1);
    // the second sign-in uses the cached key set
    sign_in(&w, &idp, &Who::new("dran@example.com")).await;
    assert_eq!(*idp.state.jwks_hits.lock(), 1, "cached");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_state_works_once_and_only_in_the_browser_that_started_it() {
    let (idp, w) = setup().await;
    let b = begin(&w).await;
    let code = idp.approve(&b.nonce, &b.challenge, &Who::new("dran@example.com"));
    let q = format!("code={code}&state={}", b.state);
    // another browser (no cookie, or another state in the cookie) cannot finish it
    assert_eq!(callback(&w, &q, "").await.status(), 400);
    assert_eq!(callback(&w, &q, "flow_oidc=not-the-state").await.status(), 400);
    // the right browser can, once
    let r = callback(&w, &q, &b.cookie).await;
    assert_eq!(r.status(), 303);
    assert!(has_session(&r));
    let session = session_cookie(&r);
    // the state cookie is cleared
    assert!(r.headers().get_all("set-cookie").iter().any(|v| v.to_str().unwrap().starts_with("flow_oidc=;")));
    // the same callback again (a replay) gets nothing
    let code2 = idp.approve(&b.nonce, &b.challenge, &Who::new("dran@example.com"));
    let again = callback(&w, &format!("code={code2}&state={}", b.state), &b.cookie).await;
    assert_eq!(again.status(), 400, "replayed state");
    assert!(!has_session(&again));
    assert_eq!(w.http.get(format!("{}/auth/me", w.base)).header("cookie", &session).send().await.unwrap().status(), 200);
    // a state nobody started
    assert_eq!(callback(&w, "code=x&state=made-up", "flow_oidc=made-up").await.status(), 400);
    // Radiance ID says no
    let b = begin(&w).await;
    assert_eq!(callback(&w, &format!("error=access_denied&state={}", b.state), &b.cookie).await.status(), 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_code_the_idp_refuses_is_a_400_and_no_session() {
    let idp = Idp::start().await;
    let w = web(&idp, &["dran@example.com"], &[]).await;
    let b = begin(&w).await;
    let code = idp.approve(&b.nonce, &b.challenge, &Who::new("dran@example.com"));
    // a wrong code at the token endpoint: Radiance ID refuses it
    let r = callback(&w, &format!("code={code}x&state={}", b.state), &b.cookie).await;
    assert_eq!(r.status(), 400);
    assert!(!has_session(&r));
}

#[test]
fn web_needs_an_oidc_section_and_an_old_handoff_key_only_warns() {
    use radiance_flow_server::config::FlowToml;
    let old: FlowToml = toml::from_str("db = \"/x/f.sqlite\"\n[web]\ndir = \"/x\"\nhosts = [\"flow.example\"]\nhandoff_secret_file = \"/x/h\"\nadmin_url = \"https://admin.example\"\n").unwrap();
    assert!(old.web.as_ref().unwrap().oidc.is_none());
    assert!(old.web.unwrap().handoff_secret_file.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_refuses_a_web_section_without_oidc() {
    use radiance_flow_core::{Config, Engine};
    use radiance_flow_server::config::{AppsToml, FlowToml};
    let dir = tempfile::tempdir().unwrap();
    let flow: FlowToml = toml::from_str(&format!("db = \"{}\"\n[web]\ndir = \"/x\"\nhosts = [\"flow.example\"]\nhandoff_secret_file = \"/x/h\"\n", dir.path().join("f.sqlite").display())).unwrap();
    let engine = Engine::open(Config { db: dir.path().join("f.sqlite"), ..Config::default() }).unwrap();
    let e = radiance_flow_server::build(flow, &AppsToml::default(), engine).await.err().expect("must refuse");
    assert!(e.contains("web.oidc"), "{e}");
}
