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
    let alerts = e.alerts(pb::AlertsRequest { open_only: true, ..Default::default() }).await.unwrap();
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

fn coalesce_spec(key: &str) -> pb::JobSpec {
    let mut s = spec("demo.coalesce");
    s.unique_key = key.into();
    s.coalesce = true;
    s
}

async fn disp(e: &Arc<Engine>, s: &pb::JobSpec) -> (String, bool) {
    let r = e.dispatch("x", pb::DispatchRequest { spec: Some(s.clone()), request_id: String::new() }).await.unwrap();
    (r.job.unwrap().id, r.deduplicated)
}

#[tokio::test]
async fn coalesce_keeps_one_running_and_one_pending_and_serializes() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    let s = coalesce_spec("admin-tools");
    let (first, d1) = disp(&e, &s).await;
    assert!(!d1);
    // while the first is only pending, a repeat still returns it
    assert_eq!(disp(&e, &s).await, (first.clone(), true));
    e.pump_now().await;
    let a1 = line.assignments();
    assert_eq!(a1.len(), 1);
    // running now: one new pending follow-up, then the third dispatch dedupes to it
    let (second, d2) = disp(&e, &s).await;
    assert!(!d2 && second != first);
    assert_eq!(disp(&e, &s).await, (second.clone(), true));
    assert_eq!(state(&e, &second).await, JobState::Pending);
    // the follow-up does not start while the first runs, even with a free slot
    e.pump_now().await;
    assert!(line.assignments().is_empty());
    assert!(complete(&e, &a1[0], true).await.accepted);
    e.pump_now().await;
    let a2 = line.assignments();
    assert_eq!(a2.len(), 1);
    assert_eq!(a2[0].job.as_ref().unwrap().id, second);
    // the follow-up now holds the key and is running: a new dispatch makes another follow-up
    let (third, d3) = disp(&e, &s).await;
    assert!(!d3 && third != second);
    assert!(complete(&e, &a2[0], true).await.accepted);
    e.pump_now().await;
    let a3 = line.assignments();
    assert_eq!(a3[0].job.as_ref().unwrap().id, third);
    assert!(complete(&e, &a3[0], true).await.accepted);
    // all done: the key is free
    let (fourth, d4) = disp(&e, &s).await;
    assert!(!d4);
    assert_ne!(fourth, third);
}

#[tokio::test]
async fn coalesce_follow_up_starts_after_the_running_one_fails_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    let mut s = coalesce_spec("k");
    s.max_attempts = 2;
    s.backoff_s = vec![10];
    let (first, _) = disp(&e, &s).await;
    e.pump_now().await;
    let a1 = line.assignments().remove(0);
    let (second, _) = disp(&e, &s).await;
    // first attempt fails: it is retrying, still the holder, the follow-up keeps waiting
    complete(&e, &a1, false).await;
    assert_eq!(state(&e, &first).await, JobState::Retrying);
    e.pump_now().await;
    assert!(line.assignments().is_empty());
    assert_eq!(disp(&e, &s).await, (second.clone(), true));
    c.advance(10_000);
    e.tick().await;
    e.pump_now().await;
    let a2 = line.assignments();
    assert_eq!(a2.len(), 1);
    assert_eq!(a2[0].job.as_ref().unwrap().id, first);
    complete(&e, &a2[0], false).await;
    assert_eq!(state(&e, &first).await, JobState::Failed);
    e.pump_now().await;
    let a3 = line.assignments();
    assert_eq!(a3.len(), 1);
    assert_eq!(a3[0].job.as_ref().unwrap().id, second);
}

#[tokio::test]
async fn coalesce_follow_up_starts_when_the_running_one_is_cancelled_and_cancelling_it_drops_it() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    let s = coalesce_spec("k");
    let (first, _) = disp(&e, &s).await;
    e.pump_now().await;
    let a1 = line.assignments().remove(0);
    let (second, _) = disp(&e, &s).await;
    // cancelling the follow-up leaves the running job alone and frees the follow-up slot
    e.cancel_job(&second, "t").await.unwrap();
    assert_eq!(state(&e, &first).await, JobState::Running);
    let (third, d) = disp(&e, &s).await;
    assert!(!d && third != second);
    // cancelling the running job: the runner answers, the job ends cancelled and the follow-up starts
    e.cancel_job(&first, "t").await.unwrap();
    assert!(complete(&e, &a1, false).await.accepted);
    assert_eq!(state(&e, &first).await, JobState::Cancelled);
    e.pump_now().await;
    let a2 = line.assignments();
    assert_eq!(a2.len(), 1);
    assert_eq!(a2[0].job.as_ref().unwrap().id, third);
}

#[tokio::test]
async fn coalesce_pair_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let s = coalesce_spec("k");
    let (first, second, held, runner_id) = {
        let e = open(dir.path(), &c);
        let mut line = runner(&e, "t", &["default"], 4).await;
        let (first, _) = disp(&e, &s).await;
        e.pump_now().await;
        let a = line.assignments().remove(0);
        let (second, _) = disp(&e, &s).await;
        (first, second, a, line.id)
    };
    let e = open(dir.path(), &c);
    assert_eq!(state(&e, &first).await, JobState::Running);
    assert_eq!(state(&e, &second).await, JobState::Pending);
    // the follow-up is still held back, and a new dispatch still dedupes to it
    assert_eq!(disp(&e, &s).await, (second.clone(), true));
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let hello = pb::Hello { held: vec![pb::LeaseRef { job_id: first.clone(), lease: held.lease.clone() }], ..Default::default() };
    e.connect_runner(runner_id, &hello, tx, "127.0.0.1").unwrap();
    e.pump_now().await;
    let mut early = 0;
    while let Ok(m) = rx.try_recv() {
        if matches!(m.msg, Some(pb::server_message::Msg::Assign(_))) {
            early += 1;
        }
    }
    assert_eq!(early, 0, "the follow-up must wait for the running job after a restart");
    assert!(complete(&e, &held, true).await.accepted);
    e.pump_now().await;
    let mut got = Vec::new();
    while let Ok(m) = rx.try_recv() {
        if let Some(pb::server_message::Msg::Assign(a)) = m.msg {
            got.push(a);
        }
    }
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].job.as_ref().unwrap().id, second);
}

#[tokio::test]
async fn without_coalesce_a_second_dispatch_still_returns_the_running_job() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 4).await;
    let mut s = spec("demo.plain");
    s.unique_key = "k".into();
    let (first, _) = disp(&e, &s).await;
    e.pump_now().await;
    let a = line.assignments().remove(0);
    assert_eq!(disp(&e, &s).await, (first, true));
    assert!(complete(&e, &a, true).await.accepted);
    assert!(!disp(&e, &s).await.1);
}

/// Random dispatch / start / complete orders: never two running on one key, and a dispatch made after the last
/// start is always followed by a later run.
#[tokio::test]
async fn coalesce_random_orders_never_overlap_and_never_lose_a_wake_up() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut line = runner(&e, "t", &["default"], 8).await;
    let s = coalesce_spec("k");
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut running: Vec<pb::Assignment> = Vec::new();
    // a dispatch since the last start (a wake-up not yet covered by a started run)
    let mut uncovered = false;
    let mut started = 0usize;
    for _ in 0..300 {
        match next() % 3 {
            0 => {
                disp(&e, &s).await;
                uncovered = true;
            }
            1 => {
                e.pump_now().await;
                let got = line.assignments();
                if !got.is_empty() {
                    started += got.len();
                    uncovered = false;
                    running.extend(got);
                }
            }
            _ => {
                if let Some(a) = running.pop() {
                    assert!(complete(&e, &a, true).await.accepted);
                }
            }
        }
        assert!(running.len() <= 1, "two copies running at once");
    }
    // drain: finish what runs; a dispatch after the last start must produce another run
    loop {
        if let Some(a) = running.pop() {
            assert!(complete(&e, &a, true).await.accepted);
        }
        e.pump_now().await;
        let got = line.assignments();
        if got.is_empty() {
            break;
        }
        started += got.len();
        uncovered = false;
        running.extend(got);
        assert!(running.len() <= 1);
    }
    assert!(!uncovered, "a dispatch after the last start never ran");
    assert!(started > 0);
}

// ---- least-busy selection and the "Set up job" section (#19) ---------------------------------------------------

async fn two_runners(e: &Arc<Engine>, cap: i32) -> (Line, Line) {
    let a = runner(e, "ra", &["default"], cap).await;
    let b = runner(e, "rb", &["default"], cap).await;
    (a, b)
}

#[tokio::test]
async fn the_idle_runner_gets_the_job_not_the_busy_one() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path(), &clock());
    let mut a = runner(&e, "ra", &["default"], 4).await;
    for _ in 0..2 {
        dispatch(&e, spec("demo.a")).await;
    }
    e.pump_now().await;
    assert_eq!(a.assignments().len(), 2, "alone, the first runner takes both");
    let mut b = runner(&e, "rb", &["default"], 4).await;
    for _ in 0..2 {
        dispatch(&e, spec("demo.a")).await;
    }
    e.pump_now().await;
    assert_eq!((a.assignments().len(), b.assignments().len()), (0, 2), "the idle runner is filled first");
}

#[tokio::test]
async fn equal_load_alternates_and_a_burst_splits_evenly() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path(), &clock());
    let (mut a, mut b) = two_runners(&e, 4).await;
    let mut seq = Vec::new();
    for _ in 0..4 {
        dispatch(&e, spec("demo.a")).await;
        e.pump_now().await;
        let (x, y) = (a.assignments(), b.assignments());
        assert_eq!(x.len() + y.len(), 1);
        seq.push(if x.is_empty() { 'b' } else { 'a' });
        complete(&e, x.first().or(y.first()).unwrap(), true).await;
    }
    assert!(seq.windows(2).all(|w| w[0] != w[1]), "alternates: {seq:?}");
    for _ in 0..6 {
        dispatch(&e, spec("demo.a")).await;
    }
    e.pump_now().await;
    assert_eq!((a.assignments().len(), b.assignments().len()), (3, 3));
}

#[tokio::test]
async fn load_is_running_over_capacity_and_capacity_is_respected() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path(), &clock());
    let mut big = runner(&e, "big", &["default"], 4).await;
    let mut small = runner(&e, "small", &["default"], 1).await;
    for _ in 0..8 {
        dispatch(&e, spec("demo.a")).await;
    }
    e.pump_now().await;
    assert_eq!((big.assignments().len(), small.assignments().len()), (4, 1), "never over capacity");
    // by ratio, the roomier runner takes more of a short queue
    let dir2 = tempfile::tempdir().unwrap();
    let e2 = open(dir2.path(), &clock());
    let mut small2 = runner(&e2, "small", &["default"], 2).await;
    let mut big2 = runner(&e2, "big", &["default"], 8).await;
    for _ in 0..5 {
        dispatch(&e2, spec("demo.a")).await;
    }
    e2.pump_now().await;
    let (s, b) = (small2.assignments().len(), big2.assignments().len());
    assert_eq!(s + b, 5);
    assert!(s <= 1 && b >= 4, "the roomier runner takes more: small {s}, big {b}");
}

#[tokio::test]
async fn a_label_mismatch_is_never_chosen_and_a_paused_runner_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path(), &clock());
    let (mut a, mut b) = two_runners(&e, 4).await;
    let mut s = spec("demo.ribs");
    s.runs_on = vec!["ribs02".into()];
    dispatch(&e, s).await;
    e.pump_now().await;
    assert!(a.assignments().is_empty() && b.assignments().is_empty());
    e.runner_action(&b.id.to_string(), pb::RunnerActionKind::Pause, "owner").await.unwrap();
    for _ in 0..3 {
        dispatch(&e, spec("demo.a")).await;
    }
    e.pump_now().await;
    assert_eq!((a.assignments().len(), b.assignments().len()), (3, 0), "the paused runner takes nothing");
    e.runner_action(&b.id.to_string(), pb::RunnerActionKind::Resume, "owner").await.unwrap();
    dispatch(&e, spec("demo.a")).await;
    e.pump_now().await;
    assert_eq!((a.assignments().len(), b.assignments().len()), (0, 1), "resumed and idle: it gets the next one");
}

#[tokio::test]
async fn every_attempt_log_opens_with_the_set_up_job_section() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let id = e.ensure_internal_runner("ribs02-a", &["default"], 2).await.unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let hello = pb::Hello { version: "9.9.9".into(), host: "ribs02".into(), os: "Ubuntu 24.04.1 LTS".into(), ..Default::default() };
    e.connect_runner(id, &hello, tx, "127.0.0.1").unwrap();
    let mut line = Line { id, conn: 0, rx };
    let job = dispatch(&e, spec("demo.a")).await;
    c.advance(2_500);
    e.pump_now().await;
    let asg = line.assignments();
    assert_eq!(asg.len(), 1);
    let live = e.get_job(&job.id).await.unwrap();
    let log = String::from_utf8(live.attempts[0].output_tail.clone()).unwrap();
    for want in [
        "::group::Set up job\n",
        "Runner: ribs02-a\n",
        "Runner kind: stream\n",
        "Host: ribs02\n",
        "OS: Ubuntu 24.04.1 LTS\n",
        "Labels: flow\n",
        "Runner version: 9.9.9\n",
        "Queue: default\n",
        "Job: demo.a\n",
        "Attempt: 1 of ",
        "Waited: 2.5 s\n",
        "Flow version: ",
        "::endgroup::\n",
    ] {
        assert!(log.contains(want), "missing {want:?} in {log:?}");
    }
    assert!(log.starts_with("::group::Set up job\n"));
    // the runner's own log and its final tail come after the section, and the section survives the tail
    e.log(&job.id, &asg[0].lease, b"hello\n").unwrap();
    let r = e
        .complete(&pb::CompleteRequest { job_id: job.id.clone(), lease: asg[0].lease.clone(), ok: true, output_tail: b"the end\n".to_vec(), ..Default::default() })
        .await
        .unwrap();
    assert!(r.accepted);
    let done = e.get_job(&job.id).await.unwrap();
    let log = String::from_utf8(done.attempts[0].output_tail.clone()).unwrap();
    assert!(log.starts_with("::group::Set up job\n") && log.ends_with("::endgroup::\nthe end\n"), "{log:?}");
}

#[tokio::test]
async fn a_runner_without_an_os_shows_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path(), &clock());
    let mut line = runner(&e, "plain", &["default"], 1).await;
    let job = dispatch(&e, spec("demo.a")).await;
    e.pump_now().await;
    assert_eq!(line.assignments().len(), 1);
    let log = String::from_utf8(e.get_job(&job.id).await.unwrap().attempts[0].output_tail.clone()).unwrap();
    assert!(log.contains("OS: unknown\n"), "{log}");
}

// ---- every job state change reaches the live line (#19) -------------------------------------------------------

fn drain_watch(rx: &mut tokio::sync::broadcast::Receiver<radiance_flow_core::WatchEvent>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    while let Ok(w) = rx.try_recv() {
        out.push((w.topic, w.kind));
    }
    out
}

fn saw(events: &[(String, String)], topic: &str, kind: &str) -> bool {
    events.iter().any(|(t, k)| t == topic && k == kind)
}

#[tokio::test]
async fn every_job_state_change_and_log_chunk_is_emitted() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    let mut rx = e.subscribe_watch();
    let mut line = runner(&e, "t", &["default"], 2).await;
    let job = dispatch(&e, spec("demo.slow")).await;
    assert!(saw(&drain_watch(&mut rx), "flow.jobs", "pending"));
    e.pump_now().await;
    let ev = drain_watch(&mut rx);
    assert!(saw(&ev, "flow.jobs", "running"), "leased: {ev:?}");
    assert!(saw(&ev, &format!("flow.logs:{}", job.id), "log"), "the Set up job section goes out live: {ev:?}");
    let first = line.assignments().remove(0);
    e.log(&job.id, &first.lease, b"hello\n").unwrap();
    assert!(saw(&drain_watch(&mut rx), &format!("flow.logs:{}", job.id), "log"));
    // lost: retry scheduled
    c.advance(30_001);
    e.tick().await;
    assert!(saw(&drain_watch(&mut rx), "flow.jobs", "retrying"));
    // the backoff ends: ready again
    c.advance(10_000);
    e.tick().await;
    assert!(saw(&drain_watch(&mut rx), "flow.jobs", "ready"));
    e.pump_now().await;
    let second = line.assignments().remove(0);
    complete(&e, &second, true).await;
    assert!(saw(&drain_watch(&mut rx), "flow.jobs", "completed"));
    // failed for good
    let mut s = spec("demo.bad");
    s.max_attempts = 1;
    let bad = dispatch(&e, s).await;
    e.pump_now().await;
    complete(&e, &line.assignments().remove(0), false).await;
    let ev = drain_watch(&mut rx);
    assert!(saw(&ev, "flow.jobs", "failed"), "{ev:?}");
    // retry, cancel and delete of a finished job
    e.retry_job(&bad.id, "owner").await.unwrap();
    assert!(saw(&drain_watch(&mut rx), "flow.jobs", "pending"));
    e.cancel_job(&bad.id, "owner").await.unwrap();
    assert!(saw(&drain_watch(&mut rx), "flow.jobs", "cancelled"));
    e.delete_job(&bad.id, "owner").await.unwrap();
    assert!(saw(&drain_watch(&mut rx), "flow.jobs", "deleted"));
    // a running job that is cancelled ends as cancelled
    let run = dispatch(&e, spec("demo.run")).await;
    e.pump_now().await;
    let a = line.assignments().remove(0);
    e.cancel_job(&run.id, "owner").await.unwrap();
    complete(&e, &a, false).await;
    assert!(saw(&drain_watch(&mut rx), "flow.jobs", "cancelled"));
}

#[tokio::test]
async fn alerts_close_reopen_filter_and_keep_who_closed_them() {
    let dir = tempfile::tempdir().unwrap();
    let c = clock();
    let e = open(dir.path(), &c);
    e.raise_alert("queue.wait", "ribs", "queue ribs: the oldest job has waited 90 s").await;
    e.raise_alert("runner.offline", "ribs02-a", "runner ribs02-a has been offline too long").await;
    let ask = |state: &str, kind: &str, search: &str| pb::AlertsRequest {
        state: state.into(),
        kind: kind.into(),
        search: search.into(),
        ..Default::default()
    };
    let one_of = |id: &str| pb::AlertsRequest { id: id.into(), ..Default::default() };
    let all = e.alerts(ask("", "", "")).await.unwrap();
    assert_eq!(all.alerts.len(), 2);
    assert_eq!(all.page.unwrap().total, 2);
    let wait = all.alerts.iter().find(|a| a.kind == "queue.wait").unwrap().clone();

    // by hand: who closed it is kept
    e.close_alert(&wait.id, "Dran").await.unwrap();
    let one = e.alerts(one_of(&wait.id)).await.unwrap().alerts.remove(0);
    assert!(!one.open && one.closed_at > 0);
    assert_eq!(one.closed_by, "Dran");
    // closing again keeps the first closer
    e.close_alert(&wait.id, "Sam").await.unwrap();
    assert_eq!(e.alerts(one_of(&wait.id)).await.unwrap().alerts[0].closed_by, "Dran");
    assert!(e.close_alert("01ARZ3NDEKTSV4RRFFQ69G5FAV", "Dran").await.is_err());

    // filters
    assert_eq!(e.alerts(ask("open", "", "")).await.unwrap().alerts.len(), 1);
    assert_eq!(e.alerts(ask("closed", "", "")).await.unwrap().alerts.len(), 1);
    assert_eq!(e.alerts(ask("", "runner.offline", "")).await.unwrap().alerts.len(), 1);
    assert_eq!(e.alerts(ask("", "", "ribs02")).await.unwrap().alerts.len(), 1);
    assert_eq!(e.alerts(ask("", "", "100%")).await.unwrap().alerts.len(), 0);

    // reopen; a second open alert of the same kind and subject blocks a reopen
    e.reopen_alert(&wait.id, "Dran").await.unwrap();
    let again = e.alerts(one_of(&wait.id)).await.unwrap().alerts.remove(0);
    assert!(again.open && again.closed_by.is_empty() && again.closed_at == 0);
    e.close_alert(&wait.id, "Dran").await.unwrap();
    e.raise_alert("queue.wait", "ribs", "again").await;
    assert!(e.reopen_alert(&wait.id, "Dran").await.is_err());

    // when the cause goes away by itself, flow closes it
    e.close_alert_for("queue.wait", "ribs").await;
    let auto = e.alerts(ask("closed", "queue.wait", "again")).await.unwrap().alerts;
    assert_eq!(auto[0].closed_by, "flow");
}
