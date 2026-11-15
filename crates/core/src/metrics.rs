//! The time series: 1-minute buckets per queue, job name, runner and event topic (throughput, runtime average and
//! p95, wait time, failures, bytes), kept 7 days. Each row has a ULID primary key whose time part is its minute
//! (owner: "ULIDs for both"), plus a unique (minute, kind, name) index for upserts.
use std::collections::HashMap;
use std::sync::Arc;

use radiance_flow_proto::v1 as pb;
use rusqlite::params;

use crate::engine::Engine;
use crate::error::Result;

const SAMPLES: usize = 1024;

#[derive(Default, Clone)]
pub(crate) struct Agg {
    pub count: i64,
    pub failed: i64,
    pub runtime_sum: i64,
    pub runtimes: Vec<u32>,
    pub wait_sum: i64,
    pub wait_n: i64,
    pub wait_max: i64,
    pub bytes: i64,
    pub lag: i64,
}

impl Agg {
    fn p95(&mut self) -> i64 {
        if self.runtimes.is_empty() {
            return 0;
        }
        self.runtimes.sort_unstable();
        let i = ((self.runtimes.len() as f64) * 0.95).ceil() as usize;
        i64::from(self.runtimes[i.saturating_sub(1).min(self.runtimes.len() - 1)])
    }
}

pub(crate) struct Metrics {
    minute: i64,
    cur: HashMap<(&'static str, String), Agg>,
    closed: Vec<(i64, &'static str, String, Agg)>,
    /// finished jobs per minute over the last hour (jobs per minute on the Overview)
    pub recent: std::collections::VecDeque<(i64, i64)>,
}

impl Metrics {
    pub fn new(now: i64) -> Self {
        Metrics { minute: now / 60_000, cur: HashMap::new(), closed: Vec::new(), recent: Default::default() }
    }

    fn roll(&mut self, now: i64) {
        let m = now / 60_000;
        if m != self.minute {
            let total: i64 = self.cur.iter().filter(|((k, _), _)| *k == "queue").map(|(_, a)| a.count).sum();
            self.recent.push_back((self.minute, total));
            while self.recent.len() > 60 {
                self.recent.pop_front();
            }
            for ((kind, name), agg) in self.cur.drain() {
                self.closed.push((self.minute, kind, name, agg));
            }
            self.minute = m;
        }
    }

    fn agg(&mut self, kind: &'static str, name: &str, now: i64) -> &mut Agg {
        self.roll(now);
        self.cur.entry((kind, name.to_string())).or_default()
    }

    pub fn wait(&mut self, queue: &str, job: &str, ms: i64, now: i64) {
        for (k, n) in [("queue", queue), ("job", job)] {
            let a = self.agg(k, n, now);
            a.wait_sum += ms;
            a.wait_n += 1;
            a.wait_max = a.wait_max.max(ms);
        }
    }

    pub fn finished(&mut self, queue: &str, job: &str, runner: &str, runtime: i64, failed: bool, now: i64) {
        for (k, n) in [("queue", queue), ("job", job), ("runner", runner)] {
            if n.is_empty() {
                continue;
            }
            let a = self.agg(k, n, now);
            a.count += 1;
            if failed {
                a.failed += 1;
            }
            a.runtime_sum += runtime;
            if a.runtimes.len() < SAMPLES {
                a.runtimes.push(runtime.clamp(0, i64::from(u32::MAX)) as u32);
            }
        }
    }

    pub fn event(&mut self, topic: &str, bytes: usize, now: i64) {
        let a = self.agg("topic", topic, now);
        a.count += 1;
        a.bytes += bytes as i64;
    }

    pub fn take(&mut self, now: i64, all: bool) -> Vec<(i64, &'static str, String, Agg)> {
        self.roll(now);
        if all {
            for ((kind, name), agg) in self.cur.drain() {
                self.closed.push((self.minute, kind, name, agg));
            }
        }
        std::mem::take(&mut self.closed)
    }

    pub fn jobs_per_minute(&self) -> f64 {
        if self.recent.is_empty() {
            return 0.0;
        }
        let n = self.recent.len().min(15);
        let sum: i64 = self.recent.iter().rev().take(n).map(|(_, c)| c).sum();
        sum as f64 / n as f64
    }
}

impl Engine {
    /// Writes the closed minutes (and, at shutdown, the open one).
    pub(crate) fn flush_metrics(&self, all: bool) {
        let now = self.now();
        let rows = self.metrics.lock().take(now, all);
        if rows.is_empty() {
            return;
        }
        let rows: Vec<_> = rows
            .into_iter()
            .map(|(minute, kind, name, mut a)| {
                let p95 = a.p95();
                (self.ids.at(minute * 60_000).to_bytes(), minute * 60_000, kind, name, a, p95)
            })
            .collect();
        self.store.write_nowait(move |c| {
            let mut s = c.prepare_cached(
                "INSERT INTO metrics(id, bucket, kind, name, count, failed, runtime_sum, runtime_p95, wait_sum, wait_n,
                   wait_max, bytes, lag)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(bucket, kind, name) DO UPDATE SET count = count + excluded.count,
                   failed = failed + excluded.failed, runtime_sum = runtime_sum + excluded.runtime_sum,
                   runtime_p95 = MAX(runtime_p95, excluded.runtime_p95), wait_sum = wait_sum + excluded.wait_sum,
                   wait_n = wait_n + excluded.wait_n, wait_max = MAX(wait_max, excluded.wait_max),
                   bytes = bytes + excluded.bytes, lag = MAX(lag, excluded.lag)",
            )?;
            for (id, bucket, kind, name, a, p95) in &rows {
                s.execute(params![
                    id,
                    bucket,
                    kind,
                    name,
                    a.count,
                    a.failed,
                    a.runtime_sum,
                    p95,
                    a.wait_sum,
                    a.wait_n,
                    a.wait_max,
                    a.bytes,
                    a.lag
                ])?;
            }
            Ok(())
        });
    }

    pub async fn metrics_points(self: &Arc<Self>, kind: &str, name: &str, from: i64, to: i64) -> Result<Vec<pb::MetricPoint>> {
        let (kind, name) = (kind.to_string(), name.to_string());
        self.store
            .read(move |c| {
                let sql = if name.is_empty() {
                    "SELECT bucket, kind, name, count, failed, runtime_sum, runtime_p95, wait_sum, wait_n, wait_max, bytes, lag
                     FROM metrics WHERE kind = ?1 AND bucket >= ?3 AND bucket <= ?4 AND ?2 = '' ORDER BY bucket LIMIT 20000"
                } else {
                    "SELECT bucket, kind, name, count, failed, runtime_sum, runtime_p95, wait_sum, wait_n, wait_max, bytes, lag
                     FROM metrics WHERE kind = ?1 AND name = ?2 AND bucket >= ?3 AND bucket <= ?4 ORDER BY bucket LIMIT 20000"
                };
                let mut s = c.prepare(sql)?;
                s.query_map(params![kind, name, from, to], |r| {
                    let count: i64 = r.get(3)?;
                    let rsum: i64 = r.get(5)?;
                    let wsum: i64 = r.get(7)?;
                    let wn: i64 = r.get(8)?;
                    Ok(pb::MetricPoint {
                        at: r.get(0)?,
                        kind: r.get(1)?,
                        name: r.get(2)?,
                        count,
                        failed: r.get(4)?,
                        runtime_avg_ms: if count > 0 { rsum as f64 / count as f64 } else { 0.0 },
                        runtime_p95_ms: r.get::<_, i64>(6)? as f64,
                        wait_avg_ms: if wn > 0 { wsum as f64 / wn as f64 } else { 0.0 },
                        wait_max_ms: r.get(9)?,
                        bytes: r.get(10)?,
                        lag: r.get(11)?,
                    })
                })?
                .collect()
            })
            .await
    }
}
