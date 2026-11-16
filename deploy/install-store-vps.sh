#!/usr/bin/env bash
# Phase 3: install Radiance Flow on store-vps. Run from the laptop ONLY after the owner's dialog for this step.
# It does not touch live-hub, :8443, certbot, Store or PostgreSQL: Flow starts on the tailnet and the unix socket only
# ([public] enabled = false). The hub swap is a separate night-time dialog.
#
#   deploy/install-store-vps.sh <ribs02 path of the release binary> <its sha256>
#
# What it does on store-vps (root over the tailnet, ssh alias store-vps):
#   - user rflow (no shell), /opt/radiance-flow, /etc/radiance-flow (700), /var/lib/radiance-flow (systemd StateDirectory)
#   - the binary copied ribs02 → store-vps directly (scp -3 through the laptop's ssh, nothing stored on the laptop),
#     its sha256 checked on both ends
#   - flow.toml (tailnet 100.115.18.3:50052 + /run/radiance-flow/grpc.sock), apps.toml with an admin token for the
#     admin and one for the runners' setup (printed once; Flow keeps only hashes), live-secret copied from
#     /etc/live-hub/secret (the compat routes are off the public internet until the swap)
#   - radiance-flow.service (CPUQuota 50%, MemoryHigh 160M, MemoryMax 256M, Nice 19, …), the backup timer
#   - checks: unit active, ports, /_flow/health over the tailnet, memory, Store's /up before and after
set -euo pipefail
src=${1:?ribs02 path of radiance-flow}
want=${2:?sha256}
here="$(cd "$(dirname "$0")" && pwd)"

have=$(ssh -o BatchMode=yes ribs "sha256sum '$src'" | cut -d' ' -f1)
[ "$have" = "$want" ] || { echo "sha256 on ribs02 is $have, not $want" >&2; exit 1; }

echo "== Store /up before"
ssh -o BatchMode=yes store-vps 'for i in 1 2 3 4 5; do curl -sk -o /dev/null -w "%{http_code} %{time_total}\n" https://127.0.0.1/up; done'

echo "== user, folders"
ssh -o BatchMode=yes store-vps 'id rflow >/dev/null 2>&1 || useradd --system --home-dir /var/lib/radiance-flow --shell /usr/sbin/nologin rflow
install -d -m 755 /opt/radiance-flow
install -d -m 700 -o rflow -g rflow /etc/radiance-flow'

echo "== binary"
scp -3 -q "ribs:$src" store-vps:/opt/radiance-flow/radiance-flow.new
ssh -o BatchMode=yes store-vps "cd /opt/radiance-flow && echo '$want  radiance-flow.new' | sha256sum -c - && chmod 755 radiance-flow.new && mv radiance-flow.new radiance-flow && ./radiance-flow --version"

echo "== config"
ssh -o BatchMode=yes store-vps 'set -e; cd /etc/radiance-flow
[ -f live-secret ] || { install -m 600 -o rflow -g rflow /etc/live-hub/secret live-secret; }
if [ ! -f flow.toml ]; then
cat > flow.toml <<T
db = "/var/lib/radiance-flow/flow.sqlite"
apps = "/etc/radiance-flow/apps.toml"
public_url = "https://live.radianceph.com:8443"
runner_url = "http://100.115.18.3:50052"
unix_socket = "/run/radiance-flow/grpc.sock"
tailnet = "100.115.18.3:50052"

[public]
enabled = false

[compat]
enabled = true
secret_file = "/etc/radiance-flow/live-secret"
origins = ["https://posv3.radianceph.com"]

[ws]
origins = ["https://posv3.radianceph.com", "https://admin.radianceph.com"]
T
fi
if [ ! -f apps.toml ]; then
  admin=$(/opt/radiance-flow/radiance-flow token new --app admin --name admin-laravel --scopes admin)
  echo "$admin" | sed -n "/^\[\[token\]\]/,\$p" > apps.toml
  # the token itself stays on this machine (root only) until the admin'"'"'s FLOW_TOKEN is set, by a later dialog
  ( umask 077; echo "$admin" | sed -n 2p | tr -d " " > /root/radiance-flow-admin.token )
  echo "admin token kept in /root/radiance-flow-admin.token (600, root)"
fi
chown rflow:rflow flow.toml apps.toml && chmod 600 flow.toml apps.toml live-secret'

echo "== units"
scp -q "$here/radiance-flow.service" "$here/radiance-flow-backup.service" "$here/radiance-flow-backup.timer" store-vps:/etc/systemd/system/
ssh -o BatchMode=yes store-vps 'systemctl daemon-reload && sudo -u rflow /opt/radiance-flow/radiance-flow doctor --config /etc/radiance-flow/flow.toml && systemctl enable --now radiance-flow.service radiance-flow-backup.timer && sleep 3 && systemctl is-active radiance-flow'

echo "== checks"
ssh -o BatchMode=yes store-vps 'ss -ltnp | grep -E "radiance-flow|:8443|:443 " ; ls -la /run/radiance-flow/;
curl -s http://100.115.18.3:50052/_flow/health; echo;
systemctl show radiance-flow -p MemoryCurrent -p CPUQuotaPerSecUSec -p MemoryHigh -p MemoryMax;
for i in 1 2 3 4 5; do curl -sk -o /dev/null -w "%{http_code} %{time_total}\n" https://127.0.0.1/up; done'
