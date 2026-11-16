//! The process's own RSS and CPU (Overview).
use std::sync::Mutex;
use std::time::Instant;

static LAST: Mutex<Option<(Instant, u64)>> = Mutex::new(None);

fn ticks() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/stat").ok()?;
    let rest = s.rsplit_once(')')?.1;
    let f: Vec<&str> = rest.split_whitespace().collect();
    Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
}

/// (RSS bytes, CPU % of one core since the last call).
pub fn self_usage() -> (i64, f64) {
    let rss = std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1).and_then(|p| p.parse::<i64>().ok()))
        .map_or(0, |p| p * 4096);
    let now = Instant::now();
    let cpu = match (ticks(), LAST.lock()) {
        (Some(t), Ok(mut last)) => {
            let pct = last.map_or(0.0, |(at, prev)| {
                let secs = now.duration_since(at).as_secs_f64();
                if secs > 0.0 { (t.saturating_sub(prev) as f64 / 100.0) / secs * 100.0 } else { 0.0 }
            });
            *last = Some((now, t));
            pct
        }
        _ => 0.0,
    };
    (rss, (cpu * 10.0).round() / 10.0)
}
