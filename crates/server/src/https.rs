//! Flow → Hostinger (owner's ruling: "the store VPS calls a signed HTTPS URL"). Each HTTPS runner gets an in-process
//! line to the engine; every job sent on it becomes `POST <site>/_flow/run`, signed with HMAC over the method, the
//! path, the time and the body's SHA-256. The PHP side answers with NDJSON lines (log, heartbeat, checkpoint, output,
//! then result). The open request is the lease. If the connection drops first, PHP keeps going (`ignore_user_abort`)
//! and reports through Connect `Work/Complete` with the lease; the lease stays until the job's deadline.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use futures_util::StreamExt;
use parking_lot::Mutex;
use radiance_flow_core::{Engine, Id, pb, pb::server_message::Msg};
use ring::{digest, hmac};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::config::HttpsRunnerToml;

pub fn signature(secret: &str, method: &str, path: &str, time: &str, body: &[u8]) -> String {
    let body_hash = hex::encode(digest::digest(&digest::SHA256, body));
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let msg = format!("{method}\n{path}\n{time}\n{body_hash}");
    format!("sha256={}", hex::encode(hmac::sign(&key, msg.as_bytes()).as_ref()))
}

/// Where to call a runner: a URL with its own path (https://admin.radianceph.com/api/flow/run) is used as it is;
/// a bare site (https://posv3.radianceph.com) gets the default path. Returns (scheme://host[:port], path); the path
/// is what the signature covers.
pub fn endpoint(url: &str, default_path: &str) -> (String, String) {
    let after_scheme = url.find("://").map_or(0, |i| i + 3);
    match url[after_scheme..].find('/') {
        Some(i) if url.len() > after_scheme + i + 1 => (url[..after_scheme + i].to_string(), url[after_scheme + i..].to_string()),
        Some(i) => (url[..after_scheme + i].to_string(), default_path.to_string()),
        None => (url.to_string(), default_path.to_string()),
    }
}

pub struct HttpsCaller {
    engine: Arc<Engine>,
    http: reqwest::Client,
    cfg: HttpsRunnerToml,
    running: Mutex<HashSet<Id>>,
}

impl HttpsCaller {
    pub fn new(engine: Arc<Engine>, cfg: HttpsRunnerToml) -> Result<Arc<Self>, String> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("radiance-flow/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(4)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(HttpsCaller { engine, http, cfg, running: Mutex::new(HashSet::new()) }))
    }

    /// Starts a line per HTTPS runner, and new ones as the owner adds them.
    pub fn start(self: &Arc<Self>) {
        let me = Arc::clone(self);
        let mut changes = self.engine.subscribe_watch();
        tokio::spawn(async move {
            loop {
                for (id, _, _, cap) in me.engine.https_runners() {
                    let fresh = me.running.lock().insert(id);
                    if fresh {
                        let me2 = Arc::clone(&me);
                        tokio::spawn(async move { me2.line(id, cap).await });
                    }
                }
                // look again when a runner changes, or every 10 s
                let wait = async {
                    loop {
                        match changes.recv().await {
                            Ok(w) if w.topic == "flow.runners" => return,
                            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => std::future::pending::<()>().await,
                        }
                    }
                };
                let _ = tokio::time::timeout(Duration::from_secs(10), wait).await;
            }
        });
    }

    async fn line(self: Arc<Self>, runner: Id, capacity: i32) {
        let (tx, mut rx) = mpsc::channel::<pb::ServerMessage>(64);
        let hello = pb::Hello { version: env!("CARGO_PKG_VERSION").into(), host: "flow".into(), capacity, ..Default::default() };
        let conn = match self.engine.connect_runner(runner, &hello, tx, "flow") {
            Ok((c, _)) => c,
            Err(e) => {
                tracing::warn!("https runner {runner}: {e}");
                self.running.lock().remove(&runner);
                return;
            }
        };
        let calls: Arc<Mutex<HashMap<String, JoinHandle<()>>>> = Arc::new(Mutex::new(HashMap::new()));
        while let Some(m) = rx.recv().await {
            match m.msg {
                Some(Msg::Assign(a)) => {
                    let id = a.job.as_ref().map(|j| j.id.clone()).unwrap_or_default();
                    let me = Arc::clone(&self);
                    let calls2 = Arc::clone(&calls);
                    let id2 = id.clone();
                    let h = tokio::spawn(async move {
                        me.call(runner, a).await;
                        calls2.lock().remove(&id2);
                    });
                    calls.lock().insert(id, h);
                }
                Some(Msg::Cancel(c)) => {
                    // closing the request; the PHP side may still finish (its late answer is fenced if a retry ran)
                    if let Some(h) = calls.lock().remove(&c.job_id) {
                        h.abort();
                    }
                }
                _ => {}
            }
        }
        self.engine.disconnect_runner(runner, conn);
        self.running.lock().remove(&runner);
    }

    async fn call(&self, runner: Id, a: pb::Assignment) {
        let Some(job) = a.job.clone() else { return };
        let Ok(jid) = Id::parse(&job.id).ok_or(()) else { return };
        let Some((_, url, secret, _)) = self.engine.https_runners().into_iter().find(|(id, ..)| *id == runner) else { return };
        let timeout = job.spec.as_ref().map_or(0, |s| s.timeout_s);
        if self.cfg.max_job_s > 0 && timeout > self.cfg.max_job_s {
            // Hostinger ends a web request's PHP at about 240 s: never start what cannot finish
            let req = pb::CompleteRequest {
                job_id: job.id.clone(),
                lease: a.lease.clone(),
                ok: false,
                error: format!(
                    "timeout {timeout} s is longer than an HTTPS runner allows ({} s; Hostinger stops PHP at about 240 s): split it into pipeline steps",
                    self.cfg.max_job_s
                ),
                no_retry: true,
                ..Default::default()
            };
            let _ = self.engine.complete(&req).await;
            return;
        }
        let (base, path) = endpoint(&url, &self.cfg.path);
        let body = serde_json::to_vec(&a).unwrap_or_default();
        let time = (self.engine.now() / 1000).to_string();
        let sig = signature(&secret, "POST", &path, &time, &body);
        let left = (a.deadline - self.engine.now()).max(1_000) as u64 + 5_000;
        let req = self
            .http
            .post(format!("{base}{path}"))
            .timeout(Duration::from_millis(left))
            .header("Content-Type", "application/json")
            .header("Accept", "application/x-ndjson")
            .header("X-Flow-Time", &time)
            .header("X-Flow-Signature", sig)
            .header("X-Flow-Lease", &a.lease)
            .header("X-Flow-Job", &job.id)
            .header("X-Flow-Attempt", a.attempt.to_string())
            .body(body);
        let fail = |error: String, no_retry: bool| pb::CompleteRequest { job_id: job.id.clone(), lease: a.lease.clone(), ok: false, error, no_retry, ..Default::default() };
        let res = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                let _ = self.engine.complete(&fail(format!("call failed: {e}"), false)).await;
                return;
            }
        };
        let status = res.status();
        if !status.is_success() {
            let text: String = res.text().await.unwrap_or_default().chars().take(500).collect();
            let no_retry = matches!(status.as_u16(), 400 | 401 | 403 | 404 | 422);
            let _ = self.engine.complete(&fail(format!("HTTP {status}: {text}"), no_retry)).await;
            return;
        }
        // the open request is the lease
        let hold = {
            let engine = Arc::clone(&self.engine);
            let (job, lease) = (jid, a.lease.clone());
            let every = self.cfg.hold_every_s.max(1);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(every)).await;
                    if !engine.hold(job, &lease) {
                        return;
                    }
                }
            })
        };
        let mut stream = res.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut done = false;
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else { break };
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                if self.line_msg(&job.id, &a.lease, &line).await {
                    done = true;
                }
            }
            if buf.len() > 1024 * 1024 {
                buf.clear();
            }
        }
        if !done && !buf.is_empty() {
            done = self.line_msg(&job.id, &a.lease, &buf).await;
        }
        hold.abort();
        if !done {
            // the connection dropped before the result: PHP may still finish and report late
            self.engine.detach(jid, &a.lease);
        }
    }

    /// One NDJSON line; true when it was the result.
    async fn line_msg(&self, job: &str, lease: &str, line: &[u8]) -> bool {
        let text = String::from_utf8_lossy(line);
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
            let _ = self.engine.log(job, lease, line);
            return false;
        };
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let map = |k: &str| -> std::collections::HashMap<String, String> {
            v.get(k)
                .and_then(|o| o.as_object())
                .map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_string))).collect())
                .unwrap_or_default()
        };
        match s("type").as_str() {
            "log" => {
                let mut d = s("data");
                d.push('\n');
                let _ = self.engine.log(job, lease, d.as_bytes());
                false
            }
            "heartbeat" => {
                if let Some(id) = Id::parse(job) {
                    self.engine.hold(id, lease);
                }
                false
            }
            "checkpoint" => {
                let data = base64::engine::general_purpose::STANDARD.decode(s("data")).unwrap_or_default();
                let _ = self.engine.checkpoint(job, lease, data).await;
                false
            }
            "output" => {
                let _ = self.engine.output(job, lease, &map("outputs"));
                false
            }
            "result" => {
                let req = pb::CompleteRequest {
                    job_id: job.to_string(),
                    lease: lease.to_string(),
                    ok: v.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false),
                    error: s("error"),
                    outputs: map("outputs"),
                    no_retry: v.get("no_retry").and_then(serde_json::Value::as_bool).unwrap_or(false),
                    output_tail: Vec::new(),
                };
                if let Err(e) = self.engine.complete(&req).await {
                    tracing::warn!("https result {job}: {e}");
                }
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn endpoints() {
        let d = "/_flow/run";
        assert_eq!(super::endpoint("https://posv3.radianceph.com", d), ("https://posv3.radianceph.com".into(), d.into()));
        assert_eq!(super::endpoint("https://posv3.radianceph.com/", d), ("https://posv3.radianceph.com".into(), d.into()));
        assert_eq!(
            super::endpoint("https://admin.radianceph.com/api/flow/run", d),
            ("https://admin.radianceph.com".into(), "/api/flow/run".into())
        );
        assert_eq!(super::endpoint("http://127.0.0.1:8080/x/y", d), ("http://127.0.0.1:8080".into(), "/x/y".into()));
        assert_eq!(
            super::endpoint("https://posv3.radianceph.com/_flow/run/", d),
            ("https://posv3.radianceph.com".into(), "/_flow/run/".into())
        );
    }
}
