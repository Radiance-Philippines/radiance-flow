//! Schedules replace cron (owner: "from cron gagawen nating siyang radiance job / record"). Every fire leaves a
//! record and starts a Flow job or pipeline run. Cron expressions are read in Asia/Manila unless the schedule says
//! otherwise. Overlap: skip (a run still pending or running, a lost lease included, makes this fire skip), queue
//! (one fire waits for the running one) or allow. Catch-up: none, or once within a window, so a missed 02:00 job never
//! runs in shop hours.
use std::str::FromStr;
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use croner::Cron;
use prost::Message;
use radiance_flow_proto::v1::{self as pb, CatchUp, JobState, Overlap};
use rusqlite::params;

use crate::engine::{Engine, State};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::jobs::{NewJob, page_size, valid_name};

pub(crate) struct ScheduleMem {
    pub spec: pb::Schedule,
    pub cron: Cron,
    pub tz: chrono_tz::Tz,
    pub next_at: i64,
    pub next_due: i64,
    pub last_due: i64,
    pub last_at: i64,
    pub last_status: String,
    pub last_ref: String,
    /// The job or run of the latest fire, while it is live.
    pub active: Option<Id>,
    pub queued: bool,
    pub catch_up: Option<i64>,
}

fn parse_cron(expr: &str) -> Result<Cron> {
    let e = expr.trim();
    let e = match e {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        other => other,
    };
    Cron::from_str(e).map_err(|err| Error::Invalid(format!("cron {expr:?}: {err}")))
}

fn parse_tz(tz: &str) -> Result<chrono_tz::Tz> {
    let name = if tz.is_empty() { "Asia/Manila" } else { tz };
    name.parse::<chrono_tz::Tz>().map_err(|_| Error::Invalid(format!("time zone {name:?}")))
}

/// The next time the cron matches strictly after `after_ms`.
pub(crate) fn next_after(cron: &Cron, tz: chrono_tz::Tz, after_ms: i64) -> Option<i64> {
    let t = tz.timestamp_millis_opt(after_ms).single()?;
    cron.find_next_occurrence(&t, false).ok().map(|d| d.with_timezone(&Utc).timestamp_millis())
}

/// "Every day at 2:00 AM"-style text for the admin.
pub fn describe(cron: &Cron, tz: &str) -> String {
    let d = cron.describe();
    if tz.is_empty() || tz == "Asia/Manila" { d } else { format!("{d} ({tz})") }
}

fn jitter(e: &Engine, s: i32) -> i64 {
    if s <= 0 {
        return 0;
    }
    let r = e.ids.at(0).0 as u64;
    (r % (u64::try_from(s).unwrap_or(0) * 1000)) as i64
}

pub(crate) fn load(e: &Arc<Engine>, st: &mut State, now: i64) -> Result<()> {
    let rows = e.store.read_now(|c| {
        let mut s = c.prepare("SELECT name, spec, enabled, next_at, last_due, last_at, last_status, last_ref FROM schedules")?;
        s.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, i64>(2)? != 0,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
    })?;
    for (name, spec, enabled, next_at, last_due, last_at, last_status, last_ref) in rows {
        let Ok(mut spec) = pb::Schedule::decode(spec.as_slice()) else { continue };
        let (Ok(cron), Ok(tz)) = (parse_cron(&spec.cron), parse_tz(&spec.timezone)) else { continue };
        spec.enabled = enabled;
        let mut m = ScheduleMem {
            spec,
            cron,
            tz,
            next_at,
            next_due: next_at,
            last_due,
            last_at,
            last_status,
            last_ref,
            active: None,
            queued: false,
            catch_up: None,
        };
        if enabled && next_at > 0 && next_at <= now {
            // missed while Flow was down
            m.catch_up = Some(m.next_due);
        }
        if enabled && (next_at <= now || next_at == 0) {
            let n = next_after(&m.cron, m.tz, now).unwrap_or(0);
            m.next_due = n;
            m.next_at = n + jitter(e, m.spec.jitter_s);
        }
        // the live job of its latest fire (overlap)
        let tag = format!("schedule:{name}");
        m.active = st.jobs.values().filter(|j| j.spec.tags.contains(&tag)).map(|j| j.id).max();
        st.schedules.insert(name, m);
    }
    Ok(())
}

impl Engine {
    fn schedule_proto(m: &ScheduleMem) -> pb::Schedule {
        let mut s = m.spec.clone();
        s.next_at = if s.enabled { m.next_at } else { 0 };
        s.last_at = m.last_at;
        s.last_status.clone_from(&m.last_status);
        s.last_ref.clone_from(&m.last_ref);
        s.human = describe(&m.cron, &s.timezone);
        s
    }

    pub async fn put_schedule(self: &Arc<Self>, mut spec: pb::Schedule, actor: &str) -> Result<pb::Schedule> {
        if !valid_name(&spec.name, 64) {
            return Err(Error::Invalid("schedule name: lower-case letters, digits and ._:-/".into()));
        }
        let cron = parse_cron(&spec.cron)?;
        let tz = parse_tz(&spec.timezone)?;
        if spec.timezone.is_empty() {
            spec.timezone = "Asia/Manila".into();
        }
        match &spec.target {
            Some(pb::schedule::Target::Job(j)) => {
                self.normalize(j.clone())?;
            }
            Some(pb::schedule::Target::Pipeline(p)) => {
                if p.is_empty() {
                    return Err(Error::Invalid("pipeline name".into()));
                }
            }
            None => return Err(Error::Invalid("a schedule needs a job or a pipeline".into())),
        }
        if spec.catch_up == CatchUp::Once as i32 && spec.catch_up_window_s <= 0 {
            spec.catch_up_window_s = 3600;
        }
        spec.jitter_s = spec.jitter_s.clamp(0, 3600);
        for f in [&mut spec.next_at, &mut spec.last_at] {
            *f = 0;
        }
        spec.last_status.clear();
        spec.last_ref.clear();
        spec.human.clear();
        let now = self.now();
        let next_due = if spec.enabled { next_after(&cron, tz, now).unwrap_or(0) } else { 0 };
        let next_at = if next_due > 0 { next_due + jitter(self, spec.jitter_s) } else { 0 };
        let bytes = spec.encode_to_vec();
        let (name, enabled) = (spec.name.clone(), spec.enabled);
        let n2 = name.clone();
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO schedules(name, spec, enabled, next_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(name) DO UPDATE SET spec = excluded.spec, enabled = excluded.enabled, next_at = excluded.next_at",
                    params![n2, bytes, enabled, next_at],
                )
                .map(|_| ())
            })
            .await?;
        let out = {
            let mut st = self.st.lock();
            let prev = st.schedules.remove(&name);
            let m = ScheduleMem {
                spec,
                cron,
                tz,
                next_at,
                next_due,
                last_due: prev.as_ref().map_or(0, |p| p.last_due),
                last_at: prev.as_ref().map_or(0, |p| p.last_at),
                last_status: prev.as_ref().map(|p| p.last_status.clone()).unwrap_or_default(),
                last_ref: prev.as_ref().map(|p| p.last_ref.clone()).unwrap_or_default(),
                active: prev.as_ref().and_then(|p| p.active),
                queued: false,
                catch_up: None,
            };
            let out = Self::schedule_proto(&m);
            st.schedules.insert(name.clone(), m);
            out
        };
        self.audit(actor, "", "schedule.put", &name, &out.cron);
        self.wake.notify_one();
        Ok(out)
    }

    pub fn get_schedule(&self, name: &str) -> Result<pb::Schedule> {
        self.st.lock().schedules.get(name).map(Self::schedule_proto).ok_or_else(|| Error::NotFound(format!("schedule {name}")))
    }

    pub fn list_schedules(&self, req: &pb::ListSchedulesRequest) -> pb::ListSchedulesResponse {
        let st = self.st.lock();
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().map(|p| p.after.clone()).unwrap_or_default();
        let mut out: Vec<pb::Schedule> =
            st.schedules.iter().filter(|(n, _)| after.is_empty() || n.as_str() > after.as_str()).map(|(_, m)| Self::schedule_proto(m)).take(size + 1).collect();
        let next = if out.len() > size {
            out.truncate(size);
            out.last().map(|s| s.name.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        pb::ListSchedulesResponse { schedules: out, page: Some(pb::PageInfo { next, total: st.schedules.len() as i64 }) }
    }

    pub async fn delete_schedule(self: &Arc<Self>, name: &str, actor: &str) -> Result<()> {
        if self.st.lock().schedules.remove(name).is_none() {
            return Err(Error::NotFound(format!("schedule {name}")));
        }
        let n = name.to_string();
        self.store.write(move |c| c.execute("DELETE FROM schedules WHERE name = ?1", [n]).map(|_| ())).await?;
        self.audit(actor, "", "schedule.delete", name, "");
        Ok(())
    }

    pub async fn set_schedule_enabled(self: &Arc<Self>, name: &str, enabled: bool, actor: &str) -> Result<pb::Schedule> {
        let now = self.now();
        let (out, next_at) = {
            let mut st = self.st.lock();
            let m = st.schedules.get_mut(name).ok_or_else(|| Error::NotFound(format!("schedule {name}")))?;
            m.spec.enabled = enabled;
            if enabled {
                m.next_due = next_after(&m.cron, m.tz, now).unwrap_or(0);
                m.next_at = m.next_due + jitter(self, m.spec.jitter_s);
            }
            (Self::schedule_proto(m), m.next_at)
        };
        let bytes = out.encode_to_vec();
        let n = name.to_string();
        self.store
            .write(move |c| {
                c.execute("UPDATE schedules SET enabled = ?2, next_at = ?3, spec = ?4 WHERE name = ?1", params![n, enabled, next_at, bytes])
                    .map(|_| ())
            })
            .await?;
        self.audit(actor, "", if enabled { "schedule.enable" } else { "schedule.disable" }, name, "");
        self.wake.notify_one();
        Ok(out)
    }

    pub async fn run_schedule_now(self: &Arc<Self>, name: &str, actor: &str) -> Result<pb::ScheduleFire> {
        if !self.st.lock().schedules.contains_key(name) {
            return Err(Error::NotFound(format!("schedule {name}")));
        }
        let now = self.now();
        self.audit(actor, "", "schedule.run_now", name, "");
        self.fire(name, now, "manual").await
    }

    /// How far the scheduler is behind: the oldest enabled schedule whose fire time has passed, in ms (0 = on time).
    /// The watchdog reads it through `/_flow/health`; a healthy loop fires within a second of `next_at`.
    #[must_use]
    pub fn schedules_late_ms(&self, now: i64) -> i64 {
        let st = self.st.lock();
        st.schedules.values().filter(|m| m.spec.enabled && m.next_at > 0).map(|m| (now - m.next_at).max(0)).max().unwrap_or(0)
    }

    /// Fires every due schedule; returns when the next one is due.
    pub(crate) async fn fire_schedules(self: &Arc<Self>, now: i64) -> i64 {
        let mut due: Vec<(String, i64, &'static str)> = Vec::new();
        let mut missed: Vec<(String, i64, chrono_tz::Tz)> = Vec::new();
        let mut next = now + 60_000;
        {
            let mut st = self.st.lock();
            for (name, m) in &mut st.schedules {
                if let Some(at) = m.catch_up.take() {
                    let window = i64::from(m.spec.catch_up_window_s) * 1000;
                    if m.spec.catch_up == CatchUp::Once as i32 && now - at <= window {
                        due.push((name.clone(), at, "caught-up"));
                    } else {
                        missed.push((name.clone(), at, m.tz));
                    }
                }
                if !m.spec.enabled || m.next_at <= 0 {
                    continue;
                }
                if m.next_at <= now {
                    due.push((name.clone(), m.next_due, "dispatched"));
                    m.next_due = next_after(&m.cron, m.tz, now.max(m.next_due)).unwrap_or(0);
                    m.next_at = if m.next_due > 0 { m.next_due + jitter(self, m.spec.jitter_s) } else { 0 };
                }
                if m.next_at > 0 {
                    next = next.min(m.next_at);
                }
            }
        }
        for (name, at, tz) in missed {
            self.record_fire(&name, at, now, "missed", String::new()).await;
            // a time a person can read, in the schedule's own time zone (never the raw epoch number)
            let when = chrono::DateTime::from_timestamp_millis(at).map_or_else(String::new, |t| format!(" at {} ({tz})", t.with_timezone(&tz).format("%Y-%m-%d %H:%M")));
            self.raise_alert("schedule.missed", &name, &format!("schedule {name} missed its run{when} (Flow was down)")).await;
        }
        for (name, at, outcome) in due {
            if let Err(e) = self.fire(&name, at, outcome).await {
                tracing::warn!("schedule {name}: {e}");
            }
        }
        next
    }

    async fn fire(self: &Arc<Self>, name: &str, due_at: i64, outcome: &str) -> Result<pb::ScheduleFire> {
        let now = self.now();
        let (spec, active, overlap) = {
            let st = self.st.lock();
            let m = st.schedules.get(name).ok_or_else(|| Error::NotFound(format!("schedule {name}")))?;
            // a job of the last fire still live (pending, running, retrying after a lost lease) overlaps
            let live = m.active.is_some_and(|id| st.jobs.contains_key(&id));
            (m.spec.clone(), if live { m.active } else { None }, Overlap::try_from(m.spec.overlap).unwrap_or(Overlap::Skip))
        };
        let run_live = match (&spec.target, active) {
            (Some(pb::schedule::Target::Pipeline(_)), None) => {
                let last = self.st.lock().schedules.get(name).and_then(|m| m.active);
                match last {
                    Some(r) => self.run_is_active(r).await,
                    None => false,
                }
            }
            _ => false,
        };
        let busy = active.is_some() || run_live;
        if busy && overlap != Overlap::Allow {
            let queued = overlap == Overlap::Queue;
            if queued
                && let Some(m) = self.st.lock().schedules.get_mut(name) {
                    m.queued = true;
                }
            let o = if queued { "queued" } else { "skipped-overlap" };
            self.record_fire(name, due_at, now, o, String::new()).await;
            return Ok(pb::ScheduleFire { schedule: name.into(), due_at, fired_at: now, outcome: o.into(), ..Default::default() });
        }
        let reference = match &spec.target {
            Some(pb::schedule::Target::Job(j)) => {
                let mut j = j.clone();
                j.tags.push(format!("schedule:{name}"));
                let made = self
                    .dispatch_many(vec![NewJob {
                        spec: j,
                        app: "flow".into(),
                        request_id: Some(format!("sched-{name}-{due_at}-{outcome}")),
                        ..Default::default()
                    }])
                    .await?;
                made.first().and_then(|(j, _)| Id::parse(&j.id))
            }
            Some(pb::schedule::Target::Pipeline(p)) => {
                let params = spec.params.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                let run = self
                    .start_run(p, params, &format!("schedule:{name}"), serde_json::json!({"schedule": name, "due_at": due_at}), "flow", Some(format!("sched-{name}-{due_at}-{outcome}")))
                    .await?;
                Id::parse(&run.id)
            }
            None => None,
        };
        let r = reference.map(|i| i.to_string()).unwrap_or_default();
        {
            let mut st = self.st.lock();
            if let Some(m) = st.schedules.get_mut(name) {
                m.active = reference;
                m.queued = false;
                m.last_at = now;
                m.last_due = due_at;
                m.last_status = outcome.to_string();
                m.last_ref.clone_from(&r);
            }
        }
        self.record_fire(name, due_at, now, outcome, r.clone()).await;
        Ok(pb::ScheduleFire {
            schedule: name.into(),
            due_at,
            fired_at: now,
            outcome: outcome.into(),
            state: "pending".into(),
            r#ref: r,
        })
    }

    async fn record_fire(self: &Arc<Self>, name: &str, due: i64, now: i64, outcome: &str, r: String) {
        let id = self.ids.next(now);
        let (n, o) = (name.to_string(), outcome.to_string());
        let next_at = {
            let mut st = self.st.lock();
            match st.schedules.get_mut(name) {
                Some(m) => {
                    m.last_at = now;
                    m.last_due = due;
                    m.last_status = outcome.to_string();
                    if !r.is_empty() {
                        m.last_ref.clone_from(&r);
                    }
                    m.next_at
                }
                None => 0,
            }
        };
        let res = self
            .store
            .write(move |c| {
                c.execute(
                    "INSERT INTO schedule_fires(id, schedule, due_at, fired_at, outcome, ref) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id.to_bytes(), n, due, now, o, r],
                )?;
                c.execute(
                    "UPDATE schedules SET last_due = ?2, last_at = ?3, last_status = ?4,
                       last_ref = CASE WHEN ?5 = '' THEN last_ref ELSE ?5 END, next_at = ?6 WHERE name = ?1",
                    params![n, due, now, o, r, next_at],
                )?;
                Ok(())
            })
            .await;
        if let Err(e) = res {
            tracing::warn!("schedule {name}: record: {e}");
        }
        self.emit("flow.schedules", outcome, serde_json::json!({"schedule": name, "due_at": due, "outcome": outcome}));
    }

    /// A job or run of a schedule finished: a queued fire runs now.
    pub(crate) async fn schedule_done(self: &Arc<Self>, id: Id) {
        let now = self.now();
        let queued: Vec<String> = {
            let mut st = self.st.lock();
            st.schedules
                .iter_mut()
                .filter(|(_, m)| m.active == Some(id))
                .filter_map(|(n, m)| {
                    m.active = None;
                    if m.queued { Some(n.clone()) } else { None }
                })
                .collect()
        };
        for n in queued {
            if let Err(e) = self.fire(&n, now, "dispatched").await {
                tracing::warn!("schedule {n}: {e}");
            }
        }
    }

    pub async fn schedule_history(self: &Arc<Self>, req: pb::HistoryRequest) -> Result<pb::HistoryResponse> {
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().and_then(|p| Id::parse(&p.after)).unwrap_or(Id(u128::MAX));
        let name = req.name.clone();
        let mut out = self
            .store
            .read(move |c| {
                let mut s = c.prepare(
                    "SELECT id, schedule, due_at, fired_at, outcome, ref FROM schedule_fires WHERE schedule = ?1 AND id < ?2
                     ORDER BY id DESC LIMIT ?3",
                )?;
                let rows = s
                    .query_map(params![name, after.to_bytes(), size as i64 + 1], |r| {
                        Ok((
                            crate::jobs::id_col(r, 0)?,
                            pb::ScheduleFire {
                                schedule: r.get(1)?,
                                due_at: r.get(2)?,
                                fired_at: r.get(3)?,
                                outcome: r.get(4)?,
                                r#ref: r.get(5)?,
                                state: String::new(),
                            },
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut jobs = c.prepare("SELECT state FROM jobs WHERE id = ?1")?;
                let mut runs = c.prepare("SELECT state FROM pipeline_runs WHERE id = ?1")?;
                let mut out = Vec::new();
                for (id, mut f) in rows {
                    if let Some(rid) = Id::parse(&f.r#ref) {
                        if let Ok(s) = jobs.query_row([rid.to_bytes()], |r| r.get::<_, i32>(0)) {
                            f.state = crate::work::state_name(JobState::try_from(s).unwrap_or(JobState::Unspecified)).into();
                        } else if let Ok(s) = runs.query_row([rid.to_bytes()], |r| r.get::<_, i32>(0)) {
                            f.state = pb::RunState::try_from(s).map(|x| x.as_str_name().trim_start_matches("RUN_STATE_").to_lowercase()).unwrap_or_default();
                        }
                    }
                    out.push((id, f));
                }
                Ok(out)
            })
            .await?;
        let next = if out.len() > size {
            out.truncate(size);
            out.last().map(|(id, _)| id.to_string()).unwrap_or_default()
        } else {
            String::new()
        };
        // live jobs are newer in memory
        let st = self.st.lock();
        let fires = out
            .into_iter()
            .map(|(_, mut f)| {
                if let Some(j) = Id::parse(&f.r#ref).and_then(|i| st.jobs.get(&i)) {
                    f.state = crate::work::state_name(j.state).into();
                }
                f
            })
            .collect();
        Ok(pb::HistoryResponse { fires, page: Some(pb::PageInfo { next, total: -1 }) })
    }
}
