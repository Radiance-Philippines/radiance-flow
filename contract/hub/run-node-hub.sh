#!/usr/bin/env bash
# Start the Node reference hub (push mode) and run the contract test against it.
#   bash contract/hub/run-node-hub.sh            # fast tests
#   HUB_SLOW=1 bash contract/hub/run-node-hub.sh # plus the heartbeat wait (about 20 s)
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
port="${HUB_PORT:-3911}"
secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"   # 48 hex characters
origin="https://posv3.example.test"
max_clients=40
max_per_ip=20

LIVE_CONFIG=/nonexistent LIVE_SOURCE=push PORT="$port" HOST=127.0.0.1 LIVE_SECRET="$secret" \
    ALLOWED_ORIGINS="$origin" LIVE_MAX_CLIENTS="$max_clients" LIVE_MAX_PER_IP="$max_per_ip" \
    node "$here/reference/server.mjs" &
hub_pid=$!
cleanup() { kill "$hub_pid" 2>/dev/null; wait "$hub_pid" 2>/dev/null; }
trap cleanup EXIT

up=0
for _ in $(seq 1 100); do
    if node -e "require('http').get('http://127.0.0.1:$port/health',r=>process.exit(r.statusCode===200?0:1)).on('error',()=>process.exit(1))"; then up=1; break; fi
    kill -0 "$hub_pid" 2>/dev/null || { echo "run-node-hub: the hub exited" >&2; exit 1; }
    sleep 0.1
done
[ "$up" = 1 ] || { echo "run-node-hub: the hub did not answer /health" >&2; exit 1; }

HUB_URL="http://127.0.0.1:$port" HUB_SECRET="$secret" HUB_ORIGIN="$origin" \
    HUB_MAX_PER_IP="$max_per_ip" HUB_MAX_CLIENTS="$max_clients" HUB_SLOW="${HUB_SLOW:-0}" \
    node --test "$here/contract.test.mjs"
exit $?
