#!/usr/bin/env bash
# Installs Ubuntu packages on a GitHub runner with strict timeouts and mirror failover.
# Usage: .github/apt-install.sh PACKAGE...
# GitHub's Azure Ubuntu mirror periodically hangs or fails to resolve, stalling apt-get for 15-30+
# minutes without Acquire timeouts. Fail fast on each mirror and switch to reliable fallbacks.
set -euo pipefail

apt_opts=(
    -o Acquire::http::Timeout=15
    -o Acquire::https::Timeout=15
    -o Acquire::Retries=2
    -o Acquire::ForceIPv4=true
)
sources=/etc/apt/sources.list.d/ubuntu.sources

for mirror in '' http://mirrors.edge.kernel.org/ubuntu/ http://archive.ubuntu.com/ubuntu/; do
    if [ -n "$mirror" ]; then
        echo "apt-install: switching mirror to $mirror" >&2
        if [ -f /etc/apt/apt-mirrors.txt ]; then
            sudo sed -i '/azure\.archive\.ubuntu\.com/d' /etc/apt/apt-mirrors.txt || true
        fi
        if [ -f "$sources" ]; then
            sudo sed -i -E "s|^URIs: .*|URIs: $mirror|" "$sources"
        fi
    fi
    if timeout 120 sudo env DEBIAN_FRONTEND=noninteractive apt-get update -qq "${apt_opts[@]}" \
        && timeout 180 sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "${apt_opts[@]}" "$@"; then
        exit 0
    fi
    sleep 3
done

echo "apt-install: failed to install $* across all mirrors" >&2
exit 1
