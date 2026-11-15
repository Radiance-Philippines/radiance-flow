//! A standalone server with the Node live hub's environment, for the contract test.
//!
//! `PORT` (3000), `HOST` (0.0.0.0), `LIVE_SECRET` or `LIVE_SECRET_FILE` (32+ characters, else exit 1),
//! `ALLOWED_ORIGINS` (comma separated), `LIVE_MAX_CLIENTS` (1500), `LIVE_MAX_PER_IP` (60).
//! Plain HTTP/1.1; SIGTERM stops it.

use std::net::SocketAddr;
use std::process::ExitCode;

use radiance_flow_events::LiveHub;
use radiance_flow_events::compat::{CompatConfig, router};
use radiance_flow_events::hub::LiveConfig;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// `Number(env.X || default)`; a value that is not a number falls back to the default here (Node would run with NaN).
fn number(name: &str, default: usize) -> usize {
    env(name).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(default)
}

#[tokio::main]
async fn main() -> ExitCode {
    let secret_from_file = env("LIVE_SECRET_FILE").and_then(|p| std::fs::read_to_string(p).ok()).map(|t| t.trim().to_owned()).unwrap_or_default();
    let secret = env("LIVE_SECRET").unwrap_or(secret_from_file);
    if secret.chars().count() < 32 {
        eprintln!("live-hub: no secret (LIVE_SECRET or LIVE_SECRET_FILE, 32+ characters)");
        return ExitCode::from(1);
    }
    let origins: Vec<String> = env("ALLOWED_ORIGINS")
        .unwrap_or_else(|| "https://posv3.radianceph.com".to_owned())
        .split(',')
        .map(|o| o.trim().to_owned())
        .filter(|o| !o.is_empty())
        .collect();
    let host = env("HOST").unwrap_or_else(|| "0.0.0.0".to_owned());
    let port = number("PORT", 3000);
    let cfg = LiveConfig { max_lines: number("LIVE_MAX_CLIENTS", 1500), max_per_ip: number("LIVE_MAX_PER_IP", 60), ..LiveConfig::default() };
    let hub = LiveHub::new(cfg);
    let mut compat = CompatConfig::new(secret);
    compat.origins.clone_from(&origins);
    let app = router(hub, compat).into_make_service_with_connect_info::<SocketAddr>();

    let listener = match TcpListener::bind(format!("{host}:{port}")).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("live-hub: cannot listen on {host}:{port}: {e}");
            return ExitCode::from(1);
        }
    };
    println!("live-hub (push) on {host}:{port}, origins {}", origins.join(" "));
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        eprintln!("live-hub: cannot watch SIGTERM");
        return ExitCode::from(1);
    };
    tokio::select! {
        r = axum::serve(listener, app) => {
            if let Err(e) = r {
                eprintln!("live-hub: {e}");
                return ExitCode::from(1);
            }
        }
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    ExitCode::SUCCESS
}
