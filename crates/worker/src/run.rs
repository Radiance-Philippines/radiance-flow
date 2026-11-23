//! `radiance-flow worker run`: connects, runs the jobs, reconnects forever, stops cleanly on SIGTERM.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use radiance_flow_client::{Client, Runner, RunnerOptions};
use tokio::signal::unix::{SignalKind, signal};

use crate::config::{Config, read_token};
use crate::exec::Worker;
use crate::passwd::Passwd;
use crate::stats::HostSampler;
use crate::{Result, err};

pub(crate) fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_string())
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

/// The host's OS name: `PRETTY_NAME` of `/etc/os-release` (empty when unreadable).
pub(crate) fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release").map(|t| pretty_name(&t)).unwrap_or_default()
}

fn pretty_name(os_release: &str) -> String {
    os_release
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|v| v.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .unwrap_or_default()
}

/// Loads `worker.toml` and runs until SIGTERM (or SIGINT): no new jobs, running ones get `drain` seconds (60 by
/// default), then they are cancelled.
pub async fn run(config: &Path) -> Result<()> {
    let cfg = Config::load(config)?;
    let mut term = signal(SignalKind::terminate()).map_err(|e| err(format!("cannot listen for SIGTERM: {e}")))?;
    let mut int = signal(SignalKind::interrupt()).map_err(|e| err(format!("cannot listen for SIGINT: {e}")))?;
    let shutdown = async move {
        tokio::select! {
            _ = term.recv() => tracing::info!("SIGTERM"),
            _ = int.recv() => tracing::info!("SIGINT"),
        }
    };
    let token = read_token(&cfg.token_file)?;
    run_config(cfg, token, shutdown).await
}

/// The same with a parsed config, the token and your own shutdown trigger.
pub async fn run_config<S>(cfg: Config, token: String, shutdown: S) -> Result<()>
where
    S: Future<Output = ()> + Send + 'static,
{
    let passwd = Passwd::load()?;
    let users = cfg.resolve_users(&passwd)?;
    let worker = Arc::new(Worker::new(cfg.clone(), users)?);
    run_worker(cfg, token, worker, shutdown).await
}

/// The same with a worker you built yourself (tests give it a [`crate::Launcher::Direct`] script launcher).
pub async fn run_worker<S>(cfg: Config, token: String, worker: Arc<Worker>, shutdown: S) -> Result<()>
where
    S: Future<Output = ()> + Send + 'static,
{
    let client = Client::connect_lazy(&cfg.url, Some(token))?;
    let sampler = Arc::new(Mutex::new(HostSampler::new()));
    let opts = RunnerOptions {
        job_names: cfg.job_names(),
        capacity: cfg.capacity,
        version: env!("CARGO_PKG_VERSION").to_string(),
        host: hostname(),
        os: os_name(),
        stats: Some(Arc::new(move || sampler.lock().sample())),
        // the worker's own kill (TERM, then KILL after kill_grace) needs to finish before the runner gives up
        cancel_grace: Duration::from_secs(cfg.kill_grace + 5),
    };
    tracing::info!(url = %cfg.url, jobs = ?opts.job_names, capacity = opts.capacity, "worker starting");
    let sweeper = worker.has_scripts().then(|| {
        let w = Arc::clone(&worker);
        tokio::spawn(async move {
            // run folders idle for more than 24 h go: at start, then every hour
            let mut tick = tokio::time::interval(Duration::from_secs(3600));
            loop {
                tick.tick().await;
                let w = Arc::clone(&w);
                if let Ok(removed) = tokio::task::spawn_blocking(move || w.cleanup_scripts()).await
                    && !removed.is_empty()
                {
                    tracing::info!(?removed, "removed idle script run folders");
                }
            }
        })
    });
    // artifacts: the folder's retention (at start, then every 6 hours: at least nightly) and the read-only listener
    let mut artifact_tasks = Vec::new();
    if let Some(a) = cfg.artifacts.clone() {
        let keep = a.keep_days;
        let root = a.root.clone();
        artifact_tasks.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(6 * 3600));
            loop {
                tick.tick().await;
                let root = root.clone();
                if let Ok(c) = tokio::task::spawn_blocking(move || crate::artifacts::cleanup(&root, std::time::SystemTime::now(), keep)).await {
                    tracing::info!(runs = c.runs, files = c.files, bytes = c.bytes, keep_days = keep, "artifact cleanup removed");
                }
            }
        }));
        if a.listen.is_some() {
            let secret_file = a.secret_file.clone();
            artifact_tasks.push(tokio::spawn(async move {
                let secret = match secret_file.as_deref().map(read_token) {
                    Some(Ok(s)) => s,
                    Some(Err(e)) => return tracing::error!("[artifacts] secret_file: {e}"),
                    None => return,
                };
                if let Err(e) = crate::artifacts::serve(a, secret).await {
                    tracing::error!("{e}");
                }
            }));
        }
    }
    Runner::new(client, opts).run_until(worker.handler(), shutdown, Duration::from_secs(cfg.drain)).await;
    if let Some(s) = sweeper {
        s.abort();
    }
    for t in artifact_tasks {
        t.abort();
    }
    tracing::info!("worker stopped");
    Ok(())
}

#[cfg(test)]
mod os_tests {
    use super::pretty_name;

    #[test]
    fn pretty_name_is_read_from_os_release() {
        let t = "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nID=ubuntu\n";
        assert_eq!(pretty_name(t), "Ubuntu 24.04.1 LTS");
        assert_eq!(pretty_name("ID=x\n"), "");
    }
}
