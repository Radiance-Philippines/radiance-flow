//! The engine: one tokio-driven event loop around in-memory hot state (ready deques per queue and priority, a delayed
//! heap, a lease-deadline heap, unique keys, runners and their connections) and the `SQLite` log in `store`. Nothing
//! polls: a dispatch, a finished attempt or a freed slot wakes the dispatcher; the timer task sleeps until the next
//! delayed job, lease deadline or schedule.
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use radiance_flow_proto::v1::{self as pb, JobSpec, JobState, ServerMessage};
use tokio::sync::{Notify, broadcast, mpsc, oneshot};

use crate::clock::{Clock, SystemClock};
use crate::error::Result;
use crate::id::{Id, IdGen};
use crate::metrics::Metrics;
use crate::store::Store;

/// Runtime settings (the server fills them from /etc/radiance-flow/flow.toml).
#[derive(Clone, Debug)]
pub struct Config {
    pub db: PathBuf,
    /// A lease lasts this long past the last heartbeat (stream and pull runners).
    pub lease_ttl_ms: i64,
    pub heartbeat_ms: i64,
    pub default_timeout_s: i32,
    pub default_max_attempts: i32,
    pub default_backoff_s: Vec<i32>,
    pub max_outputs_bytes: usize,
    pub max_checkpoint_bytes: usize,
    pub log_tail_bytes: usize,
    pub keep_completed_ms: i64,
    pub keep_monitored_ms: i64,
    pub keep_failed_ms: i64,
    pub keep_runs_ms: i64,
    pub keep_fires_ms: i64,
    pub keep_deliveries_ms: i64,
    pub keep_metrics_ms: i64,
    pub keep_audit_ms: i64,
    pub keep_requests_ms: i64,
    pub monitored_tags: Vec<String>,
    pub silenced_jobs: Vec<String>,
    pub timezone: String,
    /// Runner labels that mean "a machine" (ribs02, store-vps): pipeline steps for them never take trigger values.
    pub machine_labels: Vec<String>,
    /// The repositories pipeline templates may be read from (`owner/name`, no case). Nothing else is ever fetched.
    pub template_repos: Vec<String>,
    /// Pipeline `${{ secrets.x }}` values (masked in logs and outputs).
    pub secrets: BTreeMap<String, String>,
    /// The key that encrypts the secrets saved in the database (none: they cannot be saved or read).
    pub secret_key: Option<crate::secrets::SecretKey>,
    pub version: String,
    /// The base URL hooks are reached at (for Hook.url), e.g. <https://flow.radianceph.com>
    pub public_url: String,
    /// Flow's web app (`https://<first [web] host>`): where GitHub's check and status links point. Empty: `public_url`.
    pub web_url: String,
}

impl Default for Config {
    fn default() -> Self {
        const H: i64 = 3_600_000;
        Config {
            db: PathBuf::from("/var/lib/radiance-flow/flow.sqlite"),
            lease_ttl_ms: 30_000,
            heartbeat_ms: 10_000,
            default_timeout_s: 300,
            default_max_attempts: 5,
            default_backoff_s: vec![10, 60, 300, 900],
            max_outputs_bytes: 64 * 1024,
            max_checkpoint_bytes: 64 * 1024,
            log_tail_bytes: 64 * 1024,
            keep_completed_ms: 24 * H,
            keep_monitored_ms: 7 * 24 * H,
            keep_failed_ms: 7 * 24 * H,
            keep_runs_ms: 30 * 24 * H,
            keep_fires_ms: 30 * 24 * H,
            keep_deliveries_ms: 7 * 24 * H,
            keep_metrics_ms: 7 * 24 * H,
            keep_audit_ms: 180 * 24 * H,
            keep_requests_ms: 24 * H,
            monitored_tags: Vec::new(),
            silenced_jobs: Vec::new(),
            timezone: "Asia/Manila".into(),
            machine_labels: vec!["machine".into(), "ribs02".into(), "store-vps".into()],
            template_repos: vec!["Radiance-Philippines/devops-utilities".into()],
            secrets: BTreeMap::new(),
            secret_key: None,
            version: env!("CARGO_PKG_VERSION").into(),
            public_url: String::new(),
            web_url: String::new(),
        }
    }
}

/// Where a lease stands on secret masking (#24).
pub(crate) enum MaskSlot {
    /// The job was given no secret: nothing to hide.
    None,
    /// A recovered lease whose secrets are not looked up yet: output that arrives is held (memory only), not stored.
    Pending(Vec<u8>),
    Ready(crate::mask::StreamMask),
}

pub(crate) struct LeaseMem {
    pub fence: u64,
    pub token: String,
    pub attempt: Id,
    pub number: i32,
    pub runner: Id,
    pub runner_name: String,
    pub runner_kind: i32,
    /// The stream connection the job went out on; 0 = none (pull, HTTPS detached, or recovered after a restart).
    pub conn: u64,
    pub started: i64,
    pub deadline: i64,
    pub expires: i64,
    pub outputs: BTreeMap<String, String>,
    /// The "Set up job" section that opens the attempt's log (kept whole when the tail is cut).
    pub setup: Vec<u8>,
    pub log: VecDeque<u8>,
    pub log_dirty: bool,
    pub mask: MaskSlot,
}

pub(crate) struct JobMem {
    pub id: Id,
    pub spec: Arc<JobSpec>,
    pub app: String,
    pub state: JobState,
    pub attempts: i32,
    pub max_attempts: i32,
    pub created_at: i64,
    /// When it last became ready (wait time = first start − this).
    pub ready_at: i64,
    pub waited: bool,
    pub batch: Option<Id>,
    pub run: Option<Id>,
    pub step: Option<String>,
    pub unique_key: Option<String>,
    pub request_id: Option<String>,
    pub lease: Option<LeaseMem>,
    pub cancel_requested: bool,
    /// Its entry in a ready deque (0 = not queued).
    pub ready_seq: u64,
    pub next_try_at: i64,
    pub last_error: String,
}

#[derive(Default)]
pub(crate) struct QueueMem {
    pub settings: pb::QueueSettings,
    /// key = −priority, so iteration runs highest priority first; each deque is FIFO.
    pub ready: BTreeMap<i32, VecDeque<(u64, Id)>>,
    pub ready_len: usize,
    pub running: usize,
    pub delayed: usize,
    pub tokens: f64,
    pub tokens_at: i64,
    pub wait_alerted: bool,
}

impl QueueMem {
    pub fn new(name: &str) -> Self {
        QueueMem { settings: pb::QueueSettings { name: name.into(), ..Default::default() }, ..Default::default() }
    }

    /// The rate limit as a token bucket of `rate_per_min` tokens, refilled continuously.
    pub fn rate_ok(&mut self, now: i64) -> bool {
        let rate = self.settings.rate_per_min;
        if rate <= 0 {
            return true;
        }
        let cap = f64::from(rate);
        if self.tokens_at == 0 {
            self.tokens = cap;
        } else {
            let gained = (now - self.tokens_at).max(0) as f64 * cap / 60_000.0;
            self.tokens = (self.tokens + gained).min(cap);
        }
        self.tokens_at = now;
        self.tokens >= 1.0
    }

    pub fn take_token(&mut self) {
        if self.settings.rate_per_min > 0 {
            self.tokens -= 1.0;
        }
    }

    pub fn has_room(&self) -> bool {
        !self.settings.paused
            && (self.settings.concurrency <= 0 || self.running < self.settings.concurrency as usize)
    }
}

pub(crate) struct ConnMem {
    pub id: u64,
    pub tx: mpsc::Sender<ServerMessage>,
    /// The runner's own allow-list (worker.toml); machine runners take nothing outside it.
    pub allow: Vec<String>,
    pub since: i64,
}

pub(crate) struct RunnerMem {
    pub id: Id,
    pub name: String,
    pub kind: i32,
    pub labels: Vec<String>,
    pub queues: Vec<String>,
    pub job_names: Vec<String>,
    pub capacity: i32,
    /// Stored state: ONLINE (= active), PAUSED, DRAINING, PENDING or REJECTED.
    pub admin: i32,
    pub url: String,
    pub secret: String,
    pub version: String,
    pub host: String,
    /// The host OS the runner reported in its Hello ("" = unknown).
    pub os: String,
    pub created_at: i64,
    pub last_seen: i64,
    pub token_last_ip: String,
    pub offline_alert_s: i32,
    pub conn: Option<ConnMem>,
    pub running: HashSet<Id>,
    pub heavy: usize,
    pub stats: Option<pb::HostStats>,
    pub day: i64,
    pub done_today: i64,
    pub failed_today: i64,
    pub runtime_today_ms: i64,
    pub offline_since: i64,
    pub offline_alerted: bool,
}

impl RunnerMem {
    pub fn takes_new(&self) -> bool {
        self.admin == pb::RunnerState::Online as i32 && self.conn.is_some()
    }

    pub fn free(&self) -> usize {
        (self.capacity.max(0) as usize).saturating_sub(self.running.len())
    }

    pub fn shown_state(&self) -> pb::RunnerState {
        use pb::RunnerState as S;
        match S::try_from(self.admin).unwrap_or(S::Online) {
            S::Online | S::Busy | S::Offline | S::Unspecified => {
                if self.conn.is_none() && self.kind != pb::RunnerKind::Https as i32 {
                    S::Offline
                } else if self.free() == 0 {
                    S::Busy
                } else {
                    S::Online
                }
            }
            other => other,
        }
    }
}

/// A pull-style Lease call waiting for jobs.
pub(crate) struct Waiter {
    pub runner: Id,
    pub queues: Vec<String>,
    pub job_names: Vec<String>,
    pub max: usize,
    pub tx: oneshot::Sender<Vec<pb::Assignment>>,
}

#[derive(Default)]
pub(crate) struct State {
    pub jobs: HashMap<Id, JobMem>,
    pub queues: HashMap<String, QueueMem>,
    pub delayed: BinaryHeap<Reverse<(i64, Id)>>,
    pub leases: BinaryHeap<Reverse<(i64, Id, u64)>>,
    pub unique: HashMap<String, Id>,
    /// Coalescing follow-up per unique key: a pending job held back until the key's holder in `unique` ends.
    pub follow: HashMap<String, Id>,
    pub requests: HashMap<(String, String), (Id, i64)>,
    pub runners: HashMap<Id, RunnerMem>,
    pub runner_tokens: HashMap<String, Id>,
    pub waiters: Vec<Waiter>,
    pub seq: u64,
    pub rr: usize,
    pub schedules: BTreeMap<String, crate::schedules::ScheduleMem>,
    pub outbound: Vec<(Id, pb::OutboundWebhook)>,
    pub subscriptions: Vec<(Id, pb::Subscription)>,
    pub topics: HashMap<String, crate::events::TopicMem>,
    pub house_logs: i64,
    pub house_minute: i64,
    pub house_retention: i64,
}

impl State {
    pub fn queue(&mut self, name: &str) -> &mut QueueMem {
        self.queues.entry(name.to_string()).or_insert_with(|| QueueMem::new(name))
    }

    /// Puts a job in its queue's ready deque.
    pub fn enqueue(&mut self, id: Id, now: i64) {
        self.seq += 1;
        let seq = self.seq;
        let Some(job) = self.jobs.get_mut(&id) else { return };
        job.ready_seq = seq;
        job.ready_at = now;
        job.state = JobState::Pending;
        let prio = -job.spec.priority;
        let qname = job.spec.queue.clone();
        let q = self.queue(&qname);
        q.ready.entry(prio).or_default().push_back((seq, id));
        q.ready_len += 1;
    }

    /// Takes a job out of its ready deque (cancel, delete); the deque entry goes stale and is skipped later.
    pub fn unready(&mut self, id: Id) {
        if let Some(job) = self.jobs.get_mut(&id)
            && job.ready_seq != 0
        {
            job.ready_seq = 0;
            let qname = job.spec.queue.clone();
            let q = self.queue(&qname);
            q.ready_len = q.ready_len.saturating_sub(1);
        }
    }

    /// The job holding `key` has ended: frees the key, or hands it to the waiting coalesce follow-up and makes that
    /// one eligible (ready, or delayed to its `run_at`). Returns true when a follow-up was promoted (kick the pump).
    pub fn release_unique(&mut self, key: &str, id: Id, now: i64) -> bool {
        if self.unique.get(key) != Some(&id) {
            return false;
        }
        self.unique.remove(key);
        let Some(f) = self.follow.remove(key) else { return false };
        self.unique.insert(key.to_string(), f);
        self.promote(f, now)
    }

    /// Makes a held-back follow-up eligible. False when it is not in memory yet (its dispatch finishes the job).
    pub fn promote(&mut self, f: Id, now: i64) -> bool {
        let Some(j) = self.jobs.get(&f) else { return false };
        let at = j.spec.run_at;
        if at > now {
            self.delay(f, at);
        } else {
            self.enqueue(f, now);
        }
        true
    }

    /// True when the job has started at least once (running, or waiting for a retry): it is the key's running holder.
    pub fn started(&self, id: Id) -> bool {
        self.jobs.get(&id).is_some_and(|j| j.lease.is_some() || j.attempts > 0 || j.state != JobState::Pending)
    }

    pub fn delay(&mut self, id: Id, at: i64) {
        if let Some(job) = self.jobs.get(&id) {
            let qname = job.spec.queue.clone();
            self.queue(&qname).delayed += 1;
            self.delayed.push(Reverse((at, id)));
        }
    }
}

/// Something that happened, for the admin's live view (`/ws` topic flow.*) and gRPC `Monitor.Watch`.
#[derive(Clone, Debug)]
pub struct WatchEvent {
    pub topic: String,
    pub kind: String,
    pub payload: Arc<serde_json::Value>,
    pub at: i64,
}

/// Follow-up work after a job's write is on disk.
#[derive(Debug)]
pub(crate) enum Notice {
    JobDone { id: Id, state: JobState, batch: Option<Id>, run: Option<Id> },
    /// A job or run of a schedule finished (a queued fire may go now).
    ScheduleDone(Id),
}

pub struct Engine {
    pub cfg: Config,
    pub store: Arc<Store>,
    pub ids: IdGen,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) st: Mutex<State>,
    pub(crate) wake: Notify,
    pub(crate) pump_wake: Notify,
    pub(crate) fence: AtomicU64,
    pub(crate) conn_seq: AtomicU64,
    pub(crate) watch: broadcast::Sender<WatchEvent>,
    pub(crate) notices: mpsc::UnboundedSender<Notice>,
    pub(crate) notices_rx: Mutex<Option<mpsc::UnboundedReceiver<Notice>>>,
    pub(crate) metrics: Mutex<Metrics>,
    pub(crate) run_locks: Mutex<HashMap<Id, Arc<tokio::sync::Mutex<()>>>>,
    pub(crate) topic_tx: Mutex<HashMap<String, broadcast::Sender<Arc<pb::Event>>>>,
    /// Where pre-merge CI statuses go (set by the server when a token for GitHub is configured).
    pub(crate) status_poster: Mutex<Option<Arc<dyn crate::pipeline::StatusPoster>>>,
    /// One commit-status report at a time.
    pub(crate) status_gate: tokio::sync::Mutex<()>,
    /// The GitHub App's check runs and installation tokens (set by the server).
    pub(crate) gh: crate::github::Wiring,
    /// Pipeline templates fetched so far (docs/STEPS.md, Templates).
    pub(crate) tpl: crate::templates::Templates,
    pub started_ms: i64,
    pub(crate) stopping: std::sync::atomic::AtomicBool,
}

impl Engine {
    /// Opens the store, loads the hot state back (restart recovery) and returns the engine; call `start` to run its
    /// background tasks.
    pub fn open(cfg: Config) -> Result<Arc<Self>> {
        Self::open_with_clock(cfg, Arc::new(SystemClock))
    }

    pub fn open_with_clock(cfg: Config, clock: Arc<dyn Clock>) -> Result<Arc<Self>> {
        let store = Store::open(&cfg.db)?;
        let (watch, _) = broadcast::channel(4096);
        let (ntx, nrx) = mpsc::unbounded_channel();
        let now = clock.now_ms();
        let engine = Arc::new(Engine {
            cfg,
            store,
            ids: IdGen::new(),
            clock,
            st: Mutex::new(State::default()),
            wake: Notify::new(),
            pump_wake: Notify::new(),
            fence: AtomicU64::new(0),
            conn_seq: AtomicU64::new(0),
            watch,
            notices: ntx,
            notices_rx: Mutex::new(Some(nrx)),
            metrics: Mutex::new(Metrics::new(now)),
            run_locks: Mutex::new(HashMap::new()),
            topic_tx: Mutex::new(HashMap::new()),
            status_poster: Mutex::new(None),
            status_gate: tokio::sync::Mutex::new(()),
            gh: Default::default(),
            tpl: Default::default(),
            started_ms: now,
            stopping: std::sync::atomic::AtomicBool::new(false),
        });
        crate::recover::load(&engine)?;
        Ok(engine)
    }

    pub fn now(&self) -> i64 {
        self.clock.now_ms()
    }

    pub fn subscribe_watch(&self) -> broadcast::Receiver<WatchEvent> {
        self.watch.subscribe()
    }

    pub(crate) fn emit(&self, topic: &str, kind: &str, payload: serde_json::Value) {
        let _ = self.watch.send(WatchEvent {
            topic: topic.to_string(),
            kind: kind.to_string(),
            payload: Arc::new(payload),
            at: self.now(),
        });
    }

    pub(crate) fn next_fence(&self) -> u64 {
        self.fence.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Starts the dispatcher, the timer and the follow-up tasks on the current tokio runtime.
    pub fn start(self: &Arc<Self>) {
        let me = Arc::clone(self);
        tokio::spawn(async move { me.dispatcher().await });
        let me = Arc::clone(self);
        tokio::spawn(async move { me.timer().await });
        if let Some(rx) = self.notices_rx.lock().take() {
            let me = Arc::clone(self);
            tokio::spawn(async move { me.follow_ups(rx).await });
        }
        let me = Arc::clone(self);
        tokio::spawn(async move {
            // pipeline runs that were active before a restart pick up where they were
            me.resume_runs().await;
        });
        self.pump_wake.notify_one();
    }

    /// Stops taking work and flushes the store.
    pub async fn shutdown(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.flush_logs();
        self.flush_metrics(true);
        self.wake.notify_one();
        self.pump_wake.notify_one();
        self.store.close().await;
    }

    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    async fn dispatcher(self: Arc<Self>) {
        loop {
            self.pump_wake.notified().await;
            if self.is_stopping() {
                return;
            }
            self.pump().await;
        }
    }

    async fn timer(self: Arc<Self>) {
        loop {
            if self.is_stopping() {
                return;
            }
            let next = self.tick().await;
            let now = self.now();
            let wait = (next - now).clamp(5, 1_000);
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(wait as u64)) => {}
                () = self.wake.notified() => {}
            }
        }
    }

    async fn follow_ups(self: Arc<Self>, mut rx: mpsc::UnboundedReceiver<Notice>) {
        while let Some(n) = rx.recv().await {
            self.handle_notice(n).await;
        }
    }

    /// Runs the dispatcher once (tests and the bench drive the engine by hand instead of calling `start`).
    #[doc(hidden)]
    pub async fn pump_now(self: &Arc<Self>) {
        self.pump().await;
    }

    /// Handles every queued follow-up now (tests; only before `start`). Returns how many ran.
    #[doc(hidden)]
    pub async fn follow_ups_now(self: &Arc<Self>) -> usize {
        let mut n = 0;
        loop {
            let next = self.notices_rx.lock().as_mut().and_then(|rx| rx.try_recv().ok());
            let Some(x) = next else { return n };
            self.handle_notice(x).await;
            n += 1;
        }
    }

    async fn handle_notice(self: &Arc<Self>, n: Notice) {
        {
            match n {
                Notice::JobDone { id, state, batch, run } => {
                    if let Some(b) = batch
                        && let Err(e) = self.batch_progress(b).await
                    {
                        tracing::warn!("batch {b}: {e}");
                    }
                    if let Some(r) = run {
                        self.advance_run_logged(r).await;
                    }
                    let _ = state;
                    self.schedule_done(id).await;
                }
                Notice::ScheduleDone(r) => self.schedule_done(r).await,
            }
        }
    }

    /// One pass of the timers: due delayed jobs become ready, expired leases end, schedules fire, minute metrics
    /// flush, retention runs. Returns when the next timer is due (ms).
    pub async fn tick(self: &Arc<Self>) -> i64 {
        let now = self.now();
        let mut next = now + 1_000;
        let mut woke = false;
        let mut ended = Vec::new();
        let mut readied = Vec::new();
        {
            let mut st = self.st.lock();
            // delayed → ready
            while let Some(Reverse((at, id))) = st.delayed.peek().copied() {
                if at > now {
                    next = next.min(at);
                    break;
                }
                st.delayed.pop();
                let live = st.jobs.get(&id).is_some_and(|j| {
                    matches!(j.state, JobState::Pending | JobState::Retrying) && j.ready_seq == 0 && j.lease.is_none()
                });
                if let Some(j) = st.jobs.get(&id) {
                    let qname = j.spec.queue.clone();
                    let q = st.queue(&qname);
                    q.delayed = q.delayed.saturating_sub(1);
                }
                if live {
                    let due = st.jobs.get(&id).map_or(0, |j| j.spec.run_at.max(j.next_try_at));
                    if due > now {
                        // run_at moved later (a retry of a retry); wait again
                        st.delay(id, due);
                        next = next.min(due);
                    } else {
                        st.enqueue(id, now);
                        readied.push(id);
                        woke = true;
                    }
                }
            }
            // leases past their deadline or their heartbeat TTL
            while let Some(Reverse((at, id, fence))) = st.leases.peek().copied() {
                if at > now {
                    next = next.min(at);
                    break;
                }
                st.leases.pop();
                let Some(job) = st.jobs.get(&id) else { continue };
                let Some(lease) = job.lease.as_ref() else { continue };
                if lease.fence != fence {
                    continue;
                }
                let real = lease.expires.min(lease.deadline);
                if real > now {
                    st.leases.push(Reverse((real, id, fence)));
                    continue;
                }
                let timed_out = lease.deadline <= now;
                ended.push((id, fence, timed_out));
            }
        }
        // a retry whose backoff ended (or a job whose run_at came) is ready: screens showing it as waiting update
        for id in readied {
            self.emit("flow.jobs", "ready", serde_json::json!({"id": id.to_string(), "state": "pending"}));
        }
        for (id, fence, timed_out) in ended {
            let end = if timed_out { crate::work::End::TimedOut } else { crate::work::End::Lost };
            if let Err(e) = self.end_attempt(id, Some(fence), end, None).await {
                tracing::warn!("lease end {id}: {e}");
            }
        }
        if woke {
            self.pump_wake.notify_one();
        }
        next = next.min(self.fire_schedules(now).await);
        self.housekeeping(now).await;
        next
    }

    /// Wakes the dispatcher (after a dispatch, a finished attempt or a freed runner slot).
    pub(crate) fn kick(&self) {
        self.pump_wake.notify_one();
    }
}
