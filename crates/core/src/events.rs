//! Durable topics: pub/sub between apps (owner: "pano mag send ng events ang bawat apps sa isat isa"). Publish writes
//! the event first (with its offset), then delivers it: to live subscribers (gRPC stream, WebSocket), as a queued job
//! for each subscription with a job target, and as the start of each subscribed pipeline. Delivery is at least once:
//! an event whose fan-out did not finish before a crash is fanned out again at start-up, and the jobs' request ids
//! make that repeat harmless. Live topics (POS screens) are memory only and handled by the server's live hub.
use std::collections::BTreeMap;
use std::sync::Arc;

use prost::Message;
use radiance_flow_proto::v1::{self as pb, TopicKind};
use rusqlite::{OptionalExtension, params};
use tokio::sync::broadcast;

use crate::engine::{Engine, State};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::jobs::{NewJob, id_col, page_size, valid_name};

#[derive(Clone, Debug)]
pub(crate) struct TopicMem {
    pub kind: i32,
    pub retention_s: i32,
    pub keep_events: i32,
    pub last_offset: u64,
}

pub(crate) fn load(e: &Arc<Engine>, st: &mut State) -> Result<()> {
    let (topics, subs) = e.store.read_now(|c| {
        let mut s = c.prepare(
            "SELECT t.name, t.kind, t.retention_s, t.keep_events,
                    MAX(t.last_offset, COALESCE((SELECT MAX(offset) FROM events WHERE topic = t.name), 0))
             FROM topics t",
        )?;
        let topics = s
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    TopicMem { kind: r.get(1)?, retention_s: r.get(2)?, keep_events: r.get(3)?, last_offset: r.get::<_, i64>(4)? as u64 },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut s = c.prepare("SELECT id, spec FROM subscriptions")?;
        let subs = s
            .query_map([], |r| Ok((id_col(r, 0)?, r.get::<_, Vec<u8>>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((topics, subs))
    })?;
    for (n, t) in topics {
        st.topics.insert(n, t);
    }
    for (id, spec) in subs {
        if let Ok(s) = pb::Subscription::decode(spec.as_slice()) {
            st.subscriptions.push((id, s));
        }
    }
    Ok(())
}

fn default_topic(kind: i32) -> TopicMem {
    if kind == TopicKind::Live as i32 {
        TopicMem { kind, retention_s: 900, keep_events: 2000, last_offset: 0 }
    } else {
        TopicMem { kind: TopicKind::Durable as i32, retention_s: 7 * 86_400, keep_events: 0, last_offset: 0 }
    }
}

impl Engine {
    /// Live topics go to the server's memory-only hub; everything else is durable.
    pub fn topic_kind(&self, name: &str) -> TopicKind {
        self.st
            .lock()
            .topics
            .get(name)
            .map_or(TopicKind::Durable, |t| TopicKind::try_from(t.kind).unwrap_or(TopicKind::Durable))
    }

    pub async fn put_topic(self: &Arc<Self>, t: pb::Topic, actor: &str) -> Result<pb::Topic> {
        if !valid_name(&t.name, 128) {
            return Err(Error::Invalid("topic name".into()));
        }
        let mut m = default_topic(t.kind);
        if t.retention_s > 0 {
            m.retention_s = t.retention_s;
        }
        if t.keep_events > 0 {
            m.keep_events = t.keep_events;
        }
        if let Some(old) = self.st.lock().topics.get(&t.name) {
            m.last_offset = old.last_offset;
        }
        let (name, kind, ret, keep) = (t.name.clone(), m.kind, m.retention_s, m.keep_events);
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO topics(name, kind, retention_s, keep_events) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(name) DO UPDATE SET kind = excluded.kind, retention_s = excluded.retention_s,
                       keep_events = excluded.keep_events",
                    params![name, kind, ret, keep],
                )
                .map(|_| ())
            })
            .await?;
        self.st.lock().topics.insert(t.name.clone(), m.clone());
        self.audit(actor, "", "topic.put", &t.name, "");
        Ok(pb::Topic { name: t.name, kind: m.kind, retention_s: m.retention_s, keep_events: m.keep_events, last_offset: m.last_offset, ..Default::default() })
    }

    pub fn list_topics(&self, req: &pb::ListTopicsRequest) -> pb::ListTopicsResponse {
        let st = self.st.lock();
        let subs = self.topic_tx.lock();
        let mut names: Vec<&String> = st.topics.keys().collect();
        names.sort();
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().map(|p| p.after.clone()).unwrap_or_default();
        let mut topics: Vec<pb::Topic> = names
            .into_iter()
            .filter(|n| after.is_empty() || n.as_str() > after.as_str())
            .take(size + 1)
            .filter_map(|n| {
                st.topics.get(n).map(|t| pb::Topic {
                    name: n.clone(),
                    kind: t.kind,
                    retention_s: t.retention_s,
                    keep_events: t.keep_events,
                    last_offset: t.last_offset,
                    subscribers: subs.get(n).map_or(0, |s| s.receiver_count() as i32)
                        + st.subscriptions.iter().filter(|(_, s)| &s.topic == n && s.enabled).count() as i32,
                    ..Default::default()
                })
            })
            .collect();
        let next = if topics.len() > size {
            topics.truncate(size);
            topics.last().map(|t| t.name.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        pb::ListTopicsResponse { topics, page: Some(pb::PageInfo { next, total: st.topics.len() as i64 }) }
    }

    /// A broadcast of new events of a durable topic (for Subscribe after its backlog).
    pub fn topic_receiver(&self, topic: &str) -> broadcast::Receiver<Arc<pb::Event>> {
        let mut map = self.topic_tx.lock();
        map.entry(topic.to_string()).or_insert_with(|| broadcast::channel(1024).0).subscribe()
    }

    /// Stored events of a topic after an offset (oldest first).
    pub async fn read_events(self: &Arc<Self>, topic: &str, key: &str, after: u64, limit: usize) -> Result<Vec<pb::Event>> {
        let (t, k) = (topic.to_string(), key.to_string());
        self.store
            .read(move |c| {
                let mut s = c.prepare_cached(
                    "SELECT id, topic, offset, key, type, payload, content_type, at, app, audience, dedupe FROM events
                     WHERE topic = ?1 AND offset > ?2 AND (?3 = '' OR key = ?3) ORDER BY offset LIMIT ?4",
                )?;
                s.query_map(params![t, after as i64, k, limit as i64], event_from_row)?.collect()
            })
            .await
    }

    pub async fn publish(self: &Arc<Self>, app: &str, ev: pb::Event) -> Result<pb::PublishResponse> {
        let mut r = self.publish_batch(app, vec![ev]).await?;
        Ok(pb::PublishResponse { offset: r.offsets.pop().unwrap_or(0), duplicate: r.taken == 0 })
    }

    /// Writes durable events (answered after they are on disk), then fans them out.
    pub async fn publish_batch(self: &Arc<Self>, app: &str, events: Vec<pb::Event>) -> Result<pb::PublishBatchResponse> {
        if events.len() > 1000 {
            return Err(Error::Invalid("at most 1000 events per batch".into()));
        }
        let now = self.now();
        let mut rows = Vec::with_capacity(events.len());
        {
            let mut st = self.st.lock();
            for mut ev in events {
                if !valid_name(&ev.topic, 128) {
                    return Err(Error::Invalid(format!("topic {:?}", ev.topic)));
                }
                if ev.payload.len() > 1024 * 1024 {
                    return Err(Error::Invalid("event payload over 1 MB".into()));
                }
                let t = st.topics.entry(ev.topic.clone()).or_insert_with(|| default_topic(TopicKind::Durable as i32));
                if t.kind == TopicKind::Live as i32 {
                    return Err(Error::Invalid(format!("{} is a live topic (memory only)", ev.topic)));
                }
                t.last_offset += 1;
                ev.offset = t.last_offset;
                ev.id = self.ids.next(now).to_string();
                ev.at = now;
                ev.app = app.to_string();
                if ev.content_type.is_empty() {
                    ev.content_type = "application/json".into();
                }
                rows.push(ev);
            }
        }
        let to_write = rows.clone();
        // Ok(offset) = written; Err(offset) = a duplicate of the event at that offset
        let saved: Vec<std::result::Result<u64, u64>> = self
            .store
            .write(move |c| {
                let mut dup = c.prepare_cached("SELECT offset FROM events WHERE topic = ?1 AND dedupe = ?2")?;
                let mut ins = c.prepare_cached(
                    "INSERT INTO events(id, topic, offset, key, type, payload, content_type, at, dedupe, app, audience)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                )?;
                let mut top = c.prepare_cached(
                    "INSERT INTO topics(name, last_offset) VALUES (?1, ?2)
                     ON CONFLICT(name) DO UPDATE SET last_offset = MAX(last_offset, excluded.last_offset)",
                )?;
                let mut out = Vec::new();
                for ev in &to_write {
                    if !ev.dedupe.is_empty()
                        && let Some(o) = dup.query_row(params![ev.topic, ev.dedupe], |r| r.get::<_, i64>(0)).optional()?
                    {
                        out.push(Err(o as u64));
                        continue;
                    }
                    let id = Id::parse(&ev.id).unwrap_or(Id::NIL);
                    let dedupe = if ev.dedupe.is_empty() { None } else { Some(ev.dedupe.clone()) };
                    ins.execute(params![
                        id.to_bytes(),
                        ev.topic,
                        ev.offset as i64,
                        ev.key,
                        ev.r#type,
                        ev.payload,
                        ev.content_type,
                        ev.at,
                        dedupe,
                        ev.app,
                        ev.audience
                    ])?;
                    top.execute(params![ev.topic, ev.offset as i64])?;
                    out.push(Ok(ev.offset));
                }
                Ok(out)
            })
            .await?;
        let mut offsets = Vec::new();
        let mut taken = 0;
        let mut fresh = Vec::new();
        for (ev, s) in rows.into_iter().zip(saved) {
            match s {
                Err(first) => offsets.push(first),
                Ok(o) => {
                    offsets.push(o);
                    taken += 1;
                    fresh.push(ev);
                }
            }
        }
        for ev in fresh {
            self.metrics.lock().event(&ev.topic, ev.payload.len(), now);
            let ev = Arc::new(ev);
            if let Some(tx) = self.topic_tx.lock().get(&ev.topic) {
                let _ = tx.send(Arc::clone(&ev));
            }
            self.fan_out(&ev).await;
        }
        Ok(pb::PublishBatchResponse { taken, offsets })
    }

    /// Jobs and pipeline runs for an event's subscriptions; marks the event fanned out.
    async fn fan_out(self: &Arc<Self>, ev: &pb::Event) {
        let subs: Vec<(Id, pb::Subscription)> = self
            .st
            .lock()
            .subscriptions
            .iter()
            .filter(|(_, s)| s.enabled && s.topic == ev.topic && (s.key.is_empty() || s.key == ev.key) && (s.r#type.is_empty() || s.r#type == ev.r#type))
            .cloned()
            .collect();
        let body = event_json(ev);
        let mut jobs = Vec::new();
        for (sid, s) in &subs {
            let rid = format!("ev-{}-{sid}", ev.id);
            match &s.target {
                Some(pb::subscription::Target::Job(j)) => {
                    let mut j = j.clone();
                    if j.payload.is_empty() {
                        j.payload = serde_json::to_vec(&body).unwrap_or_default();
                        j.content_type = "application/json".into();
                    }
                    j.tags.push(format!("event:{}", ev.topic));
                    jobs.push(NewJob { spec: j, app: s.app.clone(), request_id: Some(rid), ..Default::default() });
                }
                Some(pb::subscription::Target::Pipeline(p)) => {
                    let params: BTreeMap<String, String> = s.params.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    if let Err(e) = self.start_run(p, params, &format!("event:{}", ev.topic), body.clone(), "flow", Some(rid)).await {
                        tracing::warn!("event {} → pipeline {p}: {e}", ev.id);
                    }
                }
                None => {}
            }
        }
        if !jobs.is_empty()
            && let Err(e) = self.dispatch_many(jobs).await
        {
            tracing::warn!("event {} fan-out: {e}", ev.id);
            return;
        }
        let id = Id::parse(&ev.id).unwrap_or(Id::NIL);
        self.store.write_nowait(move |c| c.execute("UPDATE events SET fanned = 1 WHERE id = ?1", [id.to_bytes()]).map(|_| ()));
        self.outbound_event(&format!("event:{}", ev.topic), body);
    }

    /// Start-up: events whose fan-out did not finish.
    pub(crate) async fn refan(self: &Arc<Self>) {
        let pending = self
            .store
            .read(|c| {
                let mut s = c.prepare(
                    "SELECT id, topic, offset, key, type, payload, content_type, at, app, audience, dedupe FROM events
                     WHERE fanned = 0 ORDER BY id LIMIT 10000",
                )?;
                s.query_map([], event_from_row)?.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await;
        match pending {
            Ok(list) => {
                for ev in list {
                    self.fan_out(&ev).await;
                }
            }
            Err(e) => tracing::warn!("refan: {e}"),
        }
    }

    pub async fn put_subscription(self: &Arc<Self>, app: &str, mut s: pb::Subscription, actor: &str) -> Result<pb::Subscription> {
        if !valid_name(&s.topic, 128) {
            return Err(Error::Invalid("topic".into()));
        }
        match &s.target {
            Some(pb::subscription::Target::Job(j)) => {
                self.normalize(j.clone())?;
            }
            Some(pb::subscription::Target::Pipeline(p)) if !p.is_empty() => {}
            _ => return Err(Error::Invalid("a subscription needs a job or a pipeline".into())),
        }
        let now = self.now();
        let id = Id::parse(&s.id).unwrap_or_else(|| self.ids.next(now));
        s.id = id.to_string();
        if s.app.is_empty() {
            s.app = app.to_string();
        }
        let (topic, enabled, spec) = (s.topic.clone(), s.enabled, s.encode_to_vec());
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO subscriptions(id, topic, enabled, spec) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(id) DO UPDATE SET topic = excluded.topic, enabled = excluded.enabled, spec = excluded.spec",
                    params![id.to_bytes(), topic, enabled, spec],
                )
                .map(|_| ())
            })
            .await?;
        {
            let mut st = self.st.lock();
            st.subscriptions.retain(|(i, _)| *i != id);
            st.subscriptions.push((id, s.clone()));
            st.topics.entry(s.topic.clone()).or_insert_with(|| default_topic(TopicKind::Durable as i32));
        }
        self.audit(actor, app, "subscription.put", &s.topic, &s.id);
        Ok(s)
    }

    pub fn list_subscriptions(&self, req: &pb::ListSubscriptionsRequest) -> pb::ListSubscriptionsResponse {
        let st = self.st.lock();
        let subs: Vec<pb::Subscription> =
            st.subscriptions.iter().filter(|(_, s)| req.topic.is_empty() || s.topic == req.topic).map(|(_, s)| s.clone()).collect();
        let total = subs.len() as i64;
        pb::ListSubscriptionsResponse { subscriptions: subs, page: Some(pb::PageInfo { next: String::new(), total }) }
    }

    pub async fn delete_subscription(self: &Arc<Self>, id: &str, actor: &str) -> Result<()> {
        let sid = Id::parse(id).ok_or_else(|| Error::Invalid("subscription id".into()))?;
        self.st.lock().subscriptions.retain(|(i, _)| *i != sid);
        self.store.write(move |c| c.execute("DELETE FROM subscriptions WHERE id = ?1", [sid.to_bytes()]).map(|_| ())).await?;
        self.audit(actor, "", "subscription.delete", id, "");
        Ok(())
    }
}

fn event_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<pb::Event> {
    Ok(pb::Event {
        id: id_col(r, 0)?.to_string(),
        topic: r.get(1)?,
        offset: r.get::<_, i64>(2)? as u64,
        key: r.get(3)?,
        r#type: r.get(4)?,
        payload: r.get::<_, Option<Vec<u8>>>(5)?.unwrap_or_default(),
        content_type: r.get(6)?,
        at: r.get(7)?,
        app: r.get(8)?,
        audience: r.get(9)?,
        dedupe: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
    })
}

/// An event as JSON for job payloads, pipeline `trigger.body` and outbound webhooks (a JSON payload is inlined).
pub fn event_json(ev: &pb::Event) -> serde_json::Value {
    let payload = if ev.content_type.contains("json") {
        serde_json::from_slice(&ev.payload).unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::String(String::from_utf8_lossy(&ev.payload).into_owned())
    };
    serde_json::json!({
        "id": ev.id, "topic": ev.topic, "key": ev.key, "offset": ev.offset, "type": ev.r#type,
        "at": ev.at, "app": ev.app, "payload": payload,
    })
}
