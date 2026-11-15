#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines)]
mod common;

use std::sync::Arc;

use common::*;
use radiance_flow_core::pb::{self, JobState};
use radiance_flow_core::{Engine, Error, ManualClock};

fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(T0))
}

#[tokio::test]
async fn dispatch_lease_complete_keeps_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 2).await;
    let job = dispatch(&e, spec("demo.a")).await;
    assert_eq!(job.state, JobState::Pending as i32);
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].attempt, 1);
    let id = job.id.clone();
    let r = e
        .complete(&pb::CompleteRequest {
            job_id: id.clone(),
            lease: a[0].lease.clone(),
            ok: true,
            outputs: [("sha".to_string(), "abc".to_string())].into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(r.accepted);
    let d = e.get_job(&id).await.unwrap();
    let j = d.job.unwrap();
    assert_eq!(j.state, JobState::Completed as i32);
    assert_eq!(j.outputs.get("sha").map(String::as_str), Some("abc"));
    assert_eq!(d.attempts.len(), 1);
    assert_eq!(d.attempts[0].state, pb::AttemptState::Succeeded as i32);
    // a second answer with the same lease is refused
    assert!(!complete(&e, &a[0], true).await.accepted);
}

#[tokio::test]
async fn retries_with_backoff_then_fails_with_an_alert() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 1).await;
    let mut s = spec("demo.flaky");
    s.max_attempts = 3;
    s.backoff_s = vec![10, 60];
    let job = dispatch(&e, s).await;
    for (n, wait) in [(1, 10_000), (2, 60_000)] {
        e.pump_now().await;
        let a = line.assignments();
        assert_eq!(a.len(), 1, "attempt {n}");
        assert_eq!(a[0].attempt, n);
        assert!(complete(&e, &a[0], false).await.accepted);
        assert_eq!(state(&e, &job.id).await, JobState::Retrying);
        let j = e.get_job(&job.id).await.unwrap().job.unwrap();
        assert_eq!(j.next_try_at, c.now_ms_for_test() + wait);
        // not before the backoff
        c.advance(wait - 1);
        e.tick().await;
        e.pump_now().await;
        assert!(line.assignments().is_empty());
        c.advance(1);
        e.tick().await;
    }
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a[0].attempt, 3);
    complete(&e, &a[0], false).await;
    assert_eq!(state(&e, &job.id).await, JobState::Failed);
    let alerts = e.alerts(pb::AlertsRequest { open_only: true, page: None }).await.unwrap();
    assert!(alerts.alerts.iter().any(|a| a.kind == "job.failed" && a.subject == "demo.flaky"));
}

trait NowForTest {
    fn now_ms_for_test(&self) -> i64;
}
impl NowForTest for ManualClock {
    fn now_ms_for_test(&self) -> i64 {
        radiance_flow_core::Clock::now_ms(self)
    }
}

#[tokio::test]
async fn a_lost_lease_retries_and_the_old_attempt_is_fenced() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 1).await;
    let job = dispatch(&e, spec("demo.slow")).await;
    e.pump_now().await;
    let first = line.assignments().remove(0);
    // no heartbeat for longer than the lease TTL
    c.advance(30_001);
    e.tick().await;
    assert_eq!(state(&e, &job.id).await, JobState::Retrying);
    let d = e.get_job(&job.id).await.unwrap();
    assert_eq!(d.attempts[0].state, pb::AttemptState::Lost as i32);
    // the runner is told to stop it
    assert_eq!(line.cancels().len(), 1);
    // the old attempt answers late: refused
    let late = complete(&e, &first, true).await;
    assert!(!late.accepted);
    assert_eq!(late.reason, "fenced");
    c.advance(10_000);
    e.tick().await;
    e.pump_now().await;
    let second = line.assignments().remove(0);
    assert!(second.fence > first.fence);
    assert_eq!(second.attempt, 2);
    assert!(complete(&e, &second, true).await.accepted);
    assert_eq!(state(&e, &job.id).await, JobState::Completed);
}

#[tokio::test]
async fn heartbeats_keep_a_lease_and_the_timeout_still_ends_it() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 1).await;
    let mut s = spec("demo.long");
    s.timeout_s = 100;
    let job = dispatch(&e, s).await;
    e.pump_now().await;
    let a = line.assignments().remove(0);
    let held = vec![pb::LeaseRef { job_id: job.id.clone(), lease: a.lease.clone() }];
    for _ in 0..4 {
        c.advance(20_000);
        assert!(e.heartbeat(line.id, &held, None).is_empty());
        e.tick().await;
        assert_eq!(state(&e, &job.id).await, JobState::Running);
    }
    c.advance(20_001);
    e.heartbeat(line.id, &held, None);
    e.tick().await;
    let d = e.get_job(&job.id).await.unwrap();
    assert_eq!(d.attempts[0].state, pb::AttemptState::TimedOut as i32);
    // a heartbeat for a lease Flow no longer honours comes back as lost
    assert_eq!(e.heartbeat(line.id, &held, None).len(), 1);
}

#[tokio::test]
async fn unique_keys_and_request_ids_deduplicate() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    let mut s = spec("demo.unique");
    s.unique_key = "shop-a".into();
    let a = e.dispatch("x", pb::DispatchRequest { spec: Some(s.clone()), request_id: String::new() }).await.unwrap();
    let b = e.dispatch("x", pb::DispatchRequest { spec: Some(s.clone()), request_id: String::new() }).await.unwrap();
    assert!(!a.deduplicated && b.deduplicated);
    assert_eq!(a.job.as_ref().unwrap().id, b.job.as_ref().unwrap().id);
    let r1 = e.dispatch("x", pb::DispatchRequest { spec: Some(spec("demo.r")), request_id: "req-1".into() }).await.unwrap();
    let r2 = e.dispatch("x", pb::DispatchRequest { spec: Some(spec("demo.r")), request_id: "req-1".into() }).await.unwrap();
    let r3 = e.dispatch("y", pb::DispatchRequest { spec: Some(spec("demo.r")), request_id: "req-1".into() }).await.unwrap();
    assert!(r2.deduplicated && !r3.deduplicated);
    assert_eq!(r1.job.unwrap().id, r2.job.unwrap().id);
    // finished: the key is free again
    e.pump_now().await;
    for a in line.assignments() {
        complete(&e, &a, true).await;
    }
    let c2 = e.dispatch("x", pb::DispatchRequest { spec: Some(s), request_id: String::new() }).await.unwrap();
    assert!(!c2.deduplicated);
}

#[tokio::test]
async fn a_checkpoint_comes_back_to_the_next_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 1).await;
    let job = dispatch(&e, spec("demo.steps")).await;
    e.pump_now().await;
    let a = line.assignments().remove(0);
    e.checkpoint(&job.id, &a.lease, b"shop-17".to_vec()).await.unwrap();
    complete(&e, &a, false).await;
    c.advance(10_000);
    e.tick().await;
    e.pump_now().await;
    let b = line.assignments().remove(0);
    assert_eq!(b.job.unwrap().checkpoint, b"shop-17");
    // a checkpoint from the old lease is refused
    assert!(matches!(e.checkpoint(&job.id, &a.lease, b"x".to_vec()).await, Err(Error::Precondition(_))));
}

#[tokio::test]
async fn after_a_crash_every_job_comes_back_and_running_ones_get_one_lease() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let (ids, held, runner_id) = {
        let e = open(dir.path(), &c);
        let mut line = runner(&e, "t", &["default"], 1).await;
        let mut ids = Vec::new();
        for i in 0..3 {
            ids.push(dispatch(&e, spec(&format!("demo.c{i}"))).await.id);
        }
        e.pump_now().await;
        let a = line.assignments().remove(0);
        // crash: no shutdown
        (ids, a, line.id)
    };
    let e = open(dir.path(), &c);
    let running = held.job.as_ref().unwrap().id.clone();
    assert_eq!(state(&e, &running).await, JobState::Running);
    // the runner reconnects holding its lease, then answers
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let hello = pb::Hello { held: vec![pb::LeaseRef { job_id: running.clone(), lease: held.lease.clone() }], ..Default::default() };
    e.connect_runner(runner_id, &hello, tx, "127.0.0.1").unwrap();
    c.advance(20_000);
    e.tick().await;
    assert_eq!(state(&e, &running).await, JobState::Running);
    assert!(complete(&e, &held, true).await.accepted);
    // the other two still run, one after the other
    let mut done = 1;
    for _ in 0..2 {
        e.pump_now().await;
        let mut got = Vec::new();
        while let Ok(m) = rx.try_recv() {
            if let Some(pb::server_message::Msg::Assign(a)) = m.msg {
                got.push(a);
            }
        }
        assert_eq!(got.len(), 1);
        assert!(complete(&e, &got[0], true).await.accepted);
        done += 1;
    }
    assert_eq!(done, 3);
    for id in ids {
        assert_eq!(state(&e, &id).await, JobState::Completed);
    }
}

#[tokio::test]
async fn after_a_crash_a_silent_running_job_is_lost_after_one_lease() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let running = {
        let e = open(dir.path(), &c);
        let mut line = runner(&e, "t", &["default"], 1).await;
        dispatch(&e, spec("demo.gone")).await;
        e.pump_now().await;
        line.assignments().remove(0).job.unwrap().id
    };
    c.advance(120_000); // Flow was down for 2 minutes
    let e = open(dir.path(), &c);
    e.tick().await;
    assert_eq!(state(&e, &running).await, JobState::Running, "one full lease first");
    c.advance(30_001);
    e.tick().await;
    assert_eq!(state(&e, &running).await, JobState::Retrying);
}

#[tokio::test]
async fn cancel_pending_and_running() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 1).await;
    let a = dispatch(&e, spec("demo.a")).await;
    let b = dispatch(&e, spec("demo.b")).await;
    e.pump_now().await;
    let run = line.assignments().remove(0);
    assert_eq!(run.job.as_ref().unwrap().id, a.id);
    e.cancel_job(&b.id, "owner").await.unwrap();
    assert_eq!(state(&e, &b.id).await, JobState::Cancelled);
    e.cancel_job(&a.id, "owner").await.unwrap();
    assert_eq!(line.cancels().len(), 1);
    // the runner stops and answers: the job ends cancelled, not failed, and is not retried
    complete(&e, &run, false).await;
    assert_eq!(state(&e, &a.id).await, JobState::Cancelled);
    // retry from the admin
    e.retry_job(&a.id, "owner").await.unwrap();
    e.pump_now().await;
    assert_eq!(line.assignments().len(), 1);
    assert!(matches!(e.delete_job(&a.id, "owner").await, Err(Error::Precondition(_))));
    e.delete_job(&b.id, "owner").await.unwrap();
    assert!(e.get_job(&b.id).await.is_err());
}

#[tokio::test]
async fn queue_pause_and_concurrency() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["q"], 4).await;
    e.put_queue(pb::QueueSettings { name: "q".into(), paused: true, ..Default::default() }, "owner").await.unwrap();
    for _ in 0..3 {
        let mut s = spec("demo.q");
        s.queue = "q".into();
        dispatch(&e, s).await;
    }
    e.pump_now().await;
    assert!(line.assignments().is_empty());
    e.put_queue(pb::QueueSettings { name: "q".into(), concurrency: 1, ..Default::default() }, "owner").await.unwrap();
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a.len(), 1);
    complete(&e, &a[0], true).await;
    e.pump_now().await;
    assert_eq!(line.assignments().len(), 1);
    let q = e.queue_stats().into_iter().find(|q| q.name == "q").unwrap();
    assert_eq!((q.pending, q.running), (1, 1));
}

#[tokio::test]
async fn labels_heavy_jobs_and_drain() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    let mut s = spec("demo.ribs");
    s.runs_on = vec!["ribs02".into()];
    dispatch(&e, s).await;
    e.pump_now().await;
    assert!(line.assignments().is_empty(), "the runner lacks the ribs02 label");
    for _ in 0..2 {
        let mut h = spec("demo.heavy");
        h.heavy = true;
        dispatch(&e, h).await;
    }
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a.len(), 1, "one heavy job at a time");
    e.runner_action(&line.id.to_string(), pb::RunnerActionKind::Drain, "owner").await.unwrap();
    complete(&e, &a[0], true).await;
    e.pump_now().await;
    assert!(line.assignments().is_empty(), "a draining runner takes nothing new");
    e.runner_action(&line.id.to_string(), pb::RunnerActionKind::Resume, "owner").await.unwrap();
    e.pump_now().await;
    assert_eq!(line.assignments().len(), 1);
}

#[tokio::test]
async fn machine_runner_registration_approval_allow_list_and_removal() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let reg = e
        .create_registration(
            pb::CreateRegistrationRequest {
                kind: pb::RunnerKind::Machine as i32,
                name: "ribs02".into(),
                labels: vec!["ribs02".into(), "machine".into()],
                queues: vec!["ops".into()],
                capacity: 2,
                ..Default::default()
            },
            "http://100.115.18.3:50052",
            "owner",
        )
        .await
        .unwrap();
    assert!(reg.command.contains("--name ribs02") && !reg.command.contains(&reg.code));
    let r = e.register_runner(&pb::RegisterRequest { code: reg.code.clone(), host: "ribs02".into(), ..Default::default() }, "100.1.1.1").await.unwrap();
    assert_eq!(r.state, pb::RunnerState::Pending as i32);
    // the code works once
    assert!(e.register_runner(&pb::RegisterRequest { code: reg.code, ..Default::default() }, "x").await.is_err());
    let id = e.runner_for_token(&r.token).unwrap();
    let mut line = connect(&e, id, &["ribs.backup"]).await;
    for name in ["ribs.backup", "ribs.other"] {
        let mut s = spec(name);
        s.queue = "ops".into();
        s.runs_on = vec!["ribs02".into()];
        dispatch(&e, s).await;
    }
    e.pump_now().await;
    assert!(line.assignments().is_empty(), "waiting for approval");
    e.runner_action(&id.to_string(), pb::RunnerActionKind::Approve, "owner").await.unwrap();
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].job.as_ref().unwrap().spec.as_ref().unwrap().name, "ribs.backup", "only its allow-list");
    e.runner_action(&id.to_string(), pb::RunnerActionKind::Remove, "owner").await.unwrap();
    assert!(e.runner_for_token(&r.token).is_none(), "a removed runner's token is refused");
    let audit = e.audit_list(pb::AuditRequest::default()).await;
    assert!(audit.is_ok());
}

#[tokio::test]
async fn batches_run_then_and_finally_once() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 8).await;
    let b = e
        .create_batch(
            "test",
            pb::CreateBatchRequest {
                name: "import".into(),
                jobs: vec![spec("demo.part"), spec("demo.part")],
                then: Some(spec("demo.then")),
                finally: Some(spec("demo.finally")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    e.pump_now().await;
    for a in line.assignments() {
        complete(&e, &a, true).await;
    }
    e.follow_ups_now().await;
    e.follow_ups_now().await;
    e.pump_now().await;
    let names: Vec<String> = line.assignments().into_iter().map(|a| a.job.unwrap().spec.unwrap().name).collect();
    assert!(names.contains(&"demo.then".to_string()) && names.contains(&"demo.finally".to_string()), "{names:?}");
    let got = e.get_batch(&b.id).await.unwrap();
    assert_eq!((got.completed, got.pending), (2, 0));
    assert!(got.finished_at > 0);
}

#[tokio::test]
async fn durable_events_fan_out_once_per_event() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 8).await;
    let mut notify = spec("posv3.notify");
    notify.payload.clear();
    e.put_subscription(
        "posv3",
        pb::Subscription {
            topic: "shop.sale".into(),
            target: Some(pb::subscription::Target::Job(notify)),
            enabled: true,
            ..Default::default()
        },
        "owner",
    )
    .await
    .unwrap();
    let ev = pb::Event { topic: "shop.sale".into(), key: "demo".into(), r#type: "sale".into(), payload: br#"{"total":5}"#.to_vec(), dedupe: "e1".into(), ..Default::default() };
    let r1 = e.publish("posv3", ev.clone()).await.unwrap();
    let r2 = e.publish("posv3", ev).await.unwrap();
    assert!(!r1.duplicate && r2.duplicate);
    assert_eq!(r1.offset, r2.offset);
    e.pump_now().await;
    let a = line.assignments();
    assert_eq!(a.len(), 1);
    let payload: serde_json::Value = serde_json::from_slice(&a[0].job.as_ref().unwrap().spec.as_ref().unwrap().payload).unwrap();
    assert_eq!(payload["payload"]["total"], 5);
    assert_eq!(payload["topic"], "shop.sale");
    let back = e.read_events("shop.sale", "", 0, 10).await.unwrap();
    assert_eq!(back.len(), 1);
}

#[tokio::test]
async fn an_engine_with_no_work_shuts_down_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e: Arc<Engine> = open(dir.path(), &c);
    e.shutdown().await;
}
