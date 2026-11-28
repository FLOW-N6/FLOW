#!/usr/bin/env bash
# Starts the browser version of FLOW (flowN6 view, 127.0.0.1 only).
#
#   tools/start-view.sh                  start page: case selection, recently opened cases
#   tools/start-view.sh case/case.db     open a case directly
#   tools/start-view.sh case/case.db --port 8080 --image <image>
#   tools/start-view.sh --app flow     overview: cases, runs, start other programs
#
# All arguments are passed unchanged to `flowN6 view`. Stop with Ctrl+C.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# No `cd` here: relative arguments (case file, --image, --catalog) refer to the caller's folder.

# Build the frontend only if it is missing
if [[ ! -f "$ROOT/web/dist/index.html" ]]; then
  echo "» Frontend missing, building web/dist …"
  (cd "$ROOT/web" && npm ci && npm run build)
fi

# Build or update the CLI (a no-op if nothing changed)
if command -v cargo >/dev/null 2>&1; then
  echo "» Building flowN6 (cargo build --release; can take a few minutes after code changes) …"
  (cd "$ROOT" && cargo build --release -q -p flown6-cli)
elif [[ ! -x "$ROOT/target/release/flowN6" ]]; then
  echo "Error: target/release/flowN6 is missing and cargo is not installed." >&2
  exit 1
fi

export FLOWN6_CATALOG="${FLOWN6_CATALOG:-$ROOT/catalog}"

echo "» Starting FLOW (the URL follows below; if no browser opens, open it manually; Ctrl+C to stop)"
exec "$ROOT/target/release/flowN6" view "$@"
