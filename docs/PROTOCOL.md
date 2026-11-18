# Radiance Flow: how apps talk to it

The contract is `proto/radiance/flow/v1/*.proto`. It is the same contract over three transports:

| Who | Transport | Where |
|---|---|---|
| store-loco, machine runners, Rust apps | gRPC: binary protobuf over HTTP/2 (`crates/client`) | unix socket `/run/radiance-flow/grpc.sock`, or tailnet `100.115.18.3:50052` |
| PHP on Hostinger (POS v3, the admin) | Connect unary: `POST /radiance.flow.v1.<Service>/<Method>`, proto3 JSON (no protobuf library, no Composer) | `https://live.radianceph.com:8443` |
| Browsers (POS v3 screens, the admin's Flow page) | WebSocket `/ws`, binary protobuf `ClientFrame` / `ServerFrame` (`live.proto`) | same host |

## 1. Connect JSON from PHP

```
POST /radiance.flow.v1.Jobs/Dispatch
Authorization: Bearer <app token>
Content-Type: application/json

{"spec": {"name": "posv3.shops", "queue": "posv3", "payload": "<base64 of the JSON payload>", "tags": ["shop:demo"]},
 "requestId": "shops-2026-11-16T02:00"}
```

- **Field names:** proto3 JSON uses lowerCamelCase (`requestId`, `maxAttempts`, `timeoutS`). snake_case is accepted too.
- **Value encodings:**
  - `bytes` fields (`payload`, `data`, `checkpoint`) are base64.
  - int64 fields come back as strings (`"createdAt": "1763240400000"`) and are accepted as numbers or strings.
  - Enums are names (`"state": "JOB_STATE_COMPLETED"`) or numbers.
- **Answer:** HTTP 200 with the response message.
- **Errors:** HTTP 4xx/5xx with `{"code": "...", "message": "..."}`. The codes are:
  - `unauthenticated` (401)
  - `permission_denied` (403)
  - `invalid_argument` / `failed_precondition` (400)
  - `not_found` (404)
  - `already_exists` (409)
  - `resource_exhausted` (429)
  - `unavailable` (503)
  - `internal` (500)
- **Safe repeats:** `requestId` makes Dispatch safe to repeat for 24 h. A repeat answers `"deduplicated": true` with the first job.
- **`uniqueKey`:** at most one pending or running job per key. A second Dispatch with the same key answers `"deduplicated": true` with the job that holds it.
- **`coalesce`** (`"coalesce": true` in the spec, only meaningful with a `uniqueKey`): "run again after you finish" for event-driven work.
  - A key may then have **one running job and one pending follow-up**.
  - Dispatch while only a running job holds the key creates one pending follow-up. Dispatch while a follow-up already exists returns it (`"deduplicated": true`). Dispatch while the holder has not started yet returns the holder, as without `coalesce`.
  - The follow-up is not eligible to start while another job with the key runs, so two copies never run at once. It becomes eligible as soon as the running job ends (completed, failed for good or cancelled).
  - A job waiting for a retry backoff still counts as the running one, so the follow-up waits for its final outcome.
  - Both survive a Flow restart. Cancelling the follow-up drops it; the running job is unaffected.
  - Without `coalesce` nothing changes. Pipeline step `unique:` and schedules do not coalesce.

**Live lines from `tools/live-forward.php`.** The key is the shop and the audience is the person. The offset is the shop's own rising `rpos_events.event_id`; an offset at or below the shop's last is dropped, as the Node hub did:

```
POST /radiance.flow.v1.Events/PublishBatch
{"events": [{"topic": "pos.live", "key": "demo", "offset": "1234", "type": "notice", "audience": "17",
             "payload": "<base64 of the JSON>"}]}
→ {"taken": 1, "offsets": ["1234"]}
```

## 2. Flow → Hostinger: `POST <site>/_flow/run` (owner's ruling: "the store VPS calls a signed HTTPS URL")

Flow calls the site for every job sent to an HTTPS runner (the admin's Runners → HTTPS runner: URL + signing secret).
A bare site URL gets `/_flow/run` (POS v3); a URL with its own path is called as it is (the admin:
`https://admin.radianceph.com/api/flow/run`). The signature covers the path actually called.

**The request:**

```
POST /_flow/run
Content-Type: application/json
Accept: application/x-ndjson
X-Flow-Time: 1763240400                       unix seconds
X-Flow-Signature: sha256=<hex HMAC-SHA256(secret, "POST\n/_flow/run\n<X-Flow-Time>\n<hex SHA-256 of the raw body>")>
X-Flow-Job: <job id>   X-Flow-Lease: <lease>   X-Flow-Attempt: <n>

{"job": {"id": "...", "spec": {"name": "posv3.snapshot", "payload": "<base64>", "params": {"shop": "demo"}, ...},
         "checkpoint": "<base64 of the last checkpoint, if any>"},
 "fence": "42", "lease": "<32 hex>", "attempt": 2, "deadline": "1763240700000"}
```

**What PHP must do before running anything:**
1. Accept calls only from the store-vps addresses.
2. Check the time (±120 s).
3. Check the signature with `hash_equals`.
4. Use each lease only once (keep the last few hundred, e.g. in `run/flow-leases`).
5. Run **only** the handler names on its own allow-list. An unknown name → HTTP 404, and Flow fails the job with no retry.
6. Take the per-job lock (per shop where it applies). A held lock → HTTP 409, and Flow retries after the backoff.
7. Call `ignore_user_abort(true)` so a dropped connection never kills the run.

**The answer** is `200` with NDJSON, one JSON object per line, flushed as it goes. **The open request is the lease.** Lines:

```
{"type":"log","data":"snapshot shop demo"}
{"type":"heartbeat"}                                   (optional; the open request already holds the lease)
{"type":"checkpoint","data":"<base64, ≤ 64 KB>"}       (a retry gets it back in job.checkpoint)
{"type":"output","outputs":{"rows":"12"}}
{"type":"result","ok":true,"outputs":{"done":"yes"}}   (last; or "ok":false,"error":"...","no_retry":false)
```

Other statuses:
- 400/401/403/404/422 → failed, no retry.
- Any other non-2xx → failed, retried after the backoff.

**If the connection drops before `result`:**
- PHP keeps going and, when it finishes, reports through Connect with its app token and the lease:

  ```
  POST /radiance.flow.v1.Work/Complete
  {"jobId": "...", "lease": "...", "ok": true, "outputs": {...}}
  → {"accepted": true}
  ```
- Flow keeps the lease until the job's deadline. A late answer from an older attempt is refused (`"accepted": false, "reason": "fenced"`). PHP should then drop its result; the newer attempt owns the job.

**Limits:**
- Flow makes at most 3 calls per site at once (the runner's capacity), and runs `heavy` jobs one at a time.
- **Hostinger stops a web request's PHP at about 240 s.** Measured 2026-11-16 on the demo line through posv3's CDN: 60 s and 120 s jobs ran and streamed every line live; 300 s and 600 s jobs stopped at 240 s.
- Flow refuses an HTTPS job whose timeout is over `[https_runner] max_job_s` (220 s) with no retry. Longer work is split into pipeline steps, for example one per shop.
- **A dropped connection does not stop PHP.** A line cut at ~35 s: PHP saw the abort at 40 s and finished at 120 s, so `ignore_user_abort` holds on LiteSpeed. The late `Work/Complete` path is real.
- REMOTE_ADDR on the site is store-vps's own address (the CDN passes it through), so the address allow-list works.
- curl, `proc_open` and the 8.5 CLI (`/opt/alt/php85/usr/bin/php`) are available to jobs.

## 3. WebSocket `/ws` (POS v3 screens)

- **Connect:** `wss://live.radianceph.com:8443/ws`. The Origin must be on `[ws] origins`.
- **Frames:** every frame is a binary `ClientFrame` or `ServerFrame` (`live.proto`); the browser code comes from protobuf-es.

The exchange:
1. On connect, the server sends `hello{version, heartbeatMs}`.
2. The screen sends `subscribe{id, ticket, topic: "pos.live", after: <last event id seen, or 0 for only new>}`. The ticket is the same `Live_hub` ticket posv3 already mints (`b64url({s,p,e}).b64url(HMAC)`, `LIVE_SECRET`). It gives that shop's line and only that person's events.
3. The server sends `hello{subscribed: id, resumedFrom}`, then `event{sub, event{offset, type, payload (JSON bytes), at}}`.
4. The screen sends `ping{at}` at least every 90 s; the server answers `pong{at}`.

**When a line closes:**
- A line that cannot keep up is closed. The screen reconnects with `after` = its last offset and gets what it missed from the last 2,000 events / 15 minutes.
- Errors arrive as `error{sub, code, message}`: 401 (ticket; mint a new one), 403, 429 (too many lines for this person), 503 (full).

## 4. Webhooks

- **Inbound:** `POST /hooks/<id>` starts one job, one pipeline, or a repo's `.flow/` pipelines. The signature checks:
  - GitHub: `X-Hub-Signature-256`, with `X-GitHub-Delivery` used once.
  - Radiance: `X-Radiance-Signature: sha256=hex(HMAC(secret, "<X-Radiance-Timestamp>.<body>"))` within ±5 min, with `X-Radiance-Nonce` used once.
  - Bearer.
- **Outbound:** Flow posts `{"event","delivery","at","data"}` with `X-Radiance-Signature` / `X-Radiance-Timestamp` / `X-Radiance-Event` / `X-Radiance-Delivery`, the same scheme as Radiance Store. A failed delivery is retried as a job.

## 5. Machine runners

`sudo radiance-flow worker setup --url http://100.115.18.3:50052 --name ribs02` reads the one-time code (from the admin's **Register a runner**) from stdin, then waits for the owner's approval. `worker.toml` lists the only jobs this machine runs. Commands run directly, never through a shell, never as root. Parameters arrive as `FLOW_PARAM_<NAME>` / `FLOW_PARAMS` (JSON). Outputs are written as `key=value` lines to `$FLOW_OUTPUT`, and checkpoints to `$FLOW_CHECKPOINT`. The full format is in `crates/worker`.

### Which runner gets a job, and the "Set up job" section

Load is balanced across runners (machine, stream and HTTPS alike). Every ready job goes to the eligible runner with the
most room: lowest running/capacity ratio, then fewest running jobs, then round-robin on a tie. Eligible means the same
rules as always: the runner's queues, the job's `runs_on` labels, the allow-list (`job_names`), one `heavy` job at a time,
the runner is active (not paused, draining, pending or rejected) and has a free slot. A runner never runs more than its
capacity.

When Flow leases a job, the attempt's log opens with a section like this (also sent live on `flow.logs:<job id>`, and kept
whole in the attempt's `output_tail` when the 64 KB tail is cut or replaced by the runner's final tail):

```
::group::Set up job
Runner: ribs02
Runner kind: machine          (machine | stream | https)
Runner id: 01K...
Host: ribs02
OS: Ubuntu 24.04.1 LTS        (unknown when the runner doesn't report it)
Labels: ribs02, linux
Runner version: 0.4.0
Queue: default
Job: demo.build
Attempt: 1 of 5
Waited: 2.5 s                 (ready until leased)
Flow version: 0.4.0
::endgroup::
```

### The Assignment

`Assignment` carries `job` (with its `spec`), `fence`, `lease`, `attempt` and `deadline` (unix ms), plus two fields that
are empty unless the job's pipeline step asked for `github_token` (docs/STEPS.md section 8):

| Field | Meaning |
| --- | --- |
| `string github_token = 6` | a GitHub App installation token for the run's repository, cut down to one permission (about an hour). Only to a machine runner, made at lease time, never stored or logged, masked in the job's output. The worker writes it to a private file and never to argv or the environment. |
| `string github_token_level = 7` | `read` or `write`: the token's permission on contents. The worker refuses a job whose `github_token` entry in `worker.toml` is missing or lower. |

`JobSpec.github_token` (`read` or `write`) and `JobSpec.github_token_repo` hold the request that is stored; only a
pipeline step may set them.

Runners report their OS in the optional `Hello.os` field (the worker sends `PRETTY_NAME` from `/etc/os-release`). The web
app shows this section as the first, collapsed step of a job, and every pipeline run step shows its runner
(`StepRun.runner`).
