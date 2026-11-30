# Using Radiance Flow from your app (start here)

Radiance Flow is the one service every Radiance app uses for background work and live updates. It's a Rust service on
store-vps; this repo is its source. Before you add a queue, cron, Pusher/Socket.io/SSE, Redis pub/sub or a CI tool to
an app, use Flow instead (owner rulings: Flow is the official CI/CD for every app and site; store-loco has no queue of
its own when it runs on Flow).

| You want | Flow gives you | Section |
|---|---|---|
| Background work / a queue | jobs with retries, leases, a Failed list, Retry from the web | [1](#1-dispatch-a-job) |
| Cron | schedules (Asia/Manila), every run leaves a record | [4](#4-schedules-instead-of-cron) |
| Apps telling each other things | pub/sub events | [2](#2-publish-an-event) |
| Live updates in the browser (chat, notifications, live lists) | WebSocket lines fed by events | [3](#3-live-updates-in-the-browser-chat-and-messaging) |
| Webhooks in / out | `/hooks/<id>`, signed outbound deliveries | [PROTOCOL.md §4](PROTOCOL.md#4-webhooks) |
| CI/CD | pipelines (`.flow/*.yml` in your repo), steps in bash/Deno/Lua | [STEPS.md](STEPS.md) |

The full contract is `proto/radiance/flow/v1/*.proto`; the wire details are in [PROTOCOL.md](PROTOCOL.md).

## Addresses

| From | Use | Address |
|---|---|---|
| Anything on the internet (PHP on Hostinger, a browser, a server elsewhere) | Connect JSON (`POST /radiance.flow.v1.<Service>/<Method>`), WebSocket `/ws`, webhooks `/hooks/<id>` | `https://live.radianceph.com:8443` |
| Our machines on the tailnet | gRPC (binary protobuf, HTTP/2) | `100.115.18.3:50052` |
| An app on store-vps itself | gRPC over a unix socket | `/run/radiance-flow/grpc.sock` |
| People | the web app (jobs, schedules, runners, events, pipelines) | `https://flow.radianceph.com`, signed in with Radiance ID (id.radianceph.com), see [STEPS.md §11](STEPS.md) |

## What you need from the owner first

Nothing below works without these, and each one is set up **only after the owner approves it in a dialog**. The
Radiance Flow session (or whoever runs store-vps) makes them; you never edit store-vps yourself.

1. **An app token**: 64 hex characters, with scopes. Flow keeps only its SHA-256. Ask for exactly what you need:
   - `dispatch:<queue glob>` (e.g. `dispatch:pickleboard*`): start jobs on your queues;
   - `publish:<topic glob>` (e.g. `publish:pickleboard.*`): publish events;
   - `subscribe:<topic glob>`: read events over gRPC/Connect;
   - `schedules:<name glob>` and `queues:<name glob>`: manage your own schedules and queue caps (a schedule may only
     target what the token may dispatch);
   - `pipelines:<name glob>`: start your pipelines;
   - `secret.put:<scope>/<NAME>` (e.g. `secret.put:group:store-admin/STORE_OPERATOR_TOKEN`): save exactly that one
     secret with `Secrets/PutSecret`, for an app that mints or rotates its own credential. Exact match, never a glob; it
     cannot delete, list or touch any other secret ([STEPS.md §6.2](STEPS.md));
   - `secret.get:<path>` (e.g. `secret.get:group/headscale-oidc/*`, a trailing `*` is a prefix; the admin scope does not
     imply it): read your own secrets by path, see "6. Read your own secrets" below.

   The token reaches your server without being printed (written straight into its env file or secret store). Never
   commit it, never log it, never put it on a command line.
2. **For browsers (WebSocket):** a **ticket secret** for your app (Flow's `[[ticket]]` of kind `flow`), and your site's
   origin (e.g. `https://pickleboard.example`) added to Flow's `[ws] origins`. Without the origin the connection is
   refused.
3. **Your topics' settings** (owner sets them with `Events/PutTopic`): how long a topic's events are kept
   (`retentionS`). The default for a new topic is 7 days on Flow's disk; for chat ask for a short one (e.g. 1 hour),
   because your own database is the record, Flow only carries the message.
4. **If your app runs jobs itself** (instead of only dispatching them): a runner registration (Runners → Register a
   runner in the web app, one-time code, then the owner approves it). See [PROTOCOL.md §2 and §5](PROTOCOL.md).
   Flow balances load across runners (least busy first) and every job's history says which runner ran it, starting with a
   "Set up job" section in its log (format in [PROTOCOL.md §5](PROTOCOL.md)).

## 1. Dispatch a job

```sh
curl -sS https://live.radianceph.com:8443/radiance.flow.v1.Jobs/Dispatch \
  -H "Authorization: Bearer $FLOW_TOKEN" -H 'Content-Type: application/json' \
  -d '{"spec": {"name": "pickleboard.digest.send", "queue": "pickleboard", "payload": "'"$(printf '{"user":42}' | base64 -w0)"'"},
       "requestId": "digest-42-2026-11-18"}'
```

- Names: lower-case letters, digits and `._:-/`, starting with a letter or digit (`<app>.<area>.<action>`).
- `payload` is base64 (proto3 JSON `bytes`), at most 1 MB.
- `requestId` makes the call safe to repeat (24 h). `uniqueKey` (+ `"coalesce": true`) keeps one running job plus one
  follow-up per key: see PROTOCOL.md §1.
- Delivery is **at least once**: a handler must be safe to run twice.

## 2. Publish an event

```sh
curl -sS https://live.radianceph.com:8443/radiance.flow.v1.Events/Publish \
  -H "Authorization: Bearer $FLOW_TOKEN" -H 'Content-Type: application/json' \
  -d '{"event": {"topic": "pickleboard.chat.room-42", "type": "message", "dedupe": "msg-9001",
                 "payload": "'"$(printf '{"id":9001,"from":7,"text":"hi"}' | base64 -w0)"'"}}'
```

- `dedupe` is your own event id: a repeat within the retention is ignored.
- Several at once: `Events/PublishBatch` with `{"events": [...]}`.
- Other apps (or your workers) can start work from an event: `Events/PutSubscription` (owner) turns a topic into jobs.

## 3. Live updates in the browser (chat and messaging)

The pattern: **your server is the record, Flow is the wire.**

```
browser ──POST /messages──► your API (auth, save in YOUR database) ──Events/Publish──► Flow
browser ◄──────────── wss://live.radianceph.com:8443/ws (event frames) ◄──────────────┘
```

1. **One topic per conversation**, e.g. `pickleboard.chat.room-42`.
2. **Your server mints a ticket** for the signed-in user, listing only the topics that user may read (exact names,
   not a wildcard over other people's rooms), valid for a few minutes:
   ```
   body   = base64url(JSON {"t": ["pickleboard.chat.room-42"], "e": <unix seconds when it expires>, "sub": "<user id>"})
   ticket = body + "." + base64url(HMAC-SHA256(<your ticket secret>, body))      // base64url without padding
   ```
3. **The browser connects** to `wss://live.radianceph.com:8443/ws`. Every frame is binary protobuf
   (`ClientFrame` / `ServerFrame` in `proto/radiance/flow/v1/live.proto`; generate the JS with protobuf-es):
   - the server sends `hello`;
   - the browser sends `subscribe{id: "room-42", ticket, topic: "pickleboard.chat.room-42", after: <last offset seen, 0 = only new>}`;
   - the server answers `hello{subscribed}`, then `event{sub, event{offset, type, payload, at}}` for each message;
   - the browser sends `ping{at}` at least every 90 s.
4. **Reconnects:** keep the last `offset` you saw and subscribe again with `after` = that offset; you get what you
   missed (as long as it is within the topic's retention). On `error` 401 mint a new ticket.
5. **Sending** never goes through the WebSocket: the browser posts to your API, your API saves and publishes.
6. **Privacy:** message text sits in Flow's database for the topic's retention, so ask for a short one (§ "What you
   need" 3) and don't put more in the payload than the screen needs.

## 4. Schedules instead of cron

`Schedules/Put` with a token that has `schedules:<app>.*`:

```json
{"name": "pickleboard.digest", "cron": "0 7 * * *", "timezone": "Asia/Manila",
 "job": {"name": "pickleboard.digest.send", "queue": "pickleboard"}, "overlap": "OVERLAP_SKIP", "enabled": true}
```

Sync your schedules from your app's code at boot: `Get` first and keep its `enabled` (the owner's on/off switch in
the web app), `Put` what the code has, `Delete` your own that the code no longer has (`List` returns only yours).

## 5. Rules that apply to every app

- Every change on store-vps (tokens, origins, topics, runners) goes through the owner's dialog first.
- Tokens: SHA-256 only on Flow; the app keeps the token outside git (going forward: SOPS + Flow deploy, issue #18).
- Handlers are idempotent (at-least-once delivery); a lost lease is retried after a backoff (10 s, 1 min, 5 min, 15 min).
- Build and test on ribs02, never on a laptop.

## 6. Read your own secrets (by path)
An app does not get its secrets through a pipeline run: it reads them from Flow at a path, like Vault KV, on the
mesh or the local socket (never over the public address, which answers 404). Ask the owner for a token with
`secret.get:<path>` for exactly your paths; the owner saves the values in the web app (Secrets and variables, each secret
shows its path with a copy button). Paths: `org/<NAME>`, `group/<group>/<NAME>`, `repo/<owner>/<repo>/<NAME>`,
`pipeline/<name>/<NAME>`.

```sh
curl -sS -H "Authorization: Bearer $(cat /etc/myapp/flow.token)" \
  http://100.115.18.3:50052/v1/secrets/group/headscale-oidc/HEADPLANE_OIDC_SECRET
# {"path":"group/headscale-oidc/HEADPLANE_OIDC_SECRET","value":"...","version":1763720000000,"updated_at":1763720000000}
curl -sS -H "Authorization: Bearer ..." http://100.115.18.3:50052/v1/secrets/group/headscale-oidc/   # names, no values
```

From systemd, without keeping the secret on disk: `ExecStartPre=radiance-flow secrets get <path> --token-file F
--out %t/myapp/secret` (a tmpfs, mode 0600; or `--env NAME` for an `EnvironmentFile=`). 403 = the token has no `secret.get`
for that path (admin does not count); 404 = no such secret, or you are not on the mesh; 429 = more than 60 reads a minute.
Read at start (and again when `flow.secrets` says it changed), not per request. Every read is in Flow's audit log by
path and token, never the value ([STEPS.md §6.3](STEPS.md)).
