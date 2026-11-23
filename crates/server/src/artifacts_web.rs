//! The run page's Artifacts tab (docs/STEPS.md §10): the list, "Open" and "Download".
//!
//! Who may: the same as viewing a run (a signed-in web session, owner or staff: the monitor scope).
//! Where the bytes are: on the runner (ribs02 `/srv/data/flow-artifacts`, 30 days). Flow asks the runner's listener for
//! one file with a bearer secret and streams the answer; nothing is kept on this machine.
//! The file is somebody's HTML: it is served with a `sandbox` Content-Security-Policy (no same-origin, so no cookies,
//! no storage and no calls to Flow), `default-src 'none'` (no network at all), `nosniff` and `no-store`.
#![allow(clippy::result_large_err)] // the Err side is the HTTP answer itself
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use radiance_flow_core::Id;
use radiance_flow_proto::artifact_wire as aw;

use crate::auth::Principal;
use crate::web::WebCtx;

/// Where Flow fetches files from.
pub struct ArtifactSource {
    /// `http://100.x.y.z:7421`, no trailing slash.
    pub url: String,
    pub secret: String,
    pub client: reqwest::Client,
}

impl ArtifactSource {
    pub fn new(url: &str, secret: String) -> Result<Self, String> {
        let url = url.trim_end_matches('/').to_owned();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("[artifacts] url must start with http:// or https://".into());
        }
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .read_timeout(std::time::Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { url, secret, client })
    }
}

/// The CSP of every served artifact. `sandbox allow-scripts` without `allow-same-origin` gives the page an opaque
/// origin: its scripts run (the report's own folding and filtering) but cannot read Flow's cookies or storage, and
/// `default-src 'none'` leaves them no network; only inline script and style and `data:` images work.
pub const SANDBOX_CSP: &str = "sandbox allow-scripts; default-src 'none'; img-src data:; font-src data:; media-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], serde_json::json!({"code": code, "message": message}).to_string()).into_response()
}

/// A file name for `Content-Disposition`: the cleaned name only, so nothing can break the header.
fn disposition(kind: &str, name: &str) -> String {
    format!("{kind}; filename=\"{name}.html\"")
}

/// The headers of a served artifact; `download` makes the browser save it instead of showing it.
pub fn file_headers(name: &str, size: Option<u64>, download: bool) -> HeaderMap {
    let mut h = HeaderMap::new();
    let mut put = |k: header::HeaderName, v: &str| {
        if let Ok(v) = HeaderValue::from_str(v) {
            h.insert(k, v);
        }
    };
    put(header::CONTENT_TYPE, "text/html; charset=utf-8");
    put(header::CONTENT_SECURITY_POLICY, SANDBOX_CSP);
    put(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    put(header::CACHE_CONTROL, "private, no-store");
    put(header::REFERRER_POLICY, "no-referrer");
    put(header::CONTENT_DISPOSITION, &disposition(if download { "attachment" } else { "inline" }, name));
    put(header::HeaderName::from_static("cross-origin-resource-policy"), "same-origin");
    if let Some(n) = size {
        put(header::CONTENT_LENGTH, &n.to_string());
    }
    h
}

/// The caller behind the cookie, if it may view runs.
async fn caller(w: &WebCtx, headers: &HeaderMap, ip: &str) -> Result<Principal, Response> {
    let Some(s) = w.session(headers).await else { return Err(error(StatusCode::UNAUTHORIZED, "unauthenticated", "sign in through admin.radianceph.com")) };
    let p = WebCtx::principal(&s, ip);
    allowed(&p)?;
    Ok(p)
}

/// Viewing a run's artifacts takes what viewing the run takes.
pub fn allowed(p: &Principal) -> Result<(), Response> {
    p.require_monitor().map_err(|_| error(StatusCode::FORBIDDEN, "permission_denied", "you may not view this run"))
}

fn run_id(s: &str) -> Result<Id, Response> {
    Id::parse(s).ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid_argument", "run id"))
}

/// `GET /_flow/artifacts/<run id>`: the run's artifacts as JSON.
pub async fn list(w: &WebCtx, headers: &HeaderMap, ip: &str, run: &str) -> Response {
    if let Err(r) = caller(w, headers, ip).await {
        return r;
    }
    let run = match run_id(run) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let now = w.engine.now();
    match w.engine.artifacts_of(run).await {
        Ok(rows) => {
            let items: Vec<_> = rows
                .iter()
                .map(|a| {
                    serde_json::json!({
                        "name": a.name, "step": a.step, "size": a.size, "sha256": a.sha256,
                        "createdAt": a.created_at, "expiresAt": a.expires_at, "expired": a.expired(now),
                        "keepDays": aw::KEEP_DAYS,
                    })
                })
                .collect();
            (StatusCode::OK, [(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], serde_json::json!({"artifacts": items}).to_string()).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, "internal", &e.to_string()),
    }
}

/// `GET /_flow/artifact/<run id>/<name>[?download=1]`: the file, sandboxed.
pub async fn file(w: &WebCtx, headers: &HeaderMap, ip: &str, run: &str, name: &str, download: bool) -> Response {
    if let Err(r) = caller(w, headers, ip).await {
        return r;
    }
    let run = match run_id(run) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let Ok(clean) = aw::clean_name(name) else { return error(StatusCode::NOT_FOUND, "not_found", "no such artifact") };
    if clean != name {
        return error(StatusCode::NOT_FOUND, "not_found", "no such artifact");
    }
    let found = match w.engine.artifact_of(run, name).await {
        Ok(f) => f,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, "internal", &e.to_string()),
    };
    let Some(a) = found else { return error(StatusCode::NOT_FOUND, "not_found", "no such artifact") };
    let gone = || error(StatusCode::GONE, "expired", &format!("expired after {} days", aw::KEEP_DAYS));
    if a.expired(w.engine.now()) {
        return gone();
    }
    let Some(src) = &w.artifacts else { return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "artifact storage is not set up on this Flow") };
    if !aw::valid_key(&a.key) {
        return error(StatusCode::NOT_FOUND, "not_found", "no such artifact");
    }
    let resp = match src.client.get(format!("{}/a/{}", src.url, a.key)).bearer_auth(&src.secret).send().await {
        Ok(r) => r,
        Err(_) => return error(StatusCode::BAD_GATEWAY, "unavailable", "the runner that holds this file cannot be reached right now"),
    };
    match resp.status().as_u16() {
        200 => {}
        404 => return gone(),
        _ => return error(StatusCode::BAD_GATEWAY, "unavailable", "the runner did not give the file"),
    }
    let len = resp.content_length();
    let mut out = Response::new(Body::from_stream(resp.bytes_stream()));
    *out.headers_mut() = file_headers(name, len, download);
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_sandbox_headers() {
        let h = file_headers("evidence", Some(10), false);
        let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.starts_with("sandbox allow-scripts;"));
        assert!(!csp.contains("allow-same-origin"));
        assert!(csp.contains("default-src 'none'"));
        assert!(!csp.contains("connect-src"));
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(h[header::CONTENT_DISPOSITION], "inline; filename=\"evidence.html\"");
        assert_eq!(file_headers("evidence", None, true)[header::CONTENT_DISPOSITION], "attachment; filename=\"evidence.html\"");
        assert_eq!(h[header::CONTENT_LENGTH], "10");
    }
}
