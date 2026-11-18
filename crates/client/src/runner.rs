//! The in-process runner: `Runner::new(client, opts).run(handler).await`.
//!
//! One `Work.Stream` at a time. The runner sends `Hello` (allow-list, capacity, the leases it still holds), then a
//! `WorkerHeartbeat` every `Welcome.heartbeat_ms`; Flow pushes `Assignment`s, `CancelJob`s and `RunnerControl`s.
//! Up to `capacity` handlers run at once. A finished job's result stays in a small "awaiting ack" table until Flow
//! acknowledges it, so a result survives a dropped connection (it is sent again after the next `Hello`). A
//! `CompleteResponse{accepted:false}` (a later attempt holds the fence) is logged and never retried.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use radiance_flow_proto::v1::{
    Assignment, CancelJob, CheckpointRequest, CompleteRequest, CompleteResponse, Hello, HostStats, Job, LeaseRef,
    LogRequest, OutputRequest, RunnerControl, ServerMessage, WorkerHeartbeat, WorkerMessage, server_message,
    worker_message,
};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::time::Instant;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Request;

use crate::{Client, Error, Result};

const CHECKPOINT_MAX: usize = 64 * 1024;
const LOG_CHUNK: usize = 32 * 1024;
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
const DEFAULT_HEARTBEAT_MS: u64 = 5_000;
const AWAITING_MAX_AGE: Duration = Duration::from_secs(15 * 60);

/// Host numbers for `Hello` and every heartbeat.
pub type StatsFn = Arc<dyn Fn() -> HostStats + Send + Sync>;

/// The job handler: gets the context, answers with a [`JobResult`].
pub type Handler = Arc<dyn Fn(JobCtx) -> BoxFuture<'static, JobResult> + Send + Sync>;

/// How a handler ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobResult {
    /// Done; the outputs feed the next pipeline steps (at most 64 KB in all).
    Ok(HashMap<String, String>),
    /// Failed, but trying again is fine.
    Retry(String),
    /// Failed; the flag skips the remaining tries (bad input).
    Fail(String, bool),
}

/// What the runner tells Flow about itself.
#[derive(Clone)]
pub struct RunnerOptions {
    /// The allow-list: Flow sends nothing else.
    pub job_names: Vec<String>,
    /// Jobs run at once (at least 1).
    pub capacity: usize,
    pub version: String,
    pub host: String,
    /// The host's OS for the job's "Set up job" step (e.g. `Ubuntu 24.04.1 LTS`); empty = not reported.
    pub os: String,
    /// Host stats for `Hello` and heartbeats; none when `None`.
    pub stats: Option<StatsFn>,
    /// After a shutdown's drain time ran out and the jobs were told to cancel: how long they get to report.
    pub cancel_grace: Duration,
}

impl Default for RunnerOptions {
    fn default() -> Self {
        Self {
            job_names: Vec::new(),
            capacity: 1,
            version: String::new(),
            host: String::new(),
            os: String::new(),
            stats: None,
            cancel_grace: Duration::from_secs(15),
        }
    }
}

struct Running {
    job_id: String,
    cancel: watch::Sender<bool>,
}

struct Awaiting {
    req: CompleteRequest,
    since: Instant,
}

struct Drain {
    deadline: Instant,
    cancelled_at: Option<Instant>,
}

struct Shared {
    opts: RunnerOptions,
    tx: Mutex<Option<mpsc::Sender<WorkerMessage>>>,
    /// lease → running job
    running: Mutex<HashMap<String, Running>>,
    /// lease → finished result Flow has not acknowledged yet
    awaiting: Mutex<HashMap<String, Awaiting>>,
    heartbeat_ms: AtomicU64,
    draining: AtomicBool,
    drain: Mutex<Option<Drain>>,
    slots: Arc<Semaphore>,
}

impl Shared {
    fn held(&self) -> Vec<LeaseRef> {
        let mut held: Vec<LeaseRef> = self
            .running
            .lock()
            .iter()
            .map(|(lease, r)| LeaseRef { job_id: r.job_id.clone(), lease: lease.clone() })
            .collect();
        held.extend(
            self.awaiting
                .lock()
                .iter()
                .map(|(lease, a)| LeaseRef { job_id: a.req.job_id.clone(), lease: lease.clone() }),
        );
        held
    }

    fn stats(&self) -> Option<HostStats> {
        self.opts.stats.as_ref().map(|f| f())
    }

    fn is_idle(&self) -> bool {
        self.running.lock().is_empty() && self.awaiting.lock().is_empty()
    }

    fn sender(&self) -> Option<mpsc::Sender<WorkerMessage>> {
        self.tx.lock().clone()
    }

    async fn send(&self, msg: worker_message::Msg) -> Result<()> {
        let tx = self.sender().ok_or(Error::Disconnected)?;
        tx.send(WorkerMessage { msg: Some(msg) }).await.map_err(|_| Error::Disconnected)
    }

    fn try_send(&self, msg: worker_message::Msg) -> bool {
        self.sender().is_some_and(|tx| tx.try_send(WorkerMessage { msg: Some(msg) }).is_ok())
    }

    fn cancel(&self, lease: &str) -> bool {
        self.running.lock().get(lease).is_some_and(|r| r.cancel.send(true).is_ok())
    }

    fn cancel_all(&self) {
        for r in self.running.lock().values() {
            let _ = r.cancel.send(true);
        }
    }

    /// True once a started drain is over: everything reported, or the time and the cancel grace ran out.
    fn poll_drain(&self) -> bool {
        let mut guard = self.drain.lock();
        let Some(d) = guard.as_mut() else { return false };
        if self.is_idle() {
            return true;
        }
        let now = Instant::now();
        if d.cancelled_at.is_none() && now >= d.deadline {
            tracing::warn!("drain time is over: cancelling the jobs that still run");
            self.cancel_all();
            d.cancelled_at = Some(now);
        }
        d.cancelled_at.is_some_and(|t| now >= t + self.opts.cancel_grace)
    }

    fn begin_drain(&self, drain: Duration) {
        self.draining.store(true, Ordering::SeqCst);
        let mut g = self.drain.lock();
        if g.is_none() {
            *g = Some(Drain { deadline: Instant::now() + drain, cancelled_at: None });
        }
    }

    fn accept(self: &Arc<Self>, handler: &Handler, a: Assignment) {
        let Some(job) = a.job else {
            tracing::warn!("assignment without a job ignored");
            return;
        };
        if self.draining.load(Ordering::SeqCst) {
            let shared = Arc::clone(self);
            tokio::spawn(async move {
                let req = CompleteRequest {
                    job_id: job.id,
                    lease: a.lease,
                    ok: false,
                    error: "runner is shutting down".into(),
                    ..Default::default()
                };
                let _ = shared.send(worker_message::Msg::Result(req)).await;
            });
            return;
        }
        let (cancel_tx, cancel_rx) = watch::channel(false);
        {
            let mut running = self.running.lock();
            if running.contains_key(&a.lease) {
                tracing::debug!(lease = %a.lease, "assignment already running (resent after a reconnect)");
                return;
            }
            running.insert(a.lease.clone(), Running { job_id: job.id.clone(), cancel: cancel_tx });
        }
        let ctx = JobCtx {
            inner: Arc::new(CtxInner {
                shared: Arc::clone(self),
                job,
                lease: a.lease,
                fence: a.fence,
                attempt: a.attempt,
                deadline: a.deadline,
                github_token: a.github_token,
                github_token_level: a.github_token_level,
                cancel: cancel_rx,
                outputs: Mutex::new(BTreeMap::new()),
                tail: Mutex::new(Vec::new()),
            }),
        };
        tokio::spawn(run_job(Arc::clone(self), Arc::clone(handler), ctx));
    }

    fn acked(&self, ack: &CompleteResponse) {
        self.awaiting.lock().retain(|_, a| a.req.job_id != ack.job_id);
        if ack.accepted {
            tracing::debug!(job = %ack.job_id, "result accepted");
        } else {
            tracing::warn!(job = %ack.job_id, reason = %ack.reason, "result not accepted (fenced by a later attempt); not retrying");
        }
    }
}

async fn run_job(shared: Arc<Shared>, handler: Handler, ctx: JobCtx) {
    let lease = ctx.inner.lease.clone();
    let job_id = ctx.inner.job.id.clone();
    // Waits for a free slot; the lease is already held (heartbeats cover queued jobs too).
    let permit = Arc::clone(&shared.slots).acquire_owned().await.ok();
    let fut = handler(ctx.clone());
    let result = match tokio::spawn(fut).await {
        Ok(r) => r,
        Err(e) => JobResult::Retry(format!("handler panicked: {e}")),
    };
    drop(permit);
    let mut req = CompleteRequest { job_id: job_id.clone(), lease: lease.clone(), ..Default::default() };
    req.output_tail = std::mem::take(&mut *ctx.inner.tail.lock());
    match result {
        JobResult::Ok(outputs) => {
            req.ok = true;
            let mut all: HashMap<String, String> = ctx.inner.outputs.lock().clone().into_iter().collect();
            all.extend(outputs);
            req.outputs = all;
        }
        JobResult::Retry(e) => req.error = e,
        JobResult::Fail(e, no_retry) => {
            req.error = e;
            req.no_retry = no_retry;
        }
    }
    shared.awaiting.lock().insert(lease.clone(), Awaiting { req: req.clone(), since: Instant::now() });
    shared.running.lock().remove(&lease);
    if shared.send(worker_message::Msg::Result(req)).await.is_err() {
        tracing::info!(job = %job_id, "no connection: the result is sent after the reconnect");
    }
}

struct CtxInner {
    shared: Arc<Shared>,
    job: Job,
    lease: String,
    fence: u64,
    attempt: i32,
    deadline: i64,
    /// The job's GitHub token and its level, when Flow sent one (a secret: never printed, see `github_token`).
    github_token: String,
    github_token_level: String,
    cancel: watch::Receiver<bool>,
    outputs: Mutex<BTreeMap<String, String>>,
    tail: Mutex<Vec<u8>>,
}

/// What a handler gets for one attempt. Cheap to clone.
#[derive(Clone)]
pub struct JobCtx {
    inner: Arc<CtxInner>,
}

impl JobCtx {
    pub fn job(&self) -> &Job {
        &self.inner.job
    }
    /// The job's typed parameters (`JobSpec.params`).
    pub fn params(&self) -> &HashMap<String, String> {
        match &self.inner.job.spec {
            Some(s) => &s.params,
            None => empty_params(),
        }
    }
    /// What the previous attempt saved with `set_checkpoint` (empty on the first).
    pub fn checkpoint(&self) -> &[u8] {
        &self.inner.job.checkpoint
    }
    pub fn lease(&self) -> &str {
        &self.inner.lease
    }
    pub fn fence(&self) -> u64 {
        self.inner.fence
    }
    pub fn attempt(&self) -> i32 {
        self.inner.attempt
    }
    /// The attempt's deadline, unix milliseconds (0 = none).
    pub fn deadline_ms(&self) -> i64 {
        self.inner.deadline
    }
    /// The GitHub token Flow made for this attempt (empty when the job has none). A secret: write it to a private file,
    /// never to argv, the environment or a log.
    pub fn github_token(&self) -> &str {
        &self.inner.github_token
    }
    /// The permission of that token: `read` or `write` (empty when there is no token).
    pub fn github_token_level(&self) -> &str {
        &self.inner.github_token_level
    }
    /// How often Flow wants a heartbeat: handlers that poll something can use the same beat.
    pub fn heartbeat_interval(&self) -> Duration {
        Duration::from_millis(self.inner.shared.heartbeat_ms.load(Ordering::Relaxed))
    }

    /// Adds a line to the job's log. Best effort: dropped while the stream is down or backed up.
    pub fn log(&self, line: &str) {
        let mut data = line.as_bytes().to_vec();
        if !data.ends_with(b"\n") {
            data.push(b'\n');
        }
        for chunk in data.chunks(LOG_CHUNK) {
            if !self.inner.shared.try_send(worker_message::Msg::Log(self.log_req(chunk))) {
                tracing::debug!("log line dropped (stream down or full)");
                return;
            }
        }
    }

    /// Sends raw log bytes, waiting when the stream is busy; fails when there is no stream.
    pub async fn write_log(&self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(LOG_CHUNK) {
            self.inner.shared.send(worker_message::Msg::Log(self.log_req(chunk))).await?;
        }
        Ok(())
    }

    fn log_req(&self, data: &[u8]) -> LogRequest {
        LogRequest { job_id: self.inner.job.id.clone(), lease: self.inner.lease.clone(), data: data.to_vec() }
    }

    /// Saves a checkpoint (at most 64 KB) that the next attempt gets back.
    pub async fn set_checkpoint(&self, data: impl Into<Vec<u8>>) -> Result<()> {
        let data = data.into();
        if data.len() > CHECKPOINT_MAX {
            return Err(Error::TooLarge(data.len()));
        }
        let req = CheckpointRequest { job_id: self.inner.job.id.clone(), lease: self.inner.lease.clone(), data };
        self.inner.shared.send(worker_message::Msg::Checkpoint(req)).await
    }

    /// Records an output now (Flow sees it at once) and again in the final result.
    pub fn output(&self, key: impl Into<String>, value: impl Into<String>) {
        let (k, v) = (key.into(), value.into());
        self.inner.outputs.lock().insert(k.clone(), v.clone());
        let req = OutputRequest {
            job_id: self.inner.job.id.clone(),
            lease: self.inner.lease.clone(),
            outputs: HashMap::from([(k, v)]),
        };
        if !self.inner.shared.try_send(worker_message::Msg::Output(req)) {
            tracing::debug!("output sent with the result only (stream down)");
        }
    }

    /// The log tail (the last 64 KB is plenty) that goes in the result's `output_tail`.
    pub fn set_output_tail(&self, tail: Vec<u8>) {
        *self.inner.tail.lock() = tail;
    }

    /// True once Flow sent `CancelJob` for this attempt (or the runner is stopping).
    pub fn is_cancelled(&self) -> bool {
        *self.inner.cancel.borrow()
    }

    /// Completes when the attempt is cancelled. Never completes otherwise.
    pub async fn cancelled(&self) {
        let mut rx = self.inner.cancel.clone();
        if rx.wait_for(|c| *c).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn empty_params() -> &'static HashMap<String, String> {
    static EMPTY: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(HashMap::new)
}

/// Holds the stream to Flow and runs the jobs it pushes.
pub struct Runner {
    client: Client,
    shared: Arc<Shared>,
}

enum SessionEnd {
    /// The stream ended or failed; `welcomed` = Flow answered with a Welcome (resets the backoff).
    Ended { welcomed: bool },
    /// Shutdown finished.
    Finished,
}

impl Runner {
    pub fn new(client: Client, mut opts: RunnerOptions) -> Self {
        opts.capacity = opts.capacity.max(1);
        let shared = Shared {
            slots: Arc::new(Semaphore::new(opts.capacity)),
            opts,
            tx: Mutex::new(None),
            running: Mutex::new(HashMap::new()),
            awaiting: Mutex::new(HashMap::new()),
            heartbeat_ms: AtomicU64::new(DEFAULT_HEARTBEAT_MS),
            draining: AtomicBool::new(false),
            drain: Mutex::new(None),
        };
        Self { client, shared: Arc::new(shared) }
    }

    /// Runs until the process ends: reconnects with backoff (1 s up to 30 s) and Hellos with the leases it holds.
    pub async fn run(self, handler: Handler) {
        self.run_until(handler, std::future::pending(), Duration::ZERO).await;
    }

    /// Like [`Runner::run`], but when `shutdown` completes it takes no new jobs, lets the running ones finish for up
    /// to `drain`, then cancels them (they get `cancel_grace` to report) and returns.
    pub async fn run_until<S>(self, handler: Handler, shutdown: S, drain: Duration)
    where
        S: Future<Output = ()> + Send + 'static,
    {
        let (sd_tx, mut sd_rx) = watch::channel(false);
        let watcher = tokio::spawn(async move {
            shutdown.await;
            let _ = sd_tx.send(true);
        });
        let mut backoff = BACKOFF_MIN;
        loop {
            if *sd_rx.borrow() {
                self.shared.begin_drain(drain);
                if self.shared.poll_drain() {
                    break;
                }
            }
            match self.session(&handler, &mut sd_rx, drain).await {
                SessionEnd::Finished => break,
                SessionEnd::Ended { welcomed } => {
                    if welcomed {
                        backoff = BACKOFF_MIN;
                    }
                }
            }
            *self.shared.tx.lock() = None;
            let wait = if self.shared.draining.load(Ordering::SeqCst) { BACKOFF_MIN.min(backoff) } else { backoff };
            tracing::info!(?wait, "stream to Flow ended; reconnecting");
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                _ = sd_rx.changed() => {}
            }
            backoff = (backoff * 2).min(BACKOFF_MAX);
        }
        watcher.abort();
    }

    fn hello(&self) -> WorkerMessage {
        let s = &self.shared;
        WorkerMessage {
            msg: Some(worker_message::Msg::Hello(Hello {
                version: s.opts.version.clone(),
                host: s.opts.host.clone(),
                job_names: s.opts.job_names.clone(),
                capacity: i32::try_from(s.opts.capacity).unwrap_or(i32::MAX),
                held: s.held(),
                stats: s.stats(),
                os: s.opts.os.clone(),
            })),
        }
    }

    async fn session(&self, handler: &Handler, sd_rx: &mut watch::Receiver<bool>, drain: Duration) -> SessionEnd {
        let shared = &self.shared;
        let (tx, rx) = mpsc::channel::<WorkerMessage>(1024);
        shared.awaiting.lock().retain(|_, a| a.since.elapsed() < AWAITING_MAX_AGE);
        if tx.send(self.hello()).await.is_err() {
            return SessionEnd::Ended { welcomed: false };
        }
        let mut inbound = match self.client.work().stream(Request::new(ReceiverStream::new(rx))).await {
            Ok(r) => r.into_inner(),
            Err(status) => {
                tracing::warn!(code = ?status.code(), msg = %status.message(), "cannot open the work stream");
                return SessionEnd::Ended { welcomed: false };
            }
        };
        // Open: results that were not acknowledged before the drop go out again, after the Hello.
        let pending: Vec<CompleteRequest> = shared.awaiting.lock().values().map(|a| a.req.clone()).collect();
        for req in pending {
            if tx.send(WorkerMessage { msg: Some(worker_message::Msg::Result(req)) }).await.is_err() {
                return SessionEnd::Ended { welcomed: false };
            }
        }
        *shared.tx.lock() = Some(tx);

        let mut welcomed = false;
        let mut hb = heartbeat_timer(shared.heartbeat_ms.load(Ordering::Relaxed));
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        let mut sd_seen = *sd_rx.borrow();
        loop {
            let mut new_period: Option<u64> = None;
            tokio::select! {
                msg = inbound.next() => match msg {
                    Some(Ok(m)) => {
                        if let Some(ms) = Self::on_server_message(shared, handler, m) {
                            welcomed = true;
                            new_period = Some(ms);
                        }
                    }
                    Some(Err(status)) => {
                        tracing::warn!(code = ?status.code(), msg = %status.message(), "work stream failed");
                        return SessionEnd::Ended { welcomed };
                    }
                    None => return SessionEnd::Ended { welcomed },
                },
                _ = hb.tick() => {
                    let msg = worker_message::Msg::Heartbeat(WorkerHeartbeat { held: shared.held(), stats: shared.stats() });
                    if shared.send(msg).await.is_err() {
                        return SessionEnd::Ended { welcomed };
                    }
                }
                _ = tick.tick() => {
                    if sd_seen && shared.poll_drain() {
                        return SessionEnd::Finished;
                    }
                }
                changed = sd_rx.changed(), if !sd_seen => {
                    sd_seen = changed.is_ok() && *sd_rx.borrow();
                    if sd_seen {
                        tracing::info!(?drain, "stopping: no new jobs, waiting for the running ones");
                        shared.begin_drain(drain);
                    }
                }
            }
            if let Some(ms) = new_period {
                hb = heartbeat_timer(ms);
            }
        }
    }

    /// Returns the heartbeat period (ms) when the message was a Welcome.
    fn on_server_message(shared: &Arc<Shared>, handler: &Handler, m: ServerMessage) -> Option<u64> {
        match m.msg? {
            server_message::Msg::Welcome(w) => {
                let ms = u64::try_from(w.heartbeat_ms).ok().filter(|ms| *ms > 0).unwrap_or(DEFAULT_HEARTBEAT_MS);
                shared.heartbeat_ms.store(ms, Ordering::Relaxed);
                tracing::info!(runner = %w.runner_id, name = %w.name, state = w.state, heartbeat_ms = ms, "welcome");
                return Some(ms);
            }
            server_message::Msg::Assign(a) => shared.accept(handler, a),
            server_message::Msg::Cancel(CancelJob { job_id, lease, reason }) => {
                if shared.cancel(&lease) {
                    tracing::info!(job = %job_id, %reason, "cancel requested");
                } else {
                    tracing::debug!(job = %job_id, "cancel for a job that is not running here");
                }
            }
            server_message::Msg::Ack(ack) => shared.acked(&ack),
            server_message::Msg::Control(RunnerControl { state }) => {
                tracing::info!(state, "runner control from Flow");
            }
        }
        None
    }
}

fn heartbeat_timer(ms: u64) -> tokio::time::Interval {
    let period = Duration::from_millis(ms.max(50));
    let mut t = tokio::time::interval_at(Instant::now() + period, period);
    t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    t
}
