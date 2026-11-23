//! Flow's own web app at flow.radianceph.com (owner, 2026-11-16: "i need the front end" → "Flow's own web app at
//! flow.radianceph.com"; sign-in "only radiance system users are allowed" → "admin.radianceph.com users").
//!
//! - Only the Host names in `[web] hosts` get the app; every other name is served exactly as before.
//! - Sign-in: admin.radianceph.com mints a one-time signed link (`/auth/handoff?t=`) for its signed-in user, owner or
//!   staff; Flow checks the signature, the expiry (≤ 2 min) and the nonce (once), then sets a session cookie
//!   (HttpOnly, Secure, SameSite=Lax, `__Host-` prefix). Only the cookie's SHA-256 is stored.
//! - The app calls Flow's Connect API on the same origin with the cookie and `X-Flow-CSRF: 1` (a header a cross-site
//!   form cannot send); the owner gets the admin scope, staff the monitor scope.
//! - Pages of the app need a session (else → the admin to sign in); its static files don't.
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use radiance_flow_core::{Engine, WebSession};

use crate::auth::Principal;

pub const DEV_COOKIE: &str = "flow_session";
pub const COOKIE: &str = "__Host-flow_session";

pub struct WebCtx {
    pub engine: Arc<Engine>,
    pub hosts: Vec<String>,
    pub dir: PathBuf,
    pub secret: String,
    pub admin_url: String,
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
        for v in headers.get_all(header::COOKIE) {
            let Ok(s) = v.to_str() else { continue };
            for part in s.split(';') {
                let part = part.trim();
                for name in [COOKIE, DEV_COOKIE] {
                    if let Some(val) = part.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
                        return Some(val.to_string());
                    }
                }
            }
        }
        None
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

    fn cookie(&self, headers: &HeaderMap, value: &str, max_age_s: i64) -> String {
        if is_dev(&host_of(headers)) {
            format!("{DEV_COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_s}")
        } else {
            format!("{COOKIE}={value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={max_age_s}")
        }
    }

    fn signin_url(&self) -> String {
        format!("{}/flow/open", self.admin_url.trim_end_matches('/'))
    }

    /// `GET /auth/handoff?t=`: the admin's one-time link → a session.
    pub async fn handoff(&self, headers: &HeaderMap, query: Option<&str>, ip: &str) -> Response {
        let ticket = query
            .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("t=")))
            .map(|t| t.replace("%2E", ".").replace("%2e", "."))
            .unwrap_or_default();
        let now_s = self.engine.now() as f64 / 1000.0;
        let refused = || secure(redirect(&self.signin_url()), headers);
        let Some(v) = radiance_flow_events::ticket::verify_ticket_json(&ticket, &self.secret, now_s) else { return refused() };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&radiance_flow_events::js::stringify(&v)) else { return refused() };
        let s = |k: &str| json.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let (user, name, role, nonce) = (s("u"), s("n"), s("r"), s("j"));
        let e = json.get("e").and_then(serde_json::Value::as_f64).unwrap_or(0.0);
        // a link lives at most two minutes, and works once
        if user.is_empty() || name.is_empty() || !(role == "owner" || role == "staff") || e > now_s + 120.0 {
            return refused();
        }
        match self.engine.use_web_nonce(&nonce, (e * 1000.0) as i64 + 60_000).await {
            Ok(true) => {}
            _ => return refused(),
        }
        let Ok((token, expires)) = self.engine.create_web_session(&user, &name, &role, self.session_hours, ip).await else {
            return refused();
        };
        let max_age = (expires - self.engine.now()) / 1000;
        let mut r = redirect("/");
        if let Ok(v) = HeaderValue::from_str(&self.cookie(headers, &token, max_age)) {
            r.headers_mut().insert(header::SET_COOKIE, v);
        }
        secure(r, headers)
    }

    pub fn signin(&self, headers: &HeaderMap) -> Response {
        secure(redirect(&self.signin_url()), headers)
    }

    pub async fn me(&self, headers: &HeaderMap) -> Response {
        match self.session(headers).await {
            Some(s) => json(StatusCode::OK, &serde_json::json!({"name": s.name, "role": s.role, "expires": s.expires_at.to_string()}), headers),
            None => json(StatusCode::UNAUTHORIZED, &serde_json::json!({"code": "unauthenticated", "message": "sign in through admin.radianceph.com"}), headers),
        }
    }

    pub async fn logout(&self, headers: &HeaderMap) -> Response {
        if !csrf_ok(headers) {
            return json(StatusCode::FORBIDDEN, &serde_json::json!({"code": "permission_denied", "message": "X-Flow-CSRF missing"}), headers);
        }
        if let Some(t) = Self::cookie_token(headers) {
            let _ = self.engine.end_web_session(&t).await;
        }
        let mut r = StatusCode::NO_CONTENT.into_response();
        if let Ok(v) = HeaderValue::from_str(&self.cookie(headers, "", 0)) {
            r.headers_mut().insert(header::SET_COOKIE, v);
        }
        secure(r, headers)
    }

    /// The app's files; an app route (no file extension) is index.html, for a signed-in user only.
    pub async fn file(&self, headers: &HeaderMap, path: &str) -> Response {
        let Some(rel) = clean(path) else { return secure(StatusCode::NOT_FOUND.into_response(), headers) };
        // a repository's name may hold a dot (`/repositories/acme/site.com`): that is still the app's page
        let is_file = !rel.starts_with("repositories") && rel.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains('.'));
        if !is_file {
            if self.session(headers).await.is_none() {
                return self.signin(headers);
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
