# radiance-flow-pipelines

Pipelines for Radiance Flow: Jenkins-like, but every step can output parameters for the next jobs.
This crate is **pure logic, no I/O**: parse, validate, template and plan. The engine (`crates/core`)
stores run state, dispatches jobs, and calls `plan` after every change.

```rust
let def = parse(yaml)?;                                  // Result<PipelineDef, Vec<Error>>
let errors = validate(&def, &ValidateOptions { machine_labels });
let params = resolve_params(&def, &given)?;              // defaults, required, type, choices, pattern
let hash = params_hash(&params);                         // approvals are tied to this
let actions = plan(&def, &run_state, &secrets);          // what to do next
let again = rerun_failed(&run_state);                    // "re-run failed"
```

## The YAML document

```yaml
name: posv3-snapshot              # ^[a-z0-9][a-z0-9._-]{0,63}$
description: Snapshot each shop, then prune, then roll up
groups: [smtp-hello]              # optional: variable groups to read ${{ secrets.X }} / ${{ vars.X }} from (^[a-z][a-z0-9-]{0,63}$; docs/STEPS.md §6.1)
on:                               # optional; default: manual only
  push:                           # repo pipelines: a push to these branches (glob * allowed) runs it
    branches: [main]
    paths: ["app/**", "*.toml"]   # optional: run only if a changed file matches (or paths_ignore, never both)
    # paths_ignore: ["docs/**"]   # optional: skip if every changed file matches
  pull_request:                   # pre-merge CI (docs/STEPS.md section 5): a PR into these BASE branches runs it
    branches: [main]              # same shape and validation as push, incl. paths / paths_ignore
  manual: true                    # default true
params:                           # ordered
  day:     { type: string, default: "", pattern: '^(\d{4}-\d{2}-\d{2})?$', description: "..." }
  dry_run: { type: bool, default: "false" }
  target:  { type: choice, choices: [demo, shops], required: true }
  limit:   { type: int, default: "10" }
steps:                            # ordered map: id -> step; ids ^[a-z0-9_-]{1,64}$
  list:
    job: posv3.shops.list         # the job name (handler)
    queue: posv3                  # default "default"
    runs_on: [pos]                # runner labels
  snapshot:
    needs: [list]
    job: posv3.snapshot
    matrix:
      shop: ${{ steps.list.outputs.shops }}   # a JSON array string from an output, OR a literal YAML list
    with: { shop: "${{ matrix.shop }}", day: "${{ params.day }}" }   # job params (strings)
    payload: { any: "yaml/json value; strings inside are templated" }
    retries: 3                    # max_attempts = retries + 1; absent -> the engine default
    timeout: 120                  # seconds, 1..=86400
    unique: "snapshot-${{ matrix.shop }}"
    heavy: true
    priority: 0
  prune:
    needs: [snapshot]
    job: posv3.live-prune
    when: always                  # success (default) | failure | always
    continue_on_error: true
  deploy:
    needs: [prune]
    approval: true                # waits for the owner's approval before its job is dispatched
    job: site.deploy
outputs:
  sha: ${{ steps.list.outputs.sha }}
```

### Script steps (`run` / `uses`, docs/STEPS.md)

A step is exactly one of `job`, `run` or `uses`. `run` is literal text (no `${{`), `shell` is `bash` (default), `deno`
or `lua`, and values reach it only through `env` (keys `^[A-Z_][A-Z0-9_]{0,63}$`, not `FLOW_*`). `uses` names a compiled
step (`^[a-z][a-z0-9-]{0,40}$`) and takes `with`. `network: true` opens the sandbox's network (default off). They render
to the jobs `flow.run` / `flow.uses` with the payload described in STEPS.md §1, which the worker's `[scripts]` runs.

Notes on reading the YAML:

- Unknown fields are errors (a typo is not silently ignored).
- Scalars may be written as `10`, `false` or `"10"`; they are kept as text. Only `true` and `false` are YAML
  booleans: `y`, `yes`, `on` stay text, so `choices: [y, n]` works.
- Parse errors carry the YAML line. Step, param and pipeline-level validation errors carry the line of the step,
  param or top-level key (found by scanning the text, so flow-style `steps: {a: ...}` on one line reports the
  `steps:` line).
- `on.manual` defaults to true. `on.push.branches`, when `push` is present, must not be empty.
  `OnDef::matches_push("refs/heads/main")` does the glob (`*` matches any run of characters, `/` included).
- `on.push.paths` / `on.push.paths_ignore` (GitHub-Actions-like) use the same glob, so `admin/**` matches
  `admin/x/y.ts`. `paths`: run only if at least one changed file matches. `paths_ignore`: skip if every changed file
  matches. Setting both is a validation error; each glob is non-empty, at most 200 characters, at most 50 per list.
  `OnDef::path_verdict(changed)` decides; `changed` is `None` when the file list is not trustworthy, and then the push
  runs. Core builds `changed` from the push body: the union of `commits[].added/modified/removed`. It is untrusted (so
  the pipeline runs) when there is no `commits` array, it is empty, it has more than 20 commits or `size > 20` (GitHub
  caps the list), the push is `forced`, or the branch was `created`. With no path filters nothing changes.
- `on.pull_request` has the same shape and validation as `on.push`; `branches` are the PR's base branches.
  `OnDef::matches_pull_request(base)` and `OnDef::pull_request_path_verdict(changed)` decide. Core builds `changed`
  from the pulls files API and passes `None` (run) when the list failed or is not complete.
- A pipeline skipped by a path filter is reported by `sync_repo` as `SyncOutcome::Skipped("skipped: ...")`, not a failure.
- `job`, `queue` and `runs_on` are literal: no templates.

## Templating

`${{ expr }}` in any string of `with`, `payload` (strings inside), `unique`, a matrix template and pipeline
`outputs`. Several per string are allowed. There is no escape for a literal `${{`.

| Expression | Value |
|---|---|
| `params.<name>` | the resolved parameter |
| `steps.<id>.outputs.<key>` | the step's output. For a matrix step: a JSON array string with every child's value in matrix order, `null` when a child has none (`["1",null,"3"]`) |
| `matrix.<key>` | this child's matrix value |
| `trigger.<dotted.path>` | looked up in the trigger JSON (`trigger.body.ref`, `trigger.kind`, `trigger.sha`; numeric segments index arrays). Objects and arrays render as compact JSON. A path that is not there renders as an empty string |
| `run.id`, `run.number`, `pipeline.name` | |
| `source.repo`, `source.ref`, `source.sha` | the repo, ref and commit the pipeline DEFINITION was loaded from (`RunState.source`). Flow fetched the YAML from GitHub itself, so these are trusted: allowed on machines, never taint. A push run: the pushed commit. A manual or API run: the stored definition's last synced commit. A pipeline not from a repo: empty strings. Only these three keys exist. A pull request run: `repo` is the base repo, `sha` the head commit, `ref` `refs/pull/<n>/head`. The engine drops (renders as empty, and logs) a `sha` that is not 40 lowercase hex digits, a `ref` that is neither `refs/heads/<name>` (`name` 1-200 of `A-Za-z0-9._/-`) nor `refs/pull/<n>/head` (`n` 1-9 digits) and a `repo` that is not `owner/name` (`A-Za-z0-9._-`); `Source::checked` does it |
| `secrets.<name>` | from the caller's `secrets` map; unknown name is a render error |

Rendering never panics; a bad expression is an error. In `plan`, a render error becomes `FailStep`.

Static checks (`validate`):

- unknown expressions, unknown params, unknown steps;
- `steps.X` may only be used by a step that (transitively) needs X (and never by X itself); the pipeline `outputs`
  may use any step;
- `matrix.<k>` only for a key of the same step, never inside a matrix template;
- pipeline `outputs` may not use `secrets.*` or `matrix.*`;
- **machine rule:** a step whose `runs_on` contains any of `ValidateOptions.machine_labels` may not use `trigger.*`
  anywhere (`with`, `payload`, `unique`, `matrix`). Trigger values never go into a machine command.
  `source.*` is not covered by it: a machine step builds "the commit this pipeline was loaded from" with
  `${{ source.sha }}`, never with `trigger.sha`.

Missing step outputs: if the step Succeeded but lacks the key, it is a render error. If the step did not succeed
(failed, skipped, cancelled) the value is an empty string, so a `when: always` cleanup step can still render.

### Untrusted runs (pull requests)

`RunState.untrusted_source` marks a run whose YAML is not merged yet (the engine sets it for the trigger
`pull_request`). `plan` then: fails a `job:` step ("job steps don't run on pull requests"), fails an `approval: true`
step ("approvals don't run on pull requests"), and makes `secrets.*` a render error everywhere except the `env` of a
`uses` step. `trigger.*` stays forbidden on machine steps as always.

### Taint and secrets

A rendered job has `tainted: true` if any field used `trigger.*`, a step output whose `StepRun.untrusted_outputs`
is set (outputs that came from a Hostinger HTTPS runner), or a matrix value that came from such a source.
`secrets_used` lists the secret **values** that were rendered into the job (sorted, empty values left out) so the
engine can mask them in logs. Don't log a `RenderedJob`.

Flow's engine (crates/core, `mask.rs`, issue #24) hands `plan` placeholders (`\u27e6flow-secret:NAME\u27e7`) instead of the
values, so a stored job spec never holds a secret; the real value is put in when the job goes to a runner, and every
value it was given is replaced by `***` in log chunks (also across chunk boundaries), the output tail, outputs, errors
and check-run text. Values under 4 bytes are not masked; only the exact value is (not a base64 or URL-encoded copy).

## Validation

`validate` returns every error it finds (empty = valid): names and ids, `needs` that point nowhere, duplicate
or self needs, cycles (reported as a path: `a -> c -> b -> a`), param type/choices/pattern/default coherence
(a default must match its type, choices and pattern; a non-string param without a default must be
`required`), template references, matrix shape (a literal list of scalars, or one single `${{ }}`; literal
products over 256 are rejected), `timeout` 1..=86400, `retries` 0..=20, a non-empty `on.push.branches`, valid `paths`/`paths_ignore` (not both).
`when`, `type` and the other enums are checked at parse time.

`resolve_params` applies defaults, checks required (a required string must be non-empty), type (`int` parses as
i64, `bool` is `true`/`false`, `choice` is one of `choices`) and `pattern` (a regex search, so anchor it yourself),
and refuses unknown params. All errors are returned together. `params_hash` is the hex SHA-256 of a version tag and,
for every key in sorted order, the big-endian u64 length and bytes of the key and of the value.

## The planner

```rust
pub fn plan(def: &PipelineDef, state: &RunState, secrets: &BTreeMap<String, String>) -> Vec<Action>;
pub fn apply_action(state: &mut RunState, action: &Action);   // how the engine should apply an action
pub fn rerun_failed(state: &RunState) -> RunState;
```

Apply the returned actions **in order**. `plan` is deterministic (steps in YAML order) and idempotent: it works on a
scratch copy of the state, applies its own actions to it and plans again until nothing is due, so one call returns
the whole cascade. A call on a state where a step is already `Running` never dispatches it again.

| Action | Meaning |
|---|---|
| `Expand { step, children }` | create these StepRuns (Waiting). Every step gets one: a plain step's key is its id; a matrix child's key is `id[k=v,k2=v2]` with keys sorted |
| `Dispatch { key, job }` | create the job; the engine sets the step Running |
| `AwaitApproval { key }` | the engine sets WaitingApproval. `plan` emits nothing for it until `approved` is set, then it dispatches |
| `Skip { key, upstream_failed, reason }` | `when` did not hold (or the matrix is empty) |
| `FailStep { key, error }` | a render error, or a matrix that is not a JSON array / has a `null` item / expands past 256 |
| `Finish { succeeded, outputs }` | every step is terminal. `succeeded` = nothing Failed without `continue_on_error` and nothing Cancelled. Outputs that fail to render become `""` |

Rules:

- A step is decided when all its needs are terminal (for a matrix need: all its children).
  `upstream_failed` = a need Failed without `continue_on_error`, or Cancelled, or Skipped with
  `skipped_upstream_failed`. `when: success` runs iff not upstream_failed, `failure` iff upstream_failed, `always`
  runs. If it does not run: `Skip { upstream_failed }`. If it runs with `approval` and not yet approved:
  `AwaitApproval`, else `Dispatch`. The job is rendered at dispatch time (after approval too), so it sees the
  latest outputs.
- Matrix steps wait for all needs before expanding (a dynamic matrix needs the outputs). Several keys form the
  cartesian product, last key fastest, max 256 children. Duplicate values of a key collapse (first wins). An empty
  matrix is `Skipped`, not failed, and its downstream steps still run.
- **Placeholder:** a matrix step that is skipped, fails to expand or is empty has no children, so the planner
  creates one StepRun with key = the step id and an empty matrix (`Expand` then `Skip`/`FailStep` in the same
  call). Aggregated outputs ignore it (`[]`). If `rerun_failed` resets it, `plan` re-evaluates the expansion;
  when it expands then, the old placeholder is Skipped (`expanded into N steps`).
- `cancelled: true`: no new dispatches (no `Expand`, no `AwaitApproval`); empty while something is Running, then
  `Finish { succeeded: false }`, even if steps are still Waiting (the engine marks those Cancelled).
- `rerun_failed` resets Failed, Cancelled and Skipped-upstream-failed StepRuns to Waiting (children one by one,
  matrix kept), clears their outputs, error, `approved`, `untrusted_outputs` and `skipped_upstream_failed`, keeps
  Succeeded steps as they are, and clears `cancelled`.
- Approval on a matrix step asks once per child.
- `retries` absent gives `max_attempts: None` (engine default); `retries: 0` gives `Some(1)`.
- A StepRun order in `RunState.steps` is the matrix order used by the aggregated output; keep it as created.

## Tests

`cargo test -p radiance-flow-pipelines` (build on ribs02). Includes a full simulated run of the example above
(`sim.rs`, a tiny engine that applies actions and fakes job results) and a proptest over random DAGs (up to 12
steps, random needs, `when`, `continue_on_error`, matrix, approval and results): the run always finishes, no
step is dispatched twice, and none before all its needs are terminal.
