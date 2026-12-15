#!/usr/bin/env bash
# Create an unprivileged Proxmox LXC container running a Fox app with the
# same systemd unit and environment file as a VPS (docs/en/deploy.md).
#
# Run on the Proxmox host as root, from a checkout with the release binary
# built (cargo build --release -p fox-deploy-example):
#
#   CTID=210 CT_HOSTNAME=fox-app TEMPLATE=local:vztmpl/debian-13-standard_13.1-1_amd64.tar.zst \
#     deploy/lxc/proxmox-create.sh target/release/fox-app /path/to/fox-app.env
#
# Optional: STORAGE (local-lvm), BRIDGE (vmbr0), IP (dhcp or a.b.c.d/nn,gw=…),
# MEMORY (512), CORES (1), DISK (4).
set -euo pipefail

binary=${1:?usage: proxmox-create.sh <fox-app binary> <env file>}
env_file=${2:?usage: proxmox-create.sh <fox-app binary> <env file>}
here=$(cd "$(dirname "$0")" && pwd)
unit="$here/../systemd/fox-app.service"

: "${CTID:?set CTID, the container id}"
: "${TEMPLATE:?set TEMPLATE, e.g. local:vztmpl/debian-13-standard_13.1-1_amd64.tar.zst}"
CT_HOSTNAME=${CT_HOSTNAME:-fox-app}
STORAGE=${STORAGE:-local-lvm}
BRIDGE=${BRIDGE:-vmbr0}
IP=${IP:-dhcp}
MEMORY=${MEMORY:-512}
CORES=${CORES:-1}
DISK=${DISK:-4}

for file in "$binary" "$env_file" "$unit"; do
  [ -f "$file" ] || { echo "missing $file" >&2; exit 1; }
done
if pct status "$CTID" >/dev/null 2>&1; then
  echo "container $CTID already exists; refusing to touch it" >&2
  exit 1
fi

# Unprivileged, with nesting: systemd inside needs it for its sandboxing
# (ProtectSystem, PrivateTmp…).
pct create "$CTID" "$TEMPLATE" \
  --hostname "$CT_HOSTNAME" \
  --unprivileged 1 \
  --features nesting=1 \
  --cores "$CORES" --memory "$MEMORY" --swap 0 \
  --rootfs "$STORAGE:$DISK" \
  --net0 "name=eth0,bridge=$BRIDGE,ip=$IP" \
  --onboot 1
pct start "$CTID"
# Wait for the container's systemd to come up.
for _ in $(seq 1 30); do
  pct exec "$CTID" -- systemctl is-system-running --quiet 2>/dev/null && break
  state=$(pct exec "$CTID" -- systemctl is-system-running 2>/dev/null || true)
  [ "$state" = degraded ] && break
  sleep 1
done

pct push "$CTID" "$binary" /usr/local/bin/fox-app --perms 0755
pct exec "$CTID" -- install -d -m 0750 /etc/fox
pct push "$CTID" "$env_file" /etc/fox/fox-app.env --perms 0640
pct push "$CTID" "$unit" /etc/systemd/system/fox-app.service --perms 0644
# Listen on the container's network so the host proxy can reach it.
pct exec "$CTID" -- install -d /etc/systemd/system/fox-app.service.d
pct exec "$CTID" -- sh -c 'printf "[Service]\nEnvironment=FOX_ADDR=0.0.0.0:8080\n" > /etc/systemd/system/fox-app.service.d/listen.conf'
pct exec "$CTID" -- systemctl daemon-reload
pct exec "$CTID" -- systemctl enable --now fox-app

for _ in $(seq 1 20); do
  if pct exec "$CTID" -- env FOX_ADDR=127.0.0.1:8080 /usr/local/bin/fox-app probe /readyz; then
    echo "container $CTID: fox-app is ready on port 8080"
    exit 0
  fi
  sleep 1
done
echo "fox-app did not become ready; see: pct exec $CTID -- journalctl -u fox-app" >&2
exit 1
