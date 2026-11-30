//! The two browser addresses of the GitHub App manifest flow (issue #22), on the web host and for the owner only:
//! `GET /github/app/connect` (a page whose one button posts the manifest to GitHub) and `GET /github/app/created`
//! (where GitHub sends the owner back with a one-time `code` and our `state`).
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use radiance_flow_core::Error;

use crate::serve::App;
use crate::web::{redirect, secure};

fn page(status: StatusCode, html: String, form_to: &str, headers: &HeaderMap) -> Response {
    let mut r = secure((status, [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], html).into_response(), headers);
    // this page alone may send a form, and only to GitHub
    let csp = format!("default-src 'none'; style-src 'unsafe-inline'; form-action {form_to}; base-uri 'none'; frame-ancestors 'none'");
    if let Ok(v) = HeaderValue::from_str(&csp) {
        r.headers_mut().insert("content-security-policy", v);
    }
    r
}

fn plain(status: StatusCode, text: &str, headers: &HeaderMap) -> Response {
    secure((status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], text.to_owned()).into_response(), headers)
}

/// The owner behind the session, or the response that sends everyone else away.
async fn owner(app: &App, headers: &HeaderMap) -> Result<(), Response> {
    let Some(web) = app.web.as_ref() else { return Err(StatusCode::NOT_FOUND.into_response()) };
    match web.session(headers).await {
        None => Err(web.signin(headers).await),
        Some(s) if !s.is_owner() => Err(plain(StatusCode::FORBIDDEN, "Only the owner can connect GitHub.", headers)),
        Some(_) => Ok(()),
    }
}

pub async fn connect(app: &App, headers: &HeaderMap) -> Response {
    if let Err(r) = owner(app, headers).await {
        return r;
    }
    let Some(gh) = app.hooks.github.as_ref().and_then(|g| g.app()) else { return StatusCode::NOT_FOUND.into_response() };
    if gh.creds().is_some() {
        return secure(redirect("/repositories"), headers);
    }
    let html = match gh.new_state().await.and_then(|state| gh.connect_page(&state)) {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!("github app connect: {e}");
            return plain(StatusCode::INTERNAL_SERVER_ERROR, "Could not start. Try again.", headers);
        }
    };
    page(StatusCode::OK, html, gh.web_origin(), headers)
}

pub async fn created(app: &App, headers: &HeaderMap, query: Option<&str>) -> Response {
    if let Err(r) = owner(app, headers).await {
        return r;
    }
    let Some(gh) = app.hooks.github.as_ref().and_then(|g| g.app()) else { return StatusCode::NOT_FOUND.into_response() };
    let q = |key: &str| query.and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix(key).and_then(|v| v.strip_prefix('=')))).unwrap_or("");
    let to = match gh.complete(q("code"), q("state")).await {
        Ok(_) => "/repositories?connected=1".to_owned(),
        Err(Error::Denied(_)) => "/repositories?github_error=expired".to_owned(),
        Err(Error::AlreadyExists(_)) => "/repositories?github_error=exists".to_owned(),
        Err(Error::Invalid(_)) => "/repositories?github_error=code".to_owned(),
        Err(e) => {
            tracing::warn!("github app created: {e}");
            "/repositories?github_error=refused".to_owned()
        }
    };
    secure(redirect(&to), headers)
}
