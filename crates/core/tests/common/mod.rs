#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::path::Path;
use std::sync::Arc;

use radiance_flow_core::pb::{self, server_message::Msg};
use radiance_flow_core::{Config, Engine, Id, ManualClock};
use tokio::sync::mpsc;

/// 2026-11-16 05:00 in Manila (21:00 UTC the day before).
pub const T0: i64 = 1_763_240_400_000;

pub fn cfg(dir: &Path) -> Config {
    Config { db: dir.join("flow.sqlite"), ..Config::default() }
}

pub fn open(dir: &Path, clock: &Arc<ManualClock>) -> Arc<Engine> {
    Engine::open_with_clock(cfg(dir), Arc::clone(clock) as Arc<dyn radiance_flow_core::Clock>).unwrap()
}

pub struct Line {
    pub id: Id,
    pub conn: u64,
    pub rx: mpsc::Receiver<pb::ServerMessage>,
}

impl Line {
    pub fn assignments(&mut self) -> Vec<pb::Assignment> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            if let Some(Msg::Assign(a)) = m.msg {
                out.push(a);
            }
        }
        out
    }

    pub fn cancels(&mut self) -> Vec<pb::CancelJob> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            if let Some(Msg::Cancel(c)) = m.msg {
                out.push(c);
            }
        }
        out
    }
}

/// A stream runner that takes every job of its queues.
pub async fn runner(e: &Arc<Engine>, name: &str, queues: &[&str], cap: i32) -> Line {
    let id = e.ensure_internal_runner(name, queues, cap).await.unwrap();
    connect(e, id, &[]).await
}

pub async fn connect(e: &Arc<Engine>, id: Id, names: &[&str]) -> Line {
    let (tx, rx) = mpsc::channel(1024);
    let hello = pb::Hello { job_names: names.iter().map(|s| (*s).to_string()).collect(), ..Default::default() };
    let (conn, _) = e.connect_runner(id, &hello, tx, "127.0.0.1").unwrap();
    Line { id, conn, rx }
}

pub fn spec(name: &str) -> pb::JobSpec {
    pb::JobSpec { name: name.into(), payload: b"{}".to_vec(), ..Default::default() }
}

pub async fn dispatch(e: &Arc<Engine>, s: pb::JobSpec) -> pb::Job {
    e.dispatch("test", pb::DispatchRequest { spec: Some(s), request_id: String::new() }).await.unwrap().job.unwrap()
}

pub async fn complete(e: &Arc<Engine>, a: &pb::Assignment, ok: bool) -> pb::CompleteResponse {
    let id = a.job.as_ref().unwrap().id.clone();
    e.complete(&pb::CompleteRequest { job_id: id, lease: a.lease.clone(), ok, error: if ok { String::new() } else { "boom".into() }, ..Default::default() })
        .await
        .unwrap()
}

pub async fn state(e: &Arc<Engine>, id: &str) -> pb::JobState {
    pb::JobState::try_from(e.get_job(id).await.unwrap().job.unwrap().state).unwrap()
}
