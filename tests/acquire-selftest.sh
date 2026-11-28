#!/usr/bin/env bash
# FLOW Acquire self-test (CI): a file stands in for the source device – no real device is listed
# or read. Acquires it as E01, AFF4 and raw, verifies each image against its acquisition report and
# against the SHA-256 of the source, checks that the raw image is byte-identical to the source and
# that `image verify` fails on a changed image.
#
#   tests/acquire-selftest.sh <flowN6 binary>
#   SUDO=sudo tests/acquire-selftest.sh bin/flowN6     # Linux: run as root like a real acquisition
#
# Works on Linux and on Windows (Git Bash, `flowN6.exe`).
set -euo pipefail

FLOW=${1:?usage: $0 <flowN6 binary>}
SUDO=${SUDO:-}
WORK=$(mktemp -d)
trap 'rm -rf "$WORK" 2>/dev/null || ${SUDO} rm -rf "$WORK"' EXIT

sha256() { sha256sum "$1" | cut -d' ' -f1; }

# 8 MiB source: random data around a zero run (exercises compression and sparse chunks).
src="$WORK/source.bin"
head -c 3145728 /dev/urandom >"$src"
head -c 2097152 /dev/zero >>"$src"
head -c 3145728 /dev/urandom >>"$src"
want=$(sha256 "$src")
echo "source: $src ($(wc -c <"$src") bytes, sha256 $want)"

fail=0
step() {
  local name=$1
  shift
  if "$@"; then
    echo "ok   $name"
  else
    echo "FAIL $name (exit $?)"
    fail=1
  fi
}

for fmt in e01 aff4 raw; do
  mkdir -p "$WORK/$fmt"
  step "create $fmt" $SUDO "$FLOW" image create "$src" -o "$WORK/$fmt/A1" --format "$fmt" --case-number SELFTEST-1 --examiner CI
  img=$(find "$WORK/$fmt" -maxdepth 1 -type f \( -name 'A1.E01' -o -name 'A1.aff4' -o -name 'A1.raw' -o -name 'A1.001' \) | head -n 1)
  if [ -z "$img" ]; then
    echo "FAIL $fmt: no image file in $WORK/$fmt:"
    ls -la "$WORK/$fmt"
    fail=1
    continue
  fi
  step "verify $fmt (acquisition report)" $SUDO "$FLOW" image verify "$img"
  step "verify $fmt (sha256 of the source)" $SUDO "$FLOW" image verify "$img" --sha256 "$want"
done

raw=$(find "$WORK/raw" -maxdepth 1 -type f \( -name 'A1.raw' -o -name 'A1.001' \) | head -n 1)
if [ -n "$raw" ]; then
  step "raw image is byte-identical to the source" test "$(sha256 "$raw")" = "$want"
  # Change one byte of the zero run in a copy: verification must report the mismatch (non-zero exit).
  bad="$WORK/bad.raw"
  cp "$raw" "$bad"
  printf '\xff' | dd of="$bad" bs=1 seek=4194304 conv=notrunc status=none
  if $SUDO "$FLOW" image verify "$bad" --sha256 "$want" >/dev/null 2>&1; then
    echo "FAIL verify accepted a changed image"
    fail=1
  else
    echo "ok   verify rejects a changed image"
  fi
fi

exit $fail
