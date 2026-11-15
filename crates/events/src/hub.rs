//! `LiveHub`: in-memory live topics. Nothing here touches the disk.
//!
//! A topic holds keys (a shop, say). A key keeps its last events for a while, so a line that reconnects resumes by
//! offset, and fans new events out to its lines. A line is a bounded queue: one that falls behind is dropped, never
//! waited for.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use indexmap::IndexMap;
use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::js;

/// Limits of a hub. The defaults are the Node hub's.
#[derive(Clone, Debug)]
pub struct LiveConfig {
    /// Events kept per key.
    pub keep_events: usize,
    /// How long events, and an idle key, are kept (ms).
    pub keep_ms: u64,
    /// Open lines, all topics together.
    pub max_lines: usize,
    /// Open lines per address.
    pub max_per_ip: usize,
    /// Open lines per audience within one key.
    pub max_per_audience: usize,
    /// Events a line may have queued before it is dropped.
    pub line_buffer: usize,
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self { keep_events: 2000, keep_ms: 15 * 60 * 1000, max_lines: 1500, max_per_ip: 60, max_per_audience: 8, line_buffer: 512 }
    }
}

/// One event of a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveEvent {
    /// Rises within a key.
    pub offset: u64,
    /// Who it is for (the Node hub's `person`).
    pub audience: String,
    /// The type as given.
    pub kind: String,
    /// JSON text, normalized the JS way.
    pub payload: Bytes,
    /// When the hub took it (ms since the epoch).
    pub at_ms: i64,
}

/// What a new line asks for.
#[derive(Clone, Debug)]
pub struct Subscribe {
    pub topic: String,
    pub key: String,
    /// `None` takes every audience's events.
    pub audience: Option<String>,
    /// Replay events above this offset; 0 means only new events.
    pub after: u64,
    pub ip: IpAddr,
}

/// Where a new line starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resume {
    /// Only events that arrive from now on.
    New,
    /// Replay every buffered event above this offset first (0 replays the whole buffer).
    After(u64),
}

/// Why a line was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Too many lines in all, or from this address (compat: 503).
    Full,
    /// Too many lines for this audience (compat: 429).
    PerAudience,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Full => f.write_str("the hub is full"),
            Refusal::PerAudience => f.write_str("too many lines for this audience"),
        }
    }
}

impl std::error::Error for Refusal {}

/// What the hub holds for one key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyStats {
    pub topic: String,
    pub key: String,
    pub lines: usize,
    pub audiences: usize,
    pub buffered: usize,
    pub last_offset: u64,
    /// 0 when nothing was taken yet.
    pub last_at_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveStats {
    /// Open lines, all topics.
    pub lines: usize,
    pub keys: Vec<KeyStats>,
}

struct LineEntry {
    tx: mpsc::Sender<LiveEvent>,
    audience: Option<String>,
    ip: IpAddr,
    /// Events at or below this offset are not sent.
    last: u64,
}

struct KeyState {
    events: VecDeque<LiveEvent>,
    last_offset: u64,
    last_at_ms: i64,
    lines: HashMap<u64, LineEntry>,
    /// When the last line went (or the key was made), while no line is open.
    idle_since_ms: Option<i64>,
}

#[derive(Default)]
struct Inner {
    topics: HashMap<String, IndexMap<String, KeyState>>,
    lines: usize,
    per_ip: HashMap<IpAddr, usize>,
    next_line: u64,
    last_sweep_ms: i64,
}

/// The live hub. Cheap to share: keep it in an `Arc`.
pub struct LiveHub {
    cfg: LiveConfig,
    inner: Mutex<Inner>,
    /// A fixed clock for tests and simulations (`i64::MIN` = use the real one).
    clock: AtomicI64,
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn release_slot(lines: &mut usize, per_ip: &mut HashMap<IpAddr, usize>, ip: IpAddr) {
    *lines = lines.saturating_sub(1);
    if let Some(n) = per_ip.get_mut(&ip) {
        *n = n.saturating_sub(1);
        if *n == 0 {
            per_ip.remove(&ip);
        }
    }
}

impl KeyState {
    fn new(now: i64) -> Self {
        Self { events: VecDeque::new(), last_offset: 0, last_at_ms: 0, lines: HashMap::new(), idle_since_ms: Some(now) }
    }
}

impl LiveHub {
    pub fn new(cfg: LiveConfig) -> Arc<Self> {
        Arc::new(Self { cfg, inner: Mutex::new(Inner::default()), clock: AtomicI64::new(i64::MIN) })
    }

    /// Fix the hub's clock (ms since the epoch) for tests and simulations; `None` goes back to the real one.
    pub fn set_clock(&self, ms: Option<i64>) {
        self.clock.store(ms.unwrap_or(i64::MIN), Ordering::Relaxed);
    }

    fn now(&self) -> i64 {
        match self.clock.load(Ordering::Relaxed) {
            i64::MIN => now_ms(),
            t => t,
        }
    }

    pub fn config(&self) -> &LiveConfig {
        &self.cfg
    }

    /// JSON text to its JS-normalized form (`JSON.stringify(JSON.parse(text))`); text that is not JSON gives `{}`.
    pub fn normalize_payload(text: &[u8]) -> Bytes {
        match js::parse_bytes(text) {
            Ok(v) => Bytes::from(js::stringify(&v)),
            Err(_) => Bytes::from_static(b"{}"),
        }
    }

    /// Events for one (topic, key). An offset at or below the key's last is dropped. Returns how many were taken.
    /// The key is made even when `events` is empty, and the buffer is trimmed by count and age on every call.
    pub fn publish(&self, topic: &str, key: &str, events: Vec<LiveEvent>) -> usize {
        let now = self.now();
        let mut guard = self.inner.lock();
        let inner = &mut *guard;
        self.sweep_locked(inner, now);
        let keys = inner.topics.entry(topic.to_owned()).or_default();
        if !keys.contains_key(key) {
            keys.insert(key.to_owned(), KeyState::new(now));
        }
        let Some(ks) = keys.get_mut(key) else { return 0 };
        let mut taken = 0;
        let mut dead: Vec<u64> = Vec::new();
        for ev in events {
            if ev.offset <= ks.last_offset {
                continue;
            }
            ks.last_offset = ev.offset;
            ks.last_at_ms = ev.at_ms;
            for (id, line) in &mut ks.lines {
                let wanted = line.audience.as_ref().is_none_or(|a| *a == ev.audience);
                if wanted && ev.offset > line.last {
                    if line.tx.try_send(ev.clone()).is_ok() {
                        line.last = ev.offset;
                    } else {
                        dead.push(*id);
                    }
                }
            }
            ks.events.push_back(ev);
            taken += 1;
        }
        dead.sort_unstable();
        dead.dedup();
        for id in dead {
            if let Some(line) = ks.lines.remove(&id) {
                release_slot(&mut inner.lines, &mut inner.per_ip, line.ip);
                tracing::debug!(topic, key, "live line dropped: its buffer was full");
            }
        }
        if ks.lines.is_empty() && ks.idle_since_ms.is_none() {
            ks.idle_since_ms = Some(now);
        }
        let keep_ms = i64::try_from(self.cfg.keep_ms).unwrap_or(i64::MAX);
        while ks.events.len() > self.cfg.keep_events || ks.events.front().is_some_and(|e| now.saturating_sub(e.at_ms) > keep_ms) {
            ks.events.pop_front();
        }
        taken
    }

    /// Open a line. Checks in the Node hub's order: capacity (all lines, this address), the key is made, then the
    /// audience's own limit.
    pub fn subscribe(self: &Arc<Self>, s: Subscribe) -> Result<Line, Refusal> {
        let resume = if s.after == 0 { Resume::New } else { Resume::After(s.after) };
        self.subscribe_from(s, resume)
    }

    /// [`LiveHub::subscribe`] with the resume point spelled out (`s.after` is ignored).
    pub fn subscribe_from(self: &Arc<Self>, s: Subscribe, resume: Resume) -> Result<Line, Refusal> {
        let now = self.now();
        let mut guard = self.inner.lock();
        let inner = &mut *guard;
        self.sweep_locked(inner, now);
        if inner.lines >= self.cfg.max_lines || inner.per_ip.get(&s.ip).copied().unwrap_or(0) >= self.cfg.max_per_ip {
            return Err(Refusal::Full);
        }
        let keys = inner.topics.entry(s.topic.clone()).or_default();
        if !keys.contains_key(&s.key) {
            keys.insert(s.key.clone(), KeyState::new(now));
        }
        let Some(ks) = keys.get_mut(&s.key) else { return Err(Refusal::Full) };
        if let Some(a) = &s.audience {
            let mine = ks.lines.values().filter(|l| l.audience.as_ref() == Some(a)).count();
            if mine >= self.cfg.max_per_audience {
                return Err(Refusal::PerAudience);
            }
        }
        let mut last = match resume {
            Resume::New => ks.last_offset,
            Resume::After(a) => a,
        };
        let mut replay = VecDeque::new();
        for ev in &ks.events {
            let wanted = s.audience.as_ref().is_none_or(|a| *a == ev.audience);
            if wanted && ev.offset > last {
                replay.push_back(ev.clone());
                last = ev.offset;
            }
        }
        let (tx, rx) = mpsc::channel(self.cfg.line_buffer.max(1));
        let id = inner.next_line;
        inner.next_line += 1;
        ks.lines.insert(id, LineEntry { tx, audience: s.audience, ip: s.ip, last });
        ks.idle_since_ms = None;
        inner.lines += 1;
        *inner.per_ip.entry(s.ip).or_insert(0) += 1;
        Ok(Line { hub: Arc::clone(self), topic: s.topic, key: s.key, id, replay, rx })
    }

    fn remove_line(&self, topic: &str, key: &str, id: u64) {
        let now = self.now();
        let mut guard = self.inner.lock();
        let inner = &mut *guard;
        let Some(ks) = inner.topics.get_mut(topic).and_then(|k| k.get_mut(key)) else { return };
        if let Some(line) = ks.lines.remove(&id) {
            release_slot(&mut inner.lines, &mut inner.per_ip, line.ip);
            if ks.lines.is_empty() {
                ks.idle_since_ms = Some(now);
            }
        }
    }

    /// Free keys that had no line for `keep_ms` (done on every call at most once a second; callable on its own).
    pub fn sweep(&self) {
        let now = self.now();
        let mut guard = self.inner.lock();
        self.sweep_locked(&mut guard, now);
    }

    fn sweep_locked(&self, inner: &mut Inner, now: i64) {
        if now.saturating_sub(inner.last_sweep_ms) < 1000 {
            return;
        }
        inner.last_sweep_ms = now;
        let keep_ms = i64::try_from(self.cfg.keep_ms).unwrap_or(i64::MAX);
        for keys in inner.topics.values_mut() {
            keys.retain(|_, ks| !(ks.lines.is_empty() && ks.idle_since_ms.is_some_and(|t| now.saturating_sub(t) > keep_ms)));
        }
    }

    pub fn stats(&self) -> LiveStats {
        self.sweep();
        let guard = self.inner.lock();
        let mut names: Vec<&String> = guard.topics.keys().collect();
        names.sort();
        let mut keys = Vec::new();
        for t in names {
            keys.extend(Self::topic_stats(t, &guard.topics[t]));
        }
        LiveStats { lines: guard.lines, keys }
    }

    /// The keys of one topic, in the order they were made.
    pub fn topic_keys(&self, topic: &str) -> Vec<KeyStats> {
        self.sweep();
        let guard = self.inner.lock();
        guard.topics.get(topic).map(|k| Self::topic_stats(topic, k)).unwrap_or_default()
    }

    /// (open lines, keys) of one topic.
    pub fn topic_counts(&self, topic: &str) -> (usize, usize) {
        self.sweep();
        let guard = self.inner.lock();
        guard.topics.get(topic).map_or((0, 0), |k| (k.values().map(|s| s.lines.len()).sum(), k.len()))
    }

    fn topic_stats(topic: &str, keys: &IndexMap<String, KeyState>) -> Vec<KeyStats> {
        keys.iter()
            .map(|(key, ks)| {
                let mut people: Vec<Option<&String>> = ks.lines.values().map(|l| l.audience.as_ref()).collect();
                people.sort();
                people.dedup();
                KeyStats {
                    topic: topic.to_owned(),
                    key: key.clone(),
                    lines: ks.lines.len(),
                    audiences: people.len(),
                    buffered: ks.events.len(),
                    last_offset: ks.last_offset,
                    last_at_ms: ks.last_at_ms,
                }
            })
            .collect()
    }
}

/// One open line. Read it with [`Line::recv`]; dropping it frees its slots.
pub struct Line {
    hub: Arc<LiveHub>,
    topic: String,
    key: String,
    id: u64,
    replay: VecDeque<LiveEvent>,
    rx: mpsc::Receiver<LiveEvent>,
}

impl Line {
    /// The buffered replay first (oldest first), then live events. `None` once the hub dropped the line.
    /// Cancel safe.
    pub async fn recv(&mut self) -> Option<LiveEvent> {
        if let Some(ev) = self.replay.pop_front() {
            return Some(ev);
        }
        self.rx.recv().await
    }

    /// The next event if one is ready.
    pub fn try_recv(&mut self) -> Option<LiveEvent> {
        if let Some(ev) = self.replay.pop_front() {
            return Some(ev);
        }
        self.rx.try_recv().ok()
    }

    pub fn topic(&self) -> &str {
        &self.topic
    }

    pub fn key(&self) -> &str {
        &self.key
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.hub.remove_line(&self.topic, &self.key, self.id);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::net::Ipv4Addr;

    fn ev(offset: u64, audience: &str, at_ms: i64) -> LiveEvent {
        LiveEvent { offset, audience: audience.into(), kind: "t".into(), payload: Bytes::from_static(b"{}"), at_ms }
    }

    fn sub(key: &str, audience: Option<&str>, after: u64, ip: u8) -> Subscribe {
        Subscribe { topic: "t".into(), key: key.into(), audience: audience.map(Into::into), after, ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, ip)) }
    }

    fn put(hub: &LiveHub, key: &str, events: Vec<LiveEvent>, now: i64) -> usize {
        hub.set_clock(Some(now));
        hub.publish("t", key, events)
    }

    fn offsets(l: &mut Line) -> Vec<u64> {
        std::iter::from_fn(|| l.try_recv()).map(|e| e.offset).collect()
    }

    #[test]
    fn normalizes_payloads() {
        assert_eq!(LiveHub::normalize_payload(br#" {"b":1.0, "2":[1e2]} "#), Bytes::from_static(br#"{"2":[100],"b":1}"#));
        assert_eq!(LiveHub::normalize_payload(b"nope"), Bytes::from_static(b"{}"));
        assert_eq!(LiveHub::normalize_payload(b""), Bytes::from_static(b"{}"));
    }

    #[test]
    fn replay_filters_audience_and_drops_old_offsets() {
        let hub = LiveHub::new(LiveConfig::default());
        let now = 1_000_000;
        assert_eq!(put(&hub, "k", vec![ev(1, "a", now), ev(2, "b", now), ev(3, "a", now), ev(3, "a", now), ev(2, "a", now)], now), 3);
        assert_eq!(put(&hub, "k", vec![ev(3, "a", now)], now), 0);
        let mut l = hub.subscribe(sub("k", Some("a"), 1, 1)).unwrap();
        assert_eq!(offsets(&mut l), vec![3]);
        let mut all = hub.subscribe_from(sub("k", Some("a"), 0, 1), Resume::After(0)).unwrap();
        assert_eq!(offsets(&mut all), vec![1, 3]);
        let mut none = hub.subscribe(sub("k", None, 0, 1)).unwrap();
        assert!(offsets(&mut none).is_empty());
        put(&hub, "k", vec![ev(4, "b", now), ev(5, "a", now)], now);
        assert_eq!(offsets(&mut l), vec![5]);
        assert_eq!(offsets(&mut none), vec![4, 5]);
    }

    #[test]
    fn claimed_future_offset_hides_live_events_below_it() {
        let hub = LiveHub::new(LiveConfig::default());
        let mut l = hub.subscribe(sub("k", Some("a"), 10, 1)).unwrap();
        put(&hub, "k", vec![ev(1, "a", 5), ev(11, "a", 5)], 5);
        assert_eq!(offsets(&mut l), vec![11]);
    }

    #[test]
    fn keeps_only_2000_and_trims_by_age() {
        let hub = LiveHub::new(LiveConfig::default());
        let evs: Vec<LiveEvent> = (1..=2100).map(|i| ev(i, "a", 1000)).collect();
        assert_eq!(put(&hub, "k", evs, 1000), 2100);
        let s = hub.topic_keys("t");
        assert_eq!(s[0].buffered, 2000);
        assert_eq!(s[0].last_offset, 2100);
        let mut l = hub.subscribe_from(sub("k", Some("a"), 0, 1), Resume::After(0)).unwrap();
        assert_eq!(offsets(&mut l).first(), Some(&101));
        // 15 minutes and a millisecond later an empty publish trims what is old
        let later = 1000 + 15 * 60 * 1000 + 1;
        put(&hub, "k", vec![ev(2101, "a", later)], later);
        assert_eq!(hub.topic_keys("t")[0].buffered, 1);
        // exactly 15 minutes keeps
        put(&hub, "k", vec![ev(2102, "a", later)], later + 15 * 60 * 1000);
        assert_eq!(hub.topic_keys("t")[0].buffered, 2);
    }

    #[test]
    fn slow_line_is_dropped_and_others_go_on() {
        let hub = LiveHub::new(LiveConfig { line_buffer: 3, ..LiveConfig::default() });
        let mut slow = hub.subscribe(sub("k", Some("a"), 0, 1)).unwrap();
        let mut fast = hub.subscribe(sub("k", Some("a"), 0, 2)).unwrap();
        for i in 1..=3 {
            put(&hub, "k", vec![ev(i, "a", 1)], 1);
            assert_eq!(offsets(&mut fast), vec![i]);
        }
        assert_eq!(hub.stats().lines, 2);
        put(&hub, "k", vec![ev(4, "a", 1)], 1);
        assert_eq!(hub.stats().lines, 1, "the slow line's slot is free");
        assert_eq!(offsets(&mut fast), vec![4]);
        assert_eq!(offsets(&mut slow), vec![1, 2, 3]);
        assert!(slow.try_recv().is_none());
        drop(slow);
        assert_eq!(hub.stats().lines, 1);
    }

    #[tokio::test]
    async fn dropped_line_receiver_ends() {
        let hub = LiveHub::new(LiveConfig { line_buffer: 1, ..LiveConfig::default() });
        let mut slow = hub.subscribe(sub("k", None, 0, 1)).unwrap();
        put(&hub, "k", vec![ev(1, "a", 1), ev(2, "a", 1)], 1);
        assert_eq!(slow.recv().await.unwrap().offset, 1);
        assert!(slow.recv().await.is_none());
    }

    #[test]
    fn caps_and_slots_released_on_drop() {
        let hub = LiveHub::new(LiveConfig { max_lines: 4, max_per_ip: 3, max_per_audience: 2, ..LiveConfig::default() });
        let a1 = hub.subscribe(sub("k", Some("a"), 0, 1)).unwrap();
        let _a2 = hub.subscribe(sub("k", Some("a"), 0, 1)).unwrap();
        // per audience (the key is made even when refused)
        assert_eq!(hub.subscribe(sub("k", Some("a"), 0, 1)).err(), Some(Refusal::PerAudience));
        let _b1 = hub.subscribe(sub("k", Some("b"), 0, 1)).unwrap();
        // per ip: three held; capacity is checked before the audience
        assert_eq!(hub.subscribe(sub("k", Some("a"), 0, 1)).err(), Some(Refusal::Full));
        assert_eq!(hub.subscribe(sub("other", Some("c"), 0, 1)).err(), Some(Refusal::Full));
        let _c = hub.subscribe(sub("k2", Some("c"), 0, 2)).unwrap();
        // all four lines used
        assert_eq!(hub.subscribe(sub("k2", Some("d"), 0, 3)).err(), Some(Refusal::Full));
        drop(a1);
        let _d = hub.subscribe(sub("k2", Some("d"), 0, 3)).unwrap();
        assert_eq!(hub.stats().lines, 4);
        assert_eq!(hub.subscribe(sub("k", Some("a"), 0, 4)).err(), Some(Refusal::Full));
    }

    #[test]
    fn idle_key_is_freed_after_keep_ms() {
        let hub = LiveHub::new(LiveConfig::default());
        put(&hub, "k", vec![ev(1, "a", 0)], 0);
        assert_eq!(hub.topic_counts("t"), (0, 1));
        hub.set_clock(Some(15 * 60 * 1000));
        hub.sweep();
        assert_eq!(hub.topic_counts("t").1, 1);
        hub.set_clock(Some(15 * 60 * 1000 + 1001));
        hub.sweep();
        assert_eq!(hub.topic_counts("t").1, 0);
        // a line keeps it alive; when it goes the clock starts again (real clock here)
        let l = hub.subscribe(sub("k", Some("a"), 0, 1)).unwrap();
        hub.set_clock(Some(i64::MAX / 4));
        hub.sweep();
        assert_eq!(hub.topic_counts("t"), (1, 1));
        drop(l);
        assert_eq!(hub.topic_counts("t"), (0, 1));
    }

    #[test]
    fn stats_per_key() {
        let hub = LiveHub::new(LiveConfig::default());
        put(&hub, "b", vec![ev(7, "a", 55)], 55);
        put(&hub, "a", vec![], 55);
        let _l1 = hub.subscribe(sub("b", Some("x"), 0, 1)).unwrap();
        let _l2 = hub.subscribe(sub("b", Some("x"), 0, 1)).unwrap();
        let _l3 = hub.subscribe(sub("b", Some("y"), 0, 1)).unwrap();
        let s = hub.stats();
        assert_eq!(s.lines, 3);
        assert_eq!(s.keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!((s.keys[0].lines, s.keys[0].audiences, s.keys[0].buffered, s.keys[0].last_offset, s.keys[0].last_at_ms), (3, 2, 1, 7, 55));
    }
}
