#!/usr/bin/env bash
# Start Radiance Flow (`radiance-flow serve`) with its live hub compat routes and run the same contract test the Node
# hub passes. Same caps and origin as run-node-hub.sh.
#   bash contract/hub/run-flow.sh                     # uses target/debug/radiance-flow
#   FLOW_BIN=target/release/radiance-flow HUB_SLOW=1 bash contract/hub/run-flow.sh
#   FLOW_TLS=1 bash contract/hub/run-flow.sh     # through the public TLS listener, as after the hub swap
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"
bin="${FLOW_BIN:-$root/target/debug/radiance-flow}"
port="${HUB_PORT:-3912}"
origin="https://posv3.example.test"
tmp="$(mktemp -d -p "$root" .flowhub.XXXXXX)"
secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
printf '%s' "$secret" > "$tmp/live-secret"
chmod 600 "$tmp/live-secret"
scheme=http
if [ "${FLOW_TLS:-0}" = 1 ]; then
    # the public listener as the hub swap runs it: TLS with hyper's auto (HTTP/1.1 + h2) builder
    scheme=https
    openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=localhost -keyout "$tmp/key.pem" -out "$tmp/cert.pem" 2>/dev/null
    listen="[public]
enabled = true
listen = \"127.0.0.1:$port\"
cert = \"$tmp/cert.pem\"
key = \"$tmp/key.pem\""
else
    listen="tailnet = \"127.0.0.1:$port\""
fi
cat > "$tmp/flow.toml" <<TOML
db = "$tmp/flow.sqlite"
apps = "$tmp/apps.toml"
$listen
[compat]
secret_file = "$tmp/live-secret"
origins = ["$origin"]
max_lines = 40
max_per_ip = 20
TOML

RUST_LOG=warn "$bin" serve --config "$tmp/flow.toml" &
pid=$!
cleanup() { kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; rm -rf "$tmp"; }
trap cleanup EXIT

up=0
for _ in $(seq 1 100); do
    if node -e "process.env.NODE_TLS_REJECT_UNAUTHORIZED='0'; require('$scheme').get('$scheme://127.0.0.1:$port/health',r=>process.exit(r.statusCode===200?0:1)).on('error',()=>process.exit(1))"; then up=1; break; fi
    kill -0 "$pid" 2>/dev/null || { echo "run-flow: radiance-flow exited" >&2; exit 1; }
    sleep 0.1
done
[ "$up" = 1 ] || { echo "run-flow: no /health" >&2; exit 1; }

HUB_URL="$scheme://127.0.0.1:$port" HUB_SECRET="$secret" HUB_ORIGIN="$origin" HUB_INSECURE=1 \
    HUB_MAX_PER_IP=20 HUB_MAX_CLIENTS=40 HUB_SLOW="${HUB_SLOW:-0}" \
    node --test "$here/contract.test.mjs"
