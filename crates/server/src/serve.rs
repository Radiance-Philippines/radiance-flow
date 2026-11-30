//! The listeners: the unix socket (store-loco), the tailnet (machine runners, admin, apps), and — after the hub swap,
//! by the owner's dialog — the public TLS port with the compat routes, /ws, /hooks and Connect for Hostinger.
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, State, WebSocketUpgrade};
use axum::http::{HeaderMap, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::service::TowerToHyperService;
use radiance_flow_core::{Engine, pb};
use radiance_flow_events::LiveHub;
use tower::ServiceExt;

use crate::api::Api;
use crate::auth::Auth;
use crate::grpc::Grpc;
use crate::hooks::Hooks;
use crate::ws::WsCtx;

/// The caller's address when the listener knows it (TCP, TLS); None on the unix socket.
pub struct Peer(pub Option<SocketAddr>);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Peer {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Peer(parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0)))
    }
}

#[derive(Clone)]
pub struct App {
    pub api: Arc<Api>,
    pub auth: Arc<Auth>,
    pub hooks: Arc<Hooks>,
    pub ws: Arc<WsCtx>,
    pub engine: Arc<Engine>,
    pub web: Option<Arc<crate::web::WebCtx>>,
}

async fn connect_route(
    State(app): State<App>,
    uri: Uri,
    headers: HeaderMap,
    Peer(peer): Peer,
    body: Bytes,
) -> Response {
    crate::connect::handle(Arc::clone(&app.api), Arc::clone(&app.auth), uri.path().to_string(), headers, peer, body).await
}

/// `GET /v1/secrets/<path>` (radiance-flow#41): a secret by path, or its names when the path ends in a slash.
async fn secret_get_route(State(app): State<App>, uri: Uri, headers: HeaderMap, Peer(peer): Peer) -> Response {
    crate::connect::secret_rest(Arc::clone(&app.api), Arc::clone(&app.auth), uri.path(), headers, peer).await
}

async fn hook_route(State(app): State<App>, Path(id): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    app.hooks.handle(&id, &headers, &body).await
}

async fn github_app_hook(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    app.hooks.handle_app(&headers, &body).await
}

async fn github_connect(State(app): State<App>, headers: HeaderMap) -> Response {
    crate::ghweb::connect(&app, &headers).await
}

async fn github_created(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    crate::ghweb::created(&app, &headers, uri.query()).await
}

async fn ws_route(State(app): State<App>, headers: HeaderMap, Peer(peer): Peer, upgrade: WebSocketUpgrade) -> Response {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    if !app.ws.origin_ok(origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ctx = Arc::clone(&app.ws);
    let addr = peer;
    upgrade.max_message_size(64 * 1024).on_upgrade(move |socket| crate::ws::run(ctx, socket, addr, false))
}

/// A scheduler more than this far behind is stuck: health answers 503 so the ribs02 watchdog (the radiance hub's
/// site round) raises an alert even though the process is still up.
const SCHEDULER_LATE_MS: i64 = 120_000;

async fn health(State(app): State<App>) -> Response {
    let now = app.engine.now();
    let up = (now - app.engine.started_ms) / 1000;
    let late_s = app.engine.schedules_late_ms(now) / 1000;
    let ok = late_s * 1000 <= SCHEDULER_LATE_MS;
    let body = serde_json::json!({"ok": ok, "version": app.engine.cfg.version, "up": up, "schedules_late_s": late_s});
    let code = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (code, [(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], body.to_string()).into_response()
}

/// The HTTP side: Connect, /ws, /hooks, Flow's health, and (when on) the live hub compat routes at the root.
pub fn http_router(app: App, compat: Option<Router>) -> Router {
    let mut r = Router::new()
        .route("/ws", get(ws_route))
        .route("/hooks/github-app", post(github_app_hook))
        .route("/hooks/{id}", post(hook_route))
        .route("/_flow/health", get(health))
        .route("/v1/secrets/{*path}", get(secret_get_route))
        .route("/{service}/{method}", post(connect_route))
        .layer(DefaultBodyLimit::max(crate::connect::MAX_BODY))
        .with_state(app);
    if let Some(c) = compat {
        r = r.merge(c);
    }
    r
}

// ---- Flow's own web app (flow.radianceph.com) --------------------------------------------------------------------

fn web_of(app: &App) -> Option<Arc<crate::web::WebCtx>> {
    app.web.clone()
}

async fn web_callback(State(app): State<App>, headers: HeaderMap, Peer(peer): Peer, uri: Uri) -> Response {
    let Some(w) = web_of(&app) else { return StatusCode::NOT_FOUND.into_response() };
    let ip = peer.map_or_else(|| "local".to_string(), |p| p.ip().to_string());
    w.callback(&headers, uri.query(), &ip).await
}

async fn web_signin(State(app): State<App>, headers: HeaderMap) -> Response {
    match web_of(&app) {
        Some(w) => w.signin(&headers).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn web_me(State(app): State<App>, headers: HeaderMap) -> Response {
    match web_of(&app) {
        Some(w) => w.me(&headers).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn web_logout(State(app): State<App>, headers: HeaderMap) -> Response {
    match web_of(&app) {
        Some(w) => w.logout(&headers).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn web_file(State(app): State<App>, headers: HeaderMap, uri: Uri) -> Response {
    match web_of(&app) {
        Some(w) => w.file(&headers, uri.path()).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The app's API calls: a bearer token works as anywhere; otherwise the session cookie plus `X-Flow-CSRF: 1`.
async fn web_connect(State(app): State<App>, uri: Uri, headers: HeaderMap, Peer(peer): Peer, body: Bytes) -> Response {
    let Some(w) = web_of(&app) else { return StatusCode::NOT_FOUND.into_response() };
    // the web app never carries a secret read, with a session or a token (radiance-flow#41)
    if is_secret_read(uri.path()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if headers.contains_key(header::AUTHORIZATION) || uri.path().ends_with("/Work/Register") {
        return crate::connect::handle(Arc::clone(&app.api), Arc::clone(&app.auth), uri.path().to_string(), headers, peer, body).await;
    }
    let resp = match w.session(&headers).await {
        None => (StatusCode::UNAUTHORIZED, [(header::CONTENT_TYPE, "application/json")], r#"{"code":"unauthenticated","message":"sign in through admin.radianceph.com"}"#).into_response(),
        Some(_) if !crate::web::csrf_ok(&headers) => {
            (StatusCode::FORBIDDEN, [(header::CONTENT_TYPE, "application/json")], r#"{"code":"permission_denied","message":"X-Flow-CSRF missing"}"#).into_response()
        }
        Some(s) => {
            let ip = peer.map_or_else(|| "local".to_string(), |p| p.ip().to_string());
            let p = crate::web::WebCtx::principal(&s, &ip);
            crate::connect::handle_as(Arc::clone(&app.api), uri.path().to_string(), headers.clone(), p, body).await
        }
    };
    crate::web::secure(resp, &headers)
}

/// The run page's Artifacts tab: the list (JSON).
async fn artifacts_list(State(app): State<App>, headers: HeaderMap, Peer(peer): Peer, axum::extract::Path(run): axum::extract::Path<String>) -> Response {
    let Some(w) = web_of(&app) else { return StatusCode::NOT_FOUND.into_response() };
    let ip = peer.map_or_else(|| "local".to_string(), |p| p.ip().to_string());
    crate::web::secure(crate::artifacts_web::list(&w, &headers, &ip, &run).await, &headers)
}

/// One artifact, sandboxed (its own CSP replaces the app's: `crate::artifacts_web::SANDBOX_CSP`).
async fn artifact_file(
    State(app): State<App>,
    headers: HeaderMap,
    uri: Uri,
    Peer(peer): Peer,
    axum::extract::Path((run, name)): axum::extract::Path<(String, String)>,
) -> Response {
    let Some(w) = web_of(&app) else { return StatusCode::NOT_FOUND.into_response() };
    let ip = peer.map_or_else(|| "local".to_string(), |p| p.ip().to_string());
    let download = uri.query().is_some_and(|q| q.split('&').any(|kv| kv == "download=1"));
    let ok = crate::artifacts_web::file(&w, &headers, &ip, &run, &name, download).await;
    if ok.headers().contains_key(header::CONTENT_SECURITY_POLICY) {
        return ok;
    }
    crate::web::secure(ok, &headers)
}

/// The app's live view: a signed-in session, same origin only.
async fn web_ws(State(app): State<App>, headers: HeaderMap, Peer(peer): Peer, upgrade: WebSocketUpgrade) -> Response {
    let Some(w) = web_of(&app) else { return StatusCode::NOT_FOUND.into_response() };
    let host = crate::web::host_of(&headers);
    let origin_ok = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|o| o.split("://").nth(1).is_some_and(|rest| rest.split(['/', ':']).next().unwrap_or("").eq_ignore_ascii_case(&host)));
    if !origin_ok || w.session(&headers).await.is_none() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ctx = Arc::clone(&app.ws);
    upgrade.max_message_size(64 * 1024).on_upgrade(move |socket| crate::ws::run(ctx, socket, peer, true))
}

/// The routes the web app's host gets: the app, its sign-in and API, and `/hooks/{id}` so GitHub can call Flow on
/// this host too (no session or cookie: the hook's own HMAC or bearer check is the auth). No compat routes.
pub fn web_router(app: App) -> Router {
    Router::new()
        // a GET of /hooks/<x> stays the app's, as before
        .route("/hooks/github-app", post(github_app_hook).get(web_file))
        .route("/github/app/connect", get(github_connect))
        .route("/github/app/created", get(github_created))
        .route("/hooks/{id}", post(hook_route).get(web_file))
        .route("/auth/callback", get(web_callback))
        .route("/auth/signin", get(web_signin))
        .route("/auth/me", get(web_me))
        .route("/auth/logout", post(web_logout))
        .route("/ws", get(web_ws))
        .route("/_flow/health", get(health))
        // the run page's Artifacts tab (session + same origin, checked in artifacts_web)
        .route("/_flow/artifacts/{run}", get(artifacts_list))
        .route("/_flow/artifact/{run}/{name}", get(artifact_file))
        // two-part paths are the API when POSTed, the app's files and pages when fetched (/assets/x.js, /jobs/<id>)
        .route("/{service}/{method}", post(web_connect).get(web_file))
        .fallback(get(web_file))
        .layer(DefaultBodyLimit::max(crate::connect::MAX_BODY))
        .with_state(app)
}

// ---- Secrets by path: mesh and unix socket only (radiance-flow#41) ---------------------------------------------------

/// Which listener a request came in on, as far as secret reads care (radiance-flow#41). Set by the listener wrapper
/// (`unix_guard`, `mesh_guard`, `public_guard`) around everything it serves; `Api` re-checks it before it answers a
/// read, so a request that got past the path guard still needs a listener that may answer it. Unset = refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The local unix socket.
    Unix,
    /// The mesh listener, and the caller's address is in the mesh.
    Mesh,
    /// Anything else: the public listener, or a mesh-listener caller outside the mesh (a proxy on this machine).
    Public,
}

tokio::task_local! {
    pub static REACH: Reach;
}

/// Whether the request being served may read secrets: only the unix socket and a real mesh caller.
pub fn reach_may_read_secrets() -> bool {
    REACH.try_with(|r| matches!(r, Reach::Unix | Reach::Mesh)).unwrap_or(false)
}

/// Whether a request path asks for a secret's value or names: the REST read, and the two RPCs over Connect or gRPC.
/// Judged twice, on the path as the router will use it (`connect::method_name`) and on a normalised copy (percent
/// escapes decoded, repeated slashes collapsed, lower case), so an odd spelling is refused rather than let through.
pub fn is_secret_read(path: &str) -> bool {
    fn hit(path: &str, lower: bool) -> bool {
        let p = crate::connect::method_name(path);
        let (get, list) = if lower { ("secrets/getsecretvalue", "secrets/listsecretnames") } else { ("Secrets/GetSecretValue", "Secrets/ListSecretNames") };
        p == "v1/secrets" || p.starts_with("v1/secrets/") || p == get || p == list
    }
    if hit(path, false) {
        return true;
    }
    let mut decoded = path.to_string();
    // decode up to three times: %252F is still a slash to a careless proxy
    for _ in 0..3 {
        let next = crate::connect::percent_decode(&decoded).unwrap_or_else(|| decoded.clone());
        if next == decoded {
            break;
        }
        decoded = next;
    }
    let decoded = decoded.replace('\\', "/");
    let mut flat = String::with_capacity(decoded.len());
    for c in decoded.chars() {
        if c == '/' && flat.ends_with('/') {
            continue;
        }
        flat.push(c.to_ascii_lowercase());
    }
    hit(&decoded, false) || hit(&flat, true)
}

/// The headscale mesh (100.64.0.0/10, fd7a:115c:a1e0::/48). Loopback is NOT the mesh: a proxy on this machine
/// (the web app's pass-through, a tunnel) shows up as 127.0.0.1 whatever the real caller is.
pub fn on_mesh(ip: std::net::IpAddr) -> bool {
    match ip.to_canonical() {
        std::net::IpAddr::V4(v4) => v4.octets()[0] == 100 && (v4.octets()[1] & 0xC0) == 64,
        std::net::IpAddr::V6(v6) => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// The public listener: any request for a secret's value or names is a plain 404, as if the route did not exist,
/// whatever token it carries (the decision comes before the token is even read).
pub fn public_guard(inner: Router) -> Router {
    guard(inner, Reach::Public)
}

/// The tailnet listener: secret reads are answered only to a caller whose address is in the mesh; loopback and
/// everything else is treated as public.
pub fn mesh_guard(inner: Router) -> Router {
    guard(inner, Reach::Mesh)
}

/// The unix socket: reads are answered (the socket's file mode is the access control).
pub fn unix_guard(inner: Router) -> Router {
    guard(inner, Reach::Unix)
}

fn guard(inner: Router, listener: Reach) -> Router {
    Router::new().fallback_service(tower::service_fn(move |req: Request<Body>| {
        let reach = match listener {
            Reach::Mesh if req.extensions().get::<ConnectInfo<SocketAddr>>().is_some_and(|c| on_mesh(c.0.ip())) => Reach::Mesh,
            Reach::Mesh => Reach::Public,
            other => other,
        };
        let refuse = reach == Reach::Public && is_secret_read(req.uri().path());
        let inner = inner.clone();
        async move {
            if refuse {
                return Ok::<Response, Infallible>(StatusCode::NOT_FOUND.into_response());
            }
            Ok(REACH.scope(reach, inner.oneshot(req)).await.unwrap_or_else(|e| match e {}))
        }
    }))
}

pub fn grpc_router(app: &App) -> Router {
    let g = Grpc { api: Arc::clone(&app.api), auth: Arc::clone(&app.auth) };
    tonic::service::Routes::new(pb::jobs_server::JobsServer::new(g.clone()))
        .add_service(pb::work_server::WorkServer::new(g.clone()))
        .add_service(pb::pipelines_server::PipelinesServer::new(g.clone()))
        .add_service(pb::schedules_server::SchedulesServer::new(g.clone()))
        .add_service(pb::events_server::EventsServer::new(g.clone()))
        .add_service(pb::hooks_server::HooksServer::new(g.clone()))
        .add_service(pb::github_server::GithubServer::new(g.clone()))
        .add_service(pb::quality_server::QualityServer::new(g.clone()))
        .add_service(pb::monitor_server::MonitorServer::new(g.clone()))
        .add_service(pb::secrets_server::SecretsServer::new(g.clone()))
        .add_service(pb::admin_server::AdminServer::new(g))
        .into_axum_router()
}

/// gRPC and Connect share paths: `application/grpc*` goes to tonic, everything else to the HTTP router.
pub fn split(grpc: Option<Router>, http: Router) -> Router {
    split_web(grpc, http, None)
}

/// As `split`, and requests for the web app's host names go to its router (only through Store's pass-through unless
/// configured otherwise; anything else for those names is 404).
pub fn split_web(grpc: Option<Router>, http: Router, web: Option<(Arc<crate::web::WebCtx>, Router)>) -> Router {
    Router::new().fallback_service(tower::service_fn(move |mut req: Request<Body>| {
        // HTTP/2 carries the host in :authority, not in a Host header; every handler reads Host, so give it one
        if !req.headers().contains_key(header::HOST)
            && let Some(v) = req.uri().authority().and_then(|a| header::HeaderValue::from_str(a.as_str().rsplit('@').next().unwrap_or("")).ok())
        {
            req.headers_mut().insert(header::HOST, v);
        }
        let is_grpc = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|c| c.starts_with("application/grpc"));
        let target = match &web {
            Some((ctx, router)) if ctx.serves(req.headers()) => {
                let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
                if ctx.peer_allowed(peer) { Some(router.clone()) } else { None }
            }
            _ => Some(match (&grpc, is_grpc) {
                (Some(g), true) => g.clone(),
                _ => http.clone(),
            }),
        };
        async move {
            match target {
                Some(t) => Ok::<Response, Infallible>(t.oneshot(req).await.unwrap_or_else(|e| match e {})),
                None => Ok(StatusCode::NOT_FOUND.into_response()),
            }
        }
    }))
}

pub async fn serve_tcp(addr: &str, router: Router) -> Result<(), String> {
    let l = tokio::net::TcpListener::bind(addr).await.map_err(|e| format!("{addr}: {e}"))?;
    tracing::info!("listening on {addr} (h2c, HTTP/1.1)");
    axum::serve(l, router.into_make_service_with_connect_info::<SocketAddr>()).await.map_err(|e| e.to_string())
}

pub async fn serve_unix(path: &std::path::Path, mode: u32, router: Router) -> Result<(), String> {
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let l = tokio::net::UnixListener::bind(path).map_err(|e| format!("{}: {e}", path.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    tracing::info!("listening on {}", path.display());
    axum::serve(l, router.into_make_service()).await.map_err(|e| e.to_string())
}

pub async fn serve_tls(addr: &str, tls: Arc<rustls::ServerConfig>, router: Router) -> Result<(), String> {
    let l = tokio::net::TcpListener::bind(addr).await.map_err(|e| format!("{addr}: {e}"))?;
    tracing::info!("listening on {addr} (TLS)");
    serve_tls_on(l, tls, router).await
}

/// The TLS accept loop on a bound listener (the tests bind 127.0.0.1:0).
pub async fn serve_tls_on(l: tokio::net::TcpListener, tls: Arc<rustls::ServerConfig>, router: Router) -> Result<(), String> {
    let acceptor = tokio_rustls::TlsAcceptor::from(tls);
    loop {
        let (tcp, peer) = match l.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("accept: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let router = router.clone();
        tokio::spawn(async move {
            let _ = tcp.set_nodelay(true);
            let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await else { return };
            let svc = router.map_request(move |mut r: Request<hyper::body::Incoming>| {
                r.extensions_mut().insert(ConnectInfo(peer));
                r.map(Body::new)
            });
            // hyper's timeouts need its timer: without .timer() the first request panics (and the release build
            // aborts), which is what ended the first hub swap attempt (2026-11-16)
            let mut b = auto::Builder::new(TokioExecutor::new());
            b.http1().timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(15));
            b.http2().timer(TokioTimer::new()).keep_alive_interval(Some(Duration::from_secs(30)));
            let _ = b.serve_connection_with_upgrades(TokioIo::new(stream), TowerToHyperService::new(svc)).await;
        });
    }
}

#[allow(dead_code)]
pub fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

#[allow(dead_code)]
fn any_route() -> axum::routing::MethodRouter<App> {
    any(|| async { StatusCode::NOT_FOUND })
}

#[allow(dead_code)]
pub fn hub_of(app: &App) -> Arc<LiveHub> {
    Arc::clone(&app.api.hub)
}
