#!/usr/bin/env bash
# Rule 2: `run`, `export` and `view` run in a network namespace without a route (loopback only).
# Usage: tests/network-namespace.sh <path-to-flowN6>
set -euo pipefail
BIN=$(realpath "$1")
cd "$(dirname "$0")/.."
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
# Keep test runs out of the FLOW overview (status files, ADR 0014).
export FLOWN6_NO_RUN_STATUS=1
# `view` remembers opened cases: keep them in the temp folder, not in the user's list.
export FLOWN6_CONFIG_DIR="$TMP/config"
# Fixed access token of the local server (ADR 0086).
export FLOWN6_LOCAL_TOKEN="network-namespace-test-token-0123456789"
unshare -rn bash -euo pipefail -c "
  ip link set lo up 2>/dev/null || true
  # No way out:
  if getent hosts example.org >/dev/null 2>&1 && timeout 3 bash -c 'echo > /dev/tcp/93.184.215.14/80' 2>/dev/null; then
    echo 'Namespace has network' >&2; exit 1
  fi
  '$BIN' run --image catalog/fixtures/com.example.chat/14.3.2 --catalog catalog --out '$TMP/case.db' --only android/com.example.chat/messages
  '$BIN' export '$TMP/case.db' --format jsonl --out '$TMP/out.jsonl'
  '$BIN' export '$TMP/case.db' --format case --out '$TMP/out.jsonld'
  '$BIN' export '$TMP/case.db' --format html --out '$TMP/html'
  '$BIN' view '$TMP/case.db' --no-open --port 47123 & pid=\$!
  trap 'kill \$pid 2>/dev/null || true' EXIT
  for i in \$(seq 1 50); do
    if (exec 3<>/dev/tcp/127.0.0.1/47123) 2>/dev/null; then break; fi
    sleep 0.1
  done
  exec 3<>/dev/tcp/127.0.0.1/47123
  printf 'GET /api/meta HTTP/1.0\r\nHost: 127.0.0.1\r\nAuthorization: Bearer $FLOWN6_LOCAL_TOKEN\r\n\r\n' >&3
  head -1 <&3 | grep -q '200'
  kill \$pid
"
echo "Network namespace: ok"
