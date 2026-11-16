#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Property: across random dispatches, results, lost leases, clock jumps and crashes (the engine dropped without a
//! shutdown, then opened again on the same database), no acknowledged job is ever lost, and a job is completed by at
//! most one accepted answer: any second answer comes from an attempt that was already fenced.
mod common;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use common::*;
use proptest::prelude::*;
use radiance_flow_core::pb::{self, JobState};
use radiance_flow_core::{Engine, ManualClock};

#[derive(Debug, Clone)]
enum Op {
    Dispatch(u8),
    Pump,
    Answer { pick: u8, ok: bool },
    Advance(u32),
    Tick,
    Crash,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (1u8..4).prop_map(Op::Dispatch),
        3 => Just(Op::Pump),
        4 => (any::<u8>(), any::<bool>()).prop_map(|(pick, ok)| Op::Answer { pick, ok }),
        2 => (1u32..40_000).prop_map(Op::Advance),
        2 => Just(Op::Tick),
        1 => Just(Op::Crash),
    ]
}

struct World {
    dir: tempfile::TempDir,
    clock: Arc<ManualClock>,
    e: Arc<Engine>,
    line: Line,
    /// every assignment ever handed out (old ones stay, so late answers get tried)
    seen: Vec<pb::Assignment>,
    acked: HashSet<String>,
    ok_accepted: HashMap<String, u32>,
}

impl World {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(T0));
        let e = open(dir.path(), &clock);
        let line = runner(&e, "t", &["default"], 3).await;
        World { dir, clock, e, line, seen: Vec::new(), acked: HashSet::new(), ok_accepted: HashMap::new() }
    }

    fn collect(&mut self) {
        self.seen.extend(self.line.assignments());
    }

    async fn crash(&mut self) {
        let old = std::mem::replace(&mut self.e, open_again(self.dir.path(), &self.clock));
        drop(old);
        self.line = runner(&self.e, "t", &["default"], 3).await;
    }

    async fn answer(&mut self, a: &pb::Assignment, ok: bool) {
        let id = a.job.as_ref().unwrap().id.clone();
        let r = complete(&self.e, a, ok).await;
        if r.accepted && ok {
            *self.ok_accepted.entry(id).or_default() += 1;
        }
    }
}

fn open_again(dir: &std::path::Path, clock: &Arc<ManualClock>) -> Arc<Engine> {
    open(dir, clock)
}

async fn play(ops: Vec<Op>) {
    let mut w = World::new().await;
    for op in ops {
        match op {
            Op::Dispatch(n) => {
                for _ in 0..n {
                    let j = dispatch(&w.e, spec("prop.job")).await;
                    w.acked.insert(j.id);
                }
            }
            Op::Pump => {
                w.e.pump_now().await;
                w.collect();
            }
            Op::Answer { pick, ok } => {
                if !w.seen.is_empty() {
                    let a = w.seen[pick as usize % w.seen.len()].clone();
                    w.answer(&a, ok).await;
                }
            }
            Op::Advance(ms) => w.clock.advance(i64::from(ms)),
            Op::Tick => {
                w.e.tick().await;
            }
            Op::Crash => w.crash().await,
        }
    }
    // drain: every job gets answered until it is completed or failed for good
    for _ in 0..200 {
        w.clock.advance(60_000);
        w.e.tick().await;
        w.e.pump_now().await;
        let fresh = w.line.assignments();
        for a in &fresh {
            w.answer(a, true).await;
        }
        w.seen.extend(fresh);
        let mut open = 0;
        for id in &w.acked {
            let st = state(&w.e, id).await;
            if !matches!(st, JobState::Completed | JobState::Failed) {
                open += 1;
            }
        }
        if open == 0 {
            break;
        }
    }
    for id in &w.acked {
        let d = w.e.get_job(id).await.unwrap_or_else(|e| panic!("acknowledged job {id} lost: {e}"));
        let st = JobState::try_from(d.job.unwrap().state).unwrap();
        assert!(matches!(st, JobState::Completed | JobState::Failed), "job {id} stuck in {st:?}");
        let succeeded = d.attempts.iter().filter(|a| a.state == pb::AttemptState::Succeeded as i32).count();
        assert!(succeeded <= 1, "job {id} succeeded {succeeded} times");
        assert_eq!(st == JobState::Completed, succeeded == 1, "job {id}: state {st:?} vs {succeeded} successes");
        assert!(w.ok_accepted.get(id).copied().unwrap_or(0) <= 1, "job {id}: two accepted ok answers");
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, .. ProptestConfig::default() })]
    #[test]
    fn no_job_is_lost_and_none_succeeds_twice(ops in prop::collection::vec(op(), 1..60)) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(play(ops));
    }
}
