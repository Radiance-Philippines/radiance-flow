//! The Radiance Flow server: gRPC, Connect unary, the /ws WebSocket, inbound and outbound webhooks, the HTTPS job
//! caller for Hostinger, and the live hub compat routes, around one engine.
pub mod api;
pub mod artifacts_web;
pub mod auth;
pub mod config;
pub mod connect;
pub mod ghapp;
pub mod ghhook;
pub mod ghweb;
pub mod oidc;
pub mod github;
pub mod githubapi;
pub mod quality_api;
pub mod grpc;
pub mod hooks;
pub mod https;
pub mod internal;
pub mod proc;
pub mod secrets_api;
pub mod serve;
pub mod tls;
pub mod web;
pub mod ws;

use std::path::Path;
use std::sync::Arc;

use radiance_flow_core::{Engine, pb};
use radiance_flow_events::{LiveConfig, LiveHub};

use crate::config::{AppsToml, FlowToml, read_secret};

/// Everything the listeners serve, built from the config files (also used by the tests and the bench).
pub struct Built {
    pub engine: Arc<Engine>,
    pub app: serve::App,
    pub compat: Option<axum::Router>,
    pub flow: FlowToml,
}

pub async fn build(flow: FlowToml, apps: &AppsToml, engine: Arc<Engine>) -> Result<Built, String> {
    let compat_secret = match &flow.compat.secret_file {
        Some(p) if flow.compat.enabled => Some(read_secret(p).map_err(|e| format!("{}: {e}", p.display()))?),
        _ => None,
    };
    let hub = LiveHub::new(LiveConfig {
        max_lines: flow.compat.max_lines,
        max_per_ip: flow.compat.max_per_ip,
        ..LiveConfig::default()
    });
    // the POS live line is a memory-only topic
    if engine.topic_kind(&flow.compat.topic) != pb::TopicKind::Live {
        engine
            .put_topic(pb::Topic { name: flow.compat.topic.clone(), kind: pb::TopicKind::Live as i32, ..Default::default() }, "flow")
            .await
            .map_err(|e| e.to_string())?;
    }
    // The personal token (github_token_file) and the GitHub App (github_app_dir) together: the App's installation
    // token is used for the repos it covers, the personal token for the rest (docs/GITHUB.md).
    let personal = match &flow.github_token_file {
        Some(p) => Some(read_secret(p).map_err(|e| format!("{}: {e}", p.display()))?),
        None => None,
    };
    let ghapp = ghapp::GhApp::new(Arc::clone(&engine), flow.github_app_dir.clone(), &flow.github_org, &flow.github_app_url).map_err(|e| e.to_string())?;
    let github = Some(github::GitHub::build(personal, Some(Arc::new(ghapp))).map_err(|e| e.to_string())?);
    if let Some(g) = &github {
        // pre-merge CI: commit statuses (no App), Check Runs (App) and the token `uses: checkout` gets
        engine.set_status_poster(Arc::new(g.clone()));
        engine.set_check_poster(Arc::new(g.clone()));
        engine.set_repo_tokens(Arc::new(g.clone()));
        // pipeline templates (devops-utilities and other repositories of the organisation)
        engine.set_template_fetcher(Arc::new(g.clone()));
    }
    let api = Arc::new(api::Api {
        engine: Arc::clone(&engine),
        hub: Arc::clone(&hub),
        live_topic: flow.compat.topic.clone(),
        runner_url: flow.runner_url.clone(),
        github: github.clone(),
        started: std::time::Instant::now(),
        secret_reads: auth::Buckets::default(),
    });
    let auth = Arc::new(auth::Auth::new(apps, Arc::clone(&engine)));
    let mut tickets = Vec::new();
    for t in &apps.ticket {
        tickets.push(ws::TicketKey {
            app: t.app.clone(),
            kind: t.kind.clone(),
            secret: read_secret(&t.secret_file).map_err(|e| format!("{}: {e}", t.secret_file.display()))?,
        });
    }
    if let Some(s) = &compat_secret
        && !tickets.iter().any(|t| t.kind == "pos")
    {
        tickets.push(ws::TicketKey { app: "posv3".into(), kind: "pos".into(), secret: s.clone() });
    }
    let ws = Arc::new(ws::WsCtx {
        engine: Arc::clone(&engine),
        hub: Arc::clone(&hub),
        live_topic: flow.compat.topic.clone(),
        tickets,
        origins: flow.ws.origins.clone(),
        buffer: flow.ws.buffer,
        version: engine.cfg.version.clone(),
    });
    let compat = compat_secret.map(|secret| {
        let mut c = radiance_flow_events::compat::CompatConfig::new(secret);
        c.origins.clone_from(&flow.compat.origins);
        c.topic.clone_from(&flow.compat.topic);
        c.version = format!("radiance-flow/{}", engine.cfg.version);
        radiance_flow_events::compat::router(Arc::clone(&hub), c)
    });
    let hooks = Arc::new(hooks::Hooks::new(Arc::clone(&engine), github));
    let web = match &flow.web {
        Some(w) => {
            if w.handoff_secret_file.is_some() || w.admin_url.is_some() {
                tracing::warn!("[web] handoff_secret_file and admin_url are ignored: the web app signs in with Radiance ID ([web.oidc])");
            }
            let o = w.oidc.as_ref().ok_or("[web] needs a [web.oidc] section (Radiance ID sign-in); the admin handoff is gone")?;
            let oidc = oidc::OidcCtx::new(o, read_secret(&o.client_secret_file).map_err(|e| format!("{}: {e}", o.client_secret_file.display()))?)?;
            Some(Arc::new(web::WebCtx {
            engine: Arc::clone(&engine),
            hosts: w.hosts.iter().map(|h| h.to_ascii_lowercase()).collect(),
            dir: w.dir.clone(),
            oidc,
            session_hours: w.session_hours,
            loopback_only: w.loopback_only,
            artifacts: match &flow.artifacts {
                Some(a) => Some(artifacts_web::ArtifactSource::new(&a.url, read_secret(&a.secret_file).map_err(|e| format!("{}: {e}", a.secret_file.display()))?)?),
                None => None,
            },
            }))
        }
        None => None,
    };
    let app = serve::App { api, auth, hooks, ws, engine: Arc::clone(&engine), web };
    Ok(Built { engine, app, compat, flow })
}

/// `radiance-flow serve`.
pub async fn run(config: &Path) -> Result<(), String> {
    let flow = FlowToml::load(config)?;
    let apps = AppsToml::load(&flow.apps)?;
    let engine = Engine::open(flow.engine_config()?).map_err(|e| e.to_string())?;
    let built = build(flow, &apps, Arc::clone(&engine)).await?;
    engine.start();
    internal::start(Arc::clone(&engine)).await?;
    https::HttpsCaller::new(Arc::clone(&engine), built.flow.https_runner.clone())?.start();
    let grpc = serve::grpc_router(&built.app);
    let inner = serve::http_router(built.app.clone(), None);
    let mut tasks = tokio::task::JoinSet::new();
    if let Some(sock) = built.flow.unix_socket.clone() {
        let r = serve::unix_guard(serve::split(Some(grpc.clone()), inner.clone()));
        let mode = built.flow.socket_mode;
        tasks.spawn(async move { serve::serve_unix(&sock, mode, r).await });
    }
    let web = built.app.web.clone().map(|w| (w, serve::web_router(built.app.clone())));
    if let Some(addr) = built.flow.tailnet.clone() {
        let r = serve::mesh_guard(serve::split_web(Some(grpc.clone()), serve::http_router(built.app.clone(), built.compat.clone()), web.clone()));
        tasks.spawn(async move { serve::serve_tcp(&addr, r).await });
    }
    if built.flow.public.enabled {
        let p = built.flow.public.clone();
        let (Some(cert), Some(key)) = (p.cert.clone(), p.key.clone()) else {
            return Err("public listener: cert and key are needed".into());
        };
        let tls = tls::server_config(cert, key)?;
        let g = if p.grpc { Some(grpc.clone()) } else { None };
        let r = serve::public_guard(serve::split_web(g, serve::http_router(built.app.clone(), built.compat.clone()), web.clone()));
        tasks.spawn(async move { serve::serve_tls(&p.listen, tls, r).await });
    }
    if tasks.is_empty() {
        return Err("no listener configured (unix_socket, tailnet or public)".into());
    }
    let stop = async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).map_err(|e| e.to_string())?;
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        Ok::<(), String>(())
    };
    tokio::select! {
        r = stop => { r?; }
        Some(r) = tasks.join_next() => {
            engine.shutdown().await;
            return r.map_err(|e| e.to_string())?;
        }
    }
    tracing::info!("stopping");
    engine.shutdown().await;
    Ok(())
}
