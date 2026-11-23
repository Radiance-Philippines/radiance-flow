//! Flow's durable log: one `SQLite` database in WAL mode with `synchronous=FULL`, written by ONE writer thread that
//! commits groups of operations (as many as are waiting, at most 512) in one transaction. Callers that must not
//! answer before their data is on disk (`Dispatch`, `Lease`, `Complete`, `Publish`) await the group's commit; each
//! operation runs in its own savepoint, so one failing operation never undoes the others in its group. Reads use
//! separate read-only connections on the blocking pool (WAL lets them run beside the writer).
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags};
use tokio::sync::oneshot;

use crate::error::{Error, Result};

const GROUP_MAX: usize = 512;
const SCHEMA_VERSION: i64 = 7;

type Value = Box<dyn Any + Send>;
type Op = Box<dyn FnOnce(&Connection) -> rusqlite::Result<Value> + Send>;

enum Msg {
    Write { op: Op, done: Option<oneshot::Sender<Result<Value>>> },
    Stop(oneshot::Sender<()>),
}

/// Counters for `doctor` and the bench.
#[derive(Default, Debug, Clone, Copy)]
pub struct WriterStats {
    pub groups: u64,
    pub ops: u64,
    pub failed_ops: u64,
    pub max_group: u64,
    pub last_commit_us: u64,
}

pub struct Store {
    path: PathBuf,
    tx: Mutex<Option<mpsc::Sender<Msg>>>,
    readers: Mutex<Vec<Connection>>,
    stats: Arc<Mutex<WriterStats>>,
}

impl Store {
    /// Opens (or creates) the database, migrates it, and starts the writer thread. `":memory:"` is not supported
    /// (readers need the file); tests use a temp dir.
    pub fn open(path: &Path) -> Result<Arc<Self>> {
        let mut conn = Connection::open(path)?;
        pragmas(&conn, true)?;
        migrate(&mut conn)?;
        let (tx, rx) = mpsc::channel::<Msg>();
        let stats = Arc::new(Mutex::new(WriterStats::default()));
        let st = Arc::clone(&stats);
        std::thread::Builder::new()
            .name("flow-writer".into())
            .spawn(move || writer(conn, &rx, &st))
            .map_err(|e| Error::Internal(format!("writer thread: {e}")))?;
        Ok(Arc::new(Store { path: path.to_path_buf(), tx: Mutex::new(Some(tx)), readers: Mutex::new(Vec::new()), stats }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn writer_stats(&self) -> WriterStats {
        *self.stats.lock()
    }

    fn send(&self, msg: Msg) -> Result<()> {
        let guard = self.tx.lock();
        let tx = guard.as_ref().ok_or_else(|| Error::Unavailable("store closed".into()))?;
        tx.send(msg).map_err(|_| Error::Unavailable("store writer stopped".into()))
    }

    /// Runs `f` in the next group and answers after the group's COMMIT is on disk.
    pub async fn write<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let (done, wait) = oneshot::channel();
        let op: Op = Box::new(move |c| f(c).map(|v| Box::new(v) as Value));
        self.send(Msg::Write { op, done: Some(done) })?;
        let v = wait.await.map_err(|_| Error::Unavailable("store writer stopped".into()))??;
        v.downcast::<T>().map(|b| *b).map_err(|_| Error::Internal("store: wrong result type".into()))
    }

    /// Queues `f` without waiting (log tails, last-seen times): lost only if the process dies in the next few ms.
    pub fn write_nowait<F>(&self, f: F)
    where
        F: FnOnce(&Connection) -> rusqlite::Result<()> + Send + 'static,
    {
        let op: Op = Box::new(move |c| f(c).map(|()| Box::new(()) as Value));
        if let Err(e) = self.send(Msg::Write { op, done: None }) {
            tracing::warn!("store: {e}");
        }
    }

    /// Runs a read on the blocking pool with a read-only connection.
    pub async fn read<T, F>(self: &Arc<Self>, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let me = Arc::clone(self);
        tokio::task::spawn_blocking(move || me.read_now(f))
            .await
            .map_err(|e| Error::Internal(format!("read task: {e}")))?
    }

    /// A read on the current thread (startup, tests, the CLI).
    pub fn read_now<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<T>,
    {
        let conn = if let Some(c) = self.readers.lock().pop() { c } else {
            let c = Connection::open_with_flags(
                &self.path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
            )?;
            pragmas(&c, false)?;
            c
        };
        let out = f(&conn).map_err(Error::from);
        let mut pool = self.readers.lock();
        if pool.len() < 4 {
            pool.push(conn);
        }
        out
    }

    /// `VACUUM INTO` a consistent copy (the backup timer; ribs-backup pulls the file).
    pub async fn backup(&self, to: PathBuf) -> Result<()> {
        let target = to.to_string_lossy().into_owned();
        self.write(move |c| c.execute("VACUUM INTO ?1", [target]).map(|_| ())).await
    }

    /// Stops the writer after the queued operations are committed.
    pub async fn close(&self) {
        let (done, wait) = oneshot::channel();
        if self.send(Msg::Stop(done)).is_ok() {
            let _ = wait.await;
        }
        self.tx.lock().take();
        self.readers.lock().clear();
    }
}

fn pragmas(c: &Connection, writer: bool) -> rusqlite::Result<()> {
    c.busy_timeout(Duration::from_secs(5))?;
    if writer {
        c.pragma_update(None, "journal_mode", "WAL")?;
        c.pragma_update(None, "synchronous", "FULL")?;
        c.pragma_update(None, "cache_size", -4000)?;
        c.pragma_update(None, "wal_autocheckpoint", 1000)?;
        c.pragma_update(None, "journal_size_limit", 64 * 1024 * 1024)?;
    } else {
        c.pragma_update(None, "cache_size", -1000)?;
    }
    c.pragma_update(None, "temp_store", "MEMORY")?;
    c.pragma_update(None, "foreign_keys", "OFF")?;
    Ok(())
}

fn writer(mut conn: Connection, rx: &mpsc::Receiver<Msg>, stats: &Mutex<WriterStats>) {
    let mut group: Vec<(Op, Option<oneshot::Sender<Result<Value>>>)> = Vec::with_capacity(GROUP_MAX);
    loop {
        let mut stop: Option<oneshot::Sender<()>> = None;
        match rx.recv() {
            Ok(Msg::Write { op, done }) => group.push((op, done)),
            Ok(Msg::Stop(s)) => stop = Some(s),
            Err(_) => return,
        }
        // everything already waiting joins this group (natural group commit: while one fsync runs, the next group fills)
        while stop.is_none() && group.len() < GROUP_MAX {
            match rx.try_recv() {
                Ok(Msg::Write { op, done }) => group.push((op, done)),
                Ok(Msg::Stop(s)) => stop = Some(s),
                Err(_) => break,
            }
        }
        if !group.is_empty() {
            commit_group(&mut conn, &mut group, stats);
        }
        if let Some(s) = stop {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
            let _ = s.send(());
            return;
        }
    }
}

fn commit_group(
    conn: &mut Connection,
    group: &mut Vec<(Op, Option<oneshot::Sender<Result<Value>>>)>,
    stats: &Mutex<WriterStats>,
) {
    let started = Instant::now();
    let n = group.len() as u64;
    let mut results: Vec<(Option<oneshot::Sender<Result<Value>>>, Result<Value>)> = Vec::with_capacity(group.len());
    if let Err(e) = conn.execute_batch("BEGIN IMMEDIATE") {
        let msg = e.to_string();
        for (_, done) in group.drain(..) {
            if let Some(d) = done {
                let _ = d.send(Err(Error::Store(msg.clone())));
            }
        }
        return;
    }
    let mut failed = 0u64;
    for (op, done) in group.drain(..) {
        let r = (|| {
            conn.execute_batch("SAVEPOINT op")?;
            match op(conn) {
                Ok(v) => {
                    conn.execute_batch("RELEASE op")?;
                    Ok(v)
                }
                Err(e) => {
                    conn.execute_batch("ROLLBACK TO op; RELEASE op")?;
                    Err(e)
                }
            }
        })();
        if r.is_err() {
            failed += 1;
        }
        results.push((done, r.map_err(Error::from)));
    }
    match conn.execute_batch("COMMIT") {
        Ok(()) => {
            for (done, r) in results {
                match (done, r) {
                    (Some(d), r) => {
                        let _ = d.send(r);
                    }
                    (None, Err(e)) => tracing::warn!("store (no wait): {e}"),
                    (None, Ok(_)) => {}
                }
            }
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            let msg = e.to_string();
            tracing::error!("store: commit failed: {msg}");
            for (done, _) in results {
                if let Some(d) = done {
                    let _ = d.send(Err(Error::Store(msg.clone())));
                }
            }
        }
    }
    let mut s = stats.lock();
    s.groups += 1;
    s.ops += n;
    s.failed_ops += failed;
    s.max_group = s.max_group.max(n);
    s.last_commit_us = started.elapsed().as_micros() as u64;
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    // the GitHub App's tables are not numbered (IF NOT EXISTS), see github.rs
    conn.execute_batch(crate::github::TABLES)?;
    conn.execute_batch(crate::quality::TABLES)?;
    conn.execute_batch(crate::artifacts::TABLES)?;
    let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v >= SCHEMA_VERSION {
        return Ok(());
    }
    let tx = conn.transaction()?;
    if v < 1 {
        tx.execute_batch(SCHEMA_V1)?;
    }
    if v < 2 {
        tx.execute_batch(SCHEMA_V2)?;
    }
    if v < 3 {
        tx.execute_batch(SCHEMA_V3)?;
    }
    if v < 4 {
        tx.execute_batch(SCHEMA_V4)?;
    }
    if v < 6 {
        // v5 (alerts.closed_by) is re-checked for every database below v6, then v6 (secrets, variables)
        ensure_alerts_closed_by(&tx)?;
        tx.execute_batch(SCHEMA_V6)?;
    }
    if v < 7 {
        tx.execute_batch(SCHEMA_V7)?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()
}

/// v7: variable groups (issue #29). A group is a name and a description; its secrets and variables are the rows of
/// `secrets` / `variables` with scope `group:<name>` (a secret's AAD is then `group:<name>|NAME`).
pub(crate) const SCHEMA_V7: &str = r"
CREATE TABLE IF NOT EXISTS variable_groups (
  name TEXT PRIMARY KEY,
  description TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  created_by TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  updated_by TEXT NOT NULL
) WITHOUT ROWID;
";

/// v6: secrets (encrypted, AES-256-GCM, AAD = scope|name) and variables for `${{ secrets.X }}` / `${{ vars.X }}`.
/// `scope` is `org`, `repo:<owner/name>` (lower case) or `pipeline:<name>`; `name` is upper case.
const SCHEMA_V6: &str = r"
CREATE TABLE IF NOT EXISTS secrets (
  scope TEXT NOT NULL,
  name TEXT NOT NULL,
  ciphertext BLOB NOT NULL,
  nonce BLOB NOT NULL,
  updated_at INTEGER NOT NULL,
  updated_by TEXT NOT NULL,
  PRIMARY KEY (scope, name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS variables (
  scope TEXT NOT NULL,
  name TEXT NOT NULL,
  value TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  updated_by TEXT NOT NULL,
  PRIMARY KEY (scope, name)
) WITHOUT ROWID;
";

/// v5: who closed an alert ('' = still open; a name; or `flow` when its cause went away by itself).
/// Applied by `ensure_alerts_closed_by` (an `ALTER TABLE ADD COLUMN` has no `IF NOT EXISTS`).
const SCHEMA_V5_COLUMN: &str = "ALTER TABLE alerts ADD COLUMN closed_by TEXT NOT NULL DEFAULT ''";

/// Adds `alerts.closed_by` unless it is already there, so v5 can be re-run safely (a database that an earlier
/// build numbered v5 for the secrets tables only gets the column on its way to v6).
fn ensure_alerts_closed_by(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    let has: i64 = tx.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('alerts') WHERE name = 'closed_by'",
        [],
        |r| r.get(0),
    )?;
    if has == 0 {
        tx.execute_batch(SCHEMA_V5_COLUMN)?;
    }
    Ok(())
}

/// v4: pre-merge CI. `status_posted` is how far a pull request run's commit status got on GitHub: 0 nothing, 1 the
/// `pending` one, 2 the final one. (A run's own YAML snapshot is `pipeline_runs.yaml`, there since v1.)
const SCHEMA_V4: &str = r"
ALTER TABLE pipeline_runs ADD COLUMN status_posted INTEGER NOT NULL DEFAULT 0;
";

/// v3: a run keeps the repo and ref its pipeline definition was loaded from (with `sha`, they are `source.*`).
const SCHEMA_V3: &str = r"
ALTER TABLE pipeline_runs ADD COLUMN src_repo TEXT NOT NULL DEFAULT '';
ALTER TABLE pipeline_runs ADD COLUMN src_ref TEXT NOT NULL DEFAULT '';
";

/// v2: sign-ins to Flow's own web app (flow.radianceph.com): sessions (kept as the SHA-256 of their cookie) and the
/// one-time nonces of the admin's sign-in links. ULID primary keys, as every record.
const SCHEMA_V2: &str = r"
CREATE TABLE web_sessions (
  id BLOB PRIMARY KEY,
  token_hash TEXT NOT NULL UNIQUE,
  user TEXT NOT NULL,
  name TEXT NOT NULL,
  role TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  last_seen INTEGER NOT NULL,
  ip TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;
CREATE INDEX web_sessions_expires ON web_sessions(expires_at);

CREATE TABLE web_nonces (
  id BLOB PRIMARY KEY,
  nonce TEXT NOT NULL UNIQUE,
  expires_at INTEGER NOT NULL
) WITHOUT ROWID;
";

/// Every record's primary key is a ULID BLOB(16) (owner: "ULIDs for both"), metrics rows included.
const SCHEMA_V1: &str = r"
CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT NOT NULL) WITHOUT ROWID;

CREATE TABLE jobs (
  id BLOB PRIMARY KEY,
  name TEXT NOT NULL,
  queue TEXT NOT NULL,
  state INTEGER NOT NULL,
  priority INTEGER NOT NULL DEFAULT 0,
  run_at INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  finished_at INTEGER NOT NULL DEFAULT 0,
  attempts INTEGER NOT NULL DEFAULT 0,
  app TEXT NOT NULL DEFAULT '',
  request_id TEXT,
  unique_key TEXT,
  batch_id BLOB,
  pipeline_run BLOB,
  pipeline_step TEXT,
  tags TEXT NOT NULL DEFAULT '',
  runner TEXT NOT NULL DEFAULT '',
  last_error TEXT NOT NULL DEFAULT '',
  next_try_at INTEGER NOT NULL DEFAULT 0,
  wait_ms INTEGER NOT NULL DEFAULT -1,
  monitored INTEGER NOT NULL DEFAULT 0,
  spec BLOB NOT NULL,
  outputs BLOB,
  checkpoint BLOB
) WITHOUT ROWID;
CREATE INDEX jobs_state ON jobs(state, id);
CREATE INDEX jobs_finished ON jobs(state, finished_at);
CREATE INDEX jobs_queue ON jobs(queue, id);
CREATE INDEX jobs_name ON jobs(name, id);
CREATE INDEX jobs_batch ON jobs(batch_id) WHERE batch_id IS NOT NULL;
CREATE INDEX jobs_run ON jobs(pipeline_run) WHERE pipeline_run IS NOT NULL;
CREATE UNIQUE INDEX jobs_request ON jobs(app, request_id) WHERE request_id IS NOT NULL;

CREATE TABLE attempts (
  id BLOB PRIMARY KEY,
  job_id BLOB NOT NULL,
  fence INTEGER NOT NULL,
  number INTEGER NOT NULL,
  runner TEXT NOT NULL,
  runner_kind INTEGER NOT NULL DEFAULT 0,
  lease TEXT NOT NULL,
  started_at INTEGER NOT NULL,
  deadline INTEGER NOT NULL,
  ended_at INTEGER NOT NULL DEFAULT 0,
  state INTEGER NOT NULL,
  error TEXT NOT NULL DEFAULT '',
  output_tail BLOB
) WITHOUT ROWID;
CREATE INDEX attempts_job ON attempts(job_id, number);
CREATE INDEX attempts_running ON attempts(state) WHERE state = 1;
CREATE INDEX attempts_runner ON attempts(runner, id);

CREATE TABLE batches (
  id BLOB PRIMARY KEY,
  name TEXT NOT NULL DEFAULT '',
  total INTEGER NOT NULL,
  completed INTEGER NOT NULL DEFAULT 0,
  failed INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  finished_at INTEGER NOT NULL DEFAULT 0,
  cancelled INTEGER NOT NULL DEFAULT 0,
  catch_at INTEGER NOT NULL DEFAULT 0,
  spec BLOB NOT NULL
) WITHOUT ROWID;

CREATE TABLE queues (
  name TEXT PRIMARY KEY,
  paused INTEGER NOT NULL DEFAULT 0,
  concurrency INTEGER NOT NULL DEFAULT 0,
  rate_per_min INTEGER NOT NULL DEFAULT 0,
  wait_alert_s INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

CREATE TABLE runners (
  id BLOB PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  kind INTEGER NOT NULL,
  labels TEXT NOT NULL DEFAULT '',
  queues TEXT NOT NULL DEFAULT '',
  job_names TEXT NOT NULL DEFAULT '',
  capacity INTEGER NOT NULL DEFAULT 1,
  token_hash TEXT,
  state INTEGER NOT NULL,
  url TEXT NOT NULL DEFAULT '',
  secret TEXT NOT NULL DEFAULT '',
  version TEXT NOT NULL DEFAULT '',
  host TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  last_seen INTEGER NOT NULL DEFAULT 0,
  token_last_ip TEXT NOT NULL DEFAULT '',
  offline_alert_s INTEGER NOT NULL DEFAULT 600
) WITHOUT ROWID;
CREATE UNIQUE INDEX runners_token ON runners(token_hash) WHERE token_hash IS NOT NULL;

CREATE TABLE registrations (
  id BLOB PRIMARY KEY,
  code_hash TEXT NOT NULL UNIQUE,
  expires_at INTEGER NOT NULL,
  used_at INTEGER NOT NULL DEFAULT 0,
  spec BLOB NOT NULL
) WITHOUT ROWID;

CREATE TABLE schedules (
  name TEXT PRIMARY KEY,
  spec BLOB NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  next_at INTEGER NOT NULL DEFAULT 0,
  last_due INTEGER NOT NULL DEFAULT 0,
  last_at INTEGER NOT NULL DEFAULT 0,
  last_status TEXT NOT NULL DEFAULT '',
  last_ref TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;

CREATE TABLE schedule_fires (
  id BLOB PRIMARY KEY,
  schedule TEXT NOT NULL,
  due_at INTEGER NOT NULL,
  fired_at INTEGER NOT NULL,
  outcome TEXT NOT NULL,
  ref TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;
CREATE INDEX schedule_fires_name ON schedule_fires(schedule, id);

CREATE TABLE pipelines (
  name TEXT PRIMARY KEY,
  source INTEGER NOT NULL,
  repo TEXT NOT NULL DEFAULT '',
  path TEXT NOT NULL DEFAULT '',
  sha TEXT NOT NULL DEFAULT '',
  ref TEXT NOT NULL DEFAULT '',
  yaml TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  updated_by TEXT NOT NULL DEFAULT '',
  next_number INTEGER NOT NULL DEFAULT 1
) WITHOUT ROWID;

CREATE TABLE pipeline_runs (
  id BLOB PRIMARY KEY,
  pipeline TEXT NOT NULL,
  number INTEGER NOT NULL,
  state INTEGER NOT NULL,
  params TEXT NOT NULL,
  params_hash TEXT NOT NULL,
  trigger TEXT NOT NULL,
  trigger_body TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  finished_at INTEGER NOT NULL DEFAULT 0,
  started_by TEXT NOT NULL DEFAULT '',
  sha TEXT NOT NULL DEFAULT '',
  yaml TEXT NOT NULL,
  outputs TEXT NOT NULL DEFAULT '{}',
  cancelled INTEGER NOT NULL DEFAULT 0,
  request_id TEXT
) WITHOUT ROWID;
CREATE INDEX pipeline_runs_pipeline ON pipeline_runs(pipeline, id);
CREATE INDEX pipeline_runs_state ON pipeline_runs(state, id);
CREATE UNIQUE INDEX pipeline_runs_request ON pipeline_runs(pipeline, request_id) WHERE request_id IS NOT NULL;

CREATE TABLE pipeline_steps (
  run_id BLOB NOT NULL,
  key TEXT NOT NULL,
  step TEXT NOT NULL,
  ord INTEGER NOT NULL,
  matrix TEXT NOT NULL DEFAULT '{}',
  state INTEGER NOT NULL,
  job_id BLOB,
  outputs TEXT NOT NULL DEFAULT '{}',
  untrusted INTEGER NOT NULL DEFAULT 0,
  approved INTEGER NOT NULL DEFAULT 0,
  approved_by TEXT NOT NULL DEFAULT '',
  error TEXT NOT NULL DEFAULT '',
  skipped_upstream_failed INTEGER NOT NULL DEFAULT 0,
  started_at INTEGER NOT NULL DEFAULT 0,
  finished_at INTEGER NOT NULL DEFAULT 0,
  gen INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (run_id, key)
) WITHOUT ROWID;

CREATE TABLE topics (
  name TEXT PRIMARY KEY,
  kind INTEGER NOT NULL DEFAULT 1,
  retention_s INTEGER NOT NULL DEFAULT 604800,
  keep_events INTEGER NOT NULL DEFAULT 2000,
  last_offset INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

CREATE TABLE events (
  id BLOB PRIMARY KEY,
  topic TEXT NOT NULL,
  offset INTEGER NOT NULL,
  key TEXT NOT NULL DEFAULT '',
  type TEXT NOT NULL DEFAULT '',
  payload BLOB,
  content_type TEXT NOT NULL DEFAULT '',
  at INTEGER NOT NULL,
  dedupe TEXT,
  app TEXT NOT NULL DEFAULT '',
  audience TEXT NOT NULL DEFAULT '',
  fanned INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX events_unfanned ON events(fanned) WHERE fanned = 0;
CREATE UNIQUE INDEX events_offset ON events(topic, offset);
CREATE UNIQUE INDEX events_dedupe ON events(topic, dedupe) WHERE dedupe IS NOT NULL;

CREATE TABLE subscriptions (
  id BLOB PRIMARY KEY,
  topic TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  spec BLOB NOT NULL
) WITHOUT ROWID;
CREATE INDEX subscriptions_topic ON subscriptions(topic);

CREATE TABLE hooks (
  id BLOB PRIMARY KEY,
  spec BLOB NOT NULL,
  secret TEXT NOT NULL,
  created_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE outbound (
  id BLOB PRIMARY KEY,
  spec BLOB NOT NULL,
  secret TEXT NOT NULL,
  created_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE deliveries (
  id BLOB PRIMARY KEY,
  hook_id BLOB NOT NULL,
  outbound INTEGER NOT NULL DEFAULT 0,
  at INTEGER NOT NULL,
  status INTEGER NOT NULL,
  outcome TEXT NOT NULL,
  ref TEXT NOT NULL DEFAULT '',
  delivery TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;
CREATE INDEX deliveries_hook ON deliveries(hook_id, id);
CREATE UNIQUE INDEX deliveries_once ON deliveries(hook_id, delivery) WHERE delivery <> '' AND outbound = 0;

CREATE TABLE metrics (
  id BLOB PRIMARY KEY,
  bucket INTEGER NOT NULL,
  kind TEXT NOT NULL,
  name TEXT NOT NULL,
  count INTEGER NOT NULL DEFAULT 0,
  failed INTEGER NOT NULL DEFAULT 0,
  runtime_sum INTEGER NOT NULL DEFAULT 0,
  runtime_p95 INTEGER NOT NULL DEFAULT 0,
  wait_sum INTEGER NOT NULL DEFAULT 0,
  wait_n INTEGER NOT NULL DEFAULT 0,
  wait_max INTEGER NOT NULL DEFAULT 0,
  bytes INTEGER NOT NULL DEFAULT 0,
  lag INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE UNIQUE INDEX metrics_point ON metrics(bucket, kind, name);
CREATE INDEX metrics_name ON metrics(kind, name, bucket);

CREATE TABLE alerts (
  id BLOB PRIMARY KEY,
  kind TEXT NOT NULL,
  subject TEXT NOT NULL,
  message TEXT NOT NULL,
  at INTEGER NOT NULL,
  open INTEGER NOT NULL DEFAULT 1,
  closed_at INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE UNIQUE INDEX alerts_open ON alerts(kind, subject) WHERE open = 1;

CREATE TABLE audit (
  id BLOB PRIMARY KEY,
  at INTEGER NOT NULL,
  actor TEXT NOT NULL,
  app TEXT NOT NULL,
  action TEXT NOT NULL,
  target TEXT NOT NULL,
  detail TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;
";
