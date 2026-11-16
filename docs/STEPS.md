# Script steps, common steps and the canvas (radiance-flow#13, #14)

Owner, 2026-11-17 (dialogs): "gusto ko mala jenkins eh pede mag script ano ang mga pede except sa python na mabagal"
→ "1 + 2 + yung mga common steps na compiled na" (Bash + TypeScript/Deno + Lua, plus compiled common steps; no
Python); "drag and drop support", "canvas" → "Canvas editor + run view"; ribs02 script runner → "Oo, i-setup".

## 1. YAML: a step is exactly one of `job`, `run` or `uses`
```yaml
steps:
  checkout:
    uses: checkout                 # a compiled common step: `radiance-flow step checkout`
    queue: ribs
    runs_on: [ribs02]
    with: { repo: "${{ source.repo }}", sha: "${{ source.sha }}" }
    env: { GITHUB_TOKEN: "${{ secrets.github }}" }
    network: true
  build:
    needs: [checkout]
    queue: ribs
    runs_on: [ribs02]
    shell: bash                    # bash (default) | deno | lua
    network: true                  # default false: the sandbox has no network
    env: { SITE: "${{ params.site }}" }
    run: |
      npm ci && npm run build
      echo "files=$(find build -type f | wc -l)" >> "$FLOW_OUTPUT"
```
- `run` is literal text: a `${{` inside `run` is a validation error. Values reach a script only through `env`
  (templated like `with`), so nothing is ever pasted into code. The machine rule holds: no `trigger.*` in `env`/`with`
  of a step on machine labels.
- `shell` only with `run`. `env` and `network` only with `run` or `uses`. `uses` names match `^[a-z][a-z0-9-]{0,40}$`.
- `env` keys match `^[A-Z_][A-Z0-9_]{0,63}$` and may not start with `FLOW_`.
- Rendered job (unchanged `RenderedJob` struct): `run` → name `flow.run`, payload
  `{"kind":"run","shell":"bash","script":"…","network":false,"env":{…},"run_id":"…"}`; `uses` → name `flow.uses`,
  payload `{"kind":"uses","step":"checkout","with":{…},"network":true,"env":{…},"run_id":"…"}`. Secrets rendered into
  `env` count in `secrets_used` (masked in logs).

## 2. The ribs02 script runner (worker)
`worker.toml`:
```toml
[scripts]
enabled = true
user = "flowscript"                 # unprivileged; root and the worker's own user are refused
work_root = "/srv/build/flow-scripts"
steps_bin = "/opt/radiance-flow/radiance-flow"
memory_max = "4G"
cpu_quota = "200%"
tasks_max = 1024
[scripts.shells]
bash = "/usr/bin/bash"
deno = "/usr/local/bin/deno"
lua = "/usr/bin/lua"
```
- With `[scripts] enabled`, the worker also takes `flow.run` and `flow.uses`.
- Every job of one pipeline run on this runner shares the workspace `<work_root>/<run_id>/ws` (its cwd), so
  checkout → build → release chain like Jenkins. The worker deletes run folders idle for more than 24 h.
- Each step runs through `systemd-run --wait --pipe --collect --quiet` (argv, never a shell string) with `--uid`/`--gid`
  = `user`, `--working-directory=<ws>`, and `-p` PrivateTmp=yes, ProtectSystem=strict, ProtectHome=yes,
  ReadWritePaths=<run folder>, NoNewPrivileges=yes, PrivateDevices=yes, MemoryMax, CPUQuota, TasksMax,
  RuntimeMaxSec=<timeout>, and PrivateNetwork=yes unless `network: true`. The environment holds only the step's `env`,
  plus FLOW_OUTPUT, FLOW_RUN_ID, FLOW_WORKSPACE, HOME=<run folder>/home and PATH.
- bash: `bash --noprofile --norc -eo pipefail <file>`. deno: `deno run --no-prompt --allow-read=<ws> --allow-write=<ws>
  [--allow-net] --allow-env=<the step's env names> <file.ts>` with DENO_DIR inside the run folder. lua: `lua <file.lua>`.
  The script file is written by the worker into the run folder, readable by `user`.
- uses: `<steps_bin> step <name>`, with each `with` key as `FLOW_WITH_<KEY>` (upper case), in the same sandbox.
- Outputs: `key=value` lines in `$FLOW_OUTPUT`, as for allow-listed jobs.

## 3. Compiled common steps: `radiance-flow step <name>` (crates/steps)
Inputs from `FLOW_WITH_*`, secrets from `env`, outputs to `$FLOW_OUTPUT`, exit 0 = success, plain one-line errors.
GitHub base URL from `FLOW_GITHUB_API` (default https://api.github.com) so tests use a local mock.
| step | with | does | outputs |
|---|---|---|---|
| `checkout` | repo, sha (40 hex), path (default `.`) | shallow fetch of that commit with `GITHUB_TOKEN` (credential helper, never argv) | sha |
| `tar` | dir, out (default `out.tar.gz`) | tar.gz of dir | file, sha256 |
| `sha256` | files (space-separated globs) | sha256 of each | `<name>`=hash, and `all` (sha256sum format) |
| `release` | repo, tag, files, notes | GitHub Release + assets with `GITHUB_TOKEN` | url |
| `http` | method (GET), url, body, expect (200) | one request | status |
| `wait-http` | url, expect (200), timeout (120) | polls every 3 s until it answers `expect` | status, seconds |

## 4. The canvas (web/, #13)
- Pipelines → a pipeline → tabs **Canvas** (default) | **YAML**. Built with React Flow (`@xyflow/react`) and dagre
  for the layout.
- **Editor:** a palette of step kinds that you drag onto the canvas: Job, Script (bash/deno/lua), every common step
  from §3, Approval. Drawing an edge between steps sets `needs`; the selected node is edited in a side panel. It
  reads and writes the same YAML (the `yaml` Document API keeps comments). Save validates (Pipelines/Validate), then
  Put; a repo pipeline commits back with a message. Owner only; staff see it read-only.
- **Run view:** the same graph, read-only, with live status per step (useFlowLive) and the log/outputs panel on click.
- Phone: the canvas pans and zooms, and a step list below it is the fallback. Screenshots at laptop, tablet and phone,
  then owner-ui-gate.
