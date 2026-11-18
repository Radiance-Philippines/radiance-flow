//! Jobs: dispatch (safe to repeat with a request id; one live job per unique key, or with `coalesce` one running plus one pending), batches, look-ups, and the owner's
//! Retry / Cancel / Delete.
use std::collections::HashMap;
use std::sync::Arc;

use prost::Message;
use radiance_flow_proto::v1::{self as pb, JobSpec, JobState, ServerMessage, server_message::Msg};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::engine::{Engine, JobMem};
use crate::error::{Error, Result};
use crate::id::Id;

/// A job to create.
#[derive(Clone, Debug, Default)]
pub struct NewJob {
    pub spec: JobSpec,
    pub app: String,
    pub request_id: Option<String>,
    pub batch: Option<Id>,
    pub run: Option<Id>,
    pub step: Option<String>,
}

pub(crate) struct JobRow {
    pub id: Id,
    pub spec: Arc<JobSpec>,
    pub app: String,
    pub request_id: Option<String>,
    pub batch: Option<Id>,
    pub run: Option<Id>,
    pub step: Option<String>,
    pub created_at: i64,
    pub monitored: bool,
    /// A coalesce follow-up: stays unqueued until the key's running job ends.
    pub follower: bool,
}

const MAX_PAYLOAD: usize = 1024 * 1024;

pub(crate) fn valid_name(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._:-/".contains(&b))
        && s.as_bytes()[0].is_ascii_alphanumeric()
}

impl Engine {
    /// Fills defaults and checks a spec.
    pub(crate) fn normalize(&self, mut spec: JobSpec) -> Result<JobSpec> {
        if spec.queue.is_empty() {
            spec.queue = "default".into();
        }
        if spec.content_type.is_empty() {
            spec.content_type = "application/json".into();
        }
        if !valid_name(&spec.name, 128) {
            return Err(Error::Invalid(format!("job name {:?}: lower-case letters, digits and ._:-/ only", spec.name)));
        }
        if !valid_name(&spec.queue, 64) {
            return Err(Error::Invalid(format!("queue {:?}", spec.queue)));
        }
        if spec.payload.len() > MAX_PAYLOAD {
            return Err(Error::Invalid("payload over 1 MB".into()));
        }
        if spec.tags.len() > 32 || spec.tags.iter().any(|t| t.is_empty() || t.len() > 64 || t.contains(' ')) {
            return Err(Error::Invalid("tags: at most 32, 1-64 characters, no spaces".into()));
        }
        if !spec.github_token.is_empty()
            && (!matches!(spec.github_token.as_str(), "read" | "write") || spec.github_token_repo.split_once('/').is_none_or(|(o, n)| o.is_empty() || n.is_empty()))
        {
            return Err(Error::Invalid("github_token: read or write, and an owner/name repository".into()));
        }
        if spec.max_attempts <= 0 {
            spec.max_attempts = self.cfg.default_max_attempts;
        }
        spec.max_attempts = spec.max_attempts.min(100);
        if spec.timeout_s <= 0 {
            spec.timeout_s = self.cfg.default_timeout_s;
        }
        spec.timeout_s = spec.timeout_s.min(7 * 86_400);
        if spec.backoff_s.iter().any(|b| *b < 0 || *b > 86_400) {
            return Err(Error::Invalid("backoff_s: 0 to 86400 seconds".into()));
        }
        if spec.params.len() > 64 || spec.params.iter().any(|(k, v)| k.len() > 64 || v.len() > 16 * 1024) {
            return Err(Error::Invalid("params: at most 64, names ≤ 64, values ≤ 16 KB".into()));
        }
        if spec.unique_key.len() > 256 {
            return Err(Error::Invalid("unique_key over 256 characters".into()));
        }
        Ok(spec)
    }

    /// Creates one job; answered after it is on disk.
    pub async fn dispatch(self: &Arc<Self>, app: &str, req: pb::DispatchRequest) -> Result<pb::DispatchResponse> {
        let spec = req.spec.ok_or_else(|| Error::Invalid("spec missing".into()))?;
        let rid = if req.request_id.is_empty() { None } else { Some(req.request_id) };
        let mut out = self
            .dispatch_many(vec![NewJob { spec, app: app.to_string(), request_id: rid, ..Default::default() }])
            .await?;
        let (job, deduplicated) = out.pop().ok_or_else(|| Error::Internal("dispatch: no result".into()))?;
        Ok(pb::DispatchResponse { job: Some(job), deduplicated })
    }

    /// Creates jobs in one write. A request id already seen for the app, or a unique key held by a live job, returns
    /// that job instead (deduplicated = true).
    pub async fn dispatch_many(self: &Arc<Self>, jobs: Vec<NewJob>) -> Result<Vec<(pb::Job, bool)>> {
        let now = self.now();
        let mut specs = Vec::with_capacity(jobs.len());
        for j in jobs {
            // a GitHub token request is a pipeline step's alone: nobody else may ask Flow to mint one
            if j.run.is_none() && (!j.spec.github_token.is_empty() || !j.spec.github_token_repo.is_empty()) {
                return Err(Error::Invalid("github_token is set by pipeline steps only".into()));
            }
            let spec = self.normalize(j.spec.clone())?;
            specs.push(NewJob { spec, ..j });
        }
        // reserve keys first, so two concurrent dispatches of one key cannot both win
        let mut results: Vec<Option<(pb::Job, bool)>> = vec![None; specs.len()];
        let mut existing: Vec<(usize, Id)> = Vec::new();
        let mut rows = Vec::new();
        {
            let mut st = self.st.lock();
            for (i, j) in specs.iter().enumerate() {
                if let Some(r) = &j.request_id
                    && let Some((id, _)) = st.requests.get(&(j.app.clone(), r.clone()))
                {
                    existing.push((i, *id));
                    continue;
                }
                let mut follower = false;
                if !j.spec.unique_key.is_empty()
                    && let Some(id) = st.unique.get(&j.spec.unique_key).copied()
                {
                    if j.spec.coalesce {
                        if let Some(f) = st.follow.get(&j.spec.unique_key) {
                            existing.push((i, *f));
                            continue;
                        }
                        if st.started(id) {
                            follower = true;
                        }
                    }
                    if !follower {
                        existing.push((i, id));
                        continue;
                    }
                }
                let id = self.ids.next(now);
                if !j.spec.unique_key.is_empty() {
                    if follower {
                        st.follow.insert(j.spec.unique_key.clone(), id);
                    } else {
                        st.unique.insert(j.spec.unique_key.clone(), id);
                    }
                }
                if let Some(r) = &j.request_id {
                    st.requests.insert((j.app.clone(), r.clone()), (id, now));
                }
                let monitored = j.spec.tags.iter().any(|t| self.cfg.monitored_tags.contains(t));
                rows.push((
                    i,
                    JobRow {
                        id,
                        spec: Arc::new(j.spec.clone()),
                        app: j.app.clone(),
                        request_id: j.request_id.clone(),
                        batch: j.batch,
                        run: j.run,
                        step: j.step.clone(),
                        created_at: now,
                        monitored,
                        follower,
                    },
                ));
            }
        }
        if !rows.is_empty() {
            let to_write: Vec<(Id, Vec<u8>, String, String, i32, i64, i64, String, Option<String>, Option<String>, Option<[u8; 16]>, Option<[u8; 16]>, Option<String>, String, bool)> = rows
                .iter()
                .map(|(_, r)| {
                    (
                        r.id,
                        r.spec.encode_to_vec(),
                        r.spec.name.clone(),
                        r.spec.queue.clone(),
                        r.spec.priority,
                        r.spec.run_at,
                        r.created_at,
                        r.app.clone(),
                        r.request_id.clone(),
                        if r.spec.unique_key.is_empty() { None } else { Some(r.spec.unique_key.clone()) },
                        r.batch.map(Id::to_bytes),
                        r.run.map(Id::to_bytes),
                        r.step.clone(),
                        r.spec.tags.join(" "),
                        r.monitored,
                    )
                })
                .collect();
            let saved = self
                .store
                .write(move |c| {
                    let mut s = c.prepare_cached(
                        "INSERT INTO jobs(id, spec, name, queue, state, priority, run_at, created_at, updated_at, app,
                           request_id, unique_key, batch_id, pipeline_run, pipeline_step, tags, monitored)
                         VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                    )?;
                    for r in &to_write {
                        s.execute(params![
                            r.0.to_bytes(),
                            r.1,
                            r.2,
                            r.3,
                            r.4,
                            r.5,
                            r.6,
                            r.7,
                            r.8,
                            r.9,
                            r.10,
                            r.11,
                            r.12,
                            r.13,
                            r.14
                        ])?;
                    }
                    Ok(())
                })
                .await;
            if let Err(e) = saved {
                let mut st = self.st.lock();
                for (_, r) in &rows {
                    if st.unique.get(&r.spec.unique_key) == Some(&r.id) {
                        st.unique.remove(&r.spec.unique_key);
                    }
                    if st.follow.get(&r.spec.unique_key) == Some(&r.id) {
                        st.follow.remove(&r.spec.unique_key);
                    }
                    if let Some(rid) = &r.request_id {
                        st.requests.remove(&(r.app.clone(), rid.clone()));
                    }
                }
                return Err(e);
            }
            let mut st = self.st.lock();
            let mut woke = false;
            for (i, r) in rows {
                let mem = JobMem {
                    id: r.id,
                    max_attempts: r.spec.max_attempts,
                    spec: Arc::clone(&r.spec),
                    app: r.app,
                    state: JobState::Pending,
                    attempts: 0,
                    created_at: now,
                    ready_at: now,
                    waited: false,
                    batch: r.batch,
                    run: r.run,
                    step: r.step,
                    unique_key: if r.spec.unique_key.is_empty() { None } else { Some(r.spec.unique_key.clone()) },
                    request_id: r.request_id,
                    lease: None,
                    cancel_requested: false,
                    ready_seq: 0,
                    next_try_at: 0,
                    last_error: String::new(),
                };
                let delayed = r.spec.run_at > now;
                // a follow-up waits for its key's running job; if that ended while we wrote, it is the holder now
                let held_back = r.follower && st.follow.get(&r.spec.unique_key) == Some(&r.id);
                st.jobs.insert(r.id, mem);
                if held_back {
                    // not queued, not delayed: `release_unique` promotes it
                } else if delayed {
                    st.delay(r.id, r.spec.run_at);
                } else {
                    st.enqueue(r.id, now);
                    woke = true;
                }
                let job = st.jobs.get(&r.id).map(|j| self.job_proto(j));
                results[i] = job.map(|j| (j, false));
            }
            drop(st);
            if woke {
                self.kick();
            }
            self.wake.notify_one();
        }
        for (i, id) in existing {
            let job = self.job_now(id).await?;
            results[i] = Some((job, true));
        }
        let out: Vec<(pb::Job, bool)> = results.into_iter().flatten().collect();
        for (j, dedup) in &out {
            if !dedup {
                self.emit(
                    "flow.jobs",
                    "pending",
                    serde_json::json!({"id": j.id, "name": j.spec.as_ref().map(|s| s.name.clone()), "queue": j.spec.as_ref().map(|s| s.queue.clone()), "state": "pending"}),
                );
            }
        }
        Ok(out)
    }

    /// The job as it is now: from memory when it is live, else from the database.
    pub async fn job_now(self: &Arc<Self>, id: Id) -> Result<pb::Job> {
        if let Some(j) = self.st.lock().jobs.get(&id).map(|j| self.job_proto(j)) {
            return Ok(j);
        }
        self.store
            .read(move |c| c.query_row(&format!("SELECT {JOB_COLS} FROM jobs WHERE id = ?1"), [id.to_bytes()], job_from_row))
            .await
    }

    pub(crate) fn job_proto(&self, j: &JobMem) -> pb::Job {
        pb::Job {
            id: j.id.to_string(),
            spec: Some((*j.spec).clone()),
            state: j.state as i32,
            attempts: j.attempts,
            created_at: j.created_at,
            updated_at: self.now(),
            finished_at: 0,
            last_error: j.last_error.clone(),
            outputs: j.lease.as_ref().map(|l| l.outputs.clone().into_iter().collect()).unwrap_or_default(),
            batch_id: j.batch.map(|b| b.to_string()).unwrap_or_default(),
            pipeline_run: j.run.map(|b| b.to_string()).unwrap_or_default(),
            pipeline_step: j.step.clone().unwrap_or_default(),
            app: j.app.clone(),
            request_id: j.request_id.clone().unwrap_or_default(),
            checkpoint: Vec::new(),
            runner: j.lease.as_ref().map(|l| l.runner_name.clone()).unwrap_or_default(),
            next_try_at: j.next_try_at,
            wait_ms: -1,
        }
    }

    pub async fn get_job(self: &Arc<Self>, id: &str) -> Result<pb::JobDetail> {
        let jid = Id::parse(id).ok_or_else(|| Error::Invalid("job id".into()))?;
        let (mut job, attempts) = self
            .store
            .read(move |c| {
                let job = c
                    .query_row(&format!("SELECT {JOB_COLS} FROM jobs WHERE id = ?1"), [jid.to_bytes()], job_from_row)
                    .optional()?;
                let mut s = c.prepare(
                    "SELECT id, fence, number, runner, started_at, ended_at, state, error, output_tail FROM attempts
                     WHERE job_id = ?1 ORDER BY number",
                )?;
                let attempts = s
                    .query_map([jid.to_bytes()], |r| {
                        Ok(pb::Attempt {
                            id: id_col(r, 0)?.to_string(),
                            fence: r.get::<_, i64>(1)? as u64,
                            number: r.get(2)?,
                            runner: r.get(3)?,
                            started_at: r.get(4)?,
                            ended_at: r.get(5)?,
                            state: r.get(6)?,
                            error: r.get(7)?,
                            output_tail: r.get::<_, Option<Vec<u8>>>(8)?.unwrap_or_default(),
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((job, attempts))
            })
            .await?;
        let mut attempts = attempts;
        let Some(j) = job.as_mut() else { return Err(Error::NotFound(format!("job {id}"))) };
        // a running attempt's live log and outputs are newer in memory
        let st = self.st.lock();
        if let Some(mem) = st.jobs.get(&jid) {
            j.state = mem.state as i32;
            j.attempts = mem.attempts;
            if let Some(l) = &mem.lease {
                j.outputs = l.outputs.clone().into_iter().collect();
                if let Some(a) = attempts.iter_mut().find(|a| a.number == l.number) {
                    a.output_tail = l.setup.iter().chain(l.log.iter()).copied().collect();
                }
            }
        }
        drop(st);
        Ok(pb::JobDetail { job, attempts })
    }

    pub async fn list_jobs(self: &Arc<Self>, req: pb::ListJobsRequest) -> Result<pb::ListJobsResponse> {
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().and_then(|p| Id::parse(&p.after));
        let silenced = self.cfg.silenced_jobs.clone();
        self.store
            .read(move |c| {
                let mut sql = format!("SELECT {JOB_COLS} FROM jobs WHERE 1=1");
                let mut args: Vec<rusqlite::types::Value> = Vec::new();
                let mut push = |sql: &mut String, cond: &str, v: rusqlite::types::Value| {
                    args.push(v);
                    sql.push_str(&cond.replace('?', &format!("?{}", args.len())));
                };
                if req.state != 0 {
                    push(&mut sql, " AND state = ?", i64::from(req.state).into());
                }
                if !req.queue.is_empty() {
                    push(&mut sql, " AND queue = ?", req.queue.clone().into());
                }
                if !req.name.is_empty() {
                    push(&mut sql, " AND name = ?", req.name.clone().into());
                }
                if !req.tag.is_empty() {
                    push(&mut sql, " AND (' ' || tags || ' ') LIKE ?", format!("% {} %", like_escape(&req.tag)).into());
                }
                if !req.search.is_empty() {
                    let pat = format!("%{}%", like_escape(&req.search));
                    push(&mut sql, " AND (name LIKE ? ESCAPE '\\'", pat.clone().into());
                    push(&mut sql, " OR tags LIKE ? ESCAPE '\\')", pat.into());
                }
                if !req.pipeline_run.is_empty() {
                    let id = Id::parse(&req.pipeline_run).unwrap_or(Id::NIL);
                    push(&mut sql, " AND pipeline_run = ?", id.to_bytes().to_vec().into());
                }
                if !req.batch_id.is_empty() {
                    let id = Id::parse(&req.batch_id).unwrap_or(Id::NIL);
                    push(&mut sql, " AND batch_id = ?", id.to_bytes().to_vec().into());
                }
                if !req.runner.is_empty() {
                    push(&mut sql, " AND runner = ?", req.runner.clone().into());
                }
                if !silenced.is_empty() && (req.silenced || req.state == JobState::Completed as i32) {
                    let list = silenced.iter().map(|s| format!("'{}'", s.replace('\'', "''"))).collect::<Vec<_>>().join(",");
                    if req.silenced {
                        sql.push_str(&format!(" AND state = 4 AND name IN ({list})"));
                    } else {
                        sql.push_str(&format!(" AND name NOT IN ({list})"));
                    }
                } else if req.silenced {
                    sql.push_str(" AND 0");
                }
                if let Some(a) = after {
                    push(&mut sql, " AND id < ?", a.to_bytes().to_vec().into());
                }
                sql.push_str(&format!(" ORDER BY id DESC LIMIT {}", size + 1));
                let mut s = c.prepare(&sql)?;
                let mut jobs = s
                    .query_map(rusqlite::params_from_iter(args.iter()), job_from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let next = if jobs.len() > size {
                    jobs.truncate(size);
                    jobs.last().map(|j| j.id.clone()).unwrap_or_default()
                } else {
                    String::new()
                };
                Ok(pb::ListJobsResponse { jobs, page: Some(pb::PageInfo { next, total: -1 }) })
            })
            .await
            .map(|mut r| {
                let st = self.st.lock();
                for j in &mut r.jobs {
                    if let Some(m) = Id::parse(&j.id).and_then(|id| st.jobs.get(&id)) {
                        j.state = m.state as i32;
                        j.attempts = m.attempts;
                    }
                }
                r
            })
    }

    /// Runs a failed or cancelled job again from the first try.
    pub async fn retry_job(self: &Arc<Self>, id: &str, actor: &str) -> Result<pb::Job> {
        let jid = Id::parse(id).ok_or_else(|| Error::Invalid("job id".into()))?;
        if self.st.lock().jobs.contains_key(&jid) {
            return Err(Error::Precondition("the job is still pending or running".into()));
        }
        let row = self
            .store
            .read(move |c| {
                c.query_row(&format!("SELECT {JOB_COLS}, spec FROM jobs WHERE id = ?1"), [jid.to_bytes()], |r| {
                    Ok((job_from_row(r)?, r.get::<_, Vec<u8>>(JOB_COLS_N)?))
                })
            })
            .await?;
        let (job, spec_bytes) = row;
        if !matches!(JobState::try_from(job.state), Ok(JobState::Failed | JobState::Cancelled)) {
            return Err(Error::Precondition("only failed or cancelled jobs can be retried".into()));
        }
        let spec = Arc::new(JobSpec::decode(spec_bytes.as_slice())?);
        let now = self.now();
        {
            let mut st = self.st.lock();
            if !spec.unique_key.is_empty() {
                if st.unique.contains_key(&spec.unique_key) {
                    return Err(Error::Precondition(format!("another job holds unique key {}", spec.unique_key)));
                }
                st.unique.insert(spec.unique_key.clone(), jid);
            }
        }
        let uk = if spec.unique_key.is_empty() { None } else { Some(spec.unique_key.clone()) };
        let uk2 = uk.clone();
        let w = self
            .store
            .write(move |c| {
                c.execute(
                    "UPDATE jobs SET state = 1, attempts = 0, next_try_at = 0, finished_at = 0, updated_at = ?2,
                       unique_key = ?3, wait_ms = -1 WHERE id = ?1",
                    params![jid.to_bytes(), now, uk2],
                )
                .map(|_| ())
            })
            .await;
        if let Err(e) = w {
            if let Some(k) = &uk {
                self.st.lock().unique.remove(k);
            }
            return Err(e);
        }
        {
            let mut st = self.st.lock();
            st.jobs.insert(
                jid,
                JobMem {
                    id: jid,
                    max_attempts: spec.max_attempts,
                    spec: Arc::clone(&spec),
                    app: job.app.clone(),
                    state: JobState::Pending,
                    attempts: 0,
                    created_at: job.created_at,
                    ready_at: now,
                    waited: false,
                    batch: Id::parse(&job.batch_id),
                    run: Id::parse(&job.pipeline_run),
                    step: if job.pipeline_step.is_empty() { None } else { Some(job.pipeline_step.clone()) },
                    unique_key: uk,
                    request_id: None,
                    lease: None,
                    cancel_requested: false,
                    ready_seq: 0,
                    next_try_at: 0,
                    last_error: job.last_error.clone(),
                },
            );
            st.enqueue(jid, now);
        }
        self.audit(actor, "", "job.retry", id, &spec.name);
        self.emit("flow.jobs", "pending", serde_json::json!({"id": id, "name": spec.name, "queue": spec.queue, "state": "pending"}));
        self.kick();
        self.job_now(jid).await
    }

    /// A pending or retrying job is dropped; a running one is told to stop (it ends as cancelled).
    pub async fn cancel_job(self: &Arc<Self>, id: &str, actor: &str) -> Result<pb::Job> {
        let jid = Id::parse(id).ok_or_else(|| Error::Invalid("job id".into()))?;
        let now = self.now();
        let mut tell: Option<(tokio::sync::mpsc::Sender<ServerMessage>, pb::CancelJob)> = None;
        let mut done: Option<(Option<Id>, Option<Id>)> = None;
        let mut promoted = false;
        {
            let mut st = self.st.lock();
            let Some(job) = st.jobs.get_mut(&jid) else {
                return Err(Error::Precondition("the job has already finished".into()));
            };
            if let Some(l) = &job.lease {
                job.cancel_requested = true;
                let rid = l.runner;
                let msg = pb::CancelJob { job_id: id.to_string(), lease: l.token.clone(), reason: format!("cancelled by {actor}") };
                if let Some(c) = st.runners.get(&rid).and_then(|r| r.conn.as_ref()) {
                    tell = Some((c.tx.clone(), msg));
                }
            } else {
                st.unready(jid);
                let Some(job) = st.jobs.remove(&jid) else { return Err(Error::Internal("job vanished".into())) };
                if let Some(k) = &job.unique_key {
                    if st.follow.get(k) == Some(&jid) {
                        st.follow.remove(k);
                    }
                    promoted = st.release_unique(k, jid, now);
                }
                done = Some((job.batch, job.run));
            }
        }
        if let Some((tx, msg)) = tell {
            let _ = tx.try_send(ServerMessage { msg: Some(Msg::Cancel(msg)) });
        }
        if promoted {
            self.kick();
        }
        if let Some((batch, run)) = done {
            self.store
                .write(move |c| {
                    c.execute(
                        "UPDATE jobs SET state = 6, finished_at = ?2, updated_at = ?2, unique_key = NULL,
                           last_error = 'cancelled' WHERE id = ?1",
                        params![jid.to_bytes(), now],
                    )
                    .map(|_| ())
                })
                .await?;
            let _ = self.notices.send(crate::engine::Notice::JobDone { id: jid, state: JobState::Cancelled, batch, run });
            self.emit("flow.jobs", "cancelled", serde_json::json!({"id": id, "state": "cancelled"}));
        }
        self.audit(actor, "", "job.cancel", id, "");
        self.job_now(jid).await
    }

    pub async fn delete_job(self: &Arc<Self>, id: &str, actor: &str) -> Result<()> {
        let jid = Id::parse(id).ok_or_else(|| Error::Invalid("job id".into()))?;
        {
            let st = self.st.lock();
            if st.jobs.get(&jid).is_some_and(|j| j.lease.is_some()) {
                return Err(Error::Precondition("the job is running: cancel it first".into()));
            }
        }
        if self.st.lock().jobs.contains_key(&jid) {
            self.cancel_job(id, actor).await?;
        }
        let n = self
            .store
            .write(move |c| {
                c.execute("DELETE FROM attempts WHERE job_id = ?1", [jid.to_bytes()])?;
                c.execute("DELETE FROM jobs WHERE id = ?1", [jid.to_bytes()])
            })
            .await?;
        if n == 0 {
            return Err(Error::NotFound(format!("job {id}")));
        }
        self.audit(actor, "", "job.delete", id, "");
        self.emit("flow.jobs", "deleted", serde_json::json!({"id": id, "state": "deleted"}));
        Ok(())
    }

    // ---- batches ------------------------------------------------------------------------------------------------

    pub async fn create_batch(self: &Arc<Self>, app: &str, req: pb::CreateBatchRequest) -> Result<pb::Batch> {
        if req.jobs.is_empty() || req.jobs.len() > 10_000 {
            return Err(Error::Invalid("a batch has 1 to 10000 jobs".into()));
        }
        let now = self.now();
        let id = self.ids.next(now);
        let total = req.jobs.len() as i64;
        let name = req.name.clone();
        let mut keep = req.clone();
        keep.jobs.clear();
        let spec = keep.encode_to_vec();
        let n2 = name.clone();
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO batches(id, name, total, created_at, spec) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id.to_bytes(), n2, total, now, spec],
                )
                .map(|_| ())
            })
            .await?;
        let jobs = req
            .jobs
            .into_iter()
            .map(|spec| NewJob { spec, app: app.to_string(), batch: Some(id), ..Default::default() })
            .collect();
        let made = self.dispatch_many(jobs).await?;
        let ids = made.iter().map(|(j, _)| j.id.clone()).collect();
        Ok(pb::Batch {
            id: id.to_string(),
            name,
            total: total as i32,
            pending: total as i32,
            failed: 0,
            completed: 0,
            created_at: now,
            finished_at: 0,
            cancelled: false,
            job_ids: ids,
        })
    }

    pub async fn get_batch(self: &Arc<Self>, id: &str) -> Result<pb::Batch> {
        let bid = Id::parse(id).ok_or_else(|| Error::Invalid("batch id".into()))?;
        self.store
            .read(move |c| {
                let mut b = c.query_row(&format!("SELECT {BATCH_COLS} FROM batches WHERE id = ?1"), [bid.to_bytes()], batch_from_row)?;
                let mut s = c.prepare("SELECT id FROM jobs WHERE batch_id = ?1 ORDER BY id LIMIT 1000")?;
                b.job_ids = s.query_map([bid.to_bytes()], |r| id_col(r, 0).map(|i| i.to_string()))?.collect::<rusqlite::Result<_>>()?;
                Ok(b)
            })
            .await
    }

    pub async fn list_batches(self: &Arc<Self>, req: pb::ListBatchesRequest) -> Result<pb::ListBatchesResponse> {
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().and_then(|p| Id::parse(&p.after)).unwrap_or(Id(u128::MAX));
        self.store
            .read(move |c| {
                let mut s = c.prepare(&format!("SELECT {BATCH_COLS} FROM batches WHERE id < ?1 ORDER BY id DESC LIMIT ?2"))?;
                let mut batches =
                    s.query_map(params![after.to_bytes(), size as i64 + 1], batch_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
                let next = if batches.len() > size {
                    batches.truncate(size);
                    batches.last().map(|b| b.id.clone()).unwrap_or_default()
                } else {
                    String::new()
                };
                Ok(pb::ListBatchesResponse { batches, page: Some(pb::PageInfo { next, total: -1 }) })
            })
            .await
    }

    /// Recounts a batch from its jobs (idempotent) and runs its catch / then / finally jobs once.
    pub(crate) async fn batch_progress(self: &Arc<Self>, bid: Id) -> Result<()> {
        let now = self.now();
        let (counts, spec, finished, catch_at, total) = self
            .store
            .read(move |c| {
                let (spec, finished, catch_at, total): (Vec<u8>, i64, i64, i64) = c.query_row(
                    "SELECT spec, finished_at, catch_at, total FROM batches WHERE id = ?1",
                    [bid.to_bytes()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;
                let mut s = c.prepare("SELECT state, COUNT(*) FROM jobs WHERE batch_id = ?1 GROUP BY state")?;
                let counts: HashMap<i32, i64> =
                    s.query_map([bid.to_bytes()], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
                Ok((counts, spec, finished, catch_at, total))
            })
            .await?;
        if finished > 0 {
            return Ok(());
        }
        let req = pb::CreateBatchRequest::decode(spec.as_slice())?;
        let completed = counts.get(&(JobState::Completed as i32)).copied().unwrap_or(0);
        let failed = counts.get(&(JobState::Failed as i32)).copied().unwrap_or(0);
        let cancelled = counts.get(&(JobState::Cancelled as i32)).copied().unwrap_or(0);
        let done = completed + failed + cancelled;
        let mut follow = Vec::new();
        let tag = |s: &str| Some(format!("batch-{bid}-{s}"));
        if failed > 0 && catch_at == 0 && let Some(c) = req.catch.clone() {
            follow.push(NewJob { spec: c, app: "flow".into(), request_id: tag("catch"), ..Default::default() });
        }
        let finishing = done >= total;
        if finishing {
            if failed == 0
                && cancelled == 0
                && let Some(t) = req.then.clone()
            {
                follow.push(NewJob { spec: t, app: "flow".into(), request_id: tag("then"), ..Default::default() });
            }
            if let Some(f) = req.finally.clone() {
                follow.push(NewJob { spec: f, app: "flow".into(), request_id: tag("finally"), ..Default::default() });
            }
        }
        if !follow.is_empty() {
            self.dispatch_many(follow).await?;
        }
        let failed_now = failed > 0 && catch_at == 0;
        self.store
            .write(move |c| {
                c.execute(
                    "UPDATE batches SET completed = ?2, failed = ?3, catch_at = CASE WHEN ?4 THEN ?5 ELSE catch_at END,
                       finished_at = CASE WHEN ?6 THEN ?5 ELSE finished_at END WHERE id = ?1",
                    params![bid.to_bytes(), completed, failed, failed_now, now, finishing],
                )
                .map(|_| ())
            })
            .await?;
        if finishing {
            self.outbound_event("batch.finished", serde_json::json!({"id": bid.to_string(), "completed": completed, "failed": failed}));
        }
        Ok(())
    }
}

pub(crate) const JOB_COLS: &str = "id, state, attempts, created_at, updated_at, finished_at, last_error, outputs, batch_id, \
     pipeline_run, pipeline_step, app, request_id, runner, next_try_at, wait_ms, spec";
pub(crate) const JOB_COLS_N: usize = 17;

pub(crate) fn id_col(r: &Row<'_>, i: usize) -> rusqlite::Result<Id> {
    let b: Vec<u8> = r.get(i)?;
    Id::from_bytes(&b).ok_or(rusqlite::Error::InvalidColumnType(i, "id".into(), rusqlite::types::Type::Blob))
}

fn opt_id(r: &Row<'_>, i: usize) -> rusqlite::Result<String> {
    let b: Option<Vec<u8>> = r.get(i)?;
    Ok(b.and_then(|b| Id::from_bytes(&b)).map(|i| i.to_string()).unwrap_or_default())
}

pub(crate) fn job_from_row(r: &Row<'_>) -> rusqlite::Result<pb::Job> {
    let outputs: Option<Vec<u8>> = r.get(7)?;
    let outputs = outputs.and_then(|b| serde_json::from_slice::<HashMap<String, String>>(&b).ok()).unwrap_or_default();
    let spec: Vec<u8> = r.get(16)?;
    Ok(pb::Job {
        id: id_col(r, 0)?.to_string(),
        state: r.get(1)?,
        attempts: r.get(2)?,
        created_at: r.get(3)?,
        updated_at: r.get(4)?,
        finished_at: r.get(5)?,
        last_error: r.get(6)?,
        outputs,
        batch_id: opt_id(r, 8)?,
        pipeline_run: opt_id(r, 9)?,
        pipeline_step: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
        app: r.get(11)?,
        request_id: r.get::<_, Option<String>>(12)?.unwrap_or_default(),
        runner: r.get(13)?,
        next_try_at: r.get(14)?,
        wait_ms: r.get(15)?,
        spec: JobSpec::decode(spec.as_slice()).ok(),
        checkpoint: Vec::new(),
    })
}

const BATCH_COLS: &str = "id, name, total, completed, failed, created_at, finished_at, cancelled";

fn batch_from_row(r: &Row<'_>) -> rusqlite::Result<pb::Batch> {
    let total: i32 = r.get(2)?;
    let completed: i32 = r.get(3)?;
    let failed: i32 = r.get(4)?;
    Ok(pb::Batch {
        id: id_col(r, 0)?.to_string(),
        name: r.get(1)?,
        total,
        completed,
        failed,
        pending: (total - completed - failed).max(0),
        created_at: r.get(5)?,
        finished_at: r.get(6)?,
        cancelled: r.get::<_, i64>(7)? != 0,
        job_ids: Vec::new(),
    })
}

pub(crate) fn page_size(p: Option<&pb::Page>) -> usize {
    p.map_or(50, |p| if p.size <= 0 { 50 } else { p.size.min(500) as usize })
}

pub(crate) fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

#[allow(dead_code)]
pub(crate) fn exists(c: &Connection, id: Id) -> rusqlite::Result<bool> {
    c.query_row("SELECT 1 FROM jobs WHERE id = ?1", [id.to_bytes()], |_| Ok(())).optional().map(|o| o.is_some())
}
