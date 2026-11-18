//! Leases: how jobs go out to runners and how attempts end. Every attempt is saved (with its fence and lease secret)
//! before its job is sent. A later attempt always has a larger fence, so a late answer from an older attempt is
//! refused ("fenced"). An attempt ends when its runner answers, when its lease runs out (no heartbeat within the TTL:
//! a crashed worker, a dropped connection), or at the job's timeout; then the job retries after its backoff or goes
//! to Failed after its last try.
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Arc;

use radiance_flow_proto::v1::{self as pb, AttemptState, JobState, ServerMessage, server_message::Msg};
use rusqlite::params;
use tokio::sync::{mpsc, oneshot};

use crate::engine::{ConnMem, Engine, LeaseMem, MaskSlot, Notice, RunnerMem, State, Waiter};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::mask::{self, Masker, StreamMask};

/// Output held for a recovered lease while its secrets are looked up (the rest is dropped, not stored).
const MAX_HELD: usize = 1 << 20;

/// How an attempt ended.
#[derive(Debug, Clone)]
pub enum End {
    Ok { outputs: BTreeMap<String, String> },
    Failed { error: String, no_retry: bool },
    Lost,
    TimedOut,
    /// Removed by the owner while running (Cancel) or its runner was removed.
    Cancelled,
}

/// Who may take the next job in a selection round.
#[derive(Clone, Copy)]
enum Cand {
    Stream(Id),
    Waiter(usize),
}

/// Where a job goes after a pick.
enum Target {
    Conn(mpsc::Sender<ServerMessage>),
    Waiter(usize),
}

struct Pick {
    job: Id,
    fence: u64,
    lease: String,
    attempt: Id,
    number: i32,
    runner: String,
    runner_kind: i32,
    started: i64,
    deadline: i64,
    first_wait: Option<i64>,
    /// The "Set up job" section, also sent as the attempt's first live log lines.
    setup: String,
    target: Target,
    /// The job spec with its secrets filled in, for a pipeline step's job (the stored spec holds placeholders).
    spec: Option<pb::JobSpec>,
    /// The GitHub token made for this attempt (it goes into the `Assignment` only) and its level.
    token: Option<(String, String)>,
    /// Why the attempt cannot start (no token could be made) and whether a retry may help: it is ended as failed
    /// instead of being sent.
    failed: Option<(String, bool)>,
}

/// What the "Set up job" section says about a runner.
struct RunnerInfo {
    name: String,
    kind: i32,
    host: String,
    os: String,
    labels: Vec<String>,
    version: String,
}

impl RunnerMem {
    fn info(&self) -> RunnerInfo {
        RunnerInfo {
            name: self.name.clone(),
            kind: self.kind,
            host: self.host.clone(),
            os: self.os.clone(),
            labels: self.labels.clone(),
            version: self.version.clone(),
        }
    }
}

/// Opens every attempt's log: a `::group::Set up job` ... `::endgroup::` section of `Key: value` lines (see
/// docs/PROTOCOL.md). The web app folds it into the first, collapsed step.
fn setup_text(r: &RunnerInfo, id: Id, queue: &str, job: &str, attempt: (i32, i32), waited_ms: i64, flow: &str) -> String {
    let kind = match pb::RunnerKind::try_from(r.kind) {
        Ok(pb::RunnerKind::Machine) => "machine",
        Ok(pb::RunnerKind::Stream) => "stream",
        Ok(pb::RunnerKind::Https) => "https",
        _ => "unknown",
    };
    let one = |s: &str| if s.trim().is_empty() { "unknown".to_string() } else { s.trim().replace('\n', " ") };
    let labels = if r.labels.is_empty() { "none".to_string() } else { r.labels.join(", ") };
    format!(
        "::group::Set up job\nRunner: {}\nRunner kind: {kind}\nRunner id: {id}\nHost: {}\nOS: {}\nLabels: {labels}\n\
         Runner version: {}\nQueue: {queue}\nJob: {job}\nAttempt: {} of {}\nWaited: {}.{} s\nFlow version: {flow}\n::endgroup::\n",
        one(&r.name),
        one(&r.host),
        one(&r.os),
        one(&r.version),
        attempt.0,
        attempt.1,
        waited_ms / 1000,
        (waited_ms % 1000) / 100,
    )
}

fn matches(r: &RunnerMem, allow: &[String], job: &crate::engine::JobMem) -> bool {
    let name = &job.spec.name;
    let kind_machine = r.kind == pb::RunnerKind::Machine as i32;
    if kind_machine && allow.is_empty() {
        return false;
    }
    // a job that asks for a GitHub token goes to a machine runner only: a stream or HTTPS runner (a Hostinger site)
    // never gets one, so the job waits for a machine that may run it
    if !job.spec.github_token.is_empty() && !kind_machine {
        return false;
    }
    (r.job_names.is_empty() || r.job_names.iter().any(|n| n == name))
        && (allow.is_empty() || allow.iter().any(|n| n == name))
        && job.spec.runs_on.iter().all(|l| r.labels.iter().any(|x| x == l))
        && (!job.spec.heavy || r.heavy == 0)
}

/// The first ready job, in the runner's queue order, that the runner may run.
fn pick_for(st: &mut State, runner: Id, queues: &[String], allow: &[String], now: i64) -> Option<Id> {
    for qname in queues {
        let Some(q) = st.queues.get_mut(qname) else { continue };
        if q.ready_len == 0 || !q.has_room() || !q.rate_ok(now) {
            continue;
        }
        let mut found: Option<(i32, usize, Id)> = None;
        let mut stale: Vec<(i32, usize)> = Vec::new();
        let mut scanned = 0;
        'outer: for (prio, dq) in &q.ready {
            for (i, (seq, id)) in dq.iter().enumerate() {
                scanned += 1;
                if scanned > 512 {
                    break 'outer;
                }
                let Some(job) = st.jobs.get(id) else {
                    stale.push((*prio, i));
                    continue;
                };
                if job.ready_seq != *seq {
                    stale.push((*prio, i));
                    continue;
                }
                let Some(r) = st.runners.get(&runner) else { return None };
                if matches(r, allow, job) {
                    found = Some((*prio, i, *id));
                    break 'outer;
                }
            }
        }
        // drop stale entries (highest index first so positions stay valid)
        let q = st.queues.get_mut(qname)?;
        let mut drop_at = stale;
        if let Some((p, i, _)) = found {
            drop_at.push((p, i));
        }
        drop_at.sort_by_key(|x| std::cmp::Reverse(x.1));
        for (p, i) in drop_at {
            if let Some(dq) = q.ready.get_mut(&p) {
                dq.remove(i);
                if dq.is_empty() {
                    q.ready.remove(&p);
                }
            }
        }
        if let Some((_, _, id)) = found {
            return Some(id);
        }
    }
    None
}

impl Engine {
    /// Hands ready jobs to runners with free slots until nothing more fits. Only the dispatcher task calls this.
    pub(crate) async fn pump(self: &Arc<Self>) {
        loop {
            let picks = {
                let now = self.now();
                let mut st = self.st.lock();
                self.select(&mut st, now)
            };
            if picks.is_empty() {
                return;
            }
            let rows: Vec<(Id, Id, u64, i32, String, i32, String, i64, i64, Option<i64>)> = picks
                .iter()
                .map(|p| {
                    (
                        p.attempt,
                        p.job,
                        p.fence,
                        p.number,
                        p.runner.clone(),
                        p.runner_kind,
                        p.lease.clone(),
                        p.started,
                        p.deadline,
                        p.first_wait,
                    )
                })
                .collect();
            let saved = self
                .store
                .write(move |c| {
                    let mut ins = c.prepare_cached(
                        "INSERT INTO attempts(id, job_id, fence, number, runner, runner_kind, lease, started_at, deadline, state)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1)",
                    )?;
                    let mut upd = c.prepare_cached(
                        "UPDATE jobs SET state = 2, attempts = ?2, runner = ?3, updated_at = ?4,
                           wait_ms = CASE WHEN ?5 IS NOT NULL AND wait_ms < 0 THEN ?5 ELSE wait_ms END
                         WHERE id = ?1 RETURNING checkpoint",
                    )?;
                    let mut cps = Vec::with_capacity(rows.len());
                    for (aid, jid, fence, number, runner, kind, lease, started, deadline, wait) in &rows {
                        ins.execute(params![
                            aid.to_bytes(),
                            jid.to_bytes(),
                            *fence as i64,
                            number,
                            runner,
                            kind,
                            lease,
                            started,
                            deadline
                        ])?;
                        let cp: Option<Vec<u8>> =
                            upd.query_row(params![jid.to_bytes(), number, runner, started, wait], |r| r.get(0))?;
                        cps.push(cp.unwrap_or_default());
                    }
                    Ok(cps)
                })
                .await;
            match saved {
                Ok(cps) => {
                    let mut picks = picks;
                    self.arm_picks(&mut picks).await;
                    let (mut keep, mut keep_cps, mut failed) = (Vec::new(), Vec::new(), Vec::new());
                    for (p, cp) in picks.into_iter().zip(cps) {
                        if p.failed.is_some() {
                            failed.push(p);
                        } else {
                            keep.push(p);
                            keep_cps.push(cp);
                        }
                    }
                    self.send_picks(keep, keep_cps);
                    // an attempt that could not be given its GitHub token ends here, plainly, and nothing runs
                    for p in failed {
                        let (error, retry) = p.failed.unwrap_or_default();
                        // a transient failure goes through the job's normal backoff; a permanent one is final
                        if let Err(e) = self.end_attempt(p.job, Some(p.fence), End::Failed { error, no_retry: !retry }, None).await {
                            tracing::warn!("job {}: could not end the attempt that had no GitHub token: {e}", p.job);
                        }
                    }
                }
                Err(e) => {
                    tracing::error!("lease write failed, jobs go back to ready: {e}");
                    let now = self.now();
                    let mut st = self.st.lock();
                    for p in picks {
                        undo_pick(&mut st, &p, now);
                    }
                    return;
                }
            }
        }
    }

    /// Least-busy selection. Every round, the runners that may take a job now (stream or machine runners on their
    /// line, and pull waiters still wanting jobs) are ranked by load: running/capacity first, then running jobs,
    /// then round-robin (the pointer moves just past the runner that last got a job). The best-ranked runner that
    /// has an eligible ready job takes it, and the round repeats until nothing more fits. A runner that finds no
    /// job is left out for the rest of the pass; its jobs only get scarcer.
    fn select(&self, st: &mut State, now: i64) -> Vec<Pick> {
        let mut picks = Vec::new();
        if self.is_stopping() {
            return picks;
        }
        let mut order: Vec<Id> = st.runners.keys().copied().collect();
        order.sort();
        let n = order.len();
        let mut got = vec![0usize; st.waiters.len()];
        let mut idle_streams: HashSet<Id> = HashSet::new();
        let mut idle_waiters: HashSet<usize> = HashSet::new();
        loop {
            let rr = if n == 0 { 0 } else { st.rr % n };
            let load = |r: &RunnerMem, idx: usize| {
                let running = r.running.len();
                let cap = usize::try_from(r.capacity.max(1)).unwrap_or(1);
                (running * 1_000_000 / cap, running, (idx + n - rr) % n)
            };
            let mut cands: Vec<((usize, usize, usize, u8), Cand)> = Vec::new();
            for (idx, rid) in order.iter().enumerate() {
                if idle_streams.contains(rid) {
                    continue;
                }
                if let Some(r) = st.runners.get(rid)
                    && r.takes_new()
                    && r.free() > 0
                {
                    let (a, b, c) = load(r, idx);
                    cands.push(((a, b, c, 1), Cand::Stream(*rid)));
                }
            }
            for (wi, w) in st.waiters.iter().enumerate() {
                if got[wi] >= w.max || idle_waiters.contains(&wi) {
                    continue;
                }
                let Some(idx) = order.iter().position(|x| *x == w.runner) else { continue };
                if let Some(r) = st.runners.get(&w.runner)
                    && r.admin == pb::RunnerState::Online as i32
                    && r.free() > 0
                {
                    let (a, b, c) = load(r, idx);
                    // on an exact tie a waiter (blocked in a request) goes before a stream line
                    cands.push(((a, b, c, 0), Cand::Waiter(wi)));
                }
            }
            if cands.is_empty() {
                break;
            }
            cands.sort_by_key(|(k, _)| *k);
            let mut progressed = false;
            for (_, cand) in cands {
                match cand {
                    Cand::Stream(rid) => {
                        let Some(r) = st.runners.get(&rid) else { continue };
                        let queues = r.queues.clone();
                        let allow = r.conn.as_ref().map(|c| c.allow.clone()).unwrap_or_default();
                        let Some(tx) = r.conn.as_ref().map(|c| c.tx.clone()) else {
                            idle_streams.insert(rid);
                            continue;
                        };
                        let pick = pick_for(st, rid, &queues, &allow, now)
                            .and_then(|job| self.lease_job(st, job, rid, Target::Conn(tx), now));
                        if let Some(p) = pick {
                            picks.push(p);
                            st.rr = order.iter().position(|x| *x == rid).map_or(0, |i| i + 1);
                            progressed = true;
                            break;
                        }
                        idle_streams.insert(rid);
                    }
                    Cand::Waiter(wi) => {
                        let (runner, queues, names) = {
                            let w = &st.waiters[wi];
                            (w.runner, w.queues.clone(), w.job_names.clone())
                        };
                        let pick = pick_for(st, runner, &queues, &names, now)
                            .and_then(|job| self.lease_job(st, job, runner, Target::Waiter(wi), now));
                        if let Some(p) = pick {
                            picks.push(p);
                            got[wi] += 1;
                            st.rr = order.iter().position(|x| *x == runner).map_or(0, |i| i + 1);
                            progressed = true;
                            break;
                        }
                        idle_waiters.insert(wi);
                    }
                }
            }
            if !progressed {
                break;
            }
        }
        picks
    }

    /// Marks a picked job as running under a new lease (memory only; the caller saves it before sending).
    fn lease_job(&self, st: &mut State, id: Id, runner: Id, target: Target, now: i64) -> Option<Pick> {
        let fence = self.next_fence();
        let token = self.ids.secret_hex(16);
        let attempt = self.ids.next(now);
        let ttl = self.cfg.lease_ttl_ms;
        let (rname, rkind, conn, info) = {
            let r = st.runners.get(&runner)?;
            (r.name.clone(), r.kind, r.conn.as_ref().map_or(0, |c| c.id), r.info())
        };
        let job = st.jobs.get_mut(&id)?;
        let timeout = if job.spec.timeout_s > 0 { job.spec.timeout_s } else { self.cfg.default_timeout_s };
        let deadline = now + i64::from(timeout) * 1000;
        job.ready_seq = 0;
        job.state = JobState::Running;
        job.attempts += 1;
        let first_wait = if job.waited {
            None
        } else {
            job.waited = true;
            Some((now - job.ready_at).max(0))
        };
        let number = job.attempts;
        let setup = setup_text(
            &info,
            runner,
            &job.spec.queue,
            &job.spec.name,
            (number, job.max_attempts),
            (now - job.ready_at).max(0),
            &self.cfg.version,
        );
        let https = rkind == pb::RunnerKind::Https as i32;
        job.lease = Some(LeaseMem {
            fence,
            token: token.clone(),
            attempt,
            number,
            runner,
            runner_name: rname.clone(),
            runner_kind: rkind,
            conn: if matches!(target, Target::Conn(_)) { conn } else { 0 },
            started: now,
            deadline,
            // an HTTPS attempt is held by its open request; the caller heartbeats it
            expires: if https { deadline } else { now + ttl },
            outputs: BTreeMap::new(),
            setup: setup.clone().into_bytes(),
            log: VecDeque::new(),
            log_dirty: true,
            mask: MaskSlot::None,
        });
        let heavy = job.spec.heavy;
        let qname = job.spec.queue.clone();
        let wait_for_metrics = first_wait;
        let jname = job.spec.name.clone();
        let q = st.queue(&qname);
        q.ready_len = q.ready_len.saturating_sub(1);
        q.running += 1;
        q.take_token();
        if let Some(r) = st.runners.get_mut(&runner) {
            r.running.insert(id);
            if heavy {
                r.heavy += 1;
            }
        }
        st.leases.push(Reverse(((now + ttl).min(deadline), id, fence)));
        if let Some(w) = wait_for_metrics {
            self.metrics.lock().wait(&qname, &jname, w, now);
        }
        Some(Pick {
            job: id,
            fence,
            lease: token,
            attempt,
            number,
            runner: rname,
            runner_kind: rkind,
            started: now,
            deadline,
            first_wait,
            setup,
            target,
            spec: None,
            token: None,
            failed: None,
        })
    }

    fn send_picks(self: &Arc<Self>, picks: Vec<Pick>, checkpoints: Vec<Vec<u8>>) {
        let mut waiter_out: BTreeMap<usize, Vec<pb::Assignment>> = BTreeMap::new();
        let mut events = Vec::new();
        let mut logs = Vec::new();
        {
            let st = self.st.lock();
            for (mut p, cp) in picks.into_iter().zip(checkpoints) {
                let Some(job) = st.jobs.get(&p.job) else { continue };
                let mut j = self.job_proto(job);
                j.checkpoint = cp;
                if let Some(spec) = p.spec.take() {
                    j.spec = Some(spec);
                }
                logs.push((p.job, p.setup.clone()));
                events.push(serde_json::json!({"id": p.job.to_string(), "name": job.spec.name, "queue": job.spec.queue,
                    "state": "running", "attempt": p.number, "runner": p.runner}));
                let (github_token, github_token_level) = p.token.take().unwrap_or_default();
                let a = pb::Assignment {
                    job: Some(j),
                    fence: p.fence,
                    lease: p.lease,
                    attempt: p.number,
                    deadline: p.deadline,
                    github_token,
                    github_token_level,
                };
                match p.target {
                    Target::Conn(tx) => {
                        // a full or closed line: the lease runs out and the job retries
                        if tx.try_send(ServerMessage { msg: Some(Msg::Assign(a)) }).is_err() {
                            tracing::warn!("runner {} did not take job {}", p.runner, p.job);
                        }
                    }
                    Target::Waiter(i) => waiter_out.entry(i).or_default().push(a),
                }
            }
        }
        for e in events {
            self.emit("flow.jobs", "running", e);
        }
        for (jid, text) in logs {
            self.emit(&format!("flow.logs:{jid}"), "log", serde_json::json!({"id": jid.to_string(), "text": text}));
        }
        if !waiter_out.is_empty() {
            let mut st = self.st.lock();
            let mut keep = Vec::new();
            let mut answer = Vec::new();
            for (i, w) in std::mem::take(&mut st.waiters).into_iter().enumerate() {
                if let Some(list) = waiter_out.remove(&i) {
                    answer.push((w, list));
                } else {
                    keep.push(w);
                }
            }
            st.waiters = keep;
            drop(st);
            for (w, list) in answer {
                let _ = w.tx.send(list);
            }
        }
    }

    // ---- stream runners -------------------------------------------------------------------------------------

    /// A runner's Work stream opened. Leases it still holds (after a reconnect or a Flow restart) are re-attached.
    pub fn connect_runner(
        self: &Arc<Self>,
        runner: Id,
        hello: &pb::Hello,
        tx: mpsc::Sender<ServerMessage>,
        ip: &str,
    ) -> Result<(u64, pb::Welcome)> {
        let now = self.now();
        let conn_id = self.conn_seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let mut st = self.st.lock();
        let r = st.runners.get_mut(&runner).ok_or_else(|| Error::Denied("unknown runner".into()))?;
        if r.admin == pb::RunnerState::Rejected as i32 {
            return Err(Error::Denied("runner rejected".into()));
        }
        r.conn = Some(ConnMem { id: conn_id, tx, allow: hello.job_names.clone(), since: now });
        r.version.clone_from(&hello.version);
        r.host.clone_from(&hello.host);
        r.os.clone_from(&hello.os);
        if hello.capacity > 0 && r.kind != pb::RunnerKind::Https as i32 {
            r.capacity = hello.capacity.min(r.capacity.max(1).max(hello.capacity));
        }
        r.stats.clone_from(&hello.stats);
        r.last_seen = now;
        r.token_last_ip = ip.to_string();
        r.offline_since = 0;
        r.offline_alerted = false;
        let welcome = pb::Welcome {
            runner_id: runner.to_string(),
            name: r.name.clone(),
            state: r.shown_state() as i32,
            heartbeat_ms: self.cfg.heartbeat_ms as i32,
            lease_ttl_ms: self.cfg.lease_ttl_ms as i32,
        };
        let (name, admin) = (r.name.clone(), r.admin);
        let ttl = self.cfg.lease_ttl_ms;
        for h in &hello.held {
            let Some(jid) = Id::parse(&h.job_id) else { continue };
            if let Some(job) = st.jobs.get_mut(&jid)
                && let Some(l) = job.lease.as_mut()
                && l.token == h.lease
                && l.runner == runner
            {
                l.conn = conn_id;
                l.expires = (now + ttl).min(l.deadline);
            }
        }
        drop(st);
        self.persist_runner_seen(runner, now, ip);
        self.emit("flow.runners", "connected", serde_json::json!({"id": runner.to_string(), "name": name, "admin": admin}));
        self.kick();
        Ok((conn_id, welcome))
    }

    /// The stream closed. Its leases are NOT ended now: the runner may reconnect within the lease TTL.
    pub fn disconnect_runner(&self, runner: Id, conn_id: u64) {
        let now = self.now();
        let mut st = self.st.lock();
        let Some(r) = st.runners.get_mut(&runner) else { return };
        if r.conn.as_ref().is_some_and(|c| c.id == conn_id) {
            r.conn = None;
            r.offline_since = now;
            let name = r.name.clone();
            drop(st);
            self.emit("flow.runners", "disconnected", serde_json::json!({"id": runner.to_string(), "name": name}));
        }
    }

    /// Extends the leases a runner still holds; returns the ones Flow no longer honours.
    pub fn heartbeat(&self, runner: Id, held: &[pb::LeaseRef], stats: Option<pb::HostStats>) -> Vec<pb::LeaseRef> {
        let now = self.now();
        let ttl = self.cfg.lease_ttl_ms;
        let mut lost = Vec::new();
        let mut st = self.st.lock();
        for h in held {
            let ok = Id::parse(&h.job_id).and_then(|jid| st.jobs.get_mut(&jid)).and_then(|j| j.lease.as_mut()).is_some_and(
                |l| {
                    if l.token == h.lease && l.runner == runner {
                        if l.runner_kind != pb::RunnerKind::Https as i32 {
                            l.expires = (now + ttl).min(l.deadline);
                        }
                        true
                    } else {
                        false
                    }
                },
            );
            if !ok {
                lost.push(h.clone());
            }
        }
        if let Some(r) = st.runners.get_mut(&runner) {
            r.last_seen = now;
            if stats.is_some() {
                r.stats = stats;
            }
        }
        lost
    }

    /// Keeps an HTTPS attempt alive while its request is open (the open request is the lease).
    pub fn hold(&self, job: Id, lease: &str) -> bool {
        let now = self.now();
        let mut st = self.st.lock();
        st.jobs.get_mut(&job).and_then(|j| j.lease.as_mut()).is_some_and(|l| {
            if l.token == lease {
                l.expires = l.deadline;
                let _ = now;
                true
            } else {
                false
            }
        })
    }

    /// An HTTPS call dropped before its result: the PHP side may still finish and report through `complete`, so the
    /// lease stays until the job's deadline (a per-job lock on the PHP side stops a second copy).
    pub fn detach(&self, job: Id, lease: &str) {
        let mut st = self.st.lock();
        if let Some(l) = st.jobs.get_mut(&job).and_then(|j| j.lease.as_mut())
            && l.token == lease
        {
            l.conn = 0;
            l.expires = l.deadline;
        }
    }

    fn lease_ok<'a>(st: &'a mut State, job: &str, lease: &str) -> Result<(Id, &'a mut LeaseMem)> {
        let jid = Id::parse(job).ok_or_else(|| Error::Invalid("job id".into()))?;
        let l = st
            .jobs
            .get_mut(&jid)
            .and_then(|j| j.lease.as_mut())
            .filter(|l| l.token == lease)
            .ok_or_else(|| Error::Precondition("fenced: this lease is no longer the job's".into()))?;
        Ok((jid, l))
    }

    /// A log chunk; the last 64 KB of each attempt are kept (saved every few seconds and at the end). Secret values the
    /// job was given are masked before the chunk is kept or emitted (a value split across two chunks too).
    pub fn log(&self, job: &str, lease: &str, data: &[u8]) -> Result<()> {
        let cap = self.cfg.log_tail_bytes;
        let (jid, text) = {
            let mut st = self.st.lock();
            let (jid, l) = Self::lease_ok(&mut st, job, lease)?;
            let out = match &mut l.mask {
                MaskSlot::None => data.to_vec(),
                MaskSlot::Ready(m) => m.push(data),
                MaskSlot::Pending(held) => {
                    // the secrets of a recovered lease are not looked up yet: hold the bytes, in memory only
                    if held.len() + data.len() <= MAX_HELD {
                        held.extend_from_slice(data);
                    }
                    return Ok(());
                }
            };
            if out.is_empty() {
                return Ok(());
            }
            Self::keep_log(l, &out, cap);
            (jid, String::from_utf8_lossy(&out).into_owned())
        };
        self.emit(&format!("flow.logs:{jid}"), "log", serde_json::json!({"id": jid.to_string(), "text": text}));
        Ok(())
    }

    fn keep_log(l: &mut LeaseMem, out: &[u8], cap: usize) {
        l.log.extend(out.iter().copied());
        while l.log.len() > cap {
            l.log.pop_front();
        }
        l.log_dirty = true;
    }

    /// Outputs set while running (merged; the final result's outputs win).
    pub fn output(&self, job: &str, lease: &str, outputs: &std::collections::HashMap<String, String>) -> Result<()> {
        let mut st = self.st.lock();
        let (_, l) = Self::lease_ok(&mut st, job, lease)?;
        let masker = match &l.mask {
            MaskSlot::Ready(m) => Some(Arc::clone(m.masker())),
            _ => None,
        };
        for (k, v) in outputs {
            match &masker {
                Some(m) => l.outputs.insert(m.mask_str(k), m.mask_str(v)),
                None => l.outputs.insert(k.clone(), v.clone()),
            };
        }
        Ok(())
    }

    /// Saves a checkpoint (at most 64 KB) the next attempt gets back, so a retry resumes where this one stopped.
    pub async fn checkpoint(&self, job: &str, lease: &str, data: Vec<u8>) -> Result<()> {
        if data.len() > self.cfg.max_checkpoint_bytes {
            return Err(Error::Invalid("checkpoint over 64 KB".into()));
        }
        let jid = {
            let mut st = self.st.lock();
            Self::lease_ok(&mut st, job, lease)?.0
        };
        self.store
            .write(move |c| c.execute("UPDATE jobs SET checkpoint = ?2 WHERE id = ?1", params![jid.to_bytes(), data]).map(|_| ()))
            .await
    }

    /// A runner's result. Refused ("fenced") when the lease is not the job's current one.
    pub async fn complete(self: &Arc<Self>, req: &pb::CompleteRequest) -> Result<pb::CompleteResponse> {
        let Some(jid) = Id::parse(&req.job_id) else {
            return Err(Error::Invalid("job id".into()));
        };
        let fence = {
            let st = self.st.lock();
            st.jobs.get(&jid).and_then(|j| j.lease.as_ref()).filter(|l| l.token == req.lease).map(|l| l.fence)
        };
        let Some(fence) = fence else {
            return Ok(pb::CompleteResponse { job_id: req.job_id.clone(), accepted: false, reason: "fenced".into() });
        };
        let end = if req.ok {
            End::Ok { outputs: req.outputs.iter().map(|(k, v)| (k.clone(), v.clone())).collect() }
        } else {
            End::Failed { error: req.error.clone(), no_retry: req.no_retry }
        };
        let tail = if req.output_tail.is_empty() { None } else { Some(req.output_tail.clone()) };
        let accepted = self.end_attempt(jid, Some(fence), end, tail).await?;
        Ok(pb::CompleteResponse {
            job_id: req.job_id.clone(),
            accepted,
            reason: if accepted { String::new() } else { "fenced".into() },
        })
    }

    /// Ends the current attempt of a job (when `fence` still matches) and moves the job on: Completed, Retrying (after
    /// its backoff), Failed or Cancelled. Saved before it returns. Returns false when the fence no longer matched.
    pub(crate) async fn end_attempt(
        self: &Arc<Self>,
        jid: Id,
        fence: Option<u64>,
        end: End,
        tail: Option<Vec<u8>>,
    ) -> Result<bool> {
        self.arm_job(jid).await;
        let now = self.now();
        let cfg = &self.cfg;
        let mut cancel_msg: Option<(mpsc::Sender<ServerMessage>, pb::CancelJob)> = None;
        let (write, notice, watch, carry_text) = {
            let mut st = self.st.lock();
            let Some(job) = st.jobs.get_mut(&jid) else { return Ok(false) };
            let Some(mut lease) = job.lease.take() else { return Ok(false) };
            if fence.is_some_and(|f| f != lease.fence) {
                job.lease = Some(lease);
                return Ok(false);
            }
            let runtime = now - lease.started;
            // what the job was given is hidden from everything stored below; the held-back log tail is let go
            let (masker, carry) = match &mut lease.mask {
                MaskSlot::Ready(m) => (Some(Arc::clone(m.masker())), m.finish()),
                _ => (None, Vec::new()),
            };
            let (astate, error, mut outputs) = match &end {
                End::Ok { outputs } => (AttemptState::Succeeded, String::new(), outputs.clone()),
                End::Failed { error, .. } => (AttemptState::Failed, error.clone(), BTreeMap::new()),
                End::Lost => (AttemptState::Lost, "lease lost: no answer from the runner in time".into(), BTreeMap::new()),
                End::TimedOut => (AttemptState::TimedOut, format!("timed out after {} s", runtime / 1000), BTreeMap::new()),
                End::Cancelled => (AttemptState::Cancelled, "cancelled".into(), BTreeMap::new()),
            };
            let error = masker.as_ref().map_or_else(|| error.clone(), |m| m.mask_str(&error));
            // outputs set while running, then the result's (which win), capped at 64 KB in all
            let mut merged = lease.outputs.clone();
            merged.append(&mut outputs);
            if let Some(m) = &masker {
                merged = m.mask_map(&merged);
            }
            let mut size = 0usize;
            merged.retain(|k, v| {
                size += k.len() + v.len();
                size <= cfg.max_outputs_bytes
            });
            let no_retry = matches!(end, End::Failed { no_retry: true, .. });
            let new_state = if matches!(end, End::Ok { .. }) {
                if job.cancel_requested { JobState::Cancelled } else { JobState::Completed }
            } else if job.cancel_requested || matches!(end, End::Cancelled) {
                JobState::Cancelled
            } else if no_retry || job.attempts >= job.max_attempts {
                JobState::Failed
            } else {
                JobState::Retrying
            };
            let backoff = if job.spec.backoff_s.is_empty() { &cfg.default_backoff_s } else { &job.spec.backoff_s };
            let step = (job.attempts - 1).max(0) as usize;
            let delay_s = backoff.get(step.min(backoff.len().saturating_sub(1))).copied().unwrap_or(10).max(0);
            let next_try = if new_state == JobState::Retrying { now + i64::from(delay_s) * 1000 } else { 0 };
            job.state = new_state;
            job.next_try_at = next_try;
            if !error.is_empty() {
                job.last_error.clone_from(&error);
            }
            if matches!(end, End::Lost | End::TimedOut | End::Cancelled) {
                // tell a still-connected runner to stop it
                let rid = lease.runner;
                if let Some(c) = st.runners.get(&rid).and_then(|r| r.conn.as_ref())
                    && (lease.conn == c.id || lease.conn == 0)
                {
                    cancel_msg = Some((
                        c.tx.clone(),
                        pb::CancelJob { job_id: jid.to_string(), lease: lease.token.clone(), reason: error.clone() },
                    ));
                }
            }
            let job = st.jobs.get(&jid).ok_or_else(|| Error::Internal("job vanished".into()))?;
            let (qname, jname, heavy) = (job.spec.queue.clone(), job.spec.name.clone(), job.spec.heavy);
            let terminal = matches!(new_state, JobState::Completed | JobState::Failed | JobState::Cancelled);
            let unique = if terminal { job.unique_key.clone() } else { None };
            let (batch, run) = (job.batch, job.run);
            let attempts = job.attempts;
            let last_error = job.last_error.clone();
            let ok = new_state == JobState::Completed;
            {
                let q = st.queue(&qname);
                q.running = q.running.saturating_sub(1);
            }
            if let Some(r) = st.runners.get_mut(&lease.runner) {
                r.running.remove(&jid);
                if heavy {
                    r.heavy = r.heavy.saturating_sub(1);
                }
                let day = now / 86_400_000;
                if r.day != day {
                    r.day = day;
                    r.done_today = 0;
                    r.failed_today = 0;
                    r.runtime_today_ms = 0;
                }
                if ok {
                    r.done_today += 1;
                } else {
                    r.failed_today += 1;
                }
                r.runtime_today_ms += runtime;
            }
            if let Some(k) = unique {
                // frees the key, or makes the coalesce follow-up eligible (the kick below wakes the pump)
                st.release_unique(&k, jid, now);
            }
            if new_state == JobState::Retrying {
                st.delay(jid, next_try);
            }
            if terminal {
                st.jobs.remove(&jid);
            }
            self.metrics.lock().finished(&qname, &jname, &lease.runner_name, runtime, !ok, now);
            let mut log: Vec<u8> = lease.log.iter().copied().collect();
            let carry_text = String::from_utf8_lossy(&carry).into_owned();
            log.extend_from_slice(&carry);
            if let Some(t) = tail {
                log = masker.as_ref().map_or_else(|| t.clone(), |m| m.mask_bytes(&t));
                if log.len() > cfg.log_tail_bytes {
                    log.drain(..log.len() - cfg.log_tail_bytes);
                }
            }
            log.splice(0..0, lease.setup.iter().copied());
            let outputs_json = serde_json::to_vec(&merged).unwrap_or_default();
            let write = (
                lease.attempt,
                astate as i32,
                error,
                log,
                new_state as i32,
                attempts,
                last_error,
                next_try,
                if terminal { now } else { 0 },
                outputs_json,
                terminal,
            );
            let watch = serde_json::json!({"id": jid.to_string(), "name": jname, "queue": qname,
                "state": state_name(new_state), "attempt": lease.number, "runner": lease.runner_name, "runtime_ms": runtime});
            (write, if terminal { Some((new_state, batch, run)) } else { None }, watch, carry_text)
        };
        if !carry_text.is_empty() {
            self.emit(&format!("flow.logs:{jid}"), "log", serde_json::json!({"id": jid.to_string(), "text": carry_text}));
        }
        if let Some((tx, c)) = cancel_msg {
            let _ = tx.try_send(ServerMessage { msg: Some(Msg::Cancel(c)) });
        }
        let (aid, astate, error, log, jstate, attempts, last_error, next_try, finished, outputs, terminal) = write;
        self.store
            .write(move |c| {
                c.execute(
                    "UPDATE attempts SET ended_at = ?2, state = ?3, error = ?4, output_tail = ?5 WHERE id = ?1",
                    params![aid.to_bytes(), now, astate, error, log],
                )?;
                c.execute(
                    "UPDATE jobs SET state = ?2, attempts = ?3, last_error = ?4, next_try_at = ?5, finished_at = ?6,
                       updated_at = ?7, outputs = ?8, unique_key = CASE WHEN ?9 THEN NULL ELSE unique_key END
                     WHERE id = ?1",
                    params![jid.to_bytes(), jstate, attempts, last_error, next_try, finished, now, outputs, terminal],
                )?;
                Ok(())
            })
            .await?;
        let kind = watch.get("state").and_then(|s| s.as_str()).unwrap_or("").to_string();
        self.emit("flow.jobs", &kind, watch);
        if let Some((state, batch, run)) = notice {
            if state == JobState::Failed {
                self.on_job_failed(jid).await;
            }
            let _ = self.notices.send(Notice::JobDone { id: jid, state, batch, run });
            self.outbound_job_event(jid, state);
        }
        self.kick();
        self.wake.notify_one();
        Ok(true)
    }

    // ---- pull ---------------------------------------------------------------------------------------------------

    /// Unary Lease for simple clients: waits up to `wait_ms` (≤ 30 s) for up to `max` jobs.
    pub async fn lease_pull(self: &Arc<Self>, runner: Id, req: &pb::LeaseRequest) -> Result<pb::LeaseResponse> {
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.st.lock();
            let r = st.runners.get(&runner).ok_or_else(|| Error::Denied("unknown runner".into()))?;
            if r.admin != pb::RunnerState::Online as i32 {
                return Ok(pb::LeaseResponse { jobs: Vec::new() });
            }
            let queues = if req.queues.is_empty() {
                r.queues.clone()
            } else {
                req.queues.iter().filter(|q| r.queues.contains(q)).cloned().collect()
            };
            st.waiters.push(Waiter {
                runner,
                queues,
                job_names: req.job_names.clone(),
                max: req.max.clamp(1, 32) as usize,
                tx,
            });
        }
        self.kick();
        let wait = u64::try_from(req.wait_ms.clamp(0, 30_000)).unwrap_or(0);
        let out = tokio::time::timeout(std::time::Duration::from_millis(wait.max(1)), rx).await;
        if let Ok(Ok(jobs)) = out { Ok(pb::LeaseResponse { jobs }) } else {
            // timed out: drop our waiter (it may have been answered just now; then the answer is in the channel)
            let mut st = self.st.lock();
            st.waiters.retain(|w| !w.tx.is_closed());
            Ok(pb::LeaseResponse { jobs: Vec::new() })
        }
    }

    /// Saves dirty log tails of running attempts (every few seconds).
    pub(crate) fn flush_logs(&self) {
        let mut rows = Vec::new();
        {
            let mut st = self.st.lock();
            for j in st.jobs.values_mut() {
                if let Some(l) = j.lease.as_mut()
                    && l.log_dirty
                {
                    l.log_dirty = false;
                    rows.push((l.attempt, l.setup.iter().chain(l.log.iter()).copied().collect::<Vec<u8>>()));
                }
            }
        }
        if rows.is_empty() {
            return;
        }
        self.store.write_nowait(move |c| {
            let mut s = c.prepare_cached("UPDATE attempts SET output_tail = ?2 WHERE id = ?1")?;
            for (id, log) in &rows {
                s.execute(params![id.to_bytes(), log])?;
            }
            Ok(())
        });
    }
}

/// True when a job spec holds secret placeholders (a pipeline step that was given a secret).
pub(crate) fn spec_has_secrets(spec: &pb::JobSpec) -> bool {
    mask::has_sentinel(&String::from_utf8_lossy(&spec.payload)) || spec.params.values().any(|v| mask::has_sentinel(v))
}

/// True when a job spec asks for a GitHub token (a `github_token` pipeline step).
fn wants_token(spec: &pb::JobSpec) -> bool {
    !spec.github_token.is_empty()
}

/// The "Set up job" section with one more `Key: value` line before its end.
fn with_setup_line(setup: &str, line: &str) -> String {
    match setup.rfind("::endgroup::") {
        Some(at) => format!("{}{line}\n{}", &setup[..at], &setup[at..]),
        None => format!("{setup}{line}\n"),
    }
}

/// The secret names a spec holds placeholders for.
fn spec_secret_names(spec: &pb::JobSpec) -> Vec<String> {
    let mut names = mask::sentinel_names(&String::from_utf8_lossy(&spec.payload));
    for v in spec.params.values() {
        names.extend(mask::sentinel_names(v));
    }
    names.sort();
    names.dedup();
    names
}

fn fill_json(v: &mut serde_json::Value, secrets: &BTreeMap<String, String>) {
    match v {
        serde_json::Value::String(s) => *s = mask::fill(s, secrets),
        serde_json::Value::Array(a) => a.iter_mut().for_each(|x| fill_json(x, secrets)),
        serde_json::Value::Object(o) => o.iter_mut().for_each(|(_, x)| fill_json(x, secrets)),
        _ => {}
    }
}

/// The spec as a runner gets it: the real values where the placeholders are.
fn fill_spec(spec: &pb::JobSpec, secrets: &BTreeMap<String, String>) -> pb::JobSpec {
    let mut out = spec.clone();
    match serde_json::from_slice::<serde_json::Value>(&spec.payload) {
        Ok(mut v) => {
            fill_json(&mut v, secrets);
            out.payload = serde_json::to_vec(&v).unwrap_or_default();
        }
        Err(_) => out.payload = mask::fill(&String::from_utf8_lossy(&spec.payload), secrets).into_bytes(),
    }
    for v in out.params.values_mut() {
        *v = mask::fill(v, secrets);
    }
    out
}

impl Engine {
    /// The mask for a job's secrets: only the values the job was actually given (the names its spec holds).
    fn masker_for(spec: &pb::JobSpec, secrets: &BTreeMap<String, String>) -> Arc<Masker> {
        Arc::new(Masker::new(spec_secret_names(spec).iter().filter_map(|n| secrets.get(n))))
    }

    /// Before jobs go out: a pipeline step's job gets its real secret values here (they are never stored), and its lease
    /// gets the mask that hides those values in everything the attempt writes. A job that asks for a GitHub token
    /// (`github_token` on its spec) gets one made for this attempt: it rides in the `Assignment` only, joins the mask,
    /// and when none can be made the pick is marked `failed` with the reason.
    async fn arm_picks(self: &Arc<Self>, picks: &mut [Pick]) {
        let mut todo: Vec<(usize, Option<Id>, Arc<pb::JobSpec>)> = Vec::new();
        {
            let st = self.st.lock();
            for (i, p) in picks.iter().enumerate() {
                if let Some(j) = st.jobs.get(&p.job)
                    && (spec_has_secrets(&j.spec) || wants_token(&j.spec))
                {
                    todo.push((i, j.run, Arc::clone(&j.spec)));
                }
            }
        }
        for (i, run, spec) in todo {
            let secrets = match run {
                Some(run) if spec_has_secrets(&spec) => self.run_secret_values(run).await,
                _ => BTreeMap::new(),
            };
            let mut values: Vec<String> = spec_secret_names(&spec).iter().filter_map(|n| secrets.get(n).cloned()).collect();
            let mut token_line = None;
            if wants_token(&spec) {
                match self.job_token(run, &spec).await {
                    Ok(t) => {
                        values.push(t.clone());
                        let name = spec.github_token_repo.rsplit('/').next().unwrap_or_default();
                        token_line = Some(format!("GitHub token: {} ({name})", spec.github_token));
                        picks[i].token = Some((t, spec.github_token.clone()));
                    }
                    Err(e) => {
                        picks[i].failed = Some((e.message, e.retry));
                        continue;
                    }
                }
            }
            let masker = Arc::new(Masker::new(values.iter()));
            let filled = spec_has_secrets(&spec).then(|| fill_spec(&spec, &secrets));
            let (job, fence) = (picks[i].job, picks[i].fence);
            if let Some(line) = &token_line {
                picks[i].setup = with_setup_line(&picks[i].setup, line);
            }
            {
                let mut st = self.st.lock();
                if let Some(l) = st.jobs.get_mut(&job).and_then(|j| j.lease.as_mut()).filter(|l| l.fence == fence) {
                    l.mask = MaskSlot::Ready(StreamMask::new(masker));
                    if token_line.is_some() {
                        l.setup = picks[i].setup.clone().into_bytes();
                    }
                }
            }
            picks[i].spec = filled;
        }
    }

    /// The GitHub token for a job's request. Only a pipeline step's job (one that belongs to a run) is ever given one.
    async fn job_token(&self, run: Option<Id>, spec: &pb::JobSpec) -> std::result::Result<String, crate::ScopedError> {
        use crate::ScopedError;
        let repo = spec.github_token_repo.as_str();
        if run.is_none() {
            return Err(ScopedError::permanent("github_token: only a pipeline step can ask for a GitHub token"));
        }
        let Some(tokens) = self.repo_tokens() else { return Err(ScopedError::permanent(format!("no GitHub App installation covers {repo}"))) };
        let token = tokens.scoped(repo, &spec.github_token).await?;
        self.audit("flow", "", "github.token", repo, &spec.github_token);
        Ok(token)
    }

    /// Looks up the secrets of one recovered lease whose mask is still pending (a restart), then lets through what
    /// the runner sent meanwhile, masked. Does nothing for a lease that has a mask or needs none.
    pub(crate) async fn arm_job(self: &Arc<Self>, job: Id) {
        let todo = {
            let st = self.st.lock();
            st.jobs.get(&job).and_then(|j| match (&j.lease, j.run) {
                (Some(l), Some(run)) if matches!(l.mask, MaskSlot::Pending(_)) => Some((run, Arc::clone(&j.spec), l.fence)),
                _ => None,
            })
        };
        let Some((run, spec, fence)) = todo else { return };
        let secrets = self.run_secret_values(run).await;
        let masker = Self::masker_for(&spec, &secrets);
        let cap = self.cfg.log_tail_bytes;
        let text = {
            let mut st = self.st.lock();
            let Some(l) = st.jobs.get_mut(&job).and_then(|j| j.lease.as_mut()).filter(|l| l.fence == fence) else { return };
            let MaskSlot::Pending(held) = std::mem::replace(&mut l.mask, MaskSlot::None) else { return };
            let mut m = StreamMask::new(Arc::clone(&masker));
            let out = m.push(&held);
            l.mask = MaskSlot::Ready(m);
            // what was reported before the mask existed (outputs set while running) is hidden now too
            l.outputs = masker.mask_map(&l.outputs);
            if out.is_empty() {
                return;
            }
            Self::keep_log(l, &out, cap);
            String::from_utf8_lossy(&out).into_owned()
        };
        self.emit(&format!("flow.logs:{job}"), "log", serde_json::json!({"id": job.to_string(), "text": text}));
    }

    /// After a restart: every recovered lease that needs a mask gets one (the engine does it as it starts).
    #[doc(hidden)]
    pub async fn arm_recovered(self: &Arc<Self>) {
        let pending: Vec<Id> = {
            let st = self.st.lock();
            st.jobs.iter().filter(|(_, j)| j.lease.as_ref().is_some_and(|l| matches!(l.mask, MaskSlot::Pending(_)))).map(|(id, _)| *id).collect()
        };
        for id in pending {
            self.arm_job(id).await;
        }
    }
}

fn undo_pick(st: &mut State, p: &Pick, now: i64) {
    let mut queue = None;
    if let Some(job) = st.jobs.get_mut(&p.job)
        && job.lease.as_ref().is_some_and(|l| l.fence == p.fence)
    {
        job.lease = None;
        job.attempts -= 1;
        if p.first_wait.is_some() {
            job.waited = false;
        }
        queue = Some((job.spec.queue.clone(), job.spec.heavy));
    }
    if let Some((q, heavy)) = queue {
        let qm = st.queue(&q);
        qm.running = qm.running.saturating_sub(1);
        for r in st.runners.values_mut() {
            if r.running.remove(&p.job) && heavy {
                r.heavy = r.heavy.saturating_sub(1);
            }
        }
        st.enqueue(p.job, now);
    }
}

pub fn state_name(s: JobState) -> &'static str {
    match s {
        JobState::Pending => "pending",
        JobState::Running => "running",
        JobState::Retrying => "retrying",
        JobState::Completed => "completed",
        JobState::Failed => "failed",
        JobState::Cancelled => "cancelled",
        JobState::Unspecified => "unknown",
    }
}
