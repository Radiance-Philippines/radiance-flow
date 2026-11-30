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
# cache_root = "/srv/build/flow-scripts-cache"   # optional: a persistent folder per repo (section 12)
# cache_keep_days = 30
[scripts.shells]
bash = "/usr/bin/bash"
deno = "/usr/local/bin/deno"
lua = "/usr/bin/lua"
```
- With `[scripts] enabled`, the worker also takes `flow.run` and `flow.uses`.
- Every job of one pipeline run on this runner shares the workspace `<work_root>/<run_id>/ws` (its cwd), so
  checkout → build → release chain like Jenkins. The worker deletes run folders idle for more than 24 h.
- Each step runs through `systemd-run --wait --collect --quiet` (argv, never a shell string) with `--uid`/`--gid`
  = `user`, `--working-directory=<ws>`, and `-p` PrivateTmp=yes, ProtectSystem=strict, ProtectHome=yes,
  ReadWritePaths=<run folder>, NoNewPrivileges=yes, PrivateDevices=yes, MemoryMax, CPUQuota, TasksMax,
  RuntimeMaxSec=<timeout>, StandardInput=null, StandardOutput=journal, StandardError=journal, and PrivateNetwork=yes
  unless `network: true`. The environment holds only the step's `env`,
  plus FLOW_OUTPUT, FLOW_RUN_ID, FLOW_WORKSPACE, HOME=<run folder>/home and PATH (and FLOW_CACHE_DIR with
  `cache_root`, section 12).
- No `--pipe`: systemd-run would hand its stdio fds to PID 1, and from inside the hardened worker service the bus drops
  the connection when a pipe owned by the service comes along ("Connection reset by peer", #14). `--wait` makes
  systemd-run exit with the unit's status (signal and `RuntimeMaxSec` results show as 1; both retry). The step's output
  goes to the journal, and the worker follows it: a `journalctl --follow --output=cat --no-tail --all --since=@<start>
  _SYSTEMD_UNIT=<unit>.service` child (found like systemctl) is started before systemd-run, feeds the same log pipeline
  (tail, masking), is read for about a second after systemd-run exits, then killed (`kill_on_drop` plus an explicit
  kill, with timeouts). The unit name is unique per attempt.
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
| `checkout` | repo, sha (40 hex), path (default `.`); optional `base_sha` (40 hex) and `depth` (section 12) | shallow fetch of that commit with `GITHUB_TOKEN` (credential helper, never argv); with `base_sha` also the pull request's base commit | sha |
| `tar` | dir, out (default `out.tar.gz`) | tar.gz of dir | file, sha256 |
| `sha256` | files (space-separated globs) | sha256 of each | `<name>`=hash, and `all` (sha256sum format) |
| `release` | repo, tag, files, notes | GitHub Release + assets with `GITHUB_TOKEN` | url |
| `http` | method (GET), url, body, expect (200) | one request | status |
| `wait-http` | url, expect (200), timeout (120) | polls every 3 s until it answers `expect` | status, seconds |
| `test-report` | files (globs) | JUnit XML totals and failed tests (§7) | passed, failed, skipped |
| `coverage` | files, format, repo, ref/pr, strip | lcov / Cobertura / Clover / llvm-cov, per file, diff coverage on a PR (§7) | lines_pct, branches_pct, diff_lines, diff_covered |
| `scan-secrets` | path, mode, config | gitleaks (§7) | findings |
| `scan-deps` | lockfiles | osv-scanner (§7) | findings, lockfiles |
| `sast` | sarif or config, kind, path | Opengrep, or import a SARIF file (§7) | findings |
| `upload-artifact` | files (globs), name | keeps `.html` files on the runner for 30 days (§10) | count, bytes |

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

### Push triggers: `branches_ignore`
`on.push.branches_ignore` (GitHub's `branches-ignore`) lists branches that never start the pipeline even when
`branches` matches: `branches: ["*"], branches_ignore: [main]` is CI on every branch but main (where the release
pipeline runs the same checks). Owner, 2026-11-18: "bakit sabay nag run ang CI at release?" → "Release lang sa main".

### Repo pipelines: the saved definition comes from the default branch only (radiance-flow#33)
A pipeline's saved definition (its YAML, sha and ref, what a manual or API run uses) comes from the repo's default
branch only: a push there saves every `.flow/*.yml`, then runs the ones whose `on.push` matches. A push to any other
branch never saves: each file whose `on.push` matches that branch (and whose path filters let it run) runs its own
copy, a YAML snapshot kept with the run, under the request id `push-<sha>-<name>` (a redelivery is the same run).
A saved pipeline of that name from a different repo is refused ("not a pipeline of <repo>"), and a YAML that fails
validation fails that file's run only. The default branch is the one Flow knows for the repo (else the push event's
`repository.default_branch`, else `main`).

## 5. Pre-merge CI: pipelines on pull requests (radiance-flow#12)
Owner, 2026-11-17: "asan na ang premerge sa CI?", with Flow ruled the official CI/CD for everything. A pull request
runs the repo's pipelines and Flow reports pass/fail on the PR as a commit status, like a GitHub Actions PR gate.

```yaml
on:
  pull_request:
    branches: [main]            # the PR's BASE branch (glob * allowed)
    paths: ["app/**"]           # or paths_ignore: [...], never both; same rules as on.push
```
- **Hook:** a repo hook (target `Acme/app`) also takes the GitHub `pull_request` event. Subscribe the webhook to
  *Pull requests* as well as *Pushes*. Actions that run: `opened`, `synchronize`, `reopened`, `ready_for_review`;
  every other action answers 200 and is ignored. A draft PR is skipped until `ready_for_review`. A **fork** PR
  (`head.repo.full_name` is not `base.repo.full_name`, or the head repo is gone) is refused: 200 and a log line,
  because its code is not ours. Any other event type (not `push`, `pull_request` or `ping`) on a repo hook is also
  answered 200 and ignored.
- **Hook filters:** a repo hook's filters apply to **push** events only. The existing filter
  `ref equals refs/heads/main` on the store-vps hook can stay: it still guards pushes, and PR payloads (which have no
  top-level `ref`) skip it. Nothing has to be removed.
- **YAML:** `.flow/*.yml` is read at the PR **head sha**. The saved pipeline definitions are never stored or
  overwritten for a PR (a PR to a pipeline that is not saved yet runs fine and saves nothing). The run keeps its own
  YAML snapshot in `pipeline_runs.yaml` (the column every run has had since schema v1: a run never reads the saved
  definition after it starts), which is what `advance_run` plans from. If a pipeline of that name is saved, it must be
  this repo's own, else the file fails ("not a pipeline of Acme/app"). Run numbers come from the saved pipeline's counter,
  or from its earlier runs when it is not saved. One run per `(PR number, head sha, pipeline)`: a redelivery is the same run.
- **Source:** trigger kind `pull_request`; `source.repo` = the base repo, `source.sha` = the head sha,
  `source.ref` = `refs/pull/<n>/head` (accepted by the `source.*` check: `^refs/pull/[0-9]{1,9}/head$`),
  `source.base_sha` = the base branch commit the pull request is compared with, `source.base_ref` = the base branch
  name (section 12).
- **Changed paths:** only fetched when a matching pipeline has `paths` / `paths_ignore`:
  `GET /repos/{repo}/pulls/{n}/files?per_page=100`, up to 30 pages (a renamed file counts under both names). If the
  API fails or the 30 pages are all full, the list is "not complete" and the pipeline **runs**.
- **Untrusted (`RunState.untrusted_source`)**, because the code is not merged:
  - only `run` and `uses` steps dispatch; a `job:` step fails with "job steps don't run on pull requests", so
    allow-listed machine jobs (site.deploy and the like) never run PR code;
  - `approval: true` fails with "approvals don't run on pull requests" (nobody can approve code into a deploy from a PR);
  - `secrets.*` renders only in the `env` of a `uses` step (our compiled steps, e.g. `checkout` with `GITHUB_TOKEN`);
    in a `run` step, in `with`, in a matrix, anywhere else it is a render error;
  - `trigger.*` stays forbidden on machine steps (the machine rule).
  A `run` step is still a script on ribs02 in the `[scripts]` sandbox (no network unless `network: true`), so keep
  PR pipelines to builds and tests, and only people who can push a branch of the repo can start one.
- **Commit statuses:** `POST /repos/{repo}/statuses/{head_sha}`, context `flow/<pipeline name>`, target
  `<public_url or https://flow.radianceph.com>/runs/<run id>`, description at most 140 characters. `pending` when the
  run starts; `success`, `failure` (names the failed step and its error) or `error` (cancelled) when it ends. A
  pipeline file that cannot start (bad YAML, name taken) posts `error` with context `flow/<file name>` so the PR is
  never green by silence. The token needs *Commit statuses: write* and *Pull requests: read* (for the files list) as
  well as *Contents: read*.
  - **Reliability:** `pipeline_runs.status_posted` (schema v4: 0 nothing, 1 pending, 2 final). A report re-reads the
    run and posts only what is due, one at a time, so it is safe to repeat and the pending status cannot land after the
    final one. It goes out where the run starts and where `advance_run` finishes it; the GitHub client retries 5xx, 429
    and network errors after 1, 4 and 16 s; a report that still fails is tried again after 5 and 30 minutes, and
    `resume_runs` sweeps every PR run of the last 7 days whose status is behind at startup. A failed post never
    fails or delays the run.

## 6. Secrets and variables (radiance-flow#21)
Like GitHub Actions: set values once in the web app (**Secrets and variables** in the nav) and read them in a pipeline as
`${{ secrets.NAME }}` and `${{ vars.NAME }}`. No hand-edited `.env` or plaintext secret file is needed.

- **Setting them.** The owner opens Secrets and variables, picks a scope, then **New secret** / **New variable**. A secret
  is write-only: the value field is a password input, never prefilled, and **Replace** asks for the whole new value.
  Variables show their value. Staff can see names (and variables) but every change is owner-only. The API is the
  `Secrets` service (`proto/radiance/flow/v1/secrets.proto`, gRPC and Connect): lists need the `monitor` scope, every
  change the `admin` scope, and each change is in the audit log as `secret.create|replace|delete` /
  `variable.create|replace|delete` with who and the `scope NAME`, never the value.
- **Names** match `^[A-Z_][A-Z0-9_]{0,63}$`; they are accepted in any case, stored in capitals, and unique per scope
  without regard to case (`tok` and `TOK` are the same name; `secrets.tok` and `secrets.TOK` read the same value).
  A secret is at most 16 KiB, a variable 4096 bytes.
- **Scopes:** `org`, `repo:<owner/name>` (the repository a `.flow` pipeline was loaded from, matched without regard to
  case; for a pull request run, the base repository), `pipeline:<name>` and `group:<name>` (a variable group, below).
  The scope picker on the page lists every scope that has saved values (`Secrets/ListScopes`, with counts), also one whose
  pipeline or repository does not exist (yet, or any more): it is marked "not created yet / removed" and still opens, so
  nothing saved is ever hidden (radiance-flow#36).
- **Precedence**, first found wins: the pipeline's scope, then the run's repository, then the pipeline's linked variable
  groups in the order listed, then `org`, then flow.toml's `[secrets]` (**deprecated**, kept as the last fallback;
  variables have no flow.toml fallback). A secret that cannot be decrypted (no key, wrong key) is left out and logged by
  name only; the step then fails with `unknown secret`.
- **At rest** secrets are AES-256-GCM (`ring`) with a random 96-bit nonce per value; the associated data is
  `scope|name`, so a ciphertext copied to another name or scope does not decrypt. The 32-byte key is 64 hex digits in a
  file read once at start. `radiance-flow secrets-key new --out /etc/radiance-flow/secrets.key` writes one with mode
  0600, never prints it and never overwrites a file. Keep a copy: without the key the saved secrets are unreadable.
  Flow refuses a key file that group or others can read. Without any key, saving a secret is refused with a clear error
  (and the page says so); variables still work.
- **Key location** (`flow.toml`): `[secrets_store] key_file = "/etc/radiance-flow/secrets.key"`; or, with systemd
  `LoadCredential=secrets-key:/etc/radiance-flow/secrets.key`, Flow reads `$CREDENTIALS_DIRECTORY/secrets-key` when
  `key_file` is not set (see `deploy/radiance-flow.service`). A configured `key_file` that is missing or unreadable stops
  the start. `radiance-flow doctor` reports whether the key loaded.
- **Masking and pull requests are unchanged.** A rendered secret's value is in the job's `secrets_used` (to be masked);
  `secrets.*` is refused in pull request runs except in the `env` of a `uses` step. `vars.*` is not secret: never
  masked, and allowed in pull request runs; it follows the same placement rules as every template (not inside `run` text;
  fine in `env`, `with` and pipeline `outputs`). An unknown `vars.X` fails the step with
  `unknown variable`; validation checks the syntax of `vars.X` but cannot know which variables exist.

### 6.1 Variable groups (radiance-flow#29)
Like Azure DevOps Library: a **variable group** is a named set of secrets and variables (e.g. `smtp-hello`, the
hello@radianceph.com mail settings) with a description. A pipeline links it by name and reads its values as
`${{ secrets.X }}` and `${{ vars.X }}`:

```yaml
name: send-mail
groups: [smtp-hello]        # first listed wins over later ones
steps:
  mail:
    run: ./send.sh
    env: { SMTP_HOST: "${{ vars.SMTP_HOST }}", SMTP_PASSWORD: "${{ secrets.SMTP_PASSWORD }}" }
```

- **Names** match `^[a-z][a-z0-9-]{0,63}$` (lower case, exactly as written in the YAML). Validation checks the syntax
  only (and at most 16 groups, no duplicates). A group that does not exist when the run is planned **fails the run** with
  `unknown variable group smtp-hello`; the other groups still resolve. Pull request runs keep today's rules: a group's
  secret is refused there exactly as any other secret (only the `env` of a `uses` step), its variables are allowed.
- **Storage.** A group is a row in `variable_groups` (name, description, created and updated, by whom; store migration v7)
  and its values are the `secrets` / `variables` rows with scope `group:<name>`. A secret keeps the same encryption; its
  associated data is `group:<name>|NAME`. Deleting a group deletes its values.
- **Masking is unchanged.** The planner renders a group secret as a sentinel (`mask::sentinel`), so a stored job spec never
  holds a value; it is filled in only when the job goes to the runner (`Engine::arm_picks`).
- **API** (`Secrets` service). Reads need the `monitor` scope: `ListScopes`, `ListGroups` (each group with its counts and
  `used_by`, the saved pipelines that link it). Changes need the `admin` scope and are audited as
  `group.create|update|delete` with the group name, never a value: `PutGroup` (creates, or edits the description),
  `DeleteGroup` (refused while a pipeline links it, naming the pipelines). A group's values use `PutSecret`, `PutVariable`,
  `ListSecrets`, `ListVariables`, `DeleteSecret`, `DeleteVariable` with scope `group:<name>`; saving into a group that does
  not exist is refused (create it first).
- **The page.** Secrets and variables has a third tab, **Variable groups**: a table of groups (name, description, contents,
  used by, updated), **New group**, **Open** (the group's own page with its secrets and variables, the YAML line
  `groups: [name]` with a copy button, Edit and Delete group). Staff see names and variables; changes are owner-only.
- **Moving values into a group (one-off).** `radiance-flow secrets move-scope --from pipeline:posv3-config --to
  group:smtp-hello [--config /etc/radiance-flow/flow.toml]` moves every secret and variable of one scope into another in
  ONE transaction: each secret is opened with its old associated data and sealed again under the new one, nothing is ever
  printed, and each move is audited by name (`secret.move`, `variable.move`). It is idempotent: a name that already exists
  in the target is left alone, a second run changes nothing, and a missing `group:` target is created. It can run
  beside the server (SQLite WAL, 30 s busy timeout) and needs the same `flow.toml` key; run `radiance-flow doctor` first
  to see that the key loads.

### 6.2 An app saves its own secret, and config follows every change (radiance-flow#38)
For an app that mints or rotates a credential itself (Store's operator token for the admin, owner 2026-11-19: "Gawa ng
Store sa server", "30 days + autho refresh"), so the value never passes through a person or a file:

- **One secret, one scope.** The app's token in `apps.toml` gets `secret.put:<scope>/<NAME>`, e.g.
  `secret.put:group:store-admin/STORE_OPERATOR_TOKEN`. With it, `Secrets/PutSecret` on exactly that scope and name is
  allowed (create or replace); the name is compared in capitals, the scope as `normalize_scope` writes it. It is an
  exact match: `secret.put:group:x/*` allows nothing. The token still cannot delete, list, read, or save any other name,
  scope or variable. The audit log says `secret.create|replace` by `<app>:<token name>`, never the value; the group must
  exist (the owner creates it).
- **Every change is an event.** Each `PutSecret`, `DeleteSecret`, `PutVariable` and `DeleteVariable` (from any caller,
  the web page included) publishes a durable event on topic `flow.secrets` (`radiance_flow_core::secrets::SECRETS_TOPIC`):
  key = the scope (`group:store-admin`), type `secret.put|secret.delete|variable.put|variable.delete`, payload
  `{"scope","name","updated_at","by"}`. Never a value. A failed publish is logged and does not undo the change.
- **Config follows by itself.** A subscription (`Events/PutSubscription`, topic `flow.secrets`, key
  `group:<name>`, target pipeline `<app>-config`) starts the app's config pipeline after each change, the way
  `posv3-config` delivers POS v3's settings. A burst of changes starts one run each; the apply step must be safe to
  repeat.

### 6.3 An app reads its own secret by path (radiance-flow#41)
Owner, 2026-11-21 ("bakit kailangan naka pipeline ang pag lagay ng secret?", "hindi ba pedeng gaya ng vault???"). A pipeline
run is no longer the way for an app to get a secret: the app asks Flow for it at a **path**, like Vault KV, and keeps it
in memory or on a tmpfs.

- **Paths.** One per secret, mapping 1:1 to the scope and name: `org/<NAME>` is scope `org`, `group/<group>/<NAME>` is
  `group:<group>`, `repo/<owner>/<repo>/<NAME>` is `repo:<owner>/<repo>` (lower case), `pipeline/<name>/<NAME>` is
  `pipeline:<name>`. Names are compared in capitals (`.../headplane_oidc_secret` reads `HEADPLANE_OIDC_SECRET`). A path
  that is none of these, or has an empty segment, `.`/`..`, or a name that is not `A-Z0-9_`, is a 400.
- **Read.** `GET /v1/secrets/<path>` with `Authorization: Bearer <app token>` answers
  `{"path","value","version","updated_at"}` (`version` is the save time in ms: it changes with every save). A path
  ending in `/` (`GET /v1/secrets/group/headscale-oidc/`) lists names: `{"prefix","names","paths"}`, only the names the
  token may read, never a value. The same as the `Secrets` RPCs `GetSecretValue` and `ListSecretNames` (gRPC, and Connect
  JSON at `POST /radiance.flow.v1.Secrets/GetSecretValue`, whose answer is proto3 JSON: `updatedAt`, `version` as strings).
  Responses carry `Cache-Control: no-store`.
- **Policy.** The token scope `secret.get:<path>` in `apps.toml`: an exact path (`secret.get:org/DEPLOY_KEY`) or a prefix
  with ONE trailing `*` (`secret.get:group/headscale-oidc/*`); a `*` anywhere else allows nothing. The admin scope does
  NOT imply it (nor does `monitor`): a read is always explicit. A path the token may not read is a 403 whether or not the
  secret exists, so a probe learns nothing; a 404 only means "inside your scope, not saved".
- **Where.** Answered only on the mesh listener (`100.115.18.3:50052`, and only to a caller whose address is in 100.64.0.0/10
  or fd7a:115c:a1e0::/48; loopback is NOT the mesh, because a proxy on this machine looks like 127.0.0.1) and the unix
  socket. The public listener (`live.radianceph.com:8443`) answers a plain 404 to the REST path and to both RPCs over
  Connect and gRPC, before the token is even read (`serve::public_guard`, `serve::mesh_guard`, `serve::unix_guard`). One
  function (`connect::method_name`) turns a path into a method name for both the guards and the router, the guard also
  judges a decoded, slash-collapsed, lower-case copy, and the web app's Connect route refuses reads outright. Each
  listener marks its requests (`serve::REACH`) and `GetSecretValue`/`ListSecretNames` re-check it: no mark, or a public
  one, is a 404.
- **Audit and rate.** Every read is audited as `secret.read` (target = the path, detail = `token <app>:<name> from <address>`,
  `local` on the socket), a refused one as `secret.read.denied`, a listing as `secret.list`; never a value. A token may
  read 60 times a minute (429 after). No value is ever in a log line, an error or the audit log.
- **CLI.** `radiance-flow secrets get <path> [--url U] [--token-file F] [--out FILE | --env NAME]`. The token is read from
  a file (`--token-file`, or `$FLOW_TOKEN_FILE`), never the command line; `--url` is `http://100.115.18.3:50052`
  (default, or `$FLOW_URL`) or `unix:/run/radiance-flow/grpc.sock`. Without `--out` the value goes to stdout; `--out` writes
  it to a file created 0600 (a temp file renamed into place; a symbolic link or a directory is refused); `--env NAME`
  writes `NAME='value'` (POSIX single quotes, each quote written as `'\''`, so $, backticks and backslashes are inert; refused for a value with a line break), so with `--out` it is an
  `EnvironmentFile=`. For systemd:

  ```
  [Service]
  RuntimeDirectory=headplane
  ExecStartPre=/usr/local/bin/radiance-flow secrets get group/headscale-oidc/HEADPLANE_OIDC_SECRET \
      --token-file=/etc/headplane/flow.token --out=%t/headplane/oidc-secret
  ```
- **The web app** shows each secret's path with a copy button (Secrets and variables).
- **First users:** Headplane and headscale OIDC client secrets (radianceph#120), group `headscale-oidc`, token scope
  `secret.get:group/headscale-oidc/*`.

## 7. Code quality (radiance-flow#23)
Owner, 2026-11-18 ~00:25 PHT ("code quality?" -> Checks + summary page, Coverage, Security scanning). Compiled tools on
ribs02, no monthly cost; Flow keeps the results per repository and commit and shows them on the pull request's check run
and in the web app (**Repositories -> a repository -> Code quality**).

### 7.1 The steps
All five write their result the same way (7.2) and exit 0 when they ran, even when they found problems: Flow's own
gate (7.4) decides if the check fails. A step fails only when it could not do its job (a missing or malformed report, a
scanner that is not installed, a report over 20 MB). Reports are untrusted input: read with a 20 MB cap, parsed with no
DTDs and bounded node counts, at most 10 000 findings kept, and Flow only ever shows them as text.

| step | with | notes |
|---|---|---|
| `test-report` | `files`: JUnit XML globs | cargo-nextest, vitest (`--reporter=junit`), PHPUnit (`--log-junit`), pytest... A failed test becomes an annotation when the report has `file` and `line`. |
| `coverage` | `files`: globs; `format`: `auto` (default), `lcov`, `cobertura`, `clover`, `llvm-cov`; `strip`: path prefixes to cut; `repo` and `ref` (`${{ source.ref }}`) or `pr`, with `GITHUB_TOKEN` in `env` and `network: true`, for **diff coverage**; `diff_min`: a percent (0 to 100): on a pull request the step fails, after reporting, when the changed lines are covered less than that (or when the diff cannot be read); off a pull request nothing is gated | Totals and per-file lines and branches. Paths are made relative to the workspace. cargo-llvm-cov JSON: the tool's own totals are used; its per-line data (for diff coverage only) is derived from the region segments and is approximate. |
| `scan-secrets` | `path` (default `.`), `mode`: `dir` (default, the files) or `git` (the history), `config`, `timeout` | `gitleaks dir --redact`; the matched text is never read, a finding is rule + file:line + gitleaks' fingerprint; severity `high`. |
| `scan-deps` | `lockfiles`: default `Cargo.lock package-lock.json composer.lock` (the ones that exist; globs allowed), `timeout` | `osv-scanner scan source`; needs `network: true` (it asks osv.dev). One finding per vulnerability group of each package; severity from OSV's `max_severity` score, else the advisory's own word. Exit 1 (vulnerabilities found) is a result, 128 (no packages) is an error. |
| `sast` | `sarif`: SARIF files to import, **or** `config`: Opengrep rules (default `/opt/flow-tools/rules/opengrep-rules`) to run Opengrep with; `kind`: `security` (default) or `lint` (import only); `path` | SARIF from any tool: clippy, phpstan, eslint... `kind: lint` keeps SARIF `error`/`warning`/`note` as lint results; `kind: security` maps `security-severity` (CVSS score) or the level to critical/high/medium/low/info. |

Binaries come from `/opt/flow-tools/bin` (or the input `bin`), installed by `deploy/ribs02/install-quality-tools.sh`
(pinned versions and sha256, root-owned). The steps run them with an argument list, never a shell.

### 7.2 How a result gets from a step to Flow
1. The step builds a `QualityPart` (`proto/radiance/flow/v1/quality.proto`): kind (`tests`, `coverage`, `lint`,
   `security`), tool, totals, findings (rule, severity, file:line, message, fingerprint) and per-file coverage.
2. It writes it as proto3 JSON, gzipped, base64, prefixed `z1:`, into **one line** of `$FLOW_OUTPUT`:
   `flow.quality=z1:...`. Flow keeps at most 64 KB of outputs per job, so the step shrinks the report to 48 KB
   (worst findings and least covered files stay) and records how many it had to drop (`findings_dropped`,
   `files_dropped`; the check run says so). Compression leaves room for thousands of findings.
3. The worker reports the job's outputs as it always did. When the pipeline engine saves the step it takes
   `flow.quality` out of the outputs (so the run page and later steps never carry it), validates it (known kinds,
   bounded numbers and strings, paths with no `..`, secret values of the run masked out) and stores it per run
   (`quality_*` tables, `IF NOT EXISTS`, not a numbered schema version). A refused report is logged and does not fail
   the run.
4. The run's check run gets a summary table; GitHub gets annotations; the web app reads the same rows.

A `run:` step can write `flow.quality` itself the same way: anyone who can edit a pipeline can already do anything a
step can, so a report is as trusted as the pipeline that produced it.

### 7.3 Where results live
Per repository, commit and pipeline run: tests passed/failed/skipped; lint and type errors and warnings; coverage lines
and branches %, per file, and diff coverage of the PR's changed lines; security findings with tool, rule, severity,
file:line and fingerprint. 90 days of records are kept, and the latest default-branch record of every repository,
branch and pipeline is kept for good. "Latest on the default branch" adds up the newest default-branch run of each
pipeline of the repository; a finding is **open** when it is in those runs, **fixed** when it was in the run before and
is gone, and **new** on a pull request when the default branch does not have its fingerprint.

### 7.4 The check run, annotations and the gate
- The pipeline's check run (`flow/<pipeline>`) gets a summary table: tests, coverage and diff coverage, lint and type
  results, findings by severity, and the gate in force.
- Annotations (findings with a file and line, worst first, at most 500) go through the Checks API in updates of at
  most 50 (GitHub's limit), serially and paced by ghclient (one write a second). Which batches were sent is
  remembered, so a retry or a restart never repeats one.
- **Gate** (Repositories -> repo -> Code quality -> Quality settings, owner only): findings at or above a severity
  (`critical`, `high` - the default, `medium`, `low`, or `none`) fail the check; so does any failing test, and line
  coverage below an optional threshold. A run whose steps all passed still ends `failure` with the title "Quality gate
  failed: ...". Lint results do not fail the check by themselves (the lint step's own exit code does). Without the
  GitHub App the same verdict goes into the commit status.

### 7.5 Examples
Rust (cargo-llvm-cov + nextest + clippy as SARIF):
```yaml
name: rust-ci
on: { pull_request: { branches: [main] } }
steps:
  checkout:
    uses: checkout
    network: true
    with: { repo: "${{ source.repo }}", sha: "${{ source.sha }}" }
    env: { GITHUB_TOKEN: "${{ secrets.github }}" }
  test:
    needs: [checkout]
    network: true
    run: |
      cargo llvm-cov nextest --json --output-path llvm-cov.json
      cargo clippy --message-format=json 2>/dev/null | clippy-sarif > clippy.sarif || true
  tests:                                  # nextest writes JUnit with [profile.ci.junit] path = "junit.xml"
    needs: [test]
    uses: test-report
    with: { files: "target/nextest/ci/junit.xml" }
  coverage:
    needs: [test]
    uses: coverage
    network: true
    with: { files: "llvm-cov.json", format: llvm-cov, repo: "${{ source.repo }}", ref: "${{ source.ref }}" }
    env: { GITHUB_TOKEN: "${{ secrets.github }}" }
  lint:
    needs: [test]
    uses: sast
    with: { sarif: "clippy.sarif", kind: lint }
  secrets: { needs: [checkout], uses: scan-secrets }
  deps: { needs: [checkout], uses: scan-deps, network: true }
```
PHP (POS v3: PHPUnit Clover + PHPStan SARIF):
```yaml
name: pos-ci
on: { pull_request: { branches: [main] } }
steps:
  checkout: { uses: checkout, network: true, with: { repo: "${{ source.repo }}", sha: "${{ source.sha }}" }, env: { GITHUB_TOKEN: "${{ secrets.github }}" } }
  phpunit:
    needs: [checkout]
    run: |
      php vendor/bin/phpunit --coverage-clover clover.xml --log-junit junit.xml
      php vendor/bin/phpstan analyse --error-format=sarif --no-progress > phpstan.sarif || true   # needs a SARIF error formatter for phpstan
  tests:    { needs: [phpunit], uses: test-report, with: { files: "junit.xml" } }
  coverage: { needs: [phpunit], uses: coverage, network: true, with: { files: "clover.xml", repo: "${{ source.repo }}", ref: "${{ source.ref }}" }, env: { GITHUB_TOKEN: "${{ secrets.github }}" } }
  phpstan:  { needs: [phpunit], uses: sast, with: { sarif: "phpstan.sarif", kind: lint } }
  sast:     { needs: [checkout], uses: sast }            # Opengrep with the installed rules
  secrets:  { needs: [checkout], uses: scan-secrets }
  deps:     { needs: [checkout], uses: scan-deps, network: true, with: { lockfiles: "composer.lock package-lock.json" } }
```
Node (vitest lcov + ESLint SARIF):
```yaml
name: web-ci
on: { pull_request: { branches: [main] } }
steps:
  checkout: { uses: checkout, network: true, with: { repo: "${{ source.repo }}", sha: "${{ source.sha }}" }, env: { GITHUB_TOKEN: "${{ secrets.github }}" } }
  test:
    needs: [checkout]
    network: true
    run: |
      npm ci --no-audit --no-fund
      npx vitest run --coverage --coverage.reporter=lcov --reporter=junit --outputFile.junit=junit.xml
      npx eslint . --format @microsoft/eslint-formatter-sarif --output-file eslint.sarif || true
  tests:    { needs: [test], uses: test-report, with: { files: "junit.xml" } }
  coverage: { needs: [test], uses: coverage, network: true, with: { files: "coverage/lcov.info", repo: "${{ source.repo }}", ref: "${{ source.ref }}" }, env: { GITHUB_TOKEN: "${{ secrets.github }}" } }
  eslint:   { needs: [test], uses: sast, with: { sarif: "eslint.sarif", kind: lint } }
  secrets:  { needs: [checkout], uses: scan-secrets }
  deps:     { needs: [checkout], uses: scan-deps, network: true }
```
Diff coverage needs the GitHub token in `env` and `network: true` on the `coverage` step; without them (or off a pull
request) it is left out and the totals still come.

## 8. A GitHub token for a job (radiance-flow#28)
Owner, 2026-11-18 (the PM's dialog): use the GitHub App instead of a personal token left in the shared home of the
`ghrunner` user on ribs02. A `job:` step may ask for a short-lived token cut down to the run's repository and one
permission. The App's private key stays on the Flow server; ribs02 holds no long-lived GitHub credential.

```yaml
steps:
  release:
    job: posv3.release
    queue: ribs
    runs_on: [ribs02]
    github_token: write        # read | write; absent = no token
```
- **Validation:** only on `job:` steps (a `run` or `uses` step with it is an error); the value is exactly `read` or
  `write`.
- **Planning** (the step fails with these words, nothing is leased):
  - pull request run: `github_token: not available on pull request runs`;
  - a run with no source repository (manual, schedule, API): `github_token needs a run from a repository`;
  - `write` when the run's ref is not `refs/heads/<default branch>`: `github_token: write only on <default> runs`
    (the default branch is the one Flow learned from the App's repository list; unknown means `write` is refused);
  - `read` works on any branch of the repository.
- **What is stored:** only the request, `JobSpec.github_token` (`read` or `write`) and `JobSpec.github_token_repo`
  (`owner/name`). Flow ignores both unless the job belongs to a pipeline run, and refuses a client dispatch (API,
  schedule, hook) that sets them.
- **At lease time** (where #24 fills secret placeholders) Flow asks the App for
  `POST /app/installations/{id}/access_tokens` with
  `{"repositories":["<name>"],"permissions":{"contents":"<level>","metadata":"read"}}`. Tokens are cached per
  (installation, repository, level) until 5 minutes before they expire (an hour after they are made), apart from the
  cache Flow uses for its own calls. The token goes into `Assignment.github_token` (and
  `Assignment.github_token_level`) only: never the job row, the payload, the spec or a log. Its value joins the job's
  mask set (#24), so logs, outputs and error texts show `***`. The "Set up job" log says `GitHub token: write (repo)`,
  never the value.
- **Failure:** no App connected, or the App does not cover the repository: the attempt fails at once, without a retry,
  with `no GitHub App installation covers <owner/repo>`. Flow never falls back to the personal token. A mint that
  GitHub refuses with 401, 403, 404 or 422 fails the same way, naming the repository. A transient failure (a network
  error, GitHub 5xx or 429, a rate limit or secondary rate limit) goes through the job's normal retries and backoff.
- **`secrets.github_app` and `secrets.github`** (section 6) are never the full installation token: they are a token for
  the run's repository alone with `contents: read`, `pull_requests: read` (diff coverage reads the PR's files) and
  `metadata: read`, cached apart from job tokens (which are contents and metadata only). A write token is only ever a
  job token. So `uses: release` (creates releases) cannot use `github_app`.
- **Who gets it:** machine runners only (the `radiance-flow worker`). A job that asks for a token is never leased to
  a stream runner or an HTTPS (Hostinger) runner; it waits until a machine that may run it is free.
- **The worker's allow-list:** a `[[job]]` in `worker.toml` takes `github_token = "read"` or `"write"`: the most that
  job may get. Absent, the job never gets a token. The worker refuses the job (it fails at once, nothing runs) when the
  assignment brings a token for a job with no `github_token`, a higher level than the job's, a level it does not know,
  or none although the job asked for one. Script steps (`flow.run`, `flow.uses`) never get a token.
- **Delivery:** before the command starts the worker makes `<state_dir>/tok/<job id>-<fence>/` (mode 0700, the job
  user's) with a file `github-token` (mode 0600, the job user's) holding the token, and sets
  `FLOW_GITHUB_TOKEN_FILE=<path>` in the job's environment. The token is never in argv or in any variable. The
  directory is removed when the job ends however it ends (result, timeout, cancel, a dropped task), and a worker
  that starts clears any `tok` directory a killed worker left behind.
- **Limits:** a job that is running when Flow restarts keeps its token, but Flow cannot mask a token it never stored,
  so that one attempt's later log lines are not masked (the token still lives only an hour and one repository).
  `write` needs the App's Contents permission set to write (see docs/GITHUB.md).

## 9. Templates
Owner, 2026-11-23: "gusto ko ganon ang lahat ng ci kita ang jobs at steps. pero may kulang sa ADO pede yung template:
tapos yung reusable ay ilagay sa ... devops-utilities na repository" (dialog: "Idagdag sa Flow + devops-utilities repo").
Like Azure DevOps templates: a pipeline reuses `template:` files from a private repository of the organisation and **the
run page still shows every job and step**, because templates are expanded before validation.

Flow's pipeline has one level, `steps:` (what the run page calls jobs and steps). A `template:` entry in `steps:` stands
for a group of steps (the "jobs" level of Azure DevOps); a `template:` entry inside a template file nests another group;
and a `stepList` parameter lets the caller hand steps to the template (the "steps" level).

```yaml
name: app-ci
resources:
  repositories:
    - repository: devops-utilities            # the alias used after @
      name: Radiance-Philippines/devops-utilities   # optional: default is <org>/<alias>
      ref: v1.0.0                             # a tag or a 40-hex commit sha
steps:
  checkout: { uses: checkout, queue: ribs, runs_on: [ribs02], network: true, with: { repo: "${{ source.repo }}", sha: "${{ source.sha }}" }, env: { GITHUB_TOKEN: "${{ secrets.github }}" } }
  deps:                                       # expands to deps_install (steps are named <entry>_<inner>)
    template: laravel/deps.yml@devops-utilities
    needs: [checkout]
    parameters: { php: "8.3" }
  test:
    template: laravel/test.yml@devops-utilities
    needs: [deps]
```
A template file (`laravel/test.yml` in devops-utilities):
```yaml
description: PHPUnit with a JUnit report
parameters:
  filter: { type: string, default: "" }       # string | number | boolean | object | stepList | jobList
  retries: { type: number, default: 0 }
  mode: { type: string, values: [fast, full], default: fast }
  target: { type: string, required: true }    # required: the caller must give it
steps:
  phpunit:
    run: vendor/bin/phpunit --filter "${{ parameters.filter }}"
    queue: ribs
    runs_on: [ribs02]
    retries: "${{ parameters.retries }}"
  report:
    needs: [phpunit]
    uses: test-report
    env: { PREV: "${{ steps.phpunit.outputs.status }}" }   # same-template steps are renamed for you
  "${{ insert }}": "${{ parameters.extra }}"  # where a stepList parameter's steps go
```

- **Pinned ref.** `resources.repositories[].ref` is a tag or a 40-hex sha, declared once per pipeline. Flow resolves a tag
  to a commit sha (`GET /repos/{repo}/commits/{ref}`, trusted for 5 minutes) and reads every template file **at that
  sha** (`contents?ref=<sha>`, cached by sha). A moving branch (`main`, `master`, `develop`, `dev`, `trunk`, `HEAD`,
  `refs/heads/*`) is refused unless `allow_floating: true` is set on that repository, and then every validation shows a
  warning (`ValidateResponse.warnings`). The expanded YAML is what a run keeps, so a run never reads a template again
  and a rerun uses the same steps.
- **Organisation only, and a list.** A repository whose owner is not the organisation (`Radiance-Philippines`) is
  refused, and so is any repository that is not on Flow's template list: `flow.toml` key `template_repos` (default
  `["Radiance-Philippines/devops-utilities"]`). Nothing else is ever fetched, so a pipeline cannot make Flow read another
  private repository its GitHub credential happens to reach. Flow reads the listed repository with the same GitHub
  credentials as `.flow/*.yml` (the App must cover it). Fork pull requests are refused before any pipeline is read
  (section 5), so a fork can never use a template.
- **Who may make Flow fetch.** Saving a pipeline, running one, a push and the admin's `Validate` fetch templates. A caller
  who only monitors gets validation from what is already loaded, and is told "has not been loaded yet" otherwise: a
  monitor token cannot make Flow reach out to GitHub.
- **Errors never quote a template.** A fetch or parse error names the file, the line and a fixed reason, not its text.
- **`template:` entries** take only `template`, `parameters` and `needs`. `path@alias` names a file in a declared
  repository; inside a template a path without `@` is relative to that template's folder, in the same repository and
  commit. Paths are `[A-Za-z0-9._/-]`, end in `.yml` or `.yaml`, no `..`, no leading `/`.
- **Names.** The expanded step id is `<entry id>_<inner id>` at every level (a step `phpunit` of entry `test` is
  `test_phpunit`; a nested entry `x` inside gives `test_x_leaf`). Use the full id from the pipeline:
  `${{ steps.test_phpunit.outputs.status }}`; inside a template the inner id is enough and is rewritten.
- **`needs`.** In a template, `needs` names steps of that template. A `needs` of the entry itself goes on the steps that
  wait for nothing inside the template. `needs: [test]` on another step means every step of the `test` entry.
- **Parameters** are checked against the template's declarations: unknown names, wrong types, missing `required`
  values and values outside `values` are errors; a parameter with no default and not given is an error. `${{ parameters.x }}`
  (and `parameters.obj.key`) is replaced at compile time; a string that is exactly one expression keeps the parameter's
  type (a number, a map), inside longer text only a string, number or boolean embeds. `${{ parameters.* }}` is refused inside
  `run:` (an expansion error): a value pasted into script text is shell injection. Pass it through `env`
  (`env: { CMD: "${{ parameters.command }}" }`) and use the quoted variable in the script; for a command line,
  `read -r -a argv <<< "$CMD"; "${argv[@]}"` splits it into words without a shell. The same rule as for `${{` in any
  `run`, now stated for parameters at expansion time.
- **Limits.** Nesting 5 deep, at most 200 template entries, 400 expanded steps, 128 KiB per template file, 512 KiB of
  expanded YAML (the budget is spent while values are copied, so a parameter referenced many times, or a template that
  fans out, stops as soon as it passes the limit), 64 KiB per parameter value, 10 repositories; a cycle (`a.yml -> b.yml -> a.yml`) is refused with its path.
- **Security.** The expanded pipeline goes through the same validator as a hand-written one, so the machine rule
  (no `trigger.*` in `env`/`with` of a step on machine labels) and the secrets placement rules apply to template steps
  unchanged, and a pull request run is still untrusted (no `job:` steps, no approvals, secrets only in the `env` of
  `uses` steps). Fork pull requests are still refused. A template cannot declare `on`, `groups`, `resources`, `name`
  or `outputs`: a template file has only `description`, `parameters` and `steps`.
- **The run page.** Each step carries `StepRun.template`, e.g. `laravel/test.yml@devops-utilities (a1b2c3d)` (empty for
  a step written in the pipeline), and the steps list is the expanded one.
- **Local check.** `radiance-flow pipeline expand .flow/ci.yml --templates devops-utilities=../devops-utilities`
  prints the expanded YAML and validates it like Flow does (machine labels `ribs02`, `store-vps`); the commit is not
  looked up locally, files come from the folder.
- **Not supported (yet).** Conditional insertion (`${{ if }}`), `${{ each }}`, templates for `on:` or `params:`.

## 10. Artifacts: one `.html` file per test run (`upload-artifact`)
Owner, 2026-11-23: "saan na pupunta ang evidence? ... walang artifacts page sa flow" -> artifacts only for now (no
dashboard yet), **"tapos .html file lang ang artifact"**, kept on **ribs02 `/srv/data`, 30 days**.

```yaml
  evidence:
    needs: [tests]
    uses: upload-artifact
    queue: ribs
    runs_on: [ribs02]
    with: { files: "evidence.html", name: evidence }
```
| with | |
|---|---|
| `files` | space-separated globs (same rules as `sha256`: inside the workspace, `*` and `?` in one path part). Every match must be a regular file ending in `.html`. |
| `name` | optional; the artifact's name (default: the file name without `.html`). Only with one file. Cleaned to `[A-Za-z0-9._-]`, at most 80 characters. |

- **Only `.html`.** Anything else (`.htm`, `.png`, `.html.txt`, no extension, a file with a NUL byte in its first 4 KB) fails the
  step with a readable error. At most **50 MB per file** and **10 artifacts per run** (counting earlier steps of the same
  run; a name that is uploaded again replaces the old file).
- **Where it goes.** The step runs in the sandbox and only checks and lists (`flow.artifacts` output: name, workspace
  path, size, sha256; hash and size are also in the step's `count` and `bytes` outputs). The **worker** then copies the files
  (`[artifacts]` in `worker.toml`, below) to `<root>/<pipeline>/<run number>/<name>.html`, owned by the worker's user, mode
  0640, folders 0750. The artifact name is cleaned to `[A-Za-z0-9._-]`. The folder of the pipeline is `<readable prefix, at most
  40 characters>-<16 hex of the SHA-256 of the exact pipeline name>`, so two pipelines never share a folder even when their
  names clean to the same text; no `..` and no slash can get in. The worker checks everything again (the step is untrusted):
  `.html`, size, the sha256 against the step's, the NUL sniff, the count. The workspace belongs to an unprivileged user who may
  swap a file for a link at any moment, so the worker opens each file **beneath the workspace without following any symlink and
  without a check-then-open gap** (the workspace directory is opened `O_NOFOLLOW|O_DIRECTORY`, then every name relative to the
  directory it already holds, `O_NOFOLLOW`; no unsafe code). A refused file fails the step.
  A runner without `[artifacts]` fails the step too.
- **What Flow keeps.** Only metadata, per run: name, step, size, sha256 and the key (rebuilt by Flow from the pipeline name and
  run number, never taken from the step); table `artifacts` (`IF NOT EXISTS`, rows dropped after 90 days). `flow.artifacts`
  is removed from every step's outputs, like `flow.quality`, but **only a step whose definition is `uses: upload-artifact` is
  ingested, and only a list the worker rewrote** (every entry has a key that is exactly this run's and no workspace path; else
  the list is refused and logged). The worker also drops `flow.artifacts` from every other job's result, so a `run:` step cannot
  print a list. **The bytes never go through cloud01 on upload.**
- **Retention.** The worker deletes run folders whose newest change is older than `keep_days` (30), at start and every 6
  hours, and logs `artifact cleanup removed runs=… files=… bytes=…`. Empty pipeline folders go too. The web app shows
  "expired after 30 days" from the upload time even before the runner's cleanup ran.

`worker.toml` on ribs02:
```toml
[artifacts]
root = "/srv/data/flow-artifacts"      # <root>/<pipeline>/<run number>/<name>.html
listen = "100.73.89.34:7421"           # the mesh address; without it nothing is served
secret_file = "/etc/radiance-flow/artifacts.secret"   # 0600; the bearer secret Flow sends
keep_days = 30
```
`flow.toml` on cloud01: `[artifacts] url = "http://100.73.89.34:7421"` and `secret_file` (the same secret).

### The run page
**Run -> Artifacts** (tab next to Steps, with the count): name, size, step, uploaded; **Open** (new tab) and **Download**.
Who may: the same as viewing the run (any signed-in session, owner or staff). Endpoints on the web host, session cookie
required (a missing or bad cookie is 401, a principal without the monitor scope 403):
- `GET /_flow/artifacts/<run id>` -> `{"artifacts":[{name, step, size, sha256, createdAt, expiresAt, expired, keepDays}]}`
- `GET /_flow/artifact/<run id>/<name>[?download=1]` -> the file, fetched from the runner on demand over the mesh
  (`GET <url>/a/<key>` with `Authorization: Bearer <secret>`; the runner's listener is read-only, serves only keys of the
  form `<pipeline>/<number>/<name>.html` and opens files `O_NOFOLLOW`) and streamed; nothing is stored on cloud01.
  410 `expired after 30 days` when the time is up or the runner no longer has the file; 503 when `[artifacts]` is not set
  on Flow; 502 when the runner cannot be reached.

The file is somebody's HTML, so it is **sandboxed** and cannot touch Flow:
`Content-Security-Policy: sandbox allow-scripts; default-src 'none'; img-src data:; font-src data:; media-src data:;
style-src 'unsafe-inline'; script-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`
(no `allow-same-origin`: the page gets an opaque origin, so its scripts cannot read Flow's cookies or storage or call Flow;
`default-src 'none'` leaves them no network), plus `X-Content-Type-Options: nosniff`, `Cache-Control: private, no-store`,
`Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, `Content-Disposition: inline` (or
`attachment` for Download).

### Evidence: one self-contained HTML per test run
`report/evidence.yml@devops-utilities` (v1.1.0) builds `evidence.html` from the run's outputs (Playwright JUnit and
screenshots inlined as `data:` URIs and scaled with ffmpeg, PHPUnit JUnit, Clover coverage with a per-file table; failed
tests first) and uploads it with this step. See that repository's README.

## 12. Change-aware CI: run only the tests a pull request affects (owner, 2026-11-30)

Three small pieces, all optional; with none of them used, nothing changes.

**The base commit.** On a `pull_request` run, two more `source.*` expressions are filled from the pull request event
(GitHub's `pull_request.base.sha` and `pull_request.base.ref` at the time of the event; a new push to the pull request
sends a new event and a new run). They are checked like the other `source.*` values (`base_sha`: 40 lowercase hex,
`base_ref`: a branch name of `A-Za-z0-9._/-`; anything else renders as empty) and never taint. On a push, manual or
scheduled run both are empty. Pass them to a step with `env:` / `with:` like any expression:

```yaml
env: { BASE_SHA: "${{ source.base_sha }}", BASE_REF: "${{ source.base_ref }}" }
```

`source.changed_files` does not exist on purpose: Flow only fetches the list when a pipeline has `paths` filters, it can
be incomplete, and file names are written by the pull request's author. Use `git diff --name-only $BASE_SHA...HEAD` in
the workspace instead (below).

**Checkout with history.** `checkout` stays a one-commit shallow fetch by default. Two optional inputs:

| input | meaning |
|---|---|
| `base_sha` | 40 hex. Also fetched, so `git diff <base>...HEAD`, `git merge-base` and `--only-changed=<base>` work. Empty (a push run) means "not given". The step fails with one line if the commit is not there afterwards. |
| `depth` | commits of history to fetch for both: `1` to `10000`, or `0` for all of it. Default `1`, or `100` when `base_sha` is given. A pull request with more commits than `depth` since its branch point has no merge base: raise it. |

**A persistent cache folder.** With `[scripts] cache_root` in `worker.toml` every repo gets a folder that survives
between runs, for tools that keep a baseline (Pest `--tia`, test impact data, package caches):

```toml
[scripts]
cache_root = "/srv/build/flow-scripts-cache"   # absolute, plain characters, apart from work_root
cache_keep_days = 30                            # files not written for this long are deleted (1..=365)
```

- Folder: `<cache_root>/<owner>/<name>/`, lower case, made on first use (the two upper folders belong to the worker, mode
  0711; the repo's folder to `user`, mode 0700). It is exposed to the step as `$FLOW_CACHE_DIR` (also to deno scripts: it
  is added to `--allow-read`, `--allow-write` and `--allow-env`). A step cannot set `FLOW_CACHE_DIR` itself.
- The repo is the run's `source.repo`: for a pull request the base repo, for a push the pushed repo. A run with no repo
  (a pipeline saved in Flow itself) gets no `FLOW_CACHE_DIR`.
- Isolation: the sandbox adds the repo's folder to `ReadWritePaths` and binds only that folder into an empty read-only
  `TemporaryFileSystem` over `cache_root`, so a step cannot list, read or write another repo's cache. The folder name is
  made from the checked `owner/name` only (`..`, hidden names and anything but `A-Za-z0-9._-` get no cache).
- Read-only for pull requests: a run whose trigger is `pull_request` (the same test as `source.base_sha`, the
  server's `untrusted_source`) executes code from the PR, so its cache is bound with `BindReadOnlyPaths` and is not in
  `ReadWritePaths` (deno gets it in `--allow-read` only), and the step env has `FLOW_CACHE_READONLY=1`. Push, manual and
  schedule runs get it read-write and no `FLOW_CACHE_READONLY`. The server puts this in the step payload
  (`cache_readonly`); a pipeline's `env` / `with` cannot set it (`FLOW_*` env names are reserved, `with` keys only become
  `FLOW_WITH_*`). A pull request reads what the last push run saved and writes to its own `$HOME` or workspace.
- Cleanup: every hour with the run-folder sweep, `find -delete` (run as `user`, never as root) removes files not written
  for `cache_keep_days` and the folders left empty. There is no size limit: keep what you store small.
- Trust: only push, manual and schedule runs write the cache (code on the repo's own branches); a pull request, which
  may come from anyone who can open one, reads it and cannot poison it. Still keep to data the tool re-verifies (test
  impact graphs, downloaded package archives), never anything a later step executes: a push run trusts what it merged.
- Unset `cache_root` (the default): no folder, no `FLOW_CACHE_DIR`, the sandbox arguments are exactly as before.

### Pest: `--tia` on pull requests, the full suite on main

```yaml
name: board-tests
on:
  pull_request: { branches: [main] }
  push: { branches: [main] }
steps:
  checkout:
    uses: checkout
    network: true
    with:
      repo: "${{ source.repo }}"
      sha: "${{ source.sha }}"
      base_sha: "${{ source.base_sha }}"      # empty on main: shallow, as before
    env: { GITHUB_TOKEN: "${{ secrets.github }}" }
  test:
    needs: [checkout]
    run: |
      composer install --no-interaction --prefer-dist
      if [ -n "$BASE_SHA" ]; then
        # pull request: the cache is read-only, so copy the baseline main saved into $HOME and run there
        export PEST_TIA_DIR="$HOME/pest-tia"
        mkdir -p "$PEST_TIA_DIR" && cp -a "$FLOW_CACHE_DIR/pest-tia/." "$PEST_TIA_DIR/" 2>/dev/null || true
        # only the tests the changed files can affect
        vendor/bin/pest --tia
      else
        # main: the only run that writes the cache: the whole suite, and rebuild the baseline for the pull requests
        export PEST_TIA_DIR="$FLOW_CACHE_DIR/pest-tia"
        vendor/bin/pest --tia --fresh
      fi
    network: true
    timeout: 1800
    env: { BASE_SHA: "${{ source.base_sha }}" }
```

### Playwright: `--only-changed` on pull requests

```yaml
steps:
  checkout:
    uses: checkout
    network: true
    with: { repo: "${{ source.repo }}", sha: "${{ source.sha }}", base_sha: "${{ source.base_sha }}", depth: "200" }
    env: { GITHUB_TOKEN: "${{ secrets.github }}" }
  e2e:
    needs: [checkout]
    run: |
      npm ci
      if [ -n "$BASE_SHA" ]; then
        npx playwright test --only-changed="$BASE_SHA"
      else
        npx playwright test
      fi
    network: true
    env: { BASE_SHA: "${{ source.base_sha }}", PLAYWRIGHT_BROWSERS_PATH: "${{ vars.PLAYWRIGHT_BROWSERS_PATH }}" }
```

Keep a full run on main so a change the tool cannot map (config, lock files) is still caught before release.

## 11. The web app signs in with Radiance ID (owner, 2026-11-30)

Flow web (https://flow.radianceph.com) signs people in with Radiance ID (https://id.radianceph.com, OpenID Connect,
authorization code flow with PKCE S256). It replaces the admin handoff (`/auth/handoff`, `handoff_secret_file`, the
admin's **Open Flow**): there is no fallback, and `radiance-flow web handoff` is gone.

- **Flow:** an unauthenticated page goes to `/auth/signin`, which redirects to Radiance ID with a fresh state, nonce and
  PKCE verifier (kept ten minutes, usable once, and tied to the browser by a short-lived `__Host-flow_oidc` cookie).
  `/auth/callback` swaps the code for an ID token (client secret from a file), checks the RS256 signature against the
  issuer's JWKS (cached; fetched again for an unknown `kid`, at most every 30 s), `iss`, `aud`/`azp`, `exp`, `iat`, `nonce`,
  then sets the same session cookie as before. `/signed-out` is the screen with the **Sign in with Radiance ID** button.
- **Roles:** Radiance ID issues no role claim (only `sub`, `name`, `email`, `email_verified`), so the role comes from
  `[web.oidc] owners` (admin scope) and `staff` (monitor scope), matched on a **verified** email, case-insensitive;
  owners win. Anyone else, an unverified email, or an account with no email gets a 403 page and no session.
- **Sign out** ends Flow's session and goes to the issuer's `end_session_endpoint` when discovery lists one (Radiance ID
  has none today), else to `/signed-out`. The Radiance ID session itself stays, so signing in again is one click.
- **Old config:** `handoff_secret_file` and `admin_url` under `[web]` still parse and only log a warning. `[web]` with no
  `[web.oidc]` refuses to start.

### For whoever deploys

1. Radiance ID's clients are fixed in the admin repo (`config/iam.php` `oidc.clients`, each with a fixed UUID id and its one
   return address) and made on the host with `php artisan iam:oidc-client make <name>`. Add a client `flow` there (name
   `Radiance Flow`, a new UUID, redirect URI exactly `https://flow.radianceph.com/auth/callback`; the admin repo needs
   this change and a deploy), then on the admin host run `php artisan iam:oidc-client make flow`: it prints the secret
   once. Scopes `openid email profile`; PKCE S256; no role claim exists, which is why `owners`/`staff` are in flow.toml.
2. Put the printed client secret in Flow Secrets and write it to the file named in `client_secret_file` on store-vps
   (owner-only, one line).
3. Add to `/etc/radiance-flow/flow.toml` (the old `handoff_secret_file` / `admin_url` lines can go):

```toml
[web.oidc]
issuer = "https://id.radianceph.com"
client_id = "<the flow client id (UUID) from admin config/iam.php>"
client_secret_file = "/etc/radiance-flow/oidc-client-secret"
redirect_uri = "https://flow.radianceph.com/auth/callback"
owners = ["<owner email>"]
staff = ["<staff email>", "..."]
```

4. Deploy the new binary and `web/dist`, restart Flow, open https://flow.radianceph.com: it should land on Radiance ID.
   Check an owner, a staff and an unlisted account (403). Retire `FLOW_HANDOFF_SECRET` and the admin's `/flow/open`.
