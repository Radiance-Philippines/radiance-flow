//! Test-only simulator: a tiny engine that applies the planner's actions and fakes job results.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, HashMap, HashSet};

use proptest::prelude::*;
use serde_json::json;

use crate::{
    Action, PipelineDef, RenderedJob, RunState, StepState, ValidateOptions, apply_action, params_hash, parse, plan,
    resolve_params, validate,
};

pub struct JobResult {
    pub ok: bool,
    pub outputs: BTreeMap<String, String>,
}

pub struct SimOut {
    pub state: RunState,
    pub actions: Vec<Action>,
    pub dispatch_order: Vec<String>,
    pub finish: Option<(bool, BTreeMap<String, String>)>,
}

fn is_terminal(s: StepState) -> bool {
    s.is_terminal()
}

/// Run the pipeline to the end. `result` fakes each dispatched job; `approve` says whether an approval is granted.
/// Completes one running job per round, in state order.
pub fn simulate(
    def: &PipelineDef,
    params: BTreeMap<String, String>,
    secrets: &BTreeMap<String, String>,
    mut result: impl FnMut(&str, &RenderedJob) -> JobResult,
    approve: bool,
) -> SimOut {
    let mut state = RunState {
        run_id: "run-1".into(),
        number: 1,
        params,
        trigger: json!({"kind": "manual"}),
        ..RunState::default()
    };
    let mut jobs: HashMap<String, RenderedJob> = HashMap::new();
    let mut dispatched: HashSet<String> = HashSet::new();
    let mut out = SimOut { state: state.clone(), actions: vec![], dispatch_order: vec![], finish: None };
    for _ in 0..10_000 {
        let acts = plan(def, &state, secrets);
        for a in acts {
            if let Action::Dispatch { key, job } = &a {
                assert!(dispatched.insert(key.clone()), "{key} dispatched twice");
                let run = state.steps.iter().find(|r| &r.key == key).unwrap();
                let sd = &def.steps[&run.step];
                for n in &sd.needs {
                    for r in state.steps.iter().filter(|r| &r.step == n) {
                        assert!(is_terminal(r.state), "{key} dispatched before {} was terminal", r.key);
                    }
                    assert!(state.steps.iter().any(|r| &r.step == n), "{key} dispatched before {n} existed");
                }
                jobs.insert(key.clone(), job.clone());
                out.dispatch_order.push(key.clone());
            }
            apply_action(&mut state, &a);
            if let Action::Finish { succeeded, outputs } = &a {
                out.finish = Some((*succeeded, outputs.clone()));
            }
            out.actions.push(a);
            if out.finish.is_some() {
                out.state = state;
                return out;
            }
        }
        // the engine: grant approvals, then finish one running job
        let mut progressed = false;
        if approve {
            for r in &mut state.steps {
                if r.state == StepState::WaitingApproval && !r.approved {
                    r.approved = true;
                    progressed = true;
                }
            }
        }
        if let Some(i) = state.steps.iter().position(|r| r.state == StepState::Running) {
            let key = state.steps[i].key.clone();
            let res = result(&key, &jobs[&key]);
            state.steps[i].state = if res.ok { StepState::Succeeded } else { StepState::Failed };
            state.steps[i].outputs = res.outputs;
            progressed = true;
        }
        if !progressed {
            assert!(!approve, "stuck: {state:?}");
            break; // waiting for an approval nobody gives
        }
    }
    out.state = state;
    out
}

pub fn ok(outputs: &[(&str, &str)]) -> JobResult {
    JobResult { ok: true, outputs: outputs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect() }
}

const EXAMPLE: &str = r#"
name: posv3-snapshot              # ^[a-z0-9][a-z0-9._-]{0,63}$
description: Snapshot each shop, then prune, then roll up
on:
  push: { branches: [main] }
  manual: true
params:
  day:    { type: string, default: "", pattern: '^(\d{4}-\d{2}-\d{2})?$', description: "the day" }
  dry_run: { type: bool, default: "false" }
  target: { type: choice, choices: [demo, shops], required: true }
  limit:  { type: int, default: "10" }
steps:
  list:
    job: posv3.shops.list
    queue: posv3
    runs_on: [pos]
  snapshot:
    needs: [list]
    job: posv3.snapshot
    matrix:
      shop: ${{ steps.list.outputs.shops }}
    with: { shop: "${{ matrix.shop }}", day: "${{ params.day }}" }
    payload: { any: "yaml/json value; ${{ params.target }}" }
    retries: 3
    timeout: 120
    unique: "snapshot-${{ matrix.shop }}"
    heavy: true
    priority: 0
  prune:
    needs: [snapshot]
    job: posv3.live-prune
    when: always
    continue_on_error: true
  deploy:
    needs: [prune]
    approval: true
    job: site.deploy
outputs:
  sha: ${{ steps.list.outputs.sha }}
"#;

fn given(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

#[test]
fn example_validates() {
    let def = parse(EXAMPLE).unwrap();
    let opts = ValidateOptions { machine_labels: vec!["ribs02".into(), "store-vps".into(), "machine".into()] };
    assert!(validate(&def, &opts).is_empty(), "{:?}", validate(&def, &opts));
    assert!(def.on.manual);
    assert!(def.on.matches_push("refs/heads/main"));
    assert_eq!(def.steps.keys().collect::<Vec<_>>(), ["list", "snapshot", "prune", "deploy"]);
    assert_eq!(def.steps["snapshot"].with["day"], "${{ params.day }}");
}

fn run_example(approve: bool, snapshot_b_fails: bool) -> SimOut {
    let def = parse(EXAMPLE).unwrap();
    let params = resolve_params(&def, &given(&[("target", "demo"), ("day", "2026-11-16")])).unwrap();
    assert_eq!(params["limit"], "10");
    let h = params_hash(&params);
    assert_eq!(h, params_hash(&params));
    simulate(
        &def,
        params,
        &BTreeMap::new(),
        |key, job| match key {
            "list" => {
                assert_eq!(job.queue, "posv3");
                assert_eq!(job.runs_on, ["pos"]);
                ok(&[("shops", r#"["a","b"]"#), ("sha", "abc123")])
            }
            "snapshot[shop=a]" | "snapshot[shop=b]" => {
                let shop = key.strip_prefix("snapshot[shop=").unwrap().trim_end_matches(']');
                assert_eq!(job.params["shop"], shop);
                assert_eq!(job.params["day"], "2026-11-16");
                assert_eq!(job.unique_key.as_deref(), Some(format!("snapshot-{shop}").as_str()));
                assert_eq!(job.max_attempts, Some(4));
                assert_eq!(job.timeout_s, Some(120));
                assert!(job.heavy);
                assert_eq!(job.payload, Some(json!({"any": "yaml/json value; demo"})));
                JobResult { ok: !(snapshot_b_fails && shop == "b"), outputs: BTreeMap::new() }
            }
            "prune" | "deploy" => ok(&[]),
            other => panic!("unexpected job {other}"),
        },
        approve,
    )
}

#[test]
fn full_run_of_the_example() {
    let out = run_example(true, false);
    assert_eq!(
        out.dispatch_order,
        ["list", "snapshot[shop=a]", "snapshot[shop=b]", "prune", "deploy"]
    );
    let (succeeded, outputs) = out.finish.unwrap();
    assert!(succeeded);
    assert_eq!(outputs["sha"], "abc123");
    assert!(out.actions.iter().any(|a| matches!(a, Action::AwaitApproval { key } if key == "deploy")));
    assert!(out.state.steps.iter().all(|r| r.state == StepState::Succeeded));
}

#[test]
fn example_with_a_failed_shop_runs_prune_then_fails_the_run() {
    let out = run_example(true, true);
    let (succeeded, _) = out.finish.unwrap();
    assert!(!succeeded);
    // prune is `always`, so it ran and succeeded; deploy only looks at its direct need (prune), so it still runs.
    assert!(out.dispatch_order.contains(&"prune".to_owned()));
    let deploy = out.state.steps.iter().find(|r| r.key == "deploy").unwrap();
    assert_eq!(deploy.state, StepState::Succeeded);
}

#[test]
fn example_stops_at_an_approval_nobody_gives() {
    let out = run_example(false, false);
    assert!(out.finish.is_none());
    let deploy = out.state.steps.iter().find(|r| r.key == "deploy").unwrap();
    assert_eq!(deploy.state, StepState::WaitingApproval);
}

#[test]
fn secrets_are_masked_list_and_trigger_taints() {
    let def = parse(
        "name: s\nsteps:\n  a:\n    job: j\n    with: { t: '${{ secrets.tok }}', ref: '${{ trigger.kind }}' }\n  b: { job: k, needs: [a] }\n",
    )
    .unwrap();
    let secrets = given(&[("tok", "hunter2")]);
    let out = simulate(&def, BTreeMap::new(), &secrets, |_, job| {
        if job.name == "j" {
            assert_eq!(job.secrets_used, ["hunter2"]);
            assert!(job.tainted);
        } else {
            assert!(job.secrets_used.is_empty());
            assert!(!job.tainted);
        }
        ok(&[])
    }, true);
    assert!(out.finish.unwrap().0);
}

// ---- proptest: random DAGs ----

#[derive(Debug, Clone)]
struct Node {
    needs: Vec<usize>,
    when: u8,
    coe: bool,
    fails: bool,
    matrix: Option<usize>,
    approval: bool,
}

fn node(i: usize) -> impl Strategy<Value = Node> {
    (
        proptest::collection::vec(0..i.max(1), 0..4),
        0u8..3,
        any::<bool>(),
        any::<bool>(),
        proptest::option::of(0usize..4),
        any::<bool>(),
    )
        .prop_map(move |(mut needs, when, coe, fails, matrix, approval)| {
            needs.retain(|n| *n < i);
            needs.sort_unstable();
            needs.dedup();
            Node { needs, when, coe, fails, matrix, approval }
        })
}

fn dag() -> impl Strategy<Value = Vec<Node>> {
    (1usize..=12).prop_flat_map(|n| (0..n).map(node).collect::<Vec<_>>())
}

fn to_yaml(nodes: &[Node]) -> String {
    use std::fmt::Write;
    let mut y = String::from("name: rand\nsteps:\n");
    for (i, n) in nodes.iter().enumerate() {
        let needs: Vec<String> = n.needs.iter().map(|d| format!("s{d}")).collect();
        let when = ["success", "failure", "always"][usize::from(n.when)];
        let _ = write!(
            y,
            "  s{i}:\n    job: j{i}\n    needs: [{}]\n    when: {when}\n    continue_on_error: {}\n    approval: {}\n",
            needs.join(", "),
            n.coe,
            n.approval
        );
        if let Some(m) = n.matrix {
            let items: Vec<String> = (0..m).map(|k| format!("v{k}")).collect();
            let _ = writeln!(y, "    matrix: {{ k: [{}] }}", items.join(", "));
        }
    }
    y
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn random_dags_always_finish_without_double_or_early_dispatch(nodes in dag()) {
        let yaml = to_yaml(&nodes);
        let def = parse(&yaml).unwrap();
        prop_assert!(validate(&def, &ValidateOptions::default()).is_empty());
        let out = simulate(&def, BTreeMap::new(), &BTreeMap::new(), |key, _| {
            let step: usize = key.trim_start_matches('s').split('[').next().unwrap().parse().unwrap();
            JobResult { ok: !nodes[step].fails, outputs: BTreeMap::new() }
        }, true);
        // `simulate` already asserts: never dispatched twice, never before every need was terminal.
        let finish = out.finish.clone();
        prop_assert!(finish.is_some(), "no Finish for\n{yaml}");
        prop_assert!(out.state.steps.iter().all(|r| r.state.is_terminal()));
        // every step got at least one StepRun
        for id in def.steps.keys() {
            prop_assert!(out.state.steps.iter().any(|r| &r.step == id));
        }
        // the verdict matches the states
        let bad = out.state.steps.iter().any(|r| r.state == StepState::Failed && !def.steps[&r.step].continue_on_error);
        prop_assert_eq!(finish.unwrap().0, !bad);
    }

    #[test]
    fn planning_twice_never_repeats_a_dispatch(nodes in dag()) {
        let def = parse(&to_yaml(&nodes)).unwrap();
        let mut state = RunState { run_id: "r".into(), number: 1, trigger: json!({}), ..RunState::default() };
        let first = plan(&def, &state, &BTreeMap::new());
        for a in &first { apply_action(&mut state, a); }
        let second = plan(&def, &state, &BTreeMap::new());
        let keys = |v: &[Action]| v.iter().filter_map(|a| match a { Action::Dispatch { key, .. } => Some(key.clone()), _ => None }).collect::<HashSet<_>>();
        prop_assert!(keys(&first).is_disjoint(&keys(&second)));
    }
}
