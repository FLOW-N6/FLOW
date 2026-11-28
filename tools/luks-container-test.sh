#!/usr/bin/env bash
# Real LUKS2 containers (cryptsetup, dm-crypt) with 512- and 4096-byte sectors, read by flowN6.
# dm-crypt counts the IV in 512-byte units even with large sectors; a wrong IV would only show
# beyond the first sector, so each container holds a 1 MiB random file plus 200 small files,
# and its SHA-256 from the logical acquisition must match the original.
#
#   tools/luks-container-test.sh [path/to/flowN6]
#
# Needs Docker (privileged container for dm-crypt, no root on the host) and network for
# apt-get inside the container. Prints OK/FAILED per sector size; exit code 1 on a failure.
set -euo pipefail
FLOW=$(readlink -f "${1:-target/release/flowN6}")
[ -x "$FLOW" ] || { echo "flowN6 not found: $FLOW" >&2; exit 2; }
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
cat >"$WORK/make.sh" <<'EOF'
set -e
apt-get update -qq >/dev/null && apt-get install -y -qq cryptsetup-bin e2fsprogs >/dev/null 2>&1
cd /w
for ss in 512 4096; do
  f=luks2-$ss.img; truncate -s 64M $f
  printf 'flow-test-pass' | cryptsetup -q luksFormat --type luks2 --sector-size $ss --pbkdf pbkdf2 --pbkdf-force-iterations 1000 $f -
  mkdir -p tree-$ss/probe; head -c 1048576 /dev/urandom >tree-$ss/probe/probe.bin
  for i in $(seq 1 200); do echo "file $i" >tree-$ss/probe/f$i.txt; done
  sha256sum tree-$ss/probe/probe.bin | cut -c1-64 >$f.sha
  printf 'flow-test-pass' | cryptsetup open $f t$ss -
  mkfs.ext4 -q -d tree-$ss /dev/mapper/t$ss
  cryptsetup close t$ss
done
chown -R "$OWNER" /w
EOF
docker run --rm --privileged -e OWNER="$(id -u):$(id -g)" -v "$WORK":/w debian:trixie bash /w/make.sh
export FLOWN6_NO_RUN_STATUS=1
fail=0
for ss in 512 4096; do
  "$FLOW" image create "$WORK/luks2-$ss.img" --unlock password:flow-test-pass --select probe -o "$WORK/acq$ss" >"$WORK/acq$ss.log" 2>&1 || true
  want=$(cat "$WORK/luks2-$ss.img.sha")
  # grep -c already prints 0 when nothing matches; `|| true` only covers its exit code (and a missing file).
  files=$(grep -c '^probe/' "$WORK/acq$ss.files.csv" 2>/dev/null || true)
  files=${files:-0}
  if grep -q "^probe/probe.bin,.*$want" "$WORK/acq$ss.files.csv" 2>/dev/null && [ "$files" = 201 ]; then
    echo "OK      LUKS2 sector size $ss (SHA-256 matches, $files files)"
  else
    echo "FAILED  LUKS2 sector size $ss (want $want, $files files; log: $(tail -2 "$WORK/acq$ss.log"))"
    fail=1
  fi
done
exit $fail
