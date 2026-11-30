//! Flow's own web app at flow.radianceph.com (owner, 2026-11-16: "i need the front end" → "Flow's own web app at
//! flow.radianceph.com"; sign-in "only radiance system users are allowed"). Since 2026-11-30 people sign in with
//! Radiance ID (owner: replace the admin handoff, no fallback).
//!
//! - Only the Host names in `[web] hosts` get the app; every other name is served exactly as before.
//! - Sign-in: `/auth/signin` sends the browser to Radiance ID (OIDC authorization code + PKCE, see `oidc.rs`);
//!   `/auth/callback` checks the answer, maps the person's email to `owner` or `staff` from `[web.oidc]`, then sets a
//!   session cookie (HttpOnly, Secure, SameSite=Lax, `__Host-` prefix). Only the cookie's SHA-256 is stored. Anyone
//!   not on the lists gets a 403 page and no session.
//! - The app calls Flow's Connect API on the same origin with the cookie and `X-Flow-CSRF: 1` (a header a cross-site
//!   form cannot send); the owner gets the admin scope, staff the monitor scope.
//! - Pages of the app need a session (else → Radiance ID); its static files and the signed-out screen don't.
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use radiance_flow_core::{Engine, WebSession};

use crate::auth::Principal;
use crate::oidc::{OidcCtx, OidcError};

pub const DEV_COOKIE: &str = "flow_session";
pub const COOKIE: &str = "__Host-flow_session";
/// Holds the state of a sign-in that is under way (ten minutes), so the callback only works in the same browser.
pub const OIDC_COOKIE: &str = "__Host-flow_oidc";
pub const OIDC_DEV_COOKIE: &str = "flow_oidc";

pub struct WebCtx {
    pub engine: Arc<Engine>,
    pub hosts: Vec<String>,
    pub dir: PathBuf,
    pub oidc: OidcCtx,
    pub session_hours: i64,
    pub loopback_only: bool,
    /// Where `upload-artifact` files are fetched from (None: not set up).
    pub artifacts: Option<crate::artifacts_web::ArtifactSource>,
}

/// The request's host name, lower case, without the port.
pub fn host_of(headers: &HeaderMap) -> String {
    let h = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let h = if let Some(rest) = h.strip_prefix('[') { rest.split(']').next().unwrap_or("") } else { h.split(':').next().unwrap_or("") };
    h.to_ascii_lowercase()
}

fn is_dev(host: &str) -> bool {
    host == "localhost" || host == "127.0.0.1"
}

fn cookie_value(headers: &HeaderMap, names: &[&str]) -> Option<String> {
    for v in headers.get_all(header::COOKIE) {
        let Ok(s) = v.to_str() else { continue };
        for part in s.split(';') {
            let part = part.trim();
            for name in names {
                if let Some(val) = part.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn no_store(mut r: Response) -> Response {
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

impl WebCtx {
    pub fn serves(&self, headers: &HeaderMap) -> bool {
        let h = host_of(headers);
        self.hosts.iter().any(|x| x.eq_ignore_ascii_case(&h))
    }

    /// The app answers only through Store's :443 pass-through (loopback) unless configured otherwise.
    pub fn peer_allowed(&self, peer: Option<std::net::SocketAddr>) -> bool {
        !self.loopback_only || peer.is_none_or(|p| p.ip().is_loopback())
    }

    fn cookie_token(headers: &HeaderMap) -> Option<String> {
        cookie_value(headers, &[COOKIE, DEV_COOKIE])
    }

    pub async fn session(&self, headers: &HeaderMap) -> Option<WebSession> {
        let token = Self::cookie_token(headers)?;
        self.engine.web_session(&token).await.ok().flatten()
    }

    /// The caller behind a session: the owner may change things (admin scope), staff may look (monitor scope).
    pub fn principal(s: &WebSession, ip: &str) -> Principal {
        Principal {
            app: "web".into(),
            name: s.user.clone(),
            scopes: vec![if s.is_owner() { "admin".into() } else { "monitor".into() }],
            runner: None,
            actor: format!("{} ({}, flow web)", s.name, s.role),
            ip: ip.to_string(),
        }
    }

    fn named_cookie(&self, headers: &HeaderMap, secure_name: &str, dev_name: &str, value: &str, max_age_s: i64) -> String {
        if is_dev(&host_of(headers)) {
            format!("{dev_name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_s}")
        } else {
            format!("{secure_name}={value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={max_age_s}")
        }
    }

    fn cookie(&self, headers: &HeaderMap, value: &str, max_age_s: i64) -> String {
        self.named_cookie(headers, COOKIE, DEV_COOKIE, value, max_age_s)
    }

    /// `GET /auth/signin`: sends the browser to Radiance ID (a fresh state, nonce and PKCE verifier each time).
    pub async fn signin(&self, headers: &HeaderMap) -> Response {
        match self.oidc.start().await {
            Ok(st) => {
                let mut r = redirect(&st.url);
                if let Ok(v) = HeaderValue::from_str(&self.named_cookie(headers, OIDC_COOKIE, OIDC_DEV_COOKIE, &st.state, 600)) {
                    r.headers_mut().append(header::SET_COOKIE, v);
                }
                no_store(secure(r, headers))
            }
            Err(e) => {
                tracing::warn!("web sign-in could not start: {e}");
                self.problem(headers, StatusCode::BAD_GATEWAY, "Radiance ID can\u{2019}t be reached", "Flow could not reach Radiance ID just now. Try again in a moment.")
            }
        }
    }

    /// `GET /auth/callback?code=&state=`: Radiance ID's answer → a session (or a page saying why not).
    pub async fn callback(&self, headers: &HeaderMap, query: Option<&str>, ip: &str) -> Response {
        let q: HashMap<String, String> =
            reqwest::Url::parse(&format!("http://x/?{}", query.unwrap_or(""))).map(|u| u.query_pairs().into_owned().collect()).unwrap_or_default();
        let get = |k: &str| q.get(k).map_or("", String::as_str);
        let (state, code) = (get("state"), get("code"));
        let started_here = !state.is_empty() && cookie_value(headers, &[OIDC_COOKIE, OIDC_DEV_COOKIE]).is_some_and(|c| c == state);
        let mut r = if get("error") == "access_denied" {
            self.problem(headers, StatusCode::FORBIDDEN, "Sign-in was cancelled", "Radiance ID did not let you in.")
        } else if !get("error").is_empty() {
            self.problem(headers, StatusCode::BAD_REQUEST, "Sign-in did not finish", "Radiance ID reported a problem. Try again.")
        } else if code.is_empty() || !started_here {
            // no code, no state, or a state this browser never started (a forged or stale link)
            self.problem(headers, StatusCode::BAD_REQUEST, "Sign-in did not finish", "This sign-in link is not valid any more. Start again.")
        } else {
            self.complete(headers, state, code, ip).await
        };
        if let Ok(v) = HeaderValue::from_str(&self.named_cookie(headers, OIDC_COOKIE, OIDC_DEV_COOKIE, "", 0)) {
            r.headers_mut().append(header::SET_COOKIE, v);
        }
        no_store(r)
    }

    async fn complete(&self, headers: &HeaderMap, state: &str, code: &str, ip: &str) -> Response {
        let now_s = self.engine.now() as f64 / 1000.0;
        let claims = match self.oidc.finish(state, code, now_s).await {
            Ok(c) => c,
            Err(OidcError::Upstream(e)) => {
                tracing::warn!("web sign-in: {e}");
                return self.problem(headers, StatusCode::BAD_GATEWAY, "Radiance ID can\u{2019}t be reached", "Flow could not finish the sign-in with Radiance ID. Try again in a moment.");
            }
            Err(e) => {
                tracing::warn!("web sign-in refused: {e}");
                return self.problem(headers, StatusCode::BAD_REQUEST, "Sign-in did not finish", "Radiance ID\u{2019}s answer could not be accepted. Start again.");
            }
        };
        let Some(role) = self.oidc.role(&claims) else {
            tracing::warn!("web sign-in: account {} is not on the lists", claims.sub);
            return self.problem(
                headers,
                StatusCode::FORBIDDEN,
                "You can\u{2019}t use Flow",
                "This Radiance ID account is not on Flow\u{2019}s list. Ask the owner to add you, or sign in with another account.",
            );
        };
        let name = claims.name.clone().filter(|n| !n.trim().is_empty()).or_else(|| claims.email.clone()).unwrap_or_else(|| claims.sub.clone());
        let Ok((token, expires)) = self.engine.create_web_session(&claims.sub, &name, role, self.session_hours, ip).await else {
            return self.problem(headers, StatusCode::INTERNAL_SERVER_ERROR, "Sign-in did not finish", "Flow could not start your session. Try again.");
        };
        let max_age = (expires - self.engine.now()) / 1000;
        let mut r = redirect("/");
        if let Ok(v) = HeaderValue::from_str(&self.cookie(headers, &token, max_age)) {
            r.headers_mut().append(header::SET_COOKIE, v);
        }
        secure(r, headers)
    }

    /// A small page for a sign-in that did not work, with a way to try again.
    fn problem(&self, headers: &HeaderMap, status: StatusCode, title: &str, message: &str) -> Response {
        const ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4"/><path d="m10 17 5-5-5-5"/><path d="M15 12H3"/></svg>"#;
        let html = format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{title}</title>\
<style>body{{font-family:Poppins,system-ui,sans-serif;margin:0;min-height:100vh;display:grid;place-items:center;background:#fafafa;color:#1b1d21}}\
main{{max-width:28rem;margin:1rem;padding:1.5rem;background:#fff;border:1px solid #e5e5e5;border-radius:1rem}}\
h1{{font-size:1.1rem;margin:0 0 .5rem}}p{{margin:0 0 1rem;color:#555;font-size:.9rem}}\
a{{display:inline-flex;gap:.5rem;align-items:center;padding:.5rem .9rem;border-radius:.6rem;background:#f38a35;color:#1b1d21;text-decoration:none;font-weight:600;font-size:.9rem}}\
@media(prefers-color-scheme:dark){{body{{background:#111214;color:#f2f2f2}}main{{background:#1b1d21;border-color:#33363b}}p{{color:#aaa}}}}</style></head>\
<body><main><h1>{title}</h1><p>{message}</p><a href=\"/auth/signin\">{ICON} Sign in with Radiance ID</a></main></body></html>"
        );
        no_store(secure((status, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response(), headers))
    }

    pub async fn me(&self, headers: &HeaderMap) -> Response {
        match self.session(headers).await {
            Some(s) => json(StatusCode::OK, &serde_json::json!({"name": s.name, "role": s.role, "expires": s.expires_at.to_string()}), headers),
            None => json(StatusCode::UNAUTHORIZED, &serde_json::json!({"code": "unauthenticated", "message": "sign in with Radiance ID"}), headers),
        }
    }

    /// Ends the session. The answer says where to go next: Radiance ID's end-session address when it has one.
    pub async fn logout(&self, headers: &HeaderMap) -> Response {
        if !csrf_ok(headers) {
            return json(StatusCode::FORBIDDEN, &serde_json::json!({"code": "permission_denied", "message": "X-Flow-CSRF missing"}), headers);
        }
        if let Some(t) = Self::cookie_token(headers) {
            let _ = self.engine.end_web_session(&t).await;
        }
        let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
        let scheme = if is_dev(&host_of(headers)) { "http" } else { "https" };
        let end = self.oidc.end_session_url(&format!("{scheme}://{host}/signed-out")).await;
        let mut r = json(StatusCode::OK, &serde_json::json!({ "end_session_url": end }), headers);
        if let Ok(v) = HeaderValue::from_str(&self.cookie(headers, "", 0)) {
            r.headers_mut().insert(header::SET_COOKIE, v);
        }
        r
    }

    /// The app's files; an app route (no file extension) is index.html, for a signed-in user only (`/signed-out` is
    /// the exception: it is the screen with the "Sign in with Radiance ID" button).
    pub async fn file(&self, headers: &HeaderMap, path: &str) -> Response {
        let Some(rel) = clean(path) else { return secure(StatusCode::NOT_FOUND.into_response(), headers) };
        // a repository's name may hold a dot (`/repositories/acme/site.com`): that is still the app's page
        let is_file = !rel.starts_with("repositories") && rel.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains('.'));
        if !is_file {
            if rel != Path::new("signed-out") && self.session(headers).await.is_none() {
                return self.signin(headers).await;
            }
            return secure(serve(&self.dir.join("index.html"), "no-store").await, headers);
        }
        let cache = if rel.starts_with("assets") { "public, max-age=31536000, immutable" } else { "no-cache" };
        secure(serve(&self.dir.join(&rel), cache).await, headers)
    }
}

pub fn csrf_ok(headers: &HeaderMap) -> bool {
    headers.get("x-flow-csrf").and_then(|v| v.to_str().ok()) == Some("1")
}

/// A safe relative path under the app's folder (no "..", no hidden files).
fn clean(path: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in Path::new(path.trim_start_matches('/')).components() {
        match c {
            Component::Normal(s) => {
                let s = s.to_str()?;
                if s.starts_with('.') {
                    return None;
                }
                out.push(s);
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

fn content_type(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn serve(path: &Path, cache: &str) -> Response {
    match tokio::fs::read(path).await {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type(path))
            .header(header::CACHE_CONTROL, cache)
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(crate) fn redirect(to: &str) -> Response {
    let mut r = StatusCode::SEE_OTHER.into_response();
    if let Ok(v) = HeaderValue::from_str(to) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}

fn json(status: StatusCode, v: &serde_json::Value, headers: &HeaderMap) -> Response {
    secure((status, [(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], v.to_string()).into_response(), headers)
}

/// The app's security headers on every response of the web host.
pub fn secure(mut r: Response, headers: &HeaderMap) -> Response {
    let h = r.headers_mut();
    let set = |h: &mut axum::http::HeaderMap, k: &'static str, v: &'static str| {
        h.insert(k, HeaderValue::from_static(v));
    };
    set(
        h,
        "content-security-policy",
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
    );
    set(h, "x-frame-options", "DENY");
    set(h, "referrer-policy", "same-origin");
    set(h, "x-content-type-options", "nosniff");
    set(h, "permissions-policy", "camera=(), microphone=(), geolocation=()");
    if !is_dev(&host_of(headers)) {
        set(h, "strict-transport-security", "max-age=31536000");
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_kept_inside() {
        assert_eq!(clean("/assets/app.js"), Some(PathBuf::from("assets/app.js")));
        assert_eq!(clean("/jobs/01ABC"), Some(PathBuf::from("jobs/01ABC")));
        assert!(clean("/../etc/passwd").is_none());
        assert!(clean("/.env").is_none());
        assert!(clean("/assets/../../x").is_none());
    }

    #[test]
    fn hosts_without_ports() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("Flow.RadiancePH.com:8443"));
        assert_eq!(host_of(&h), "flow.radianceph.com");
        h.insert(header::HOST, HeaderValue::from_static("[::1]:9"));
        assert_eq!(host_of(&h), "::1");
    }
}
