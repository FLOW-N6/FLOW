#!/usr/bin/env bash
# Checks the device tree, spanned volumes and live acquisition on Linux (ADR 0061, 0063) with
# loop devices: MD RAID-1 over two devices, LVM over two devices, LUKS on a partition.
# Needs root plus mdadm, lvm2, cryptsetup, parted, mkfs.ext4 (missing parts are
# skipped). Everything is created in files under $WORK; cleaned up afterwards.
#
#   sudo tools/linux-live-test.sh [/path/to/flowN6]
#
# Result: $WORK/summary.txt (OK/FAILED per step) and one .log file per step.
set -u
FLOW=${1:-$(command -v flowN6 || echo ./target/debug/flowN6)}
FLOW=$(readlink -f "$FLOW")
[ "$(id -u)" = 0 ] || { echo "Please run with sudo." >&2; exit 1; }
[ -x "$FLOW" ] || { echo "flowN6 not found: $FLOW" >&2; exit 1; }
WORK=$(mktemp -d /var/tmp/flow-live-test.XXXXXX)
OUT=$WORK/out
mkdir -p "$OUT"
SUM=$WORK/summary.txt
LOOPS=()
MNT=()

cleanup() {
  for m in "${MNT[@]}"; do umount "$m" 2>/dev/null; done
  cryptsetup close flowtest-luks 2>/dev/null
  vgchange -an flowtestvg >/dev/null 2>&1
  mdadm --stop /dev/md/flowtest >/dev/null 2>&1
  for l in "${LOOPS[@]}"; do losetup -d "$l" 2>/dev/null; done
  # Hand the results to the calling user (otherwise only readable by root).
  [ -n "${SUDO_USER:-}" ] && chown -R "$SUDO_USER" "$WORK" 2>/dev/null
}
trap cleanup EXIT

step() { # name, expected exit code, pattern (empty = any), command …
  local name=$1 want=$2 pat=$3; shift 3
  local log=$WORK/$name.log
  "$@" >"$log" 2>&1
  local code=$?
  local ok=1
  [ "$code" = "$want" ] || ok=0
  if [ -n "$pat" ] && ! grep -qE "$pat" "$log"; then ok=0; fi
  if [ $ok = 1 ]; then echo "OK      $name" | tee -a "$SUM"; else echo "FAILED  $name (exit $code)" | tee -a "$SUM"; fi
}

loop() { # size in MiB → loop device
  local f=$WORK/disk$((${#LOOPS[@]})).img
  truncate -s "${1}M" "$f"
  local l
  l=$(losetup --find --show --partscan "$f") || return 1
  LOOPS+=("$l")
  echo "$l"
}

echo "FLOW Linux live test $(date -u +%FT%TZ) – $("$FLOW" --version 2>/dev/null)" >"$SUM"
echo "Work folder: $WORK" >>"$SUM"

# MD RAID-1 over two devices → spanned volume
if command -v mdadm >/dev/null; then
  a=$(loop 96); b=$(loop 96)
  yes | mdadm --create /dev/md/flowtest --level=1 --raid-devices=2 --metadata=1.2 "$a" "$b" >/dev/null 2>&1
  mkfs.ext4 -q -L FLOWRAID /dev/md/flowtest
  mkdir -p "$WORK/raid"; mount /dev/md/flowtest "$WORK/raid" && MNT+=("$WORK/raid")
  mkdir -p "$WORK/raid/akten"; echo "raid-inhalt" >"$WORK/raid/akten/a.txt"; sync
fi

# LVM over two devices (linear LV over both PVs) → spanned volume
if command -v vgcreate >/dev/null; then
  c=$(loop 64); d=$(loop 64)
  pvcreate -q "$c" "$d" && vgcreate -q flowtestvg "$c" "$d" && lvcreate -q -y -l 100%FREE -n daten flowtestvg >/dev/null
  mkfs.ext4 -q -L FLOWLVM /dev/flowtestvg/daten
  mkdir -p "$WORK/lvm"; mount /dev/flowtestvg/daten "$WORK/lvm" && MNT+=("$WORK/lvm")
  echo "lvm-inhalt" >"$WORK/lvm/b.txt"; sync
fi

# LUKS on a partition → volume below the partition
if command -v cryptsetup >/dev/null && command -v parted >/dev/null; then
  e=$(loop 64)
  parted -s "$e" mklabel gpt mkpart daten 1MiB 100% && partprobe "$e" 2>/dev/null; sleep 1
  printf 'flow-test-pass' | cryptsetup -q luksFormat --pbkdf pbkdf2 "${e}p1" - &&
    printf 'flow-test-pass' | cryptsetup open "${e}p1" flowtest-luks -
  mkfs.ext4 -q -L FLOWLUKS /dev/mapper/flowtest-luks
  mkdir -p "$WORK/luks"; mount /dev/mapper/flowtest-luks "$WORK/luks" && MNT+=("$WORK/luks")
  echo "luks-inhalt" >"$WORK/luks/c.txt"; sync
fi

step 1-devices 0 "" "$FLOW" image devices
step 1-devices-json 0 "" "$FLOW" --json image devices
[ -e /dev/md/flowtest ] && step 2-raid-is-group 0 '"group":true.*md' bash -c "'$FLOW' --json image devices | grep group"
[ -e /dev/flowtestvg/daten ] && step 2-lvm-is-group 0 'flowtestvg' bash -c "'$FLOW' --json image devices | grep group"
[ -e /dev/mapper/flowtest-luks ] && step 2-luks-below-partition 0 'flowtest-luks' bash -c "'$FLOW' image devices"
[ -e /dev/md/flowtest ] && step 3-raid-browse 0 'akten' "$FLOW" image browse "$(readlink -f /dev/md/flowtest)"
[ -e /dev/md/flowtest ] && step 4-raid-logical 0 '[Hh]ashes match' "$FLOW" image create "$(readlink -f /dev/md/flowtest)" --select akten -o "$OUT/raid-akten"
[ -e /dev/flowtestvg/daten ] && step 4-lvm-logical 0 '[Hh]ashes match' "$FLOW" image create /dev/flowtestvg/daten --select b.txt -o "$OUT/lvm"
[ -e /dev/mapper/flowtest-luks ] && step 4-luks-image 0 '[Hh]ashes match' "$FLOW" image create /dev/mapper/flowtest-luks -o "$OUT/luks" --format raw
# Browse the system volume raw (locked files hardly exist on Linux; check readability)
ROOTDEV=$(findmnt -no SOURCE /)
case "$ROOTDEV" in /dev/*) step 5-root-browse 0 'etc' "$FLOW" image browse "$ROOTDEV" --mount / ;; esac
# A target on the acquired disk must be rejected
[ -e /dev/md/flowtest ] && step 6-target-on-source 1 'same disk' "$FLOW" image create "$(readlink -f /dev/md/flowtest)" --select akten -o "$WORK/raid/must-not-exist"
step 7-volatile 0 "" "$FLOW" live volatile -o "$OUT/volatile"
step 8-memory 0 '[Hh]ashes|SHA-256' "$FLOW" live memory -o "$OUT/ram.lime"
echo
echo "Done. Summary: $SUM"
