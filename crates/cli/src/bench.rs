//! `radiance-flow bench`: 100k jobs through dispatch → lease → complete with stream runners, the time from a
//! dispatch to its runner holding the job, 5k live lines with 1k events/s, and durable events; RSS and CPU throughout.
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use radiance_flow_core::pb::{self, server_message::Msg};
use radiance_flow_core::{Config, Engine, NewJob};
use radiance_flow_events::{LiveConfig, LiveEvent, LiveHub, Resume, Subscribe};
use tokio::sync::mpsc;

#[derive(clap::Args)]
pub struct Args {
    /// Where the bench database goes (on ribs02: inside the build copy, never /tmp).
    #[arg(long)]
    dir: std::path::PathBuf,
    #[arg(long, default_value_t = 100_000)]
    jobs: usize,
    #[arg(long, default_value_t = 4)]
    runners: usize,
    #[arg(long, default_value_t = 200)]
    samples: usize,
    #[arg(long, default_value_t = 5_000)]
    lines: usize,
    #[arg(long, default_value_t = 50)]
    shops: usize,
    #[arg(long, default_value_t = 1_000)]
    events_per_s: usize,
    #[arg(long, default_value_t = 10)]
    seconds: u64,
}

fn rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1).and_then(|p| p.parse::<f64>().ok()))
        .map_or(0.0, |p| p * 4096.0 / 1_048_576.0)
}

fn cpu_s() -> f64 {
    std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            let rest = s.rsplit_once(')')?.1.to_string();
            let f: Vec<&str> = rest.split_whitespace().collect();
            Some((f.get(11)?.parse::<f64>().ok()? + f.get(12)?.parse::<f64>().ok()?) / 100.0)
        })
        .unwrap_or(0.0)
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    v[((v.len() as f64 * p).ceil() as usize).saturating_sub(1).min(v.len() - 1)]
}

pub async fn run(a: Args) -> Result<(), String> {
    std::fs::create_dir_all(&a.dir).map_err(|e| e.to_string())?;
    let db = a.dir.join("bench.sqlite");
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{ext}", db.display()));
    }
    let rss_start = rss_mb();
    let engine = Engine::open(Config { db, ..Config::default() }).map_err(|e| e.to_string())?;
    engine.start();
    let hub = LiveHub::new(LiveConfig { max_lines: a.lines + 100, max_per_ip: a.lines + 100, max_per_audience: 64, ..LiveConfig::default() });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rss_idle = rss_mb();

    // runners: complete every job at once; note when a job arrived
    let done = Arc::new(AtomicU64::new(0));
    let (arrive_tx, mut arrive_rx) = mpsc::unbounded_channel::<(String, Instant)>();
    for i in 0..a.runners {
        let id = engine.ensure_internal_runner(&format!("bench-{i}"), &["bench"], 64).await.map_err(|e| e.to_string())?;
        let (tx, mut rx) = mpsc::channel::<pb::ServerMessage>(8192);
        engine.connect_runner(id, &pb::Hello { capacity: 64, ..Default::default() }, tx, "bench").map_err(|e| e.to_string())?;
        let (e, d, at) = (Arc::clone(&engine), Arc::clone(&done), arrive_tx.clone());
        tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if let Some(Msg::Assign(asg)) = m.msg {
                    let jid = asg.job.as_ref().map(|j| j.id.clone()).unwrap_or_default();
                    let _ = at.send((jid.clone(), Instant::now()));
                    let (e, d) = (Arc::clone(&e), Arc::clone(&d));
                    tokio::spawn(async move {
                        let _ = e.complete(&pb::CompleteRequest { job_id: jid, lease: asg.lease, ok: true, ..Default::default() }).await;
                        d.fetch_add(1, Ordering::Relaxed);
                    });
                }
            }
        });
    }
    let spec = || pb::JobSpec { name: "bench.job".into(), queue: "bench".into(), payload: br#"{"n":1}"#.to_vec(), ..Default::default() };

    // 1. start latency, one job at a time with idle runners
    let mut lat = Vec::new();
    for _ in 0..a.samples {
        while arrive_rx.try_recv().is_ok() {}
        let t0 = Instant::now();
        let j = engine.dispatch("bench", pb::DispatchRequest { spec: Some(spec()), request_id: String::new() }).await.map_err(|e| e.to_string())?;
        let id = j.job.map(|j| j.id).unwrap_or_default();
        loop {
            let (got, at) = tokio::time::timeout(Duration::from_secs(5), arrive_rx.recv()).await.map_err(|_| "no assignment in 5 s")?.ok_or("closed")?;
            if got == id {
                lat.push(at.duration_since(t0).as_secs_f64() * 1000.0);
                break;
            }
        }
    }
    let (p50, p99) = (pct(&mut lat, 0.5), pct(&mut lat, 0.99));
    println!("start latency (dispatch → runner holds it), {} samples: p50 {p50:.2} ms, p99 {p99:.2} ms", a.samples);

    // 2. throughput
    let base = done.load(Ordering::Relaxed);
    let cpu0 = cpu_s();
    let t0 = Instant::now();
    let mut peak = rss_mb();
    let per_task = a.jobs / 4;
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let e = Arc::clone(&engine);
        tasks.push(tokio::spawn(async move {
            let mut left = per_task;
            while left > 0 {
                let n = left.min(500);
                let batch = (0..n).map(|_| NewJob { spec: spec(), app: "bench".into(), ..Default::default() }).collect();
                if let Err(err) = e.dispatch_many(batch).await {
                    return Err(err.to_string());
                }
                left -= n;
            }
            Ok(())
        }));
    }
    for t in tasks {
        t.await.map_err(|e| e.to_string())??;
    }
    let dispatched_s = t0.elapsed().as_secs_f64();
    let want = base + (per_task * 4) as u64;
    while done.load(Ordering::Relaxed) < want {
        tokio::time::sleep(Duration::from_millis(50)).await;
        peak = peak.max(rss_mb());
        if t0.elapsed() > Duration::from_secs(600) {
            return Err("throughput run did not finish in 10 minutes".into());
        }
    }
    let total_s = t0.elapsed().as_secs_f64();
    let n = (per_task * 4) as f64;
    println!(
        "jobs: {} dispatched in {dispatched_s:.1} s, all completed in {total_s:.1} s = {:.0} jobs/s; CPU {:.1} s; RSS peak {peak:.1} MB",
        per_task * 4,
        n / total_s,
        cpu_s() - cpu0
    );
    let w = engine.store.writer_stats();
    println!("store: {} commits, {} ops, largest group {}, last commit {} µs", w.groups, w.ops, w.max_group, w.last_commit_us);

    // 3. live lines
    let delivered = Arc::new(AtomicU64::new(0));
    let lats = Arc::new(parking_lot::Mutex::new(Vec::<f64>::with_capacity(100_000)));
    let people = 20usize;
    for i in 0..a.lines {
        let shop = format!("shop{}", i % a.shops);
        let person = ((i / a.shops) % people + 1).to_string();
        let mut line = hub
            .subscribe_from(Subscribe { topic: "pos.live".into(), key: shop, audience: Some(person), after: 0, ip: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST) }, Resume::New)
            .map_err(|_| "line refused")?;
        let (d, l) = (Arc::clone(&delivered), Arc::clone(&lats));
        tokio::spawn(async move {
            while let Some(ev) = line.recv().await {
                let now = radiance_flow_events::hub::now_ms();
                d.fetch_add(1, Ordering::Relaxed);
                let mut g = l.lock();
                if g.len() < 200_000 {
                    g.push((now - ev.at_ms) as f64);
                }
            }
        });
    }
    let rss_lines = rss_mb();
    let cpu0 = cpu_s();
    let mut offsets = vec![0u64; a.shops];
    let tick = Duration::from_millis(10);
    let per_tick = (a.events_per_s / 100).max(1);
    let start = Instant::now();
    let mut sent = 0usize;
    let mut k = 0usize;
    while start.elapsed() < Duration::from_secs(a.seconds) {
        for _ in 0..per_tick {
            let s = k % a.shops;
            k += 1;
            offsets[s] += 1;
            let ev = LiveEvent {
                offset: offsets[s],
                audience: ((k / a.shops) % people + 1).to_string(),
                kind: "notice".into(),
                payload: LiveHub::normalize_payload(br#"{"title":"Sale","total":125.5,"items":[1,2,3]}"#),
                at_ms: radiance_flow_events::hub::now_ms(),
            };
            hub.publish("pos.live", &format!("shop{s}"), vec![ev]);
            sent += 1;
        }
        tokio::time::sleep(tick).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut l = std::mem::take(&mut *lats.lock());
    let lines_per_event = a.lines as f64 / (a.shops * people) as f64;
    println!(
        "live: {} lines, {sent} events in {} s ({:.0}/s), {} deliveries (expected ~{:.0}), latency p50 {:.1} ms p99 {:.1} ms; CPU {:.1} s; RSS {rss_lines:.1} MB with the lines open",
        a.lines,
        a.seconds,
        sent as f64 / a.seconds as f64,
        delivered.load(Ordering::Relaxed),
        sent as f64 * lines_per_event,
        pct(&mut l, 0.5),
        pct(&mut l, 0.99),
        cpu_s() - cpu0
    );

    // 4. durable events
    let t0 = Instant::now();
    let mut published = 0;
    for b in 0..20 {
        let events = (0..100)
            .map(|i| pb::Event { topic: "bench.sale".into(), key: format!("shop{}", i % 10), r#type: "sale".into(), payload: format!(r#"{{"b":{b},"i":{i}}}"#).into_bytes(), ..Default::default() })
            .collect();
        published += engine.publish_batch("bench", events).await.map_err(|e| e.to_string())?.taken;
    }
    println!("durable events: {published} in {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0);
    println!(
        "RSS: start {rss_start:.1} MB, idle engine {rss_idle:.1} MB, peak under jobs {peak:.1} MB, now {:.1} MB",
        rss_mb()
    );
    let ok = p99 < 5.0;
    println!("start-latency target (< 5 ms): {}", if ok { "PASS" } else { "FAIL" });
    engine.shutdown().await;
    Ok(())
}
