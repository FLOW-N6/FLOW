#!/bin/sh
# Sample files for carving (ADR 0028), created with real tools from synthetic
# content. Needs 7z, ffmpeg, python3 with Pillow and docker (rar is non-free: Debian non-free
# for RAR 5, rarlab RAR 5.50 for the RAR 4 format, which newer versions no longer write).
# EVTX and registry hive are created in the test itself following the format description
# (`src/carve/tests.rs`: `evtx_bytes`, `regf_bytes`), as are the other formats.
set -eu
cd "$(dirname "$0")"
T=$(mktemp -d)
python3 -c "
import random
open('$T/text.txt', 'w').write(''.join('Zeile %04d synthetischer Testinhalt fuer das Carving\n' % i for i in range(120)))
random.seed(7)
open('$T/noise.bin', 'wb').write(bytes(random.randrange(256) for _ in range(3000)))"

rm -f sample.7z store.7z
(cd "$T" && 7z a -bd -mx=5 sample.7z text.txt noise.bin && 7z a -bd -mx=0 -mhc=off store.7z text.txt) >/dev/null
cp "$T/sample.7z" "$T/store.7z" .

SRC="-f lavfi -i testsrc=size=96x64:rate=5:duration=2"
ffmpeg -v error -y $SRC -f lavfi -i sine=frequency=440:duration=2 -c:v mpeg4 -q:v 20 -c:a libvorbis -b:a 32k -shortest sample.mkv
ffmpeg -v error -y $SRC -c:v libvpx -b:v 30k sample.webm
# Segment of unknown size (output into a pipe, like a running recording).
ffmpeg -v error -y -f lavfi -i testsrc=size=96x64:rate=5:duration=1 -c:v mpeg4 -q:v 20 -f matroska -live 1 pipe:1 >unknown-size.mkv

python3 gen_mpf.py mpf.jpg

docker run --rm -v "$T":/w -w /w debian:bookworm sh -c '
  sed -i "s/Components: main/Components: main non-free/" /etc/apt/sources.list.d/debian.sources
  apt-get update -qq && apt-get install -y -qq rar curl ca-certificates >/dev/null
  rar a -ma5 -idq r5.rar text.txt noise.bin
  rar a -ma5 -idq -hpgeheim r5enc.rar text.txt
  curl -fsSL -o /tmp/r.tgz https://www.rarlab.com/rar/rarlinux-x64-5.5.0.tar.gz && tar xzf /tmp/r.tgz -C /tmp
  /tmp/rar/rar a -ma4 -idq r4.rar text.txt noise.bin
  /tmp/rar/rar a -ma4 -idq -m0 r4store.rar text.txt
  /tmp/rar/rar a -ma4 -idq -hpgeheim r4enc.rar text.txt
  chmod 644 *.rar'
cp "$T"/*.rar .
