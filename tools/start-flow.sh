#!/usr/bin/env bash
# Starts FLOW in the browser: the start page with Create disk image, New case, Open case and
# Find new artefacts (flowN6 view --app flow, 127.0.0.1 only).
#
#   tools/start-flow.sh                  start page
#   tools/start-flow.sh --port 8080      fixed port
#   tools/start-flow.sh --no-open        do not open the browser
#
# Further arguments are passed unchanged to `flowN6 view`. Stop with Ctrl+C.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# No `cd` here: relative arguments (--image, --catalog) refer to the caller's folder.

# Rebuild the frontend if it is missing or the sources are newer than the last build
# (start-view.sh only builds when web/dist is missing).
if [[ ! -f "$ROOT/web/dist/index.html" ]] || [[ -n "$(cd "$ROOT" && find web/src web/index.html web/package.json -newer web/dist/index.html -print -quit)" ]]; then
  echo "» Frontend is not up to date, building web/dist …"
  (cd "$ROOT/web" && { [[ -d node_modules ]] || npm ci; } && npm run build)
fi

exec "$ROOT/tools/start-view.sh" --app flow "$@"
