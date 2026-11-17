//! Start-up: the hot state comes back from the database. Jobs that were running get ONE full lease to check back in
//! (a machine runner reconnects with the leases it still holds; a Hostinger request that outlived a Flow restart
//! reports through `Work/Complete` before the job's deadline) before they are marked lost.
use std::collections::HashMap;
use std::sync::Arc;

use prost::Message;
use radiance_flow_proto::v1::{self as pb, JobSpec, JobState};
use rusqlite::params;

use crate::engine::{Engine, JobMem, LeaseMem, MaskSlot, RunnerMem, State};
use crate::work::spec_has_secrets;
use crate::error::Result;
use crate::id::Id;
use crate::jobs::id_col;

pub(crate) fn split_list(s: &str) -> Vec<String> {
    s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

pub(crate) fn runner_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(RunnerMem, Option<String>)> {
    Ok((
        RunnerMem {
            id: id_col(r, 0)?,
            name: r.get(1)?,
            kind: r.get(2)?,
            labels: split_list(&r.get::<_, String>(3)?),
            queues: split_list(&r.get::<_, String>(4)?),
            job_names: split_list(&r.get::<_, String>(5)?),
            capacity: r.get(6)?,
            admin: r.get(8)?,
            url: r.get(9)?,
            secret: r.get(10)?,
            version: r.get(11)?,
            host: r.get(12)?,
            os: String::new(),
            created_at: r.get(13)?,
            last_seen: r.get(14)?,
            token_last_ip: r.get(15)?,
            offline_alert_s: r.get(16)?,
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
        },
        r.get(7)?,
    ))
}

pub(crate) const RUNNER_COLS: &str = "id, name, kind, labels, queues, job_names, capacity, token_hash, state, url, secret, \
     version, host, created_at, last_seen, token_last_ip, offline_alert_s";

struct Loaded {
    fence: u64,
    queues: Vec<pb::QueueSettings>,
    runners: Vec<(RunnerMem, Option<String>)>,
    jobs: Vec<(Id, JobSpec, String, i32, i32, i64, i64, Option<Id>, Option<Id>, Option<String>, Option<String>, Option<String>, String, i64)>,
    running: HashMap<Id, (Id, u64, i32, String, i32, String, i64, i64)>,
    requests: Vec<(String, String, Id, i64)>,
}

pub(crate) fn load(e: &Arc<Engine>) -> Result<()> {
    let now = e.now();
    let req_since = now - e.cfg.keep_requests_ms;
    let loaded = e.store.read_now(|c| {
        let fence: i64 = c.query_row("SELECT COALESCE(MAX(fence), 0) FROM attempts", [], |r| r.get(0))?;
        let mut s = c.prepare("SELECT name, paused, concurrency, rate_per_min, wait_alert_s FROM queues")?;
        let queues = s
            .query_map([], |r| {
                Ok(pb::QueueSettings {
                    name: r.get(0)?,
                    paused: r.get::<_, i64>(1)? != 0,
                    concurrency: r.get(2)?,
                    rate_per_min: r.get(3)?,
                    wait_alert_s: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut s = c.prepare(&format!("SELECT {RUNNER_COLS} FROM runners"))?;
        let runners = s.query_map([], runner_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut s = c.prepare(
            "SELECT id, spec, app, state, attempts, next_try_at, created_at, batch_id, pipeline_run, pipeline_step,
                    unique_key, request_id, last_error, wait_ms
             FROM jobs WHERE state IN (1, 2, 3) ORDER BY id",
        )?;
        let jobs = s
            .query_map([], |r| {
                let spec: Vec<u8> = r.get(1)?;
                let opt = |i: usize| -> rusqlite::Result<Option<Id>> {
                    Ok(r.get::<_, Option<Vec<u8>>>(i)?.and_then(|b| Id::from_bytes(&b)))
                };
                Ok((
                    id_col(r, 0)?,
                    JobSpec::decode(spec.as_slice()).unwrap_or_default(),
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    opt(7)?,
                    opt(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut s = c.prepare(
            "SELECT job_id, id, fence, number, runner, runner_kind, lease, started_at, deadline FROM attempts WHERE state = 1",
        )?;
        let running = s
            .query_map([], |r| {
                Ok((
                    id_col(r, 0)?,
                    (
                        id_col(r, 1)?,
                        r.get::<_, i64>(2)? as u64,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ),
                ))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        let mut s = c.prepare("SELECT app, request_id, id, created_at FROM jobs WHERE request_id IS NOT NULL AND created_at >= ?1")?;
        let requests = s
            .query_map(params![req_since], |r| Ok((r.get(0)?, r.get(1)?, id_col(r, 2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Loaded { fence: fence as u64, queues, runners, jobs, running, requests })
    })?;

    e.fence.store(loaded.fence, std::sync::atomic::Ordering::SeqCst);
    let ttl = e.cfg.lease_ttl_ms;
    let mut st = e.st.lock();
    let st: &mut State = &mut st;
    for q in loaded.queues {
        let name = q.name.clone();
        st.queue(&name).settings = q;
    }
    let mut by_name: HashMap<String, Id> = HashMap::new();
    for (r, token) in loaded.runners {
        if let Some(t) = token {
            st.runner_tokens.insert(t, r.id);
        }
        by_name.insert(r.name.clone(), r.id);
        st.runners.insert(r.id, r);
    }
    let mut stale_attempts = Vec::new();
    // two live jobs on one key = a coalesce pair: the one that already started holds it, the other is held back
    let mut followers: std::collections::HashSet<Id> = std::collections::HashSet::new();
    {
        let mut holder: HashMap<&str, (Id, bool)> = HashMap::new();
        let mut waiting: HashMap<&str, Id> = HashMap::new();
        for (id, _, _, state, attempts, _, _, _, _, _, unique, ..) in &loaded.jobs {
            let Some(k) = unique.as_deref() else { continue };
            let started = *state != JobState::Pending as i32 || *attempts > 0;
            match holder.get(k).copied() {
                None => {
                    holder.insert(k, (*id, started));
                }
                Some((h, h_started)) => {
                    if started && !h_started {
                        waiting.insert(k, h);
                        holder.insert(k, (*id, true));
                    } else {
                        waiting.entry(k).or_insert(*id);
                    }
                }
            }
        }
        followers.extend(waiting.values().copied());
    }
    for (id, spec, app, state, attempts, next_try, created, batch, run, step, unique, request, last_error, wait_ms) in loaded.jobs {
        let spec = Arc::new(spec);
        let mut mem = JobMem {
            id,
            max_attempts: if spec.max_attempts > 0 { spec.max_attempts } else { e.cfg.default_max_attempts },
            spec: Arc::clone(&spec),
            app,
            state: JobState::try_from(state).unwrap_or(JobState::Pending),
            attempts,
            created_at: created,
            ready_at: now,
            waited: wait_ms >= 0,
            batch,
            run,
            step,
            unique_key: unique.clone(),
            request_id: request,
            lease: None,
            cancel_requested: false,
            ready_seq: 0,
            next_try_at: next_try,
            last_error,
        };
        let follower = followers.contains(&id);
        if let Some(k) = unique {
            if follower {
                st.follow.insert(k, id);
            } else {
                st.unique.insert(k, id);
            }
        }
        let qname = spec.queue.clone();
        match mem.state {
            JobState::Running => {
                if let Some((aid, fence, number, runner, kind, token, started, deadline)) = loaded.running.get(&id).cloned() {
                    let rid = by_name.get(&runner).copied().unwrap_or(Id::NIL);
                    let https = kind == pb::RunnerKind::Https as i32;
                    // one full lease to check back in; a Hostinger request may run to its deadline
                    let expires = if https { (now + ttl).max(deadline) } else { now + ttl };
                    mem.lease = Some(LeaseMem {
                        fence,
                        token,
                        attempt: aid,
                        number,
                        runner: rid,
                        runner_name: runner,
                        runner_kind: kind,
                        conn: 0,
                        started,
                        deadline: deadline.max(now + ttl),
                        expires,
                        outputs: Default::default(),
                        setup: Vec::new(),
                        log: Default::default(),
                        log_dirty: false,
                        // a pipeline step's secrets are looked up again once the engine starts (`arm_recovered`)
                        mask: if run.is_some() && spec_has_secrets(&spec) { MaskSlot::Pending(Vec::new()) } else { MaskSlot::None },
                    });
                    let heavy = spec.heavy;
                    st.jobs.insert(id, mem);
                    st.queue(&qname).running += 1;
                    if let Some(r) = st.runners.get_mut(&rid) {
                        r.running.insert(id);
                        if heavy {
                            r.heavy += 1;
                        }
                    }
                    st.leases.push(std::cmp::Reverse((expires.min(deadline.max(now + ttl)), id, fence)));
                } else {
                    // running without an open attempt: it never went out; run it again
                    mem.state = JobState::Pending;
                    st.jobs.insert(id, mem);
                    st.enqueue(id, now);
                    stale_attempts.push(id);
                }
            }
            JobState::Retrying => {
                st.jobs.insert(id, mem);
                st.delay(id, next_try.max(spec.run_at));
            }
            _ if follower => {
                // held back until the key's running job ends
                st.jobs.insert(id, mem);
            }
            _ => {
                let at = spec.run_at;
                st.jobs.insert(id, mem);
                if at > now {
                    st.delay(id, at);
                } else {
                    st.enqueue(id, now);
                }
            }
        }
    }
    for (app, rid, id, at) in loaded.requests {
        st.requests.insert((app, rid), (id, at));
    }
    drop(stale_attempts);
    crate::schedules::load(e, st, now)?;
    crate::events::load(e, st)?;
    crate::notices::load(e, st)?;
    Ok(())
}
