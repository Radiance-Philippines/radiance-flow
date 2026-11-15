//! Host stats from /proc: load average, memory, CPU % from /proc/stat deltas.

use radiance_flow_proto::v1::HostStats;

/// Samples /proc; the CPU % is the busy share since the previous sample (since boot for the first).
#[derive(Debug, Default)]
pub struct HostSampler {
    prev: Option<(u64, u64)>,
}

impl HostSampler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample(&mut self) -> HostStats {
        let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
        let stat = read("/proc/stat");
        let cpu_now = parse_cpu_stat(&stat);
        let cpu_pct = match (cpu_now, self.prev) {
            (Some(now), Some(prev)) => cpu_percent(prev, now),
            (Some(now), None) => cpu_percent((0, 0), now),
            _ => 0.0,
        };
        if cpu_now.is_some() {
            self.prev = cpu_now;
        }
        let (mem_used, mem_total) = parse_meminfo(&read("/proc/meminfo"));
        HostStats {
            cpu_pct,
            mem_used,
            mem_total,
            load: parse_loadavg(&read("/proc/loadavg")),
            cpus: i32::try_from(count_cpus(&stat)).unwrap_or(0),
        }
    }
}

/// `(idle, total)` jiffies from the aggregate `cpu ` line.
pub fn parse_cpu_stat(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    if v.len() < 4 {
        return None;
    }
    // user nice system idle iowait irq softirq steal (guest is already inside user)
    let total: u64 = v.iter().take(8).sum();
    let idle = v[3] + v.get(4).copied().unwrap_or(0);
    Some((idle, total))
}

fn cpu_percent(prev: (u64, u64), now: (u64, u64)) -> f64 {
    let total = now.1.saturating_sub(prev.1);
    if total == 0 {
        return 0.0;
    }
    let idle = now.0.saturating_sub(prev.0).min(total);
    (100.0 * (total - idle) as f64 / total as f64 * 10.0).round() / 10.0
}

pub fn count_cpus(stat: &str) -> usize {
    stat.lines().filter(|l| l.starts_with("cpu") && l.as_bytes().get(3).is_some_and(u8::is_ascii_digit)).count()
}

/// The 1, 5 and 15 minute load averages.
pub fn parse_loadavg(text: &str) -> Vec<f64> {
    text.split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect()
}

/// `(used, total)` bytes; used = `MemTotal` - `MemAvailable`.
pub fn parse_meminfo(text: &str) -> (u64, u64) {
    let kb = |key: &str| -> u64 {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|r| r.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    };
    let total = kb("MemTotal:");
    let avail = kb("MemAvailable:");
    (total.saturating_sub(avail), total)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 50 0 25 400 25 0 0 0 0 0\ncpu1 50 0 25 400 25 0 0 0 0 0\nintr 1\n";

    #[test]
    fn cpu() {
        assert_eq!(parse_cpu_stat(STAT), Some((850, 1000)));
        assert_eq!(count_cpus(STAT), 2);
        // 100 more jiffies, 50 of them idle: 50 %
        assert!((cpu_percent((850, 1000), (900, 1100)) - 50.0).abs() < 0.01);
        assert!((cpu_percent((0, 0), (850, 1000)) - 15.0).abs() < 0.01);
        assert!(cpu_percent((5, 5), (5, 5)).abs() < f64::EPSILON);
        assert_eq!(parse_cpu_stat("nope"), None);
    }

    #[test]
    fn load_and_mem() {
        assert_eq!(parse_loadavg("0.52 0.40 0.31 1/300 12345\n"), vec![0.52, 0.40, 0.31]);
        let (used, total) = parse_meminfo("MemTotal:       16000 kB\nMemFree: 1 kB\nMemAvailable:    4000 kB\n");
        assert_eq!((used, total), (12000 * 1024, 16000 * 1024));
    }

    #[test]
    fn live_sample_is_sane() {
        let mut s = HostSampler::new();
        let a = s.sample();
        assert!(a.cpus >= 1 && a.mem_total > 0 && a.load.len() == 3);
        assert!((0.0..=100.0).contains(&s.sample().cpu_pct));
    }
}
