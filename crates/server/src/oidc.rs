//! Sign-in to Flow's web app with Radiance ID (owner, 2026-11-30: "Flow web must sign people in with Radiance ID",
//! replacing the admin handoff). OpenID Connect, authorization code flow with PKCE (S256).
//!
//! - `start` makes a state, a nonce and a PKCE verifier, keeps them server side (ten minutes, once) and sends the
//!   browser to the issuer's authorization endpoint; a short-lived cookie holds the state so a callback only works in
//!   the browser that started it.
//! - The callback exchanges the code (client secret from a file), then checks the ID token: RS256 signature against
//!   the issuer's JWKS (cached, fetched again for an unknown `kid`), `iss`, `aud` (and `azp`), `exp`, `iat`, `nonce`.
//! - Radiance ID issues no role claim (sub, name, email, email_verified only), so the role comes from the email lists
//!   in `[web.oidc]`: `owners` then `staff`; anyone else, or an unverified email, is refused and gets no session.
//!
//! The signature check uses `ring` (already in the build); no JWT library is pulled in.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use parking_lot::Mutex;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::Deserialize;

use crate::config::OidcToml;

/// How long a started sign-in may take before the callback comes back.
const PENDING_TTL: Duration = Duration::from_secs(600);
const PENDING_MAX: usize = 2000;
const DISCOVERY_TTL: Duration = Duration::from_secs(3600);
/// Do not fetch the key set more often than this because of unknown key ids.
const JWKS_MIN_GAP: Duration = Duration::from_secs(30);
const LEEWAY_S: f64 = 30.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OidcError {
    /// The issuer could not be reached or answered nonsense.
    Upstream(String),
    /// The token or the callback is not valid.
    Invalid(String),
    /// A valid sign-in by someone Flow does not let in.
    Forbidden(String),
}

impl std::fmt::Display for OidcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Upstream(m) | Self::Invalid(m) | Self::Forbidden(m) => f.write_str(m),
        }
    }
}

fn invalid<T>(m: &str) -> Result<T, OidcError> {
    Err(OidcError::Invalid(m.to_string()))
}

// ---- pure parts ---------------------------------------------------------------------------------------------------

/// `n` random bytes, base64url without padding.
pub fn random_urlsafe(n: usize) -> String {
    let mut b = vec![0u8; n];
    // a failed system RNG would leave zeros: refuse to hand out a predictable value
    if SystemRandom::new().fill(&mut b).is_err() {
        return String::new();
    }
    B64.encode(b)
}

/// The PKCE S256 challenge of a verifier (RFC 7636 §4.2).
pub fn pkce_challenge(verifier: &str) -> String {
    B64.encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()))
}

/// The role for a verified email: `owners` win over `staff`; anyone else None. Matching ignores case and spaces.
pub fn role_for(email: Option<&str>, email_verified: bool, owners: &[String], staff: &[String]) -> Option<&'static str> {
    let email = email?.trim().to_ascii_lowercase();
    if email.is_empty() || !email_verified {
        return None;
    }
    let has = |l: &[String]| l.iter().any(|x| x.trim().eq_ignore_ascii_case(&email));
    if has(owners) {
        Some("owner")
    } else if has(staff) {
        Some("staff")
    } else {
        None
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Jwk {
    pub kty: String,
    #[serde(default)]
    pub kid: Option<String>,
    #[serde(default)]
    pub alg: Option<String>,
    #[serde(default, rename = "use")]
    pub use_: Option<String>,
    #[serde(default)]
    pub n: String,
    #[serde(default)]
    pub e: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Claims {
    pub sub: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub email_verified: bool,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    #[serde(default)]
    kid: Option<String>,
}

#[derive(Deserialize)]
struct Payload {
    iss: String,
    aud: serde_json::Value,
    #[serde(default)]
    azp: Option<String>,
    exp: f64,
    #[serde(default)]
    iat: Option<f64>,
    #[serde(default)]
    nbf: Option<f64>,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(flatten)]
    claims: Claims,
}

/// The `kid` an ID token names (None: it names none), after checking the algorithm is RS256.
pub fn token_kid(token: &str) -> Result<Option<String>, OidcError> {
    let header = token.split('.').next().unwrap_or("");
    let bytes = B64.decode(header).or_else(|_| invalid("token header"))?;
    let h: Header = serde_json::from_slice(&bytes).or_else(|_| invalid("token header"))?;
    if h.alg != "RS256" {
        return invalid("token algorithm is not RS256");
    }
    Ok(h.kid)
}

/// Verifies an ID token against the key set: signature, `iss`, `aud`, `azp`, `exp`, `nbf`, `iat`, `nonce`.
pub fn verify_id_token(token: &str, keys: &[Jwk], issuer: &str, client_id: &str, nonce: &str, now_s: f64) -> Result<Claims, OidcError> {
    let kid = token_kid(token)?;
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return invalid("token is not a JWT");
    };
    let sig = B64.decode(s).or_else(|_| invalid("token signature"))?;
    let candidates: Vec<&Jwk> = keys
        .iter()
        .filter(|k| k.kty == "RSA" && k.use_.as_deref().is_none_or(|u| u == "sig") && k.alg.as_deref().is_none_or(|a| a == "RS256"))
        .filter(|k| kid.is_none() || k.kid == kid)
        .collect();
    if candidates.is_empty() {
        return invalid("no key for this token");
    }
    let signed = format!("{h}.{p}");
    let verified = candidates.iter().any(|k| {
        let (Ok(n), Ok(e)) = (B64.decode(&k.n), B64.decode(&k.e)) else { return false };
        RsaPublicKeyComponents { n, e }.verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &sig).is_ok()
    });
    if !verified {
        return invalid("token signature is not valid");
    }
    let body = B64.decode(p).or_else(|_| invalid("token payload"))?;
    let t: Payload = serde_json::from_slice(&body).or_else(|_| invalid("token payload"))?;
    if t.iss.trim_end_matches('/') != issuer.trim_end_matches('/') {
        return invalid("token issuer");
    }
    match &t.aud {
        serde_json::Value::String(a) if a == client_id => {}
        serde_json::Value::Array(a) if a.iter().any(|x| x.as_str() == Some(client_id)) => {
            if a.len() > 1 && t.azp.as_deref() != Some(client_id) {
                return invalid("token authorized party");
            }
        }
        _ => return invalid("token audience"),
    }
    if t.azp.as_deref().is_some_and(|a| a != client_id) {
        return invalid("token authorized party");
    }
    if t.exp + LEEWAY_S < now_s {
        return invalid("token expired");
    }
    if t.nbf.is_some_and(|n| n - LEEWAY_S > now_s) || t.iat.is_some_and(|i| i - 300.0 > now_s) {
        return invalid("token not valid yet");
    }
    if t.nonce.as_deref() != Some(nonce) || nonce.is_empty() {
        return invalid("token nonce");
    }
    if t.claims.sub.is_empty() {
        return invalid("token subject");
    }
    Ok(t.claims)
}

// ---- state kept between the redirect and the callback -------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Pending {
    pub nonce: String,
    pub verifier: String,
    pub at: Instant,
}

/// Started sign-ins by state. `take` removes the entry, so a state works once.
#[derive(Default)]
pub struct PendingStore {
    map: Mutex<HashMap<String, Pending>>,
}

impl PendingStore {
    pub fn insert(&self, state: String, p: Pending) {
        let mut m = self.map.lock();
        m.retain(|_, v| v.at.elapsed() < PENDING_TTL);
        if m.len() >= PENDING_MAX {
            // under a flood keep the newest; the oldest sign-in simply has to start again
            if let Some(oldest) = m.iter().min_by_key(|(_, v)| v.at).map(|(k, _)| k.clone()) {
                m.remove(&oldest);
            }
        }
        m.insert(state, p);
    }

    pub fn take(&self, state: &str) -> Option<Pending> {
        self.map.lock().remove(state).filter(|p| p.at.elapsed() < PENDING_TTL)
    }
}

// ---- the client ---------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    #[serde(default)]
    pub end_session_endpoint: Option<String>,
}

#[derive(Deserialize)]
struct JwkSet {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct TokenAnswer {
    id_token: String,
}

#[derive(Default)]
struct JwksCache {
    keys: Vec<Jwk>,
    fetched: Option<Instant>,
}

pub struct OidcCtx {
    pub issuer: String,
    pub client_id: String,
    client_secret: String,
    pub redirect_uri: String,
    owners: Vec<String>,
    staff: Vec<String>,
    http: reqwest::Client,
    discovery: Mutex<Option<(Instant, Discovery)>>,
    jwks: Mutex<JwksCache>,
    pub pending: PendingStore,
}

/// Where the browser goes to sign in, and what to keep for the callback.
pub struct Started {
    pub url: String,
    pub state: String,
}

impl OidcCtx {
    pub fn new(c: &OidcToml, client_secret: String) -> Result<Self, String> {
        let issuer = c.issuer.trim().trim_end_matches('/').to_string();
        if issuer.is_empty() || reqwest::Url::parse(&issuer).is_err() {
            return Err("[web.oidc] issuer must be a URL".into());
        }
        if client_secret.is_empty() {
            return Err(format!("{}: the client secret is empty", c.client_secret_file.display()));
        }
        if reqwest::Url::parse(&c.redirect_uri).is_err() {
            return Err("[web.oidc] redirect_uri must be a URL".into());
        }
        if c.owners.is_empty() && c.staff.is_empty() {
            tracing::warn!("[web.oidc] owners and staff are both empty: nobody will be let in");
        }
        let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).build().map_err(|e| e.to_string())?;
        Ok(Self {
            issuer,
            client_id: c.client_id.clone(),
            client_secret,
            redirect_uri: c.redirect_uri.clone(),
            owners: c.owners.clone(),
            staff: c.staff.clone(),
            http,
            discovery: Mutex::new(None),
            jwks: Mutex::new(JwksCache::default()),
            pending: PendingStore::default(),
        })
    }

    pub fn role(&self, claims: &Claims) -> Option<&'static str> {
        role_for(claims.email.as_deref(), claims.email_verified, &self.owners, &self.staff)
    }

    pub async fn discovery(&self) -> Result<Discovery, OidcError> {
        if let Some((at, d)) = &*self.discovery.lock()
            && at.elapsed() < DISCOVERY_TTL
        {
            return Ok(d.clone());
        }
        let url = format!("{}/.well-known/openid-configuration", self.issuer);
        let up = |e: String| OidcError::Upstream(format!("discovery: {e}"));
        let r = self.http.get(&url).send().await.map_err(|e| up(e.to_string()))?;
        if !r.status().is_success() {
            return Err(up(format!("HTTP {}", r.status())));
        }
        let d: Discovery = r.json().await.map_err(|e| up(e.to_string()))?;
        if d.issuer.trim_end_matches('/') != self.issuer {
            return Err(up("the issuer in discovery is not the configured one".into()));
        }
        *self.discovery.lock() = Some((Instant::now(), d.clone()));
        Ok(d)
    }

    /// The authorization request for a new sign-in.
    pub async fn start(&self) -> Result<Started, OidcError> {
        let d = self.discovery().await?;
        let (state, nonce, verifier) = (random_urlsafe(32), random_urlsafe(32), random_urlsafe(48));
        if state.is_empty() || nonce.is_empty() || verifier.is_empty() {
            return Err(OidcError::Upstream("no random numbers".into()));
        }
        let mut url = reqwest::Url::parse(&d.authorization_endpoint).map_err(|e| OidcError::Upstream(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("scope", "openid email profile")
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &pkce_challenge(&verifier))
            .append_pair("code_challenge_method", "S256");
        self.pending.insert(state.clone(), Pending { nonce, verifier, at: Instant::now() });
        Ok(Started { url: url.to_string(), state })
    }

    async fn fetch_jwks(&self, uri: &str) -> Result<Vec<Jwk>, OidcError> {
        let up = |e: String| OidcError::Upstream(format!("jwks: {e}"));
        let r = self.http.get(uri).send().await.map_err(|e| up(e.to_string()))?;
        if !r.status().is_success() {
            return Err(up(format!("HTTP {}", r.status())));
        }
        Ok(r.json::<JwkSet>().await.map_err(|e| up(e.to_string()))?.keys)
    }

    /// The signing keys, from the cache unless the token names a key the cache lacks (then fetched again, at most
    /// every 30 s).
    async fn keys_for(&self, kid: Option<&str>, jwks_uri: &str) -> Result<Vec<Jwk>, OidcError> {
        let known = |keys: &[Jwk]| match kid {
            Some(k) => keys.iter().any(|j| j.kid.as_deref() == Some(k)),
            None => !keys.is_empty(),
        };
        {
            let c = self.jwks.lock();
            if known(&c.keys) || c.fetched.is_some_and(|t| t.elapsed() < JWKS_MIN_GAP) {
                return Ok(c.keys.clone());
            }
        }
        let keys = self.fetch_jwks(jwks_uri).await?;
        let mut c = self.jwks.lock();
        c.keys.clone_from(&keys);
        c.fetched = Some(Instant::now());
        Ok(keys)
    }

    /// Callback step: state → code exchange → verified claims. `state` is single use.
    pub async fn finish(&self, state: &str, code: &str, now_s: f64) -> Result<Claims, OidcError> {
        let Some(p) = self.pending.take(state) else { return invalid("this sign-in expired or was already used") };
        let d = self.discovery().await?;
        let up = |e: String| OidcError::Upstream(format!("token: {e}"));
        let r = self
            .http
            .post(&d.token_endpoint)
            .header("accept", "application/json")
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", self.redirect_uri.as_str()),
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("code_verifier", p.verifier.as_str()),
            ])
            .send()
            .await
            .map_err(|e| up(e.to_string()))?;
        let status = r.status();
        if status.is_server_error() {
            return Err(up(format!("HTTP {status}")));
        }
        if !status.is_success() {
            return invalid("Radiance ID refused the code");
        }
        let tok: TokenAnswer = r.json().await.or_else(|_| invalid("no id_token in the answer"))?;
        let kid = token_kid(&tok.id_token)?;
        let keys = self.keys_for(kid.as_deref(), &d.jwks_uri).await?;
        verify_id_token(&tok.id_token, &keys, &self.issuer, &self.client_id, &p.nonce, now_s)
    }

    /// The issuer's end-session address for "Sign out", when discovery lists one.
    pub async fn end_session_url(&self, post_logout: &str) -> Option<String> {
        let d = self.discovery().await.ok()?;
        let mut u = reqwest::Url::parse(d.end_session_endpoint.as_deref()?).ok()?;
        u.query_pairs_mut().append_pair("client_id", &self.client_id).append_pair("post_logout_redirect_uri", post_logout);
        Some(u.to_string())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_the_rfc_example() {
        // RFC 7636 appendix B
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn random_values_are_long_and_different() {
        let (a, b) = (random_urlsafe(32), random_urlsafe(32));
        assert_eq!(a.len(), 43);
        assert_ne!(a, b);
    }

    #[test]
    fn roles_come_from_verified_emails_only() {
        let owners = vec!["Dran@Example.com".to_string()];
        let staff = vec!["ana@example.com".to_string(), "dran@example.com".to_string()];
        assert_eq!(role_for(Some("dran@example.com"), true, &owners, &staff), Some("owner"), "owner wins, case ignored");
        assert_eq!(role_for(Some(" ANA@example.com "), true, &owners, &staff), Some("staff"));
        assert_eq!(role_for(Some("ana@example.com"), false, &owners, &staff), None, "unverified email");
        assert_eq!(role_for(Some("eve@example.com"), true, &owners, &staff), None);
        assert_eq!(role_for(None, true, &owners, &staff), None, "a shop person without an email");
        assert_eq!(role_for(Some(""), true, &[String::new()], &[]), None);
    }

    #[test]
    fn a_state_works_once_and_not_after_ten_minutes() {
        let s = PendingStore::default();
        s.insert("a".into(), Pending { nonce: "n".into(), verifier: "v".into(), at: Instant::now() });
        assert!(s.take("a").is_some());
        assert!(s.take("a").is_none(), "replayed state");
        assert!(s.take("never-started").is_none());
        let old = Instant::now().checked_sub(PENDING_TTL + Duration::from_secs(1));
        if let Some(at) = old {
            s.insert("b".into(), Pending { nonce: "n".into(), verifier: "v".into(), at });
            assert!(s.take("b").is_none(), "expired");
        }
    }

    #[test]
    fn only_rs256_tokens_are_read() {
        let hs = format!("{}.{}.x", B64.encode(r#"{"alg":"HS256"}"#), B64.encode("{}"));
        assert!(token_kid(&hs).is_err());
        let none = format!("{}.{}.", B64.encode(r#"{"alg":"none"}"#), B64.encode("{}"));
        assert!(token_kid(&none).is_err());
        let rs = format!("{}.{}.x", B64.encode(r#"{"alg":"RS256","kid":"k1"}"#), B64.encode("{}"));
        assert_eq!(token_kid(&rs).unwrap().as_deref(), Some("k1"));
        assert!(token_kid("garbage").is_err());
    }
}
