//! Alerts (always in the admin; Telegram later), the audit log (every admin action, with who did it), outbound
//! webhooks (delivered as queued jobs on queue "flow", so they retry), inbound hook definitions and their deliveries,
//! the Overview numbers, and housekeeping (log tails, minute metrics, offline runners, queue waits, retention).
use std::sync::Arc;

use prost::Message;
use radiance_flow_proto::v1::{self as pb, JobSpec, JobState};
use rusqlite::params;

use crate::engine::{Engine, State};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::jobs::{NewJob, id_col, page_size};

pub const DELIVER_JOB: &str = "flow.webhook.deliver";

pub(crate) fn load(e: &Arc<Engine>, st: &mut State) -> Result<()> {
    let rows = e.store.read_now(|c| {
        let mut s = c.prepare("SELECT id, spec FROM outbound")?;
        s.query_map([], |r| Ok((id_col(r, 0)?, r.get::<_, Vec<u8>>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    for (id, spec) in rows {
        if let Ok(o) = pb::OutboundWebhook::decode(spec.as_slice()) {
            st.outbound.push((id, o));
        }
    }
    Ok(())
}

fn on_matches(on: &[String], kind: &str) -> bool {
    on.iter().any(|p| p == kind || p == "*" || (p.ends_with('*') && kind.starts_with(&p[..p.len() - 1])))
}

impl Engine {
    // ---- audit ---------------------------------------------------------------------------------------------------

    /// Writes an audit entry (not waited for).
    pub fn audit(&self, actor: &str, app: &str, action: &str, target: &str, detail: &str) {
        let now = self.now();
        let id = self.ids.next(now);
        let (a, p, ac, t, d) = (actor.to_string(), app.to_string(), action.to_string(), target.to_string(), detail.to_string());
        self.store.write_nowait(move |c| {
            c.execute(
                "INSERT INTO audit(id, at, actor, app, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id.to_bytes(), now, a, p, ac, t, d],
            )
            .map(|_| ())
        });
    }

    pub async fn audit_list(self: &Arc<Self>, req: pb::AuditRequest) -> Result<pb::AuditResponse> {
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().and_then(|p| Id::parse(&p.after)).unwrap_or(Id(u128::MAX));
        self.store
            .read(move |c| {
                let mut s = c.prepare("SELECT id, at, actor, app, action, target, detail FROM audit WHERE id < ?1 ORDER BY id DESC LIMIT ?2")?;
                let mut rows = s
                    .query_map(params![after.to_bytes(), size as i64 + 1], |r| {
                        Ok((
                            id_col(r, 0)?,
                            pb::AuditEntry {
                                at: r.get(1)?,
                                actor: r.get(2)?,
                                app: r.get(3)?,
                                action: r.get(4)?,
                                target: r.get(5)?,
                                detail: r.get(6)?,
                            },
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let next = if rows.len() > size {
                    rows.truncate(size);
                    rows.last().map(|(i, _)| i.to_string()).unwrap_or_default()
                } else {
                    String::new()
                };
                Ok(pb::AuditResponse { entries: rows.into_iter().map(|(_, e)| e).collect(), page: Some(pb::PageInfo { next, total: -1 }) })
            })
            .await
    }

    // ---- alerts --------------------------------------------------------------------------------------------------

    /// Opens an alert unless one of the same kind and subject is already open.
    pub async fn raise_alert(self: &Arc<Self>, kind: &str, subject: &str, message: &str) {
        let now = self.now();
        let id = self.ids.next(now);
        let (k, s, m) = (kind.to_string(), subject.to_string(), message.to_string());
        let new = self
            .store
            .write(move |c| {
                c.execute(
                    "INSERT INTO alerts(id, kind, subject, message, at) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(kind, subject) WHERE open = 1 DO UPDATE SET message = excluded.message, at = excluded.at",
                    params![id.to_bytes(), k, s, m, now],
                )
            })
            .await;
        match new {
            Ok(_) => {
                let body = serde_json::json!({"kind": kind, "subject": subject, "message": message, "at": now});
                self.emit("flow.alerts", kind, body.clone());
                self.outbound_event(&format!("alert.{kind}"), body);
            }
            Err(e) => tracing::warn!("alert {kind} {subject}: {e}"),
        }
    }

    /// The cause went away by itself (a runner came back, a queue drained, an approval was given): closed by `flow`.
    pub async fn close_alert_for(self: &Arc<Self>, kind: &str, subject: &str) {
        let now = self.now();
        let (k, s) = (kind.to_string(), subject.to_string());
        let closed = self
            .store
            .write(move |c| {
                c.execute(
                    "UPDATE alerts SET open = 0, closed_at = ?3, closed_by = 'flow' WHERE kind = ?1 AND subject = ?2 AND open = 1",
                    params![k, s, now],
                )
            })
            .await;
        if matches!(closed, Ok(n) if n > 0) {
            self.emit("flow.alerts", "closed", serde_json::json!({"kind": kind, "subject": subject, "by": "flow", "at": now}));
        }
    }

    /// Closes one alert by hand; `actor` is kept as who closed it. Closing a closed alert changes nothing.
    pub async fn close_alert(self: &Arc<Self>, id: &str, actor: &str) -> Result<()> {
        let aid = Id::parse(id).ok_or_else(|| Error::Invalid("alert id".into()))?;
        let now = self.now();
        let who = actor.to_string();
        let (closed, exists) = self
            .store
            .write(move |c| {
                let key = aid.to_bytes();
                let closed = c.execute("UPDATE alerts SET open = 0, closed_at = ?2, closed_by = ?3 WHERE id = ?1 AND open = 1", params![key, now, who])?;
                let exists = closed > 0 || c.query_row("SELECT COUNT(*) FROM alerts WHERE id = ?1", params![key], |r| r.get::<_, i64>(0))? > 0;
                Ok((closed > 0, exists))
            })
            .await?;
        if !exists {
            return Err(Error::NotFound(format!("alert {id}")));
        }
        if closed {
            self.audit(actor, "", "alert.close", id, "");
            self.emit("flow.alerts", "closed", serde_json::json!({"id": id, "by": actor, "at": now}));
        }
        Ok(())
    }

    /// Opens a closed alert again. Refused when another alert of the same kind and subject is open now.
    pub async fn reopen_alert(self: &Arc<Self>, id: &str, actor: &str) -> Result<()> {
        let aid = Id::parse(id).ok_or_else(|| Error::Invalid("alert id".into()))?;
        // 0 = reopened, 1 = already open, 2 = another one of the same kind and subject is open, 3 = no such alert
        let outcome = self
            .store
            .write(move |c| {
                let key = aid.to_bytes();
                let row: Option<(i64, String, String)> = c
                    .query_row("SELECT open, kind, subject FROM alerts WHERE id = ?1", params![key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .ok();
                let Some((open, kind, subject)) = row else { return Ok(3_u8) };
                if open != 0 {
                    return Ok(1);
                }
                let twin: i64 =
                    c.query_row("SELECT COUNT(*) FROM alerts WHERE kind = ?1 AND subject = ?2 AND open = 1", params![kind, subject], |r| r.get(0))?;
                if twin > 0 {
                    return Ok(2);
                }
                c.execute("UPDATE alerts SET open = 1, closed_at = 0, closed_by = '' WHERE id = ?1", params![key])?;
                Ok(0)
            })
            .await?;
        match outcome {
            0 => {
                self.audit(actor, "", "alert.reopen", id, "");
                self.emit("flow.alerts", "reopened", serde_json::json!({"id": id, "by": actor, "at": self.now()}));
                Ok(())
            }
            1 => Ok(()),
            2 => Err(Error::Precondition("another alert for the same thing is open now".into())),
            _ => Err(Error::NotFound(format!("alert {id}"))),
        }
    }

    pub async fn alerts(self: &Arc<Self>, req: pb::AlertsRequest) -> Result<pb::AlertsResponse> {
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().and_then(|p| Id::parse(&p.after)).unwrap_or(Id(u128::MAX));
        let one = if req.id.is_empty() { None } else { Some(Id::parse(&req.id).ok_or_else(|| Error::Invalid("alert id".into()))?) };
        // 1 = open only, 2 = closed only, 0 = both
        let state: i64 = match req.state.as_str() {
            "open" => 1,
            "closed" => 2,
            _ if req.open_only => 1,
            _ => 0,
        };
        let kind = req.kind.clone();
        let like = if req.search.trim().is_empty() {
            String::new()
        } else {
            let q = req.search.trim().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            format!("%{q}%")
        };
        self.store
            .read(move |c| {
                const COLS: &str = "id, kind, subject, message, at, open, closed_at, closed_by";
                const FILTER: &str = "(?2 = 0 OR (?2 = 1 AND open = 1) OR (?2 = 2 AND open = 0))
                     AND (?3 = '' OR kind = ?3)
                     AND (?4 = '' OR subject LIKE ?4 ESCAPE '\\' OR message LIKE ?4 ESCAPE '\\')";
                let map = |r: &rusqlite::Row<'_>| {
                    Ok(pb::Alert {
                        id: id_col(r, 0)?.to_string(),
                        kind: r.get(1)?,
                        subject: r.get(2)?,
                        message: r.get(3)?,
                        at: r.get(4)?,
                        open: r.get::<_, i64>(5)? != 0,
                        closed_at: r.get(6)?,
                        closed_by: r.get(7)?,
                    })
                };
                if let Some(id) = one {
                    let alerts = c
                        .prepare(&format!("SELECT {COLS} FROM alerts WHERE id = ?1"))?
                        .query_map(params![id.to_bytes()], map)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    let total = alerts.len() as i64;
                    return Ok(pb::AlertsResponse { alerts, page: Some(pb::PageInfo { next: String::new(), total }) });
                }
                let mut s = c.prepare(&format!("SELECT {COLS} FROM alerts WHERE id < ?1 AND {FILTER} ORDER BY id DESC LIMIT ?5"))?;
                let mut alerts = s
                    .query_map(params![after.to_bytes(), state, kind, like, size as i64 + 1], map)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let next = if alerts.len() > size {
                    alerts.truncate(size);
                    alerts.last().map(|a| a.id.clone()).unwrap_or_default()
                } else {
                    String::new()
                };
                let total: i64 = c.query_row(
                    &format!("SELECT COUNT(*) FROM alerts WHERE ?1 = ?1 AND {FILTER}"),
                    params![0, state, kind, like],
                    |r| r.get(0),
                )?;
                Ok(pb::AlertsResponse { alerts, page: Some(pb::PageInfo { next, total }) })
            })
            .await
    }

    pub(crate) async fn on_job_failed(self: &Arc<Self>, id: Id) {
        let job = self.job_now(id).await.ok();
        let (name, err) = job.map(|j| (j.spec.map(|s| s.name).unwrap_or_default(), j.last_error)).unwrap_or_default();
        if name == DELIVER_JOB {
            return;
        }
        self.raise_alert("job.failed", &name, &format!("{name} failed for good (job {id}): {err}")).await;
    }

    // ---- outbound webhooks ---------------------------------------------------------------------------------------

    /// Queues a delivery job for every outbound webhook that wants this kind of change.
    pub(crate) fn outbound_event(self: &Arc<Self>, kind: &str, data: serde_json::Value) {
        let targets: Vec<Id> =
            self.st.lock().outbound.iter().filter(|(_, o)| o.enabled && on_matches(&o.on, kind)).map(|(id, _)| *id).collect();
        if targets.is_empty() {
            return;
        }
        let now = self.now();
        let jobs: Vec<NewJob> = targets
            .into_iter()
            .map(|t| NewJob {
                spec: JobSpec {
                    name: DELIVER_JOB.into(),
                    queue: "flow".into(),
                    payload: serde_json::to_vec(&serde_json::json!({"outbound": t.to_string(), "event": kind, "at": now, "data": data}))
                        .unwrap_or_default(),
                    max_attempts: 6,
                    backoff_s: vec![10, 60, 300, 900, 3600],
                    timeout_s: 30,
                    tags: vec![format!("outbound:{t}")],
                    ..Default::default()
                },
                app: "flow".into(),
                ..Default::default()
            })
            .collect();
        let me = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(e) = me.dispatch_many(jobs).await {
                tracing::warn!("outbound: {e}");
            }
        });
    }

    pub(crate) fn outbound_job_event(self: &Arc<Self>, id: Id, state: JobState) {
        let kind = match state {
            JobState::Completed => "job.completed",
            JobState::Failed => "job.failed",
            JobState::Cancelled => "job.cancelled",
            _ => return,
        };
        let has = self.st.lock().outbound.iter().any(|(_, o)| o.enabled && on_matches(&o.on, kind));
        if !has {
            return;
        }
        let me = Arc::clone(self);
        let kind = kind.to_string();
        tokio::spawn(async move {
            if let Ok(job) = me.job_now(id).await {
                // never another delivery about a delivery
                if job.spec.as_ref().is_some_and(|s| s.name == DELIVER_JOB) {
                    return;
                }
                let data = serde_json::json!({"id": job.id, "name": job.spec.as_ref().map(|s| s.name.clone()),
                    "queue": job.spec.as_ref().map(|s| s.queue.clone()), "attempts": job.attempts, "error": job.last_error,
                    "outputs": job.outputs});
                me.outbound_event(&kind, data);
            }
        });
    }

    /// The URL and secret of an outbound webhook (for the delivery job).
    pub async fn outbound_target(self: &Arc<Self>, id: &str) -> Result<(String, String)> {
        let oid = Id::parse(id).ok_or_else(|| Error::Invalid("outbound id".into()))?;
        let url = self.st.lock().outbound.iter().find(|(i, _)| *i == oid).map(|(_, o)| o.url.clone());
        let url = url.ok_or_else(|| Error::NotFound(format!("outbound {id}")))?;
        let secret = self
            .store
            .read(move |c| c.query_row("SELECT secret FROM outbound WHERE id = ?1", [oid.to_bytes()], |r| r.get::<_, String>(0)))
            .await?;
        Ok((url, secret))
    }

    pub async fn put_outbound(self: &Arc<Self>, mut o: pb::OutboundWebhook, actor: &str) -> Result<pb::HookSecret> {
        if !o.url.starts_with("https://") && !o.url.starts_with("http://127.0.0.1") && !o.url.starts_with("http://localhost") {
            return Err(Error::Invalid("the URL must be https://".into()));
        }
        if o.on.is_empty() {
            return Err(Error::Invalid("say what to send (on)".into()));
        }
        let now = self.now();
        let existing = Id::parse(&o.id).filter(|i| self.st.lock().outbound.iter().any(|(x, _)| x == i));
        let id = existing.unwrap_or_else(|| self.ids.next(now));
        o.id = id.to_string();
        let secret = if existing.is_some() { String::new() } else { self.ids.secret_hex(32) };
        let (spec, s2) = (o.encode_to_vec(), secret.clone());
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO outbound(id, spec, secret, created_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(id) DO UPDATE SET spec = excluded.spec",
                    params![id.to_bytes(), spec, s2, now],
                )
                .map(|_| ())
            })
            .await?;
        {
            let mut st = self.st.lock();
            st.outbound.retain(|(i, _)| *i != id);
            st.outbound.push((id, o.clone()));
        }
        self.audit(actor, "", "outbound.put", &o.url, &o.on.join(","));
        Ok(pb::HookSecret { id: id.to_string(), secret, url: o.url })
    }

    pub fn list_outbound(&self) -> pb::ListOutboundResponse {
        let st = self.st.lock();
        let webhooks: Vec<pb::OutboundWebhook> = st.outbound.iter().map(|(_, o)| o.clone()).collect();
        let total = webhooks.len() as i64;
        pb::ListOutboundResponse { webhooks, page: Some(pb::PageInfo { next: String::new(), total }) }
    }

    pub async fn delete_outbound(self: &Arc<Self>, id: &str, actor: &str) -> Result<()> {
        let oid = Id::parse(id).ok_or_else(|| Error::Invalid("outbound id".into()))?;
        self.st.lock().outbound.retain(|(i, _)| *i != oid);
        self.store.write(move |c| c.execute("DELETE FROM outbound WHERE id = ?1", [oid.to_bytes()]).map(|_| ())).await?;
        self.audit(actor, "", "outbound.delete", id, "");
        Ok(())
    }

    // ---- inbound hooks (definitions; the HTTP side lives in the server) -----------------------------------------

    pub async fn put_hook(self: &Arc<Self>, mut h: pb::Hook, actor: &str) -> Result<pb::HookSecret> {
        if h.target.is_none() {
            return Err(Error::Invalid("a hook points at one job, one pipeline or one repo".into()));
        }
        if let Some(pb::hook::Target::Job(j)) = &h.target {
            self.normalize(j.clone())?;
        }
        for f in &h.filters {
            if !f.matches.is_empty() {
                regex::Regex::new(&f.matches).map_err(|e| Error::Invalid(format!("filter {}: {e}", f.field)))?;
            }
        }
        let now = self.now();
        let existing = match Id::parse(&h.id) {
            Some(i) => self.hook(&i.to_string()).await.ok().map(|_| i),
            None => None,
        };
        let id = existing.unwrap_or_else(|| self.ids.next(now));
        h.id = id.to_string();
        if h.rate_per_min <= 0 {
            h.rate_per_min = 30;
        }
        h.url = format!("{}/hooks/{id}", self.cfg.public_url.trim_end_matches('/'));
        let secret = if existing.is_some() { String::new() } else { self.ids.secret_hex(32) };
        let (spec, s2) = (h.encode_to_vec(), secret.clone());
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO hooks(id, spec, secret, created_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(id) DO UPDATE SET spec = excluded.spec",
                    params![id.to_bytes(), spec, s2, now],
                )
                .map(|_| ())
            })
            .await?;
        self.audit(actor, "", "hook.put", &h.name, &h.id);
        Ok(pb::HookSecret { id: h.id.clone(), secret, url: h.url })
    }

    pub async fn hook(self: &Arc<Self>, id: &str) -> Result<pb::Hook> {
        Ok(self.hook_with_secret(id).await?.0)
    }

    /// The hook and its secret (for verifying a delivery).
    pub async fn hook_with_secret(self: &Arc<Self>, id: &str) -> Result<(pb::Hook, String)> {
        let hid = Id::parse(id).ok_or_else(|| Error::NotFound("hook".into()))?;
        let (spec, secret) = self
            .store
            .read(move |c| c.query_row("SELECT spec, secret FROM hooks WHERE id = ?1", [hid.to_bytes()], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?))))
            .await
            .map_err(|_| Error::NotFound("hook".into()))?;
        Ok((pb::Hook::decode(spec.as_slice())?, secret))
    }

    pub async fn list_hooks(self: &Arc<Self>, req: pb::ListHooksRequest) -> Result<pb::ListHooksResponse> {
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().and_then(|p| Id::parse(&p.after)).unwrap_or(Id(u128::MAX));
        self.store
            .read(move |c| {
                let mut s = c.prepare("SELECT id, spec FROM hooks WHERE id < ?1 ORDER BY id DESC LIMIT ?2")?;
                let mut rows = s
                    .query_map(params![after.to_bytes(), size as i64 + 1], |r| Ok((id_col(r, 0)?, r.get::<_, Vec<u8>>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let next = if rows.len() > size {
                    rows.truncate(size);
                    rows.last().map(|(i, _)| i.to_string()).unwrap_or_default()
                } else {
                    String::new()
                };
                let hooks = rows.into_iter().filter_map(|(_, s)| pb::Hook::decode(s.as_slice()).ok()).collect();
                Ok(pb::ListHooksResponse { hooks, page: Some(pb::PageInfo { next, total: -1 }) })
            })
            .await
    }

    pub async fn delete_hook(self: &Arc<Self>, id: &str, actor: &str) -> Result<()> {
        let hid = Id::parse(id).ok_or_else(|| Error::Invalid("hook id".into()))?;
        self.store.write(move |c| c.execute("DELETE FROM hooks WHERE id = ?1", [hid.to_bytes()]).map(|_| ())).await?;
        self.audit(actor, "", "hook.delete", id, "");
        Ok(())
    }

    pub async fn rotate_hook_secret(self: &Arc<Self>, id: &str, actor: &str) -> Result<pb::HookSecret> {
        let hid = Id::parse(id).ok_or_else(|| Error::Invalid("hook id".into()))?;
        let h = self.hook(id).await?;
        let secret = self.ids.secret_hex(32);
        let s2 = secret.clone();
        self.store
            .write(move |c| c.execute("UPDATE hooks SET secret = ?2 WHERE id = ?1", params![hid.to_bytes(), s2]).map(|_| ()))
            .await?;
        self.audit(actor, "", "hook.rotate", id, "");
        Ok(pb::HookSecret { id: id.to_string(), secret, url: h.url })
    }

    /// Records a delivery. A repeated delivery id for the same inbound hook fails with `AlreadyExists` (a replay).
    pub async fn record_delivery(self: &Arc<Self>, hook: &str, outbound: bool, status: i32, outcome: &str, r: &str, delivery: &str) -> Result<()> {
        let hid = Id::parse(hook).unwrap_or(Id::NIL);
        let now = self.now();
        let id = self.ids.next(now);
        let (o, rr, d) = (outcome.to_string(), r.to_string(), delivery.to_string());
        let res = self
            .store
            .write(move |c| {
                c.execute(
                    "INSERT INTO deliveries(id, hook_id, outbound, at, status, outcome, ref, delivery) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![id.to_bytes(), hid.to_bytes(), outbound, now, status, o, rr, d],
                )
                .map(|_| ())
            })
            .await;
        match res {
            Err(Error::Store(m)) if m.contains("UNIQUE") => Err(Error::AlreadyExists("delivery seen before".into())),
            other => other,
        }
    }

    pub async fn deliveries(self: &Arc<Self>, req: pb::DeliveriesRequest) -> Result<pb::DeliveriesResponse> {
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().and_then(|p| Id::parse(&p.after)).unwrap_or(Id(u128::MAX));
        let hid = Id::parse(&req.hook_id).unwrap_or(Id::NIL);
        let outbound = req.outbound;
        self.store
            .read(move |c| {
                let mut s = c.prepare(
                    "SELECT id, hook_id, at, status, outcome, ref, delivery FROM deliveries
                     WHERE id < ?1 AND (?2 = zeroblob(16) OR hook_id = ?2) AND outbound = ?3 ORDER BY id DESC LIMIT ?4",
                )?;
                let mut out = s
                    .query_map(params![after.to_bytes(), hid.to_bytes(), outbound, size as i64 + 1], |r| {
                        Ok(pb::Delivery {
                            id: id_col(r, 0)?.to_string(),
                            hook_id: id_col(r, 1)?.to_string(),
                            at: r.get(2)?,
                            status: r.get(3)?,
                            outcome: r.get(4)?,
                            r#ref: r.get(5)?,
                            delivery: r.get(6)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let next = if out.len() > size {
                    out.truncate(size);
                    out.last().map(|d| d.id.clone()).unwrap_or_default()
                } else {
                    String::new()
                };
                Ok(pb::DeliveriesResponse { deliveries: out, page: Some(pb::PageInfo { next, total: -1 }) })
            })
            .await
    }

    // ---- queues and the overview ---------------------------------------------------------------------------------

    pub async fn put_queue(self: &Arc<Self>, q: pb::QueueSettings, actor: &str) -> Result<pb::QueueSettings> {
        if !crate::jobs::valid_name(&q.name, 64) {
            return Err(Error::Invalid("queue name".into()));
        }
        let q2 = q.clone();
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO queues(name, paused, concurrency, rate_per_min, wait_alert_s) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(name) DO UPDATE SET paused = excluded.paused, concurrency = excluded.concurrency,
                       rate_per_min = excluded.rate_per_min, wait_alert_s = excluded.wait_alert_s",
                    params![q2.name, q2.paused, q2.concurrency.max(0), q2.rate_per_min.max(0), q2.wait_alert_s.max(0)],
                )
                .map(|_| ())
            })
            .await?;
        self.st.lock().queue(&q.name).settings = q.clone();
        self.audit(actor, "", if q.paused { "queue.pause" } else { "queue.put" }, &q.name, "");
        self.kick();
        Ok(q)
    }

    pub fn queue_stats(&self) -> Vec<pb::QueueStat> {
        let now = self.now();
        let st = self.st.lock();
        let mut out: Vec<pb::QueueStat> = st
            .queues
            .iter()
            .map(|(name, q)| {
                let oldest = q
                    .ready
                    .values()
                    .filter_map(|dq| dq.iter().find_map(|(seq, id)| st.jobs.get(id).filter(|j| j.ready_seq == *seq).map(|j| j.ready_at)))
                    .min();
                pb::QueueStat {
                    name: name.clone(),
                    pending: q.ready_len as i64,
                    running: q.running as i64,
                    delayed: q.delayed as i64,
                    longest_wait_ms: oldest.map_or(0, |t| (now - t).max(0)),
                    paused: q.settings.paused,
                    concurrency: q.settings.concurrency,
                    rate_per_min: q.settings.rate_per_min,
                    wait_alert_s: q.settings.wait_alert_s,
                }
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    pub async fn overview(self: &Arc<Self>) -> Result<pb::OverviewResponse> {
        let now = self.now();
        let queues = self.queue_stats();
        let (runners_online, runners_total) = {
            let st = self.st.lock();
            (
                st.runners.values().filter(|r| r.conn.is_some() || r.kind == pb::RunnerKind::Https as i32).count() as i32,
                st.runners.len() as i32,
            )
        };
        let since7 = now - 7 * 86_400_000;
        let since1 = now - 3_600_000;
        let (failed_7d, completed_1h, alerts_open) = self
            .store
            .read(move |c| {
                let f: i64 = c.query_row("SELECT COUNT(*) FROM jobs WHERE state = 5 AND finished_at >= ?1", [since7], |r| r.get(0))?;
                let d: i64 = c.query_row("SELECT COUNT(*) FROM jobs WHERE state = 4 AND finished_at >= ?1", [since1], |r| r.get(0))?;
                let a: i64 = c.query_row("SELECT COUNT(*) FROM alerts WHERE open = 1", [], |r| r.get(0))?;
                Ok((f, d, a))
            })
            .await?;
        Ok(pb::OverviewResponse {
            status: "running".into(),
            version: self.cfg.version.clone(),
            up_s: (now - self.started_ms) / 1000,
            jobs_per_minute: self.metrics.lock().jobs_per_minute(),
            pending: queues.iter().map(|q| q.pending + q.delayed).sum(),
            running: queues.iter().map(|q| q.running).sum(),
            failed_7d,
            completed_1h,
            queues,
            runners_online,
            runners_total,
            live_lines: 0,
            rss: 0,
            cpu_pct: 0.0,
            alerts_open: alerts_open as i32,
        })
    }

    // ---- housekeeping --------------------------------------------------------------------------------------------

    pub(crate) async fn housekeeping(self: &Arc<Self>, now: i64) {
        let (logs, minute, retention) = {
            let mut st = self.st.lock();
            let logs = now - st.house_logs >= 2_000;
            let minute = now - st.house_minute >= 60_000;
            let retention = now - st.house_retention >= 600_000;
            if logs {
                st.house_logs = now;
            }
            if minute {
                st.house_minute = now;
            }
            if retention {
                st.house_retention = now;
            }
            (logs, minute, retention)
        };
        if logs {
            self.flush_logs();
        }
        if minute {
            self.flush_metrics(false);
            self.check_runners_and_queues(now).await;
            let keep = self.cfg.keep_requests_ms;
            self.st.lock().requests.retain(|_, (_, at)| now - *at < keep);
        }
        if retention && let Err(e) = self.retention(now).await {
            tracing::warn!("retention: {e}");
        }
    }

    async fn check_runners_and_queues(self: &Arc<Self>, now: i64) {
        let mut offline = Vec::new();
        let mut back = Vec::new();
        let mut waits = Vec::new();
        {
            let mut st = self.st.lock();
            for r in st.runners.values_mut() {
                if r.kind == pb::RunnerKind::Https as i32 || r.admin != pb::RunnerState::Online as i32 {
                    continue;
                }
                if r.conn.is_none() && r.offline_since > 0 && !r.offline_alerted && now - r.offline_since > i64::from(r.offline_alert_s) * 1000 {
                    r.offline_alerted = true;
                    offline.push(r.name.clone());
                } else if r.conn.is_some() && r.offline_alerted {
                    r.offline_alerted = false;
                    back.push(r.name.clone());
                }
            }
        }
        for q in self.queue_stats() {
            if q.wait_alert_s > 0 {
                let over = q.longest_wait_ms > i64::from(q.wait_alert_s) * 1000;
                let mut st = self.st.lock();
                let qm = st.queue(&q.name);
                if over && !qm.wait_alerted {
                    qm.wait_alerted = true;
                    waits.push((q.name.clone(), q.longest_wait_ms, true));
                } else if !over && qm.wait_alerted {
                    qm.wait_alerted = false;
                    waits.push((q.name.clone(), 0, false));
                }
            }
        }
        for n in offline {
            self.raise_alert("runner.offline", &n, &format!("runner {n} has been offline too long")).await;
        }
        for n in back {
            self.close_alert_for("runner.offline", &n).await;
        }
        for (n, ms, open) in waits {
            if open {
                self.raise_alert("queue.wait", &n, &format!("queue {n}: the oldest job has waited {} s", ms / 1000)).await;
            } else {
                self.close_alert_for("queue.wait", &n).await;
            }
        }
    }

    /// Completed jobs 24 h (monitored tags 7 days), failed and cancelled 7 days, pipeline runs 30 days; events by
    /// their topic's retention; fires, deliveries, metrics, audit and closed alerts by their own limits.
    async fn retention(self: &Arc<Self>, now: i64) -> Result<()> {
        let c = &self.cfg;
        let (done, mon, failed, runs, fires, deliv, metrics, audit) = (
            now - c.keep_completed_ms,
            now - c.keep_monitored_ms,
            now - c.keep_failed_ms,
            now - c.keep_runs_ms,
            now - c.keep_fires_ms,
            now - c.keep_deliveries_ms,
            now - c.keep_metrics_ms,
            now - c.keep_audit_ms,
        );
        let topics: Vec<(String, i64)> =
            self.st.lock().topics.iter().filter(|(_, t)| t.kind != pb::TopicKind::Live as i32).map(|(n, t)| (n.clone(), now - i64::from(t.retention_s) * 1000)).collect();
        self.store
            .write(move |c| {
                c.execute(
                    "DELETE FROM attempts WHERE job_id IN (SELECT id FROM jobs WHERE
                       (state = 4 AND ((monitored = 0 AND finished_at < ?1) OR finished_at < ?2)) OR (state IN (5, 6) AND finished_at < ?3))",
                    params![done, mon, failed],
                )?;
                c.execute(
                    "DELETE FROM jobs WHERE (state = 4 AND ((monitored = 0 AND finished_at < ?1) OR finished_at < ?2))
                       OR (state IN (5, 6) AND finished_at < ?3)",
                    params![done, mon, failed],
                )?;
                c.execute("DELETE FROM pipeline_steps WHERE run_id IN (SELECT id FROM pipeline_runs WHERE finished_at > 0 AND finished_at < ?1)", [runs])?;
                c.execute("DELETE FROM pipeline_runs WHERE finished_at > 0 AND finished_at < ?1", [runs])?;
                c.execute("DELETE FROM batches WHERE finished_at > 0 AND finished_at < ?1", [failed])?;
                c.execute("DELETE FROM schedule_fires WHERE fired_at < ?1", [fires])?;
                c.execute("DELETE FROM deliveries WHERE at < ?1", [deliv])?;
                c.execute("DELETE FROM metrics WHERE bucket < ?1", [metrics])?;
                c.execute("DELETE FROM audit WHERE at < ?1", [audit])?;
                c.execute("DELETE FROM alerts WHERE open = 0 AND closed_at < ?1", [fires])?;
                c.execute("DELETE FROM registrations WHERE expires_at < ?1", [deliv])?;
                c.execute("DELETE FROM web_sessions WHERE expires_at < ?1", [now])?;
                c.execute("DELETE FROM web_nonces WHERE expires_at < ?1", [now])?;
                for (t, before) in &topics {
                    c.execute("DELETE FROM events WHERE topic = ?1 AND at < ?2 AND fanned = 1", params![t, before])?;
                }
                Ok(())
            })
            .await
    }
}
