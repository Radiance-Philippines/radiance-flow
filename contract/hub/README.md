# Live hub contract test

Outside-in test for the POS v3 live hub, push mode. It talks HTTP to a URL and nothing else, so one file checks
both the Node hub (today) and Flow's compat routes (later). The Node reference defines the contract: if a test and
`reference/server.mjs` disagree, the test is wrong.

- `reference/server.mjs`: the Node hub, copied unchanged from radiance-pos `live-hub/server.mjs` at origin/main
  `9044ba4d2469560f4ffd6f0d4228aa58c696fb7b` (header comment added).
- `contract.test.mjs`: `node:test`, no npm packages, Node 22+.
- `run-node-hub.sh`: starts the reference hub, waits for `/health`, runs the test, kills the hub by PID.

## Run against the Node hub

Builds and tests run on ribs02, not the laptop:

    ~/.claude/skills/ribs/scripts/ribs-run.sh flow-hubtest -- 'bash contract/hub/run-node-hub.sh'
    ~/.claude/skills/ribs/scripts/ribs-run.sh flow-hubtest -- 'HUB_SLOW=1 bash contract/hub/run-node-hub.sh'   # + heartbeat (about 20 s)
    ~/.claude/skills/ribs/scripts/ribs-clean.sh flow-hubtest

The script uses port 3911 (`HUB_PORT` to change), a random 48-char secret, origin `https://posv3.example.test`,
`LIVE_MAX_CLIENTS=40`, `LIVE_MAX_PER_IP=20`.

## Run against any other URL (Flow)

Start the server with a secret of 32+ characters, one allowed origin and known caps, then:

    HUB_URL=http://127.0.0.1:3911 \
    HUB_SECRET=<the secret> \
    HUB_ORIGIN=<an allowed origin> \
    HUB_MAX_PER_IP=20 HUB_MAX_CLIENTS=40 \
    node --test contract/hub/contract.test.mjs

| Variable | Meaning |
| --- | --- |
| `HUB_URL` | base URL (http or https; `HUB_INSECURE=1` accepts a self-signed certificate) |
| `HUB_SECRET` | the shared secret (tickets and pushes), 32+ characters |
| `HUB_ORIGIN` | an origin the server allows |
| `HUB_MAX_PER_IP`, `HUB_MAX_CLIENTS` | the caps the server was started with (also checked in `/status` caps) |
| `HUB_SLOW=1` | include the heartbeat test |

Needs: the server holds no other lines from this address during the run; at least 9 lines of room under the caps
(the cap tests open up to `min(MAX_PER_IP, MAX_CLIENTS)` lines from 127.0.0.1); the test must not run against a
live shop hub. Tests run one after another and each uses its own random slug `ct-<hex>`. Note that `/status`
shops from earlier runs stay visible until the server idles them (15 min) or restarts.

## Pinned behaviours

Routing and common
- Every response has `X-Content-Type-Options: nosniff`.
- Unknown path 404 (also `/`, `/health/`, `/stream/`, `/push/`), empty body. `GET /push`, `PUT /push`, `POST /stream`,
  `OPTIONS /stream`, `POST /status` are all 404.

`/health` (any method, query ignored)
- 200, `Cache-Control: no-store`, `Content-Type: application/json`, compact JSON with exactly
  `ok, source:"push", clients, shops, up` in that order. `clients` counts open lines, `shops` known shops.

`/push` (POST only)
- Signature: `X-Live-Time` + `X-Live-Signature` = lower-case hex HMAC-SHA256 of `"<time>." + raw body`. Missing,
  wrong, upper-case hex, short, other body, time changed, no time prefix, non-numeric or empty time, skew over 120 s
  (past or future): 401, empty body, `badPushes` +1. A time within the skew (also fractional) is fine.
- Order of checks: size (413, even unsigned) then signature (401) then JSON (400).
- Body over 2 MiB: 413 (a client may see a connection reset instead; the hub stays up). Exactly 2 MiB is taken.
- Signed bad or empty JSON: 400, empty body, counts neither as push nor bad push.
- Valid JSON that is not `{shops:{...}}` (`null`, `[]`, `5`, `"x"`, `{}`, `{"shops":null}` ...): 200 `taken` 0.
- 200: `Content-Type: application/json`, body exactly `{"ok":true,"taken":N}`.
- `taken` counts rows with `Number(id)` an integer above the shop's last id (ids must keep rising inside one push,
  last id updates per row) and `Number(person)` an integer; `"2"` is accepted, `2.5`, `"abc"`, missing are not.
- Slugs must match `^[a-z0-9_-]{1,64}$`; others are skipped (no shop created). A non-array value is skipped.
  A valid slug with `[]` still creates the shop (`lastEvent` 0, `lastAt` null).
- Counters: `pushes`, `taken`, `lastPushAt` (ISO) after good pushes.

`/stream?t=<ticket>&after=<id>` (GET only)
- Order of checks: origin (403) then ticket (401) then capacity (503) then per person (429).
- CORS: allowed Origin gives `Access-Control-Allow-Origin` echo plus `Vary: Origin` (also on the 401, 429, 503);
  other, `null`, trailing-slash or different-case origin: 403 with no CORS headers and no `refusedTicket` bump;
  no Origin: allowed, no ACAO, no Vary.
- Ticket `b64url(JSON{s,p,e}).b64url(HMAC-SHA256(secret, first part))`. 401 + `Cache-Control: no-store`, empty body,
  `refusedTicket` +1 for: missing, empty, over 512 chars (exactly 512 is fine), no dot, empty signature, bad signature,
  tampered body, expired `e`, `e` missing/string/null, bad slug (missing, not a string, upper-case, empty, 65 chars,
  space), `p` not a positive integer (0, negative, fractional, string, null, missing), broken base64, non-JSON, JSON
  `null`/array/string.
- Three parts: `split('.', 2)`, so `body.sig.extra` is accepted when `body.sig` verifies; `a.b.c` is refused.
- 200 headers: `Content-Type: text/event-stream; charset=utf-8`, `Cache-Control: no-cache, no-store, no-transform`,
  `X-Accel-Buffering: no`, `Connection: keep-alive`. First bytes exactly `retry: 3000\n\n`, then nothing until an event.
- Frame: `id: <id>\nevent: <type with [^a-z_] removed>\ndata: <JSON>\n\n`. Missing/null/numeric type gives an empty name.
- Only the ticket's own person in the ticket's own shop gets an event; every line of that person gets it. Order kept.
- Resume start = max(`Last-Event-ID`, `after`) with `Number()` coercion (NaN is 0). If that is <= 0, only events newer than
  the shop's last id come. Otherwise buffered events above it for this person replay first, oldest first, then live.
  A start above the shop's last id also silences ids up to it (`after=50`, push 20: not delivered, push 60: delivered).
- Buffer: last 2000 events per shop (shared by all people). 2100 pushed, `after=1`: first replayed id is 101, last 2100,
  `buffered` 2000.
- Caps: 9th line for one person in one shop is 429 + `Retry-After: 15` (`refusedPerson`); other person or other shop is
  unaffected; a closed line frees a place. Above `min(HUB_MAX_PER_IP, HUB_MAX_CLIENTS)` lines: 503 + `Retry-After: 15`
  (`refusedFull`), and 503 wins over the per-person 429 while full; a bad ticket is still 401 and a bad origin 403.
- Heartbeat (slow): a quiet line gets `: hb\n\n` between about 15 and 22 s after opening (reference: 15 to 20 s).

Payload bytes (`JSON.stringify(typeof p === 'string' ? JSON.parse(p) : p)`)
- Key order kept, except integer-like keys sort first and ascending (`{"b":1,"2":2,"1":3}` gives `{"1":3,"2":2,"b":1}`);
  duplicate key: last value, first position; `__proto__` is an ordinary key.
- Non-ASCII and `/` unescaped; `\"` `\\` `\n` `\t` `\r` `\b` `\f` as such; other control characters as lower-case
  `\u00xx`; DEL, U+2028, U+2029 raw; lone surrogates as lower-case `\udxxx`.
- Numbers as JS prints them: `1.0` is `1`, `1.5e300` is `1.5e+300`, `-0` is `0`, `1e20` is plain digits, `1e21` is
  `1e+21`, `1e-7` is `1e-7`, `0.000001` is plain, integers above 2^53 round, `1e400` becomes `null`.
- A string payload is parsed as JSON (object, number, `null`, `true`, string); a string that is not JSON (also empty or
  blank) gives `{}`. `null` or a missing payload gives `{}`; `false`, `0`, `[]` stay as they are.
- A replayed frame has the same bytes as the live frame.

`/status` (GET only, signed over the literal body `status`)
- Unsigned, wrong secret, signed over another body (also a push body), stale time, upper-case hex: 401, empty body.
  A refused `/status` does not count as a bad push.
- 200, `Cache-Control: no-store`, JSON keys: `ok, source, at, started, up, node, lines, caps, shops, counts, memory,
  cpuPct, loop, service, machine`; shapes as in the issue. `caps` equals the started caps plus `perPerson` 8,
  `keepEvents` 2000, `keepMinutes` 15. Per shop `{lines, people, buffered, lastEvent, lastAt}`.
- `counts` by delta: `opened`, `refusedTicket`, `refusedPerson`, `refusedFull`, `pushes`, `badPushes`, `taken`.

Quirks pinned on purpose (group "quirks of the reference"; drop them if the migration rules them out)
- `person` of `null`, `""` or `[]` coerces to 0 and counts as taken; `id` `true` is 1, `" 7 "` is 7, `"1e2"` is 100.
- Ticket first part may be padded standard base64 (Node's lenient decoder) when that is what was signed.
- `after=0x5` is 5 (`Number()`).

## Known hazard, not tested

A pushed row that is `null` (for example `{"shops":{"s":[null]}}`) makes the reference throw inside the request handler,
which should crash the Node process (`Number(r.id)` on null; found by reading, not run). Not tested, since it would kill the hub; Flow should skip
such a row (or the compat layer should match the crash, which nobody wants).
