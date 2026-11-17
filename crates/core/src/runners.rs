//! Runners: anything that runs jobs (owner: "mag add ng runners page", "add the agent/runners monitoring /
//! registration page"). Machine runners register with a one-time code from the admin and wait for the owner's
//! approval; HTTPS runners (Hostinger sites) are added by the owner with their URL; Flow's own in-process runner
//! handles queue "flow". Tokens are kept only as SHA-256.
use std::sync::Arc;

use prost::Message;
use radiance_flow_proto::v1::{self as pb, RunnerKind, RunnerState, ServerMessage, server_message::Msg};
use rusqlite::{OptionalExtension, params};

use crate::engine::{Engine, RunnerMem};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::jobs::page_size;

pub fn sha256_hex(s: &str) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, s.as_bytes()))
}

/// A bare site loses its trailing slash ("https://x/" → "https://x"); a URL with a path keeps it exactly.
pub(crate) fn site_url(url: &str) -> String {
    let after = url.find("://").map_or(0, |i| i + 3);
    match url[after..].find('/') {
        Some(i) if url[after + i..].trim_end_matches('/').is_empty() => url[..after + i].to_string(),
        _ => url.to_string(),
    }
}

fn join(v: &[String]) -> String {
    v.join(",")
}

fn clean_list(v: &[String]) -> Vec<String> {
    let mut out: Vec<String> = v.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    out.dedup();
    out
}

impl Engine {
    pub fn runner_for_token(&self, token: &str) -> Option<Id> {
        let h = sha256_hex(token);
        self.st.lock().runner_tokens.get(&h).copied()
    }

    pub fn runner_name(&self, id: Id) -> Option<String> {
        self.st.lock().runners.get(&id).map(|r| r.name.clone())
    }

    pub fn runner_kind(&self, id: Id) -> Option<i32> {
        self.st.lock().runners.get(&id).map(|r| r.kind)
    }

    /// HTTPS runners and their signing secrets (the server's HTTPS caller connects one line per runner).
    pub fn https_runners(&self) -> Vec<(Id, String, String, i32)> {
        self.st
            .lock()
            .runners
            .values()
            .filter(|r| r.kind == RunnerKind::Https as i32)
            .map(|r| (r.id, r.url.clone(), r.secret.clone(), r.capacity))
            .collect()
    }

    fn runner_proto(&self, r: &RunnerMem) -> pb::Runner {
        let current = r.running.iter().map(ToString::to_string).collect();
        let done = r.done_today + r.failed_today;
        pb::Runner {
            id: r.id.to_string(),
            name: r.name.clone(),
            kind: r.kind,
            labels: r.labels.clone(),
            queues: r.queues.clone(),
            job_names: if r.job_names.is_empty() {
                r.conn.as_ref().map(|c| c.allow.clone()).unwrap_or_default()
            } else {
                r.job_names.clone()
            },
            capacity: r.capacity,
            version: r.version.clone(),
            host: r.host.clone(),
            state: r.shown_state() as i32,
            last_heartbeat: r.last_seen,
            current_jobs: current,
            done_today: r.done_today,
            failed_today: r.failed_today,
            avg_runtime_ms: if done > 0 { r.runtime_today_ms as f64 / done as f64 } else { 0.0 },
            url: r.url.clone(),
            stats: r.stats.clone(),
            created_at: r.created_at,
            token_last_used: r.last_seen,
            token_last_ip: r.token_last_ip.clone(),
            offline_alert_s: r.offline_alert_s,
            connected_at: r.conn.as_ref().map_or(0, |c| c.since),
            os: r.os.clone(),
        }
    }

    pub fn list_runners(&self, req: &pb::ListRunnersRequest) -> pb::ListRunnersResponse {
        let st = self.st.lock();
        let q = req.search.to_lowercase();
        let mut all: Vec<&RunnerMem> = st
            .runners
            .values()
            .filter(|r| q.is_empty() || r.name.to_lowercase().contains(&q) || r.labels.iter().any(|l| l.to_lowercase().contains(&q)))
            .collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        let total = all.len() as i64;
        let size = page_size(req.page.as_ref());
        let start = req.page.as_ref().map_or(0, |p| all.iter().position(|r| r.name.as_str() > p.after.as_str()).unwrap_or(all.len()))
            .min(all.len());
        let slice: Vec<pb::Runner> = all[start..].iter().take(size).map(|r| self.runner_proto(r)).collect();
        let next = if start + size < all.len() { slice.last().map(|r| r.name.clone()).unwrap_or_default() } else { String::new() };
        pb::ListRunnersResponse { runners: slice, page: Some(pb::PageInfo { next, total }) }
    }

    pub async fn runner_detail(self: &Arc<Self>, id: &str) -> Result<pb::RunnerDetail> {
        let rid = Id::parse(id).ok_or_else(|| Error::Invalid("runner id".into()))?;
        let (runner, name, created) = {
            let st = self.st.lock();
            let r = st.runners.get(&rid).ok_or_else(|| Error::NotFound(format!("runner {id}")))?;
            (self.runner_proto(r), r.name.clone(), r.created_at)
        };
        let recent = self
            .list_jobs(pb::ListJobsRequest {
                runner: name.clone(),
                page: Some(pb::Page { size: 20, after: String::new() }),
                ..Default::default()
            })
            .await?
            .jobs;
        let now = self.now();
        let load = self.metrics_points("runner", &name, now - 24 * 3_600_000, now).await?;
        let up = if runner.connected_at > 0 { (now - runner.connected_at) / 1000 } else { 0 };
        let _ = created;
        Ok(pb::RunnerDetail { runner: Some(runner), recent, load, uptime_s: up })
    }

    /// Admin: a one-time registration code (1 h, kept hashed) and the setup command for a new machine/stream runner.
    pub async fn create_registration(
        self: &Arc<Self>,
        req: pb::CreateRegistrationRequest,
        runner_url: &str,
        actor: &str,
    ) -> Result<pb::Registration> {
        if !crate::jobs::valid_name(&req.name, 64) {
            return Err(Error::Invalid("runner name: lower-case letters, digits and ._:-/".into()));
        }
        if req.kind == RunnerKind::Https as i32 {
            return Err(Error::Invalid("HTTPS runners are added with their URL (PutHttpsRunner)".into()));
        }
        if self.st.lock().runners.values().any(|r| r.name == req.name) {
            return Err(Error::AlreadyExists(format!("runner {}", req.name)));
        }
        let now = self.now();
        let id = self.ids.next(now);
        // 20 random bytes, grouped for reading aloud: xxxx-xxxx-…
        let raw = self.ids.secret_hex(10);
        let code = raw.as_bytes().chunks(5).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-");
        let hash = sha256_hex(&code);
        let expires = now + 3_600_000;
        let spec = req.encode_to_vec();
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO registrations(id, code_hash, expires_at, spec) VALUES (?1, ?2, ?3, ?4)",
                    params![id.to_bytes(), hash, expires, spec],
                )
                .map(|_| ())
            })
            .await?;
        self.audit(actor, "", "runner.registration", &req.name, &format!("kind {}", req.kind));
        Ok(pb::Registration {
            command: format!("sudo radiance-flow worker setup --url {runner_url} --name {}", req.name),
            code,
            expires_at: expires,
            name: req.name,
        })
    }

    /// `radiance-flow worker setup`: trades a registration code for the runner's own token. The runner then waits
    /// for the owner's approval (state PENDING).
    pub async fn register_runner(self: &Arc<Self>, req: &pb::RegisterRequest, ip: &str) -> Result<pb::RegisterResponse> {
        let now = self.now();
        let hash = sha256_hex(req.code.trim());
        let found = self
            .store
            .read(move |c| {
                c.query_row(
                    "SELECT id, expires_at, used_at, spec FROM registrations WHERE code_hash = ?1",
                    [hash],
                    |r| Ok((crate::jobs::id_col(r, 0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, Vec<u8>>(3)?)),
                )
                .optional()
            })
            .await?;
        let Some((reg_id, expires, used, spec)) = found else {
            return Err(Error::Denied("unknown registration code".into()));
        };
        if used > 0 || expires < now {
            return Err(Error::Denied("the registration code was used or has expired".into()));
        }
        let spec = pb::CreateRegistrationRequest::decode(spec.as_slice())?;
        let token = self.ids.secret_hex(32);
        let id = self.ids.next(now);
        let r = RunnerMem {
            id,
            name: spec.name.clone(),
            kind: if spec.kind == 0 { RunnerKind::Machine as i32 } else { spec.kind },
            labels: clean_list(&spec.labels),
            queues: clean_list(&spec.queues),
            job_names: clean_list(&spec.job_names),
            capacity: spec.capacity.max(1),
            admin: RunnerState::Pending as i32,
            url: String::new(),
            secret: String::new(),
            version: req.version.clone(),
            host: req.host.clone(),
            os: String::new(),
            created_at: now,
            last_seen: now,
            token_last_ip: ip.to_string(),
            offline_alert_s: if spec.offline_alert_s > 0 { spec.offline_alert_s } else { 600 },
            conn: None,
            running: Default::default(),
            heavy: 0,
            stats: None,
            day: 0,
            done_today: 0,
            failed_today: 0,
            runtime_today_ms: 0,
            offline_since: now,
            offline_alerted: false,
        };
        let th = sha256_hex(&token);
        self.save_runner(&r, Some(th.clone())).await?;
        let reg = reg_id;
        self.store
            .write(move |c| c.execute("UPDATE registrations SET used_at = ?2 WHERE id = ?1", params![reg.to_bytes(), now]).map(|_| ()))
            .await?;
        let name = r.name.clone();
        {
            let mut st = self.st.lock();
            st.runner_tokens.insert(th, id);
            st.runners.insert(id, r);
        }
        self.raise_alert("runner.pending", &name, &format!("runner {name} registered from {ip} and waits for approval")).await;
        self.emit("flow.runners", "registered", serde_json::json!({"id": id.to_string(), "name": name}));
        Ok(pb::RegisterResponse { runner_id: id.to_string(), name, token, state: RunnerState::Pending as i32 })
    }

    async fn save_runner(self: &Arc<Self>, r: &RunnerMem, token_hash: Option<String>) -> Result<()> {
        let (id, name, kind, labels, queues, names, cap, admin, url, secret, version, host, created, seen, ip, alert) = (
            r.id,
            r.name.clone(),
            r.kind,
            join(&r.labels),
            join(&r.queues),
            join(&r.job_names),
            r.capacity,
            r.admin,
            r.url.clone(),
            r.secret.clone(),
            r.version.clone(),
            r.host.clone(),
            r.created_at,
            r.last_seen,
            r.token_last_ip.clone(),
            r.offline_alert_s,
        );
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO runners(id, name, kind, labels, queues, job_names, capacity, token_hash, state, url, secret,
                        version, host, created_at, last_seen, token_last_ip, offline_alert_s)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
                     ON CONFLICT(id) DO UPDATE SET name = excluded.name, labels = excluded.labels, queues = excluded.queues,
                        job_names = excluded.job_names, capacity = excluded.capacity,
                        token_hash = COALESCE(excluded.token_hash, runners.token_hash), state = excluded.state,
                        url = excluded.url, secret = excluded.secret, offline_alert_s = excluded.offline_alert_s",
                    params![
                        id.to_bytes(),
                        name,
                        kind,
                        labels,
                        queues,
                        names,
                        cap,
                        token_hash,
                        admin,
                        url,
                        secret,
                        version,
                        host,
                        created,
                        seen,
                        ip,
                        alert
                    ],
                )
                .map(|_| ())
            })
            .await
    }

    pub(crate) fn persist_runner_seen(&self, id: Id, now: i64, ip: &str) {
        let ip = ip.to_string();
        self.store.write_nowait(move |c| {
            c.execute("UPDATE runners SET last_seen = ?2, token_last_ip = ?3 WHERE id = ?1", params![id.to_bytes(), now, ip])
                .map(|_| ())
        });
    }

    /// Admin: adds or updates an HTTPS runner (a Hostinger site Flow calls at `<url>/_flow/run`). A new one gets its
    /// signing secret, shown once.
    pub async fn put_https_runner(self: &Arc<Self>, req: pb::HttpsRunnerRequest, actor: &str) -> Result<pb::RunnerSecret> {
        if !crate::jobs::valid_name(&req.name, 64) {
            return Err(Error::Invalid("runner name".into()));
        }
        if !req.url.starts_with("https://") && !req.url.starts_with("http://127.0.0.1") && !req.url.starts_with("http://localhost") {
            return Err(Error::Invalid("the URL must be https://".into()));
        }
        let now = self.now();
        let existing = self.st.lock().runners.values().find(|r| r.name == req.name).map(|r| (r.id, r.secret.clone(), r.kind));
        let (id, secret, fresh) = match existing {
            Some((_, _, kind)) if kind != RunnerKind::Https as i32 => {
                return Err(Error::AlreadyExists(format!("a non-HTTPS runner is called {}", req.name)));
            }
            Some((id, secret, _)) => (id, secret, false),
            None => (self.ids.next(now), self.ids.secret_hex(32), true),
        };
        let r = RunnerMem {
            id,
            name: req.name.clone(),
            kind: RunnerKind::Https as i32,
            labels: clean_list(&req.labels),
            queues: clean_list(&req.queues),
            job_names: clean_list(&req.job_names),
            capacity: if req.capacity > 0 { req.capacity.min(16) } else { 3 },
            admin: RunnerState::Online as i32,
            // a bare site gets /_flow/run; a URL with its own path (the admin's /api/flow/run, POS v3's /_flow/run/ on
            // Hostinger, whose folder redirect would turn a POST into a GET) is called exactly as given
            url: site_url(&req.url),
            secret: secret.clone(),
            version: String::new(),
            host: String::new(),
            os: String::new(),
            created_at: now,
            last_seen: 0,
            token_last_ip: String::new(),
            offline_alert_s: if req.offline_alert_s > 0 { req.offline_alert_s } else { 600 },
            conn: None,
            running: Default::default(),
            heavy: 0,
            stats: None,
            day: 0,
            done_today: 0,
            failed_today: 0,
            runtime_today_ms: 0,
            offline_since: 0,
            offline_alerted: false,
        };
        self.save_runner(&r, None).await?;
        {
            let mut st = self.st.lock();
            if let Some(old) = st.runners.get_mut(&id) {
                old.labels = r.labels.clone();
                old.queues = r.queues.clone();
                old.job_names = r.job_names.clone();
                old.capacity = r.capacity;
                old.url = r.url.clone();
                old.offline_alert_s = r.offline_alert_s;
            } else {
                st.runners.insert(id, r);
            }
        }
        self.audit(actor, "", "runner.https", &req.name, &req.url);
        self.emit("flow.runners", "https", serde_json::json!({"id": id.to_string(), "name": req.name}));
        self.kick();
        let runner = self.st.lock().runners.get(&id).map(|r| self.runner_proto(r));
        Ok(pb::RunnerSecret { runner, secret: if fresh { secret } else { String::new() } })
    }

    /// Flow's own in-process runner (queue "flow": outbound webhooks, pipeline starts from events). Created once.
    pub async fn ensure_internal_runner(self: &Arc<Self>, name: &str, queues: &[&str], capacity: i32) -> Result<Id> {
        if let Some(id) = self.st.lock().runners.values().find(|r| r.name == name).map(|r| r.id) {
            return Ok(id);
        }
        let now = self.now();
        let r = RunnerMem {
            id: self.ids.next(now),
            name: name.into(),
            kind: RunnerKind::Stream as i32,
            labels: vec!["flow".into()],
            queues: queues.iter().map(|s| (*s).to_string()).collect(),
            job_names: Vec::new(),
            capacity,
            admin: RunnerState::Online as i32,
            url: String::new(),
            secret: String::new(),
            version: self.cfg.version.clone(),
            host: "flow".into(),
            os: String::new(),
            created_at: now,
            last_seen: now,
            token_last_ip: String::new(),
            offline_alert_s: 600,
            conn: None,
            running: Default::default(),
            heavy: 0,
            stats: None,
            day: 0,
            done_today: 0,
            failed_today: 0,
            runtime_today_ms: 0,
            offline_since: 0,
            offline_alerted: false,
        };
        let id = r.id;
        self.save_runner(&r, None).await?;
        self.st.lock().runners.insert(id, r);
        Ok(id)
    }

    /// Admin actions on a runner (owner only, audited). Rotate returns the new token once.
    pub async fn runner_action(self: &Arc<Self>, id: &str, action: pb::RunnerActionKind, actor: &str) -> Result<pb::RunnerSecret> {
        use pb::RunnerActionKind as A;
        let rid = Id::parse(id).ok_or_else(|| Error::Invalid("runner id".into()))?;
        let mut secret = String::new();
        let mut tell: Option<(tokio::sync::mpsc::Sender<ServerMessage>, i32)> = None;
        let name;
        let new_admin;
        {
            let mut st = self.st.lock();
            let r = st.runners.get_mut(&rid).ok_or_else(|| Error::NotFound(format!("runner {id}")))?;
            name = r.name.clone();
            new_admin = match action {
                A::Approve => {
                    if r.admin != RunnerState::Pending as i32 {
                        return Err(Error::Precondition("only a waiting runner can be approved".into()));
                    }
                    RunnerState::Online
                }
                A::Reject => RunnerState::Rejected,
                A::Pause => RunnerState::Paused,
                A::Drain => RunnerState::Draining,
                A::Resume => {
                    if r.admin == RunnerState::Pending as i32 || r.admin == RunnerState::Rejected as i32 {
                        return Err(Error::Precondition("approve the runner first".into()));
                    }
                    RunnerState::Online
                }
                A::RotateToken | A::Remove | A::Unspecified => RunnerState::try_from(r.admin).unwrap_or(RunnerState::Online),
            };
            r.admin = new_admin as i32;
            if let Some(c) = &r.conn {
                tell = Some((c.tx.clone(), r.shown_state() as i32));
            }
        }
        match action {
            A::RotateToken => {
                let token = self.ids.secret_hex(32);
                let h = sha256_hex(&token);
                let h2 = h.clone();
                self.store
                    .write(move |c| c.execute("UPDATE runners SET token_hash = ?2 WHERE id = ?1", params![rid.to_bytes(), h2]).map(|_| ()))
                    .await?;
                let mut st = self.st.lock();
                st.runner_tokens.retain(|_, v| *v != rid);
                st.runner_tokens.insert(h, rid);
                if let Some(r) = st.runners.get_mut(&rid) {
                    // the old token's stream is closed; the runner reconnects with the new one
                    r.conn = None;
                }
                secret = token;
            }
            A::Remove => {
                let running: Vec<Id> = {
                    let mut st = self.st.lock();
                    st.runner_tokens.retain(|_, v| *v != rid);
                    st.runners.remove(&rid).map(|r| r.running.into_iter().collect()).unwrap_or_default()
                };
                self.store
                    .write(move |c| c.execute("DELETE FROM runners WHERE id = ?1", [rid.to_bytes()]).map(|_| ()))
                    .await?;
                // its jobs go back for another runner (their leases end as lost)
                for j in running {
                    let _ = self.end_attempt(j, None, crate::work::End::Lost, None).await;
                }
            }
            _ => {
                let s = new_admin as i32;
                self.store
                    .write(move |c| c.execute("UPDATE runners SET state = ?2 WHERE id = ?1", params![rid.to_bytes(), s]).map(|_| ()))
                    .await?;
            }
        }
        if let Some((tx, state)) = tell {
            let _ = tx.try_send(ServerMessage { msg: Some(Msg::Control(pb::RunnerControl { state })) });
        }
        if action == A::Approve {
            self.close_alert_for("runner.pending", &name).await;
        }
        self.audit(actor, "", &format!("runner.{}", action.as_str_name().trim_start_matches("RUNNER_ACTION_KIND_").to_lowercase()), &name, "");
        self.emit("flow.runners", "changed", serde_json::json!({"id": id, "name": name}));
        self.kick();
        let runner = self.st.lock().runners.get(&rid).map(|r| self.runner_proto(r));
        Ok(pb::RunnerSecret { runner, secret })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn site_urls() {
        assert_eq!(super::site_url("https://posv3.radianceph.com/"), "https://posv3.radianceph.com");
        assert_eq!(super::site_url("https://posv3.radianceph.com"), "https://posv3.radianceph.com");
        assert_eq!(super::site_url("https://posv3.radianceph.com/_flow/run/"), "https://posv3.radianceph.com/_flow/run/");
        assert_eq!(super::site_url("https://admin.radianceph.com/api/flow/run"), "https://admin.radianceph.com/api/flow/run");
    }
}
