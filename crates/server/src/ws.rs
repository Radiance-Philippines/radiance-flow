//! The WebSocket at /ws (owner: "replace SSE with real websocket / grpc / protobuf"): binary protobuf frames
//! (live.proto). POS v3 screens subscribe with their `Live_hub` ticket ({s, p, e}: their shop's live line, their own
//! person's events); the admin's Flow page subscribes with a "flow" ticket to flow.* (it only watches). The Origin
//! is checked on connect; every line has a bounded send buffer and a slow line is dropped (it resumes by offset).
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use prost::Message as _;
use radiance_flow_core::{Engine, pb};
use radiance_flow_events::{LiveHub, Resume, Subscribe};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const MAX_SUBS: usize = 16;
const IDLE: Duration = Duration::from_secs(90);
const HEARTBEAT_MS: i32 = 25_000;

#[derive(Clone)]
pub struct TicketKey {
    pub app: String,
    pub kind: String,
    pub secret: String,
}

pub struct WsCtx {
    pub engine: Arc<Engine>,
    pub hub: Arc<LiveHub>,
    pub live_topic: String,
    pub tickets: Vec<TicketKey>,
    pub origins: Vec<String>,
    pub buffer: usize,
    pub version: String,
}

/// What a ticket allows.
enum Grant {
    /// A POS v3 screen: one shop's live line, one person's events.
    Pos { shop: String, person: String },
    /// The admin's live view: these topic globs.
    Flow { topics: Vec<String> },
}

impl WsCtx {
    pub fn origin_ok(&self, origin: Option<&str>) -> bool {
        origin.is_none_or(|o| self.origins.iter().any(|a| a == o))
    }

    fn grant(&self, ticket: &str) -> Option<Grant> {
        let now = self.engine.now() as f64 / 1000.0;
        for t in &self.tickets {
            match t.kind.as_str() {
                "pos" => {
                    if let Some((shop, person)) = radiance_flow_events::ticket::verify_pos_ticket(ticket, &t.secret, now) {
                        return Some(Grant::Pos { shop, person });
                    }
                }
                "flow" => {
                    if let Some(v) = radiance_flow_events::ticket::verify_ticket_json(ticket, &t.secret, now) {
                        let json: serde_json::Value = serde_json::from_str(&radiance_flow_events::js::stringify(&v)).ok()?;
                        let topics: Vec<String> = json.get("t")?.as_array()?.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
                        if !ticket_topics_ok(&t.app, &topics) {
                            continue;
                        }
                        return Some(Grant::Flow { topics });
                    }
                }
                _ => {}
            }
        }
        None
    }
}

/// An app's "flow" ticket may only name its own topics (`<app>.…`); only the admin's key may name others
/// (flow.* and any app's). A secret handed to an outside server can then never open another app's topics.
fn ticket_topics_ok(app: &str, topics: &[String]) -> bool {
    if app == "admin" {
        return true;
    }
    let prefix = format!("{app}.");
    !topics.is_empty() && topics.iter().all(|t| t.starts_with(&prefix) && t.len() > prefix.len())
}

fn frame(f: pb::server_frame::Frame) -> Message {
    Message::Binary(pb::ServerFrame { frame: Some(f) }.encode_to_vec().into())
}

fn error(sub: &str, code: i32, message: &str) -> Message {
    frame(pb::server_frame::Frame::Error(pb::FrameError { sub: sub.into(), code, message: message.into() }))
}

/// `web_session`: the line belongs to a signed-in user of Flow's web app; an empty ticket then watches flow.*.
pub async fn run(ctx: Arc<WsCtx>, socket: WebSocket, peer: Option<SocketAddr>, web_session: bool) {
    let ip: IpAddr = peer.map_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), |p| p.ip());
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Message>(ctx.buffer.max(16));
    let writer = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            let close = matches!(m, Message::Close(_));
            if sink.send(m).await.is_err() || close {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let hello = frame(pb::server_frame::Frame::Hello(pb::ServerHello {
        version: ctx.version.clone(),
        heartbeat_ms: HEARTBEAT_MS,
        subscribed: String::new(),
        resumed_from: 0,
    }));
    let _ = tx.send(hello).await;
    let mut subs: HashMap<String, JoinHandle<()>> = HashMap::new();
    loop {
        let next = tokio::time::timeout(IDLE, stream.next()).await;
        let msg = match next {
            Ok(Some(Ok(m))) => m,
            _ => break,
        };
        let data = match msg {
            Message::Binary(b) => b,
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Text(_) => {
                let _ = tx.try_send(error("", 400, "binary protobuf frames only"));
                continue;
            }
        };
        let Ok(cf) = pb::ClientFrame::decode(data.as_ref()) else {
            let _ = tx.try_send(error("", 400, "bad frame"));
            continue;
        };
        match cf.frame {
            Some(pb::client_frame::Frame::Ping(p)) => {
                if tx.try_send(frame(pb::server_frame::Frame::Pong(pb::Pong { at: p.at }))).is_err() {
                    break;
                }
            }
            Some(pb::client_frame::Frame::Unsubscribe(u)) => {
                if let Some(h) = subs.remove(&u.id) {
                    h.abort();
                }
            }
            Some(pb::client_frame::Frame::Ack(_)) | None => {}
            Some(pb::client_frame::Frame::Subscribe(s)) => {
                if subs.len() >= MAX_SUBS && !subs.contains_key(&s.id) {
                    let _ = tx.try_send(error(&s.id, 429, "too many subscriptions on one line"));
                    continue;
                }
                match subscribe(&ctx, &s, ip, tx.clone(), web_session) {
                    Ok(h) => {
                        if let Some(old) = subs.insert(s.id.clone(), h) {
                            old.abort();
                        }
                    }
                    Err((code, m)) => {
                        let _ = tx.try_send(error(&s.id, code, m));
                    }
                }
            }
        }
        if tx.is_closed() {
            break;
        }
    }
    for (_, h) in subs {
        h.abort();
    }
    drop(tx);
    let _ = writer.await;
}

/// Starts forwarding one subscription into the line. A full line buffer closes the whole line (slow screen).
fn subscribe(
    ctx: &Arc<WsCtx>,
    s: &pb::Subscribe,
    ip: IpAddr,
    tx: mpsc::Sender<Message>,
    web_session: bool,
) -> Result<JoinHandle<()>, (i32, &'static str)> {
    let grant = if s.ticket.is_empty() && web_session {
        Grant::Flow { topics: vec!["flow.*".into()] }
    } else {
        ctx.grant(&s.ticket).ok_or((401, "ticket"))?
    };
    let sub = s.id.clone();
    match grant {
        Grant::Pos { shop, person } => {
            let topic = if s.topic.is_empty() { ctx.live_topic.clone() } else { s.topic.clone() };
            if topic != ctx.live_topic || (!s.key.is_empty() && s.key != shop) {
                return Err((403, "this ticket is for its own shop's live line"));
            }
            let resume = if s.after == 0 { Resume::New } else { Resume::After(s.after) };
            let mut line = ctx
                .hub
                .subscribe_from(Subscribe { topic: topic.clone(), key: shop.clone(), audience: Some(person), after: s.after, ip }, resume)
                .map_err(|r| match r {
                    radiance_flow_events::Refusal::Full => (503, "full"),
                    radiance_flow_events::Refusal::PerAudience => (429, "too many lines for this person"),
                })?;
            let _ = tx.try_send(frame(pb::server_frame::Frame::Hello(pb::ServerHello {
                version: ctx.version.clone(),
                heartbeat_ms: HEARTBEAT_MS,
                subscribed: sub.clone(),
                resumed_from: s.after,
            })));
            Ok(tokio::spawn(async move {
                while let Some(ev) = line.recv().await {
                    let e = pb::Event {
                        topic: topic.clone(),
                        key: shop.clone(),
                        offset: ev.offset,
                        r#type: ev.kind,
                        payload: ev.payload.to_vec(),
                        content_type: "application/json".into(),
                        at: ev.at_ms,
                        audience: ev.audience,
                        ..Default::default()
                    };
                    let m = frame(pb::server_frame::Frame::Event(pb::LiveEvent { sub: sub.clone(), event: Some(e) }));
                    if tx.try_send(m).is_err() {
                        // slow or gone: drop the line; the screen reconnects and resumes by offset
                        let _ = tx.try_send(Message::Close(None));
                        return;
                    }
                }
            }))
        }
        Grant::Flow { topics } => {
            let topic = s.topic.clone();
            if !topics.iter().any(|t| crate::auth::glob(t, &topic)) {
                return Err((403, "topic not in this ticket"));
            }
            let _ = tx.try_send(frame(pb::server_frame::Frame::Hello(pb::ServerHello {
                version: ctx.version.clone(),
                heartbeat_ms: HEARTBEAT_MS,
                subscribed: sub.clone(),
                resumed_from: s.after,
            })));
            if topic.starts_with("flow.") {
                let mut rx = ctx.engine.subscribe_watch();
                Ok(tokio::spawn(async move {
                    loop {
                        match rx.recv().await {
                            Ok(w) => {
                                if !crate::auth::glob(&topic, &w.topic) {
                                    continue;
                                }
                                let e = pb::Event {
                                    topic: w.topic,
                                    r#type: w.kind,
                                    payload: serde_json::to_vec(&*w.payload).unwrap_or_default(),
                                    content_type: "application/json".into(),
                                    at: w.at,
                                    ..Default::default()
                                };
                                let m = frame(pb::server_frame::Frame::Event(pb::LiveEvent { sub: sub.clone(), event: Some(e) }));
                                if tx.try_send(m).is_err() {
                                    let _ = tx.try_send(Message::Close(None));
                                    return;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        }
                    }
                }))
            } else {
                let engine = Arc::clone(&ctx.engine);
                let req = pb::SubscribeRequest { topic, key: s.key.clone(), after: s.after, audience: String::new() };
                Ok(tokio::spawn(async move {
                    let (etx, mut erx) = mpsc::channel(256);
                    tokio::spawn(crate::grpc::durable_feed(engine, req, etx));
                    while let Some(Ok(e)) = erx.recv().await {
                        let m = frame(pb::server_frame::Frame::Event(pb::LiveEvent { sub: sub.clone(), event: Some(e) }));
                        if tx.try_send(m).is_err() {
                            let _ = tx.try_send(Message::Close(None));
                            return;
                        }
                    }
                }))
            }
        }
    }
}

#[cfg(test)]
mod ticket_scope_tests {
    use super::ticket_topics_ok;

    fn v(x: &[&str]) -> Vec<String> {
        x.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn app_tickets_stay_in_their_own_topics() {
        assert!(ticket_topics_ok("826", &v(&["826.queue.branch.1", "826.customer.7"])));
        assert!(ticket_topics_ok("826", &v(&["826.*"])));
        assert!(!ticket_topics_ok("826", &v(&["826.queue.branch.1", "pos.live"])));
        assert!(!ticket_topics_ok("826", &v(&["flow.*"])));
        assert!(!ticket_topics_ok("826", &v(&["*"])));
        assert!(!ticket_topics_ok("826", &v(&["8260.x"])));
        assert!(!ticket_topics_ok("826", &v(&["826."])));
        assert!(!ticket_topics_ok("826", &v(&[])));
        assert!(ticket_topics_ok("admin", &v(&["flow.*", "pos.live"])));
    }
}
