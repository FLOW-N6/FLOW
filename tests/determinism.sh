#!/usr/bin/env bash
# Determinism (principle 3): two runs with the same input → byte-identical case file
# when created_at is fixed (SOURCE_DATE_EPOCH); without it, the same content hash.
set -euo pipefail
BIN=$(realpath "$1")
cd "$(dirname "$0")/.."
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
# Keep test runs out of the FLOW overview (status files, ADR 0014).
export FLOWN6_NO_RUN_STATUS=1
for n in a b; do
  mkdir -p "$TMP/$n"
  SOURCE_DATE_EPOCH=1792504992 "$BIN" run --image catalog/fixtures/com.example.chat/14.3.2 --catalog catalog \
    --out "$TMP/$n/case.db" --only android/com.example.chat/messages >/dev/null 2>&1
done
a=$(sha256sum "$TMP/a/case.db" | cut -d' ' -f1)
b=$(sha256sum "$TMP/b/case.db" | cut -d' ' -f1)
test "$a" = "$b" || { echo "Case files differ: $a $b" >&2; exit 1; }
for f in jsonl case; do
  "$BIN" export "$TMP/a/case.db" --format $f --out "$TMP/a.$f" >/dev/null
  "$BIN" export "$TMP/b/case.db" --format $f --out "$TMP/b.$f" >/dev/null
  cmp "$TMP/a.$f" "$TMP/b.$f"
done
echo "Determinism: ok ($a)"
