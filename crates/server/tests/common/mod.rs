#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
//! A fake Radiance ID for the web sign-in tests: discovery, a JWKS, and a token endpoint that checks the client, the
//! code (once) and the PKCE verifier, then signs an RS256 ID token.
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

pub mod web;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use parking_lot::Mutex;
use ring::rand::SystemRandom;
use ring::rsa::PublicKeyComponents;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};

pub const CLIENT_ID: &str = "radiance-flow";
pub const CLIENT_SECRET: &str = "client-secret-for-tests";

/// What the IdP puts in the ID token it will sign for a code.
#[derive(Clone)]
pub struct Grant {
    pub nonce: String,
    pub challenge: String,
    pub sub: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub email_verified: bool,
    /// Overrides for the bad-token cases.
    pub aud: Option<String>,
    pub exp_in_s: i64,
    pub kid: String,
}

pub struct IdpState {
    key: RsaKeyPair,
    pub kid: Mutex<String>,
    pub grants: Mutex<HashMap<String, Grant>>,
    pub issuer: Mutex<String>,
    pub jwks_hits: Mutex<u32>,
    /// Keys the JWKS lists; the token's kid may name one that is not listed yet.
    pub listed_kids: Mutex<Vec<String>>,
}

pub struct Idp {
    pub issuer: String,
    pub state: Arc<IdpState>,
}

fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn json(v: &serde_json::Value) -> Response {
    ([("content-type", "application/json")], v.to_string()).into_response()
}

impl Idp {
    pub async fn start() -> Idp {
        let der = B64_STD.decode(include_str!("../fixtures/idp-test-rsa2048.der.b64").trim()).unwrap();
        let key = RsaKeyPair::from_der(&der).unwrap();
        let state = Arc::new(IdpState {
            key,
            kid: Mutex::new("key-1".into()),
            grants: Mutex::new(HashMap::new()),
            issuer: Mutex::new(String::new()),
            jwks_hits: Mutex::new(0),
            listed_kids: Mutex::new(vec!["key-1".into()]),
        });
        let router = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/oauth/jwks", get(jwks))
            .route("/oauth/token", post(token))
            .with_state(Arc::clone(&state));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        *state.issuer.lock() = issuer.clone();
        tokio::spawn(async move { axum::serve(l, router.into_make_service_with_connect_info::<SocketAddr>()).await });
        Idp { issuer, state }
    }

    /// The user "approves" an authorization request: returns the code the browser would bring back.
    pub fn approve(&self, nonce: &str, challenge: &str, who: &Who) -> String {
        let code = format!("code-{}", B64.encode(rand_bytes()));
        self.state.grants.lock().insert(
            code.clone(),
            Grant {
                nonce: nonce.into(),
                challenge: challenge.into(),
                sub: who.sub.clone(),
                name: who.name.clone(),
                email: who.email.clone(),
                email_verified: who.verified,
                aud: who.aud.clone(),
                exp_in_s: who.exp_in_s,
                kid: self.state.kid.lock().clone(),
            },
        );
        code
    }
}

pub struct Who {
    pub sub: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub verified: bool,
    pub aud: Option<String>,
    pub exp_in_s: i64,
}

impl Who {
    pub fn new(email: &str) -> Who {
        Who { sub: format!("acct-{email}"), name: Some("Juan".into()), email: Some(email.into()), verified: true, aud: None, exp_in_s: 300 }
    }
}

use base64::engine::general_purpose::STANDARD as B64_STD;

fn rand_bytes() -> [u8; 12] {
    let mut b = [0u8; 12];
    ring::rand::SecureRandom::fill(&SystemRandom::new(), &mut b).unwrap();
    b
}

async fn discovery(State(s): State<Arc<IdpState>>) -> Response {
    let i = s.issuer.lock().clone();
    json(&serde_json::json!({
        "issuer": i,
        "authorization_endpoint": format!("{i}/oauth/authorize"),
        "token_endpoint": format!("{i}/oauth/token"),
        "jwks_uri": format!("{i}/oauth/jwks"),
        "userinfo_endpoint": format!("{i}/oauth/userinfo"),
        "id_token_signing_alg_values_supported": ["RS256"],
        "code_challenge_methods_supported": ["S256"],
    }))
}

async fn jwks(State(s): State<Arc<IdpState>>) -> Response {
    *s.jwks_hits.lock() += 1;
    let c = PublicKeyComponents::<Vec<u8>>::from(s.key.public());
    let keys: Vec<_> = s
        .listed_kids
        .lock()
        .iter()
        .map(|k| serde_json::json!({"kty": "RSA", "use": "sig", "alg": "RS256", "kid": k, "n": B64.encode(&c.n), "e": B64.encode(&c.e)}))
        .collect();
    json(&serde_json::json!({ "keys": keys }))
}

async fn token(State(s): State<Arc<IdpState>>, body: String) -> Response {
    let form: HashMap<String, String> = reqwest::Url::parse(&format!("http://x/?{body}")).unwrap().query_pairs().into_owned().collect();
    let f = |k: &str| form.get(k).cloned().unwrap_or_default();
    let bad = |m: &str| (StatusCode::BAD_REQUEST, json(&serde_json::json!({"error": "invalid_grant", "error_description": m}))).into_response();
    if f("grant_type") != "authorization_code" || f("client_id") != CLIENT_ID || f("client_secret") != CLIENT_SECRET {
        return bad("client");
    }
    let Some(g) = s.grants.lock().remove(&f("code")) else { return bad("code") };
    let challenge = B64.encode(ring::digest::digest(&ring::digest::SHA256, f("code_verifier").as_bytes()));
    if challenge != g.challenge {
        return bad("pkce");
    }
    let now = now_s();
    let mut claims = serde_json::json!({
        "iss": s.issuer.lock().clone(),
        "aud": g.aud.clone().unwrap_or_else(|| CLIENT_ID.to_string()),
        "sub": g.sub, "iat": now, "exp": now + g.exp_in_s, "nonce": g.nonce,
    });
    if let Some(n) = &g.name {
        claims["name"] = n.clone().into();
    }
    if let Some(e) = &g.email {
        claims["email"] = e.clone().into();
        claims["email_verified"] = g.email_verified.into();
    }
    let head = B64.encode(serde_json::json!({"alg": "RS256", "typ": "JWT", "kid": g.kid}).to_string());
    let signed = format!("{head}.{}", B64.encode(claims.to_string()));
    let mut sig = vec![0u8; s.key.public().modulus_len()];
    s.key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), signed.as_bytes(), &mut sig).unwrap();
    json(&serde_json::json!({"token_type": "Bearer", "access_token": "x", "id_token": format!("{signed}.{}", B64.encode(sig))}))
}
