#!/usr/bin/env bash
# Starts FLOW in the browser: overview of cases and runs, starts the other programs.
# Same as `tools/start-flow.sh` (rebuilds the frontend if its sources changed); further
# arguments are passed on (e.g. `./start-flow.sh --port 8080`). Stop with Ctrl+C.
set -euo pipefail
exec "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/tools/start-flow.sh" "$@"
