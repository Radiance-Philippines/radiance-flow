#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{State, assignment, serve};
use futures_util::future::BoxFuture;
use radiance_flow_client::proto::v1::{CancelJob, JobSpec, server_message};
use radiance_flow_client::{Client, Handler, JobCtx, JobResult, Runner, RunnerOptions};
use tokio::sync::Notify;

fn opts(capacity: usize) -> RunnerOptions {
    RunnerOptions {
        job_names: vec!["app.job".into()],
        capacity,
        version: "9.9.9".into(),
        host: "test-host".into(),
        ..Default::default()
    }
}

fn handler<F, Fut>(f: F) -> Handler
where
    F: Fn(JobCtx) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = JobResult> + Send + 'static,
{
    Arc::new(move |ctx| -> BoxFuture<'static, JobResult> { Box::pin(f(ctx)) })
}

struct Setup {
    state: Arc<State>,
    client: Client,
    _dir: tempfile::TempDir,
}

async fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let state = State::new();
    let url = serve(&state, &dir.path().join("flow.sock"));
    let client = Client::connect(&url, Some("runner-token".into())).await.unwrap();
    Setup { state, client, _dir: dir }
}

#[tokio::test]
async fn hello_heartbeat_log_checkpoint_output_result() {
    let s = setup().await;
    s.state.assign(assignment("01J1", "app.job", "lease-1", 7));
    let seen = Arc::new(parking_lot::Mutex::new(None));
    let seen2 = Arc::clone(&seen);
    let h = handler(move |ctx| {
        let seen = Arc::clone(&seen2);
        async move {
            *seen.lock() = Some((ctx.job().id.clone(), ctx.lease().to_string(), ctx.fence(), ctx.attempt()));
            ctx.log("hello log");
            ctx.output("a", "1");
            ctx.set_checkpoint(b"cp-1".to_vec()).await.unwrap();
            // stay alive for a couple of heartbeats
            tokio::time::sleep(Duration::from_millis(350)).await;
            JobResult::Ok(HashMap::from([("b".to_string(), "2".to_string())]))
        }
    });
    let task = tokio::spawn(Runner::new(s.client.clone(), opts(2)).run(h));

    s.state.wait("the result", |st| !st.results().is_empty()).await;
    let hello = &s.state.hellos()[0];
    assert_eq!(hello.job_names, vec!["app.job"]);
    assert_eq!(hello.capacity, 2);
    assert_eq!(hello.version, "9.9.9");
    assert_eq!(hello.host, "test-host");
    assert!(hello.held.is_empty());
    assert!(s.state.tokens.lock().iter().all(|t| t == "Bearer runner-token"));
    assert_eq!(seen.lock().clone().unwrap(), ("01J1".to_string(), "lease-1".to_string(), 7, 1));
    assert!(s.state.heartbeats() >= 1, "no heartbeat");
    let hb_held = s.state.msgs().into_iter().find_map(|m| match m {
        radiance_flow_client::proto::v1::worker_message::Msg::Heartbeat(h) if !h.held.is_empty() => Some(h.held),
        _ => None,
    });
    assert_eq!(hb_held.unwrap()[0].lease, "lease-1");
    assert_eq!(s.state.logs(), b"hello log\n");
    assert_eq!(s.state.checkpoints(), vec![b"cp-1".to_vec()]);
    let r = &s.state.results()[0];
    assert!(r.ok && !r.no_retry);
    assert_eq!((r.job_id.as_str(), r.lease.as_str()), ("01J1", "lease-1"));
    assert_eq!(r.outputs.get("a").map(String::as_str), Some("1"));
    assert_eq!(r.outputs.get("b").map(String::as_str), Some("2"));
    task.abort();
}

#[tokio::test]
async fn retry_and_fail_results() {
    let s = setup().await;
    s.state.assign(assignment("01R", "app.job", "l-retry", 1));
    s.state.assign(assignment("01F", "app.job", "l-fail", 2));
    let h = handler(|ctx| async move {
        if ctx.job().id == "01R" { JobResult::Retry("try again".into()) } else { JobResult::Fail("bad input".into(), true) }
    });
    let task = tokio::spawn(Runner::new(s.client.clone(), opts(2)).run(h));
    s.state.wait("two results", |st| st.results().len() == 2).await;
    let results = s.state.results();
    let r = results.iter().find(|r| r.job_id == "01R").unwrap();
    assert!(!r.ok && !r.no_retry && r.error == "try again");
    let f = results.iter().find(|r| r.job_id == "01F").unwrap();
    assert!(!f.ok && f.no_retry && f.error == "bad input");
    task.abort();
}

#[tokio::test]
async fn fenced_result_is_logged_never_retried() {
    let s = setup().await;
    s.state.fenced.store(true, Ordering::SeqCst);
    s.state.assign(assignment("01X", "app.job", "l-x", 3));
    let h = handler(|_| async { JobResult::Ok(HashMap::new()) });
    let task = tokio::spawn(Runner::new(s.client.clone(), opts(1)).run(h));
    s.state.wait("the result", |st| !st.results().is_empty()).await;
    // Let the ack arrive, then drop the stream: a fenced result must not be sent again, nor held.
    tokio::time::sleep(Duration::from_millis(300)).await;
    s.state.disconnect();
    s.state.wait("a second Hello", |st| st.hellos().len() >= 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.state.results().len(), 1, "a fenced result was sent again");
    assert!(s.state.hellos()[1].held.is_empty());
    task.abort();
}

#[tokio::test]
async fn reconnect_hellos_with_held_leases_and_delivers_the_result_once() {
    let s = setup().await;
    s.state.assign(assignment("01H", "app.job", "l-held", 5));
    let release = Arc::new(Notify::new());
    let rel = Arc::clone(&release);
    let starts = Arc::new(AtomicUsize::new(0));
    let st2 = Arc::clone(&starts);
    let h = handler(move |_| {
        let rel = Arc::clone(&rel);
        let starts = Arc::clone(&st2);
        async move {
            starts.fetch_add(1, Ordering::SeqCst);
            rel.notified().await;
            JobResult::Ok(HashMap::new())
        }
    });
    let task = tokio::spawn(Runner::new(s.client.clone(), opts(1)).run(h));
    s.state.wait("job start", |_| starts.load(Ordering::SeqCst) == 1).await;
    s.state.disconnect();
    // backoff is 1 s, then a new stream with a new Hello
    s.state.wait("a second Hello", |st| st.hellos().len() >= 2).await;
    let held = &s.state.hellos()[1].held;
    assert_eq!(held.len(), 1);
    assert_eq!((held[0].job_id.as_str(), held[0].lease.as_str()), ("01H", "l-held"));
    release.notify_one();
    s.state.wait("the result", |st| !st.results().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.state.results().len(), 1);
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    task.abort();
}

#[tokio::test]
async fn result_finished_while_disconnected_is_sent_after_reconnect() {
    let s = setup().await;
    s.state.assign(assignment("01D", "app.job", "l-d", 5));
    let release = Arc::new(Notify::new());
    let rel = Arc::clone(&release);
    let h = handler(move |_| {
        let rel = Arc::clone(&rel);
        async move {
            rel.notified().await;
            JobResult::Ok(HashMap::from([("k".to_string(), "v".to_string())]))
        }
    });
    let task = tokio::spawn(Runner::new(s.client.clone(), opts(1)).run(h));
    s.state.wait("hello", |st| !st.hellos().is_empty()).await;
    s.state.wait("connection", |st| st.heartbeats() >= 1).await;
    s.state.disconnect();
    tokio::time::sleep(Duration::from_millis(200)).await;
    release.notify_one(); // finishes while there is no stream
    s.state.wait("the result on the new stream", |st| !st.results().is_empty()).await;
    assert!(s.state.hellos().len() >= 2);
    assert_eq!(s.state.results()[0].outputs.get("k").map(String::as_str), Some("v"));
    task.abort();
}

#[tokio::test]
async fn cancel_reaches_the_handler() {
    let s = setup().await;
    s.state.assign(assignment("01C", "app.job", "l-c", 1));
    let h = handler(|ctx| async move {
        ctx.cancelled().await;
        JobResult::Fail("cancelled".into(), true)
    });
    let task = tokio::spawn(Runner::new(s.client.clone(), opts(1)).run(h));
    s.state.wait("heartbeat with the held lease", |st| st.heartbeats() >= 1).await;
    s.state
        .push(server_message::Msg::Cancel(CancelJob { job_id: "01C".into(), lease: "l-c".into(), reason: "test".into() }))
        .await;
    s.state.wait("the result", |st| !st.results().is_empty()).await;
    assert_eq!(s.state.results()[0].error, "cancelled");
    task.abort();
}

#[tokio::test]
async fn capacity_limits_concurrency() {
    let s = setup().await;
    for i in 0..4 {
        s.state.assign(assignment(&format!("01K{i}"), "app.job", &format!("l-{i}"), i + 1));
    }
    let now = Arc::new(AtomicUsize::new(0));
    let max = Arc::new(AtomicUsize::new(0));
    let (n2, m2) = (Arc::clone(&now), Arc::clone(&max));
    let h = handler(move |_| {
        let (now, max) = (Arc::clone(&n2), Arc::clone(&m2));
        async move {
            let c = now.fetch_add(1, Ordering::SeqCst) + 1;
            max.fetch_max(c, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(100)).await;
            now.fetch_sub(1, Ordering::SeqCst);
            JobResult::Ok(HashMap::new())
        }
    });
    let task = tokio::spawn(Runner::new(s.client.clone(), opts(2)).run(h));
    s.state.wait("four results", |st| st.results().len() == 4).await;
    assert_eq!(max.load(Ordering::SeqCst), 2);
    task.abort();
}

#[tokio::test]
async fn shutdown_drains_then_returns() {
    let s = setup().await;
    s.state.assign(assignment("01S", "app.job", "l-s", 1));
    let h = handler(|_| async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        JobResult::Ok(HashMap::new())
    });
    let stop = Arc::new(Notify::new());
    let stop2 = Arc::clone(&stop);
    let task = tokio::spawn(
        Runner::new(s.client.clone(), opts(1)).run_until(h, async move { stop2.notified().await }, Duration::from_secs(10)),
    );
    s.state.wait("heartbeat", |st| st.heartbeats() >= 1).await;
    stop.notify_one();
    // the running job finishes and is acknowledged, then run_until returns
    tokio::time::timeout(Duration::from_secs(10), task).await.unwrap().unwrap();
    assert_eq!(s.state.results().len(), 1);
    assert!(s.state.results()[0].ok);
}

#[tokio::test]
async fn shutdown_cancels_after_the_drain_time() {
    let s = setup().await;
    s.state.assign(assignment("01T", "app.job", "l-t", 1));
    let h = handler(|ctx| async move {
        ctx.cancelled().await;
        JobResult::Retry("stopped".into())
    });
    let stop = Arc::new(Notify::new());
    let stop2 = Arc::clone(&stop);
    let task = tokio::spawn(
        Runner::new(s.client.clone(), opts(1)).run_until(h, async move { stop2.notified().await }, Duration::from_millis(300)),
    );
    s.state.wait("heartbeat", |st| st.heartbeats() >= 1).await;
    stop.notify_one();
    tokio::time::timeout(Duration::from_secs(10), task).await.unwrap().unwrap();
    assert_eq!(s.state.results()[0].error, "stopped");
}

#[tokio::test]
async fn dispatch_and_publish() {
    let s = setup().await;
    let job = s
        .client
        .dispatch(JobSpec { name: "ribs.backup".into(), queue: "ops".into(), ..Default::default() })
        .await
        .unwrap();
    assert_eq!(job.id, "01HJOB");
    assert_eq!(s.state.dispatched.lock()[0].0.queue, "ops");
    let offset = s.client.publish("music.plays", "shop-1", "played", br#"{"a":1}"#.to_vec()).await.unwrap();
    assert_eq!(offset, 42);
    let ev = s.state.published.lock()[0].clone();
    assert_eq!((ev.topic.as_str(), ev.key.as_str(), ev.r#type.as_str()), ("music.plays", "shop-1", "played"));
    assert_eq!(ev.payload, br#"{"a":1}"#);
    assert_eq!(ev.content_type, "application/json");
    assert!(s.state.tokens.lock().iter().any(|t| t == "Bearer runner-token"));
}

#[tokio::test]
async fn connect_to_nothing_fails_and_lazy_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("unix://{}", dir.path().join("none.sock").display());
    assert!(Client::connect(&url, None).await.is_err());
    assert!(Client::connect_lazy(&url, None).is_ok());
}
