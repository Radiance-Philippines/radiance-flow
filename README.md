# Radiance Flow

One small Rust service, on store-vps, that every Radiance app uses for:

- **jobs**, with leases, retries, checkpoints and a Failed list;
- **pipelines** whose steps pass outputs to the next ones. A pipeline is YAML, kept in Flow or as `.flow/*.yml` in an app's repo;
- **schedules** that replace cron, where every run leaves a record;
- **pub/sub events** between apps;
- **webhooks**, inbound and outbound;
- **WebSocket live lines** for browsers.

**Building an app that needs a queue, cron, events, live updates (chat, notifications), webhooks or CI/CD? Start
with [docs/APPS.md](docs/APPS.md).** The web app is https://flow.radianceph.com (sign in through admin.radianceph.com →
Open Flow).

Owner's request and rulings: issue #1 (2026-11-16).

| Piece | Where |
|---|---|
| Contract (gRPC, Connect JSON, WebSocket frames) | `proto/radiance/flow/v1/*.proto` |
| Engine: SQLite WAL with one writer, leases, fencing, retries, schedules, runners, metrics | `crates/core` |
| Pipeline YAML, templating, matrix, DAG planner | `crates/pipelines` |
| Live topics (memory only), tickets, live hub compat encoding | `crates/events` |
| gRPC, Connect, `/ws`, `/hooks/{id}`, outbound webhooks, the HTTPS job caller, compat routes | `crates/server` |
| Machine runner (allow-list, no shell, never root) | `crates/worker` |
| Rust client | `crates/client` |
| CLI: `serve`, `worker`, `token`, `bench`, `doctor`, `backup`, `export`, `import` | `crates/cli` |
| Live hub contract test (Node; runs against the Node hub and Flow) | `contract/hub` |

## Building

Builds run on ribs02 only, never on the laptop:

```sh
~/.claude/skills/ribs/scripts/ribs-run.sh flow -- 'CARGO_TARGET_DIR=$PWD/target CARGO_BUILD_JOBS=4 cargo test --workspace'
```
