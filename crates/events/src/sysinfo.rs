//! What `/status` reports about the process and the machine, read from /proc and cgroup v2 (Linux only; elsewhere
//! the numbers are zero and the service is null).

use crate::js::{JsObject, JsValue};

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn kb_field(text: &str, name: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with(name))?;
    line.split_whitespace().nth(1)?.parse::<f64>().ok()
}

/// (rss, `heapUsed`, `heapTotal`) in bytes: statm resident pages, `RssAnon` and `VmData`.
pub fn memory() -> (f64, f64, f64) {
    let rss = read("/proc/self/statm").and_then(|s| s.split_whitespace().nth(1)?.parse::<f64>().ok()).map_or(0.0, |pages| pages * 4096.0);
    let status = read("/proc/self/status").unwrap_or_default();
    let used = kb_field(&status, "RssAnon:").map_or(0.0, |k| k * 1024.0);
    let total = kb_field(&status, "VmData:").map_or(0.0, |k| k * 1024.0);
    (rss, used, total)
}

/// CPU time of the process (user + system) in ms, from /proc/self/stat (100 ticks a second).
pub fn cpu_ms() -> f64 {
    let Some(stat) = read("/proc/self/stat") else { return 0.0 };
    let Some(after) = stat.rsplit_once(')').map(|(_, rest)| rest) else { return 0.0 };
    let f: Vec<&str> = after.split_whitespace().collect();
    let ticks = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    (ticks(11) + ticks(12)) * 10.0
}

pub fn loadavg() -> [f64; 3] {
    let text = read("/proc/loadavg").unwrap_or_default();
    let mut it = text.split_whitespace().map(|v| v.parse::<f64>().unwrap_or(0.0));
    [it.next().unwrap_or(0.0), it.next().unwrap_or(0.0), it.next().unwrap_or(0.0)]
}

pub fn cpu_count() -> usize {
    let n = read("/proc/stat").map_or(0, |s| {
        s.lines().filter(|l| l.strip_prefix("cpu").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))).count()
    });
    if n > 0 { n } else { std::thread::available_parallelism().map_or(1, usize::from) }
}

/// (total, available) memory in bytes.
pub fn meminfo() -> (f64, f64) {
    let text = read("/proc/meminfo").unwrap_or_default();
    let total = kb_field(&text, "MemTotal:").unwrap_or(0.0) * 1024.0;
    let free = kb_field(&text, "MemAvailable:").or_else(|| kb_field(&text, "MemFree:")).unwrap_or(0.0) * 1024.0;
    (total, free)
}

/// `Number(v)` of a cgroup file's trimmed text: null for a missing file or `max`.
fn num(v: Option<&str>) -> JsValue {
    match v {
        None | Some("max") => JsValue::Null,
        Some(t) => JsValue::Number(crate::js::string_to_number(t)),
    }
}

/// The service's own memory and CPU caps as systemd sets them (cgroup v2), or null off such a machine.
pub fn cgroup() -> JsValue {
    let Some(all) = read("/proc/self/cgroup") else { return JsValue::Null };
    let Some(path) = all.trim().lines().find(|l| l.starts_with("0::")) else { return JsValue::Null };
    let rel = path[3..].trim_start_matches('/');
    let dir = if rel.is_empty() { "/sys/fs/cgroup".to_owned() } else { format!("/sys/fs/cgroup/{rel}") };
    let get = |f: &str| read(&format!("{dir}/{f}")).map(|t| t.trim().to_owned());
    let stat = get("cpu.stat").unwrap_or_default();
    let throttled = stat.lines().find_map(|l| l.strip_prefix("throttled_usec ")).and_then(|v| v.trim().parse::<f64>().ok());
    let cpu_max = get("cpu.max").unwrap_or_else(|| "max 100000".to_owned());
    let mut parts = cpu_max.split(' ');
    let quota = parts.next().unwrap_or("max");
    let period = parts.next().unwrap_or("");
    let quota_pct = if quota == "max" {
        JsValue::Null
    } else {
        JsValue::Number(crate::js_round(crate::js::string_to_number(quota) / crate::js::string_to_number(period) * 100.0))
    };
    JsValue::Object(
        JsObject::new()
            .with("memory", num(get("memory.current").as_deref()))
            .with("memoryHigh", num(get("memory.high").as_deref()))
            .with("memoryMax", num(get("memory.max").as_deref()))
            .with("cpuQuotaPct", quota_pct)
            .with("throttledMs", throttled.map_or(JsValue::Null, |u| JsValue::Number(crate::js_round(u / 1000.0))))
            .with("tasks", num(get("pids.current").as_deref()))
            .with("tasksMax", num(get("pids.max").as_deref())),
    )
}
