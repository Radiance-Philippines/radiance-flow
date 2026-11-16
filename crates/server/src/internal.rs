//! Flow's own runner (queue "flow"): outbound webhooks, delivered as jobs so they retry. Signed like Radiance
//! Store's: `X-Radiance-Signature: sha256=<hex HMAC of "<timestamp>.<body>">` and `X-Radiance-Timestamp`.
use std::sync::Arc;
use std::time::Duration;

use radiance_flow_core::{DELIVER_JOB, Engine, pb, pb::server_message::Msg};
use ring::hmac;
use tokio::sync::mpsc;

pub async fn start(engine: Arc<Engine>) -> Result<(), String> {
    let id = engine.ensure_internal_runner("flow", &["flow"], 8).await.map_err(|e| e.to_string())?;
    let http = reqwest::Client::builder()
        .user_agent(concat!("radiance-flow/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let (tx, mut rx) = mpsc::channel::<pb::ServerMessage>(64);
    let hello = pb::Hello { version: env!("CARGO_PKG_VERSION").into(), host: "flow".into(), capacity: 8, job_names: vec![DELIVER_JOB.into()], ..Default::default() };
    engine.connect_runner(id, &hello, tx, "flow").map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if let Some(Msg::Assign(a)) = m.msg {
                let (engine, http) = (Arc::clone(&engine), http.clone());
                tokio::spawn(async move {
                    let req = deliver(&engine, &http, &a).await;
                    if let Err(e) = engine.complete(&req).await {
                        tracing::warn!("outbound: {e}");
                    }
                });
            }
        }
    });
    Ok(())
}

async fn deliver(engine: &Arc<Engine>, http: &reqwest::Client, a: &pb::Assignment) -> pb::CompleteRequest {
    let job = a.job.clone().unwrap_or_default();
    let mut out = pb::CompleteRequest { job_id: job.id.clone(), lease: a.lease.clone(), ..Default::default() };
    let spec = job.spec.unwrap_or_default();
    if spec.name != DELIVER_JOB {
        out.error = format!("the flow runner does not run {}", spec.name);
        out.no_retry = true;
        return out;
    }
    let v: serde_json::Value = serde_json::from_slice(&spec.payload).unwrap_or_default();
    let target = v.get("outbound").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let Ok((url, secret)) = engine.outbound_target(&target).await else {
        out.error = "the outbound webhook was removed".into();
        out.no_retry = true;
        return out;
    };
    let body = serde_json::json!({"event": v.get("event"), "delivery": job.id, "at": v.get("at"), "data": v.get("data")}).to_string();
    let ts = (engine.now() / 1000).to_string();
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let sig = hex::encode(hmac::sign(&key, format!("{ts}.{body}").as_bytes()).as_ref());
    let event = v.get("event").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let res = http
        .post(&url)
        .header("Content-Type", "application/json")
        .header("X-Radiance-Signature", format!("sha256={sig}"))
        .header("X-Radiance-Timestamp", &ts)
        .header("X-Radiance-Event", &event)
        .header("X-Radiance-Delivery", &job.id)
        .body(body)
        .send()
        .await;
    let (status, outcome) = match res {
        Ok(r) if r.status().is_success() => {
            out.ok = true;
            (i32::from(r.status().as_u16()), "delivered".to_string())
        }
        Ok(r) => {
            let s = r.status().as_u16();
            out.error = format!("HTTP {s}");
            out.no_retry = (400..500).contains(&s) && s != 408 && s != 429;
            (i32::from(s), "failed".to_string())
        }
        Err(e) => {
            out.error = format!("{e}");
            (0, "failed".to_string())
        }
    };
    let _ = engine.record_delivery(&target, true, status, &outcome, &job.id, &job.id).await;
    out
}
