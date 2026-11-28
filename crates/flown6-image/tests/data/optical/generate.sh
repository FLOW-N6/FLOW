#!/bin/sh
# Creates s1.iso.gz/s2.iso.gz (multisession ISO) with genisoimage in Docker.
#   docker run --rm -v "$PWD":/w debian:trixie-slim sh /w/generate.sh
set -eu
apt-get update -qq >/dev/null && apt-get install -y -qq genisoimage >/dev/null
cd /tmp && rm -rf t1 t2 && mkdir -p t1/docs t2
printf 'Hallo Session 1\n' > t1/hallo.txt
printf 'zweite Datei\n' > t1/docs/b.txt
head -c 5000 /dev/zero | tr '\0' 'A' > t1/docs/a.bin
printf 'neu in Session 2\n' > t2/neu.txt
touch -d '2020-01-02 03:04:05' t1/hallo.txt t1/docs/b.txt t1/docs/a.bin t2/neu.txt
genisoimage -quiet -R -J -V S1 -o s1.iso t1
N1=$(( $(stat -c %s s1.iso) / 2048 ))
# Second session from lead-out 6750 + lead-in 4500 + pregap 150 after session 1
genisoimage -quiet -R -J -V S2 -C 0,$(( N1 + 11400 )) -M s1.iso -o s2.iso t2
gzip -9 -n -c s1.iso > /w/s1.iso.gz && gzip -9 -n -c s2.iso > /w/s2.iso.gz
chown "$(stat -c %u:%g /w)" /w/s1.iso.gz /w/s2.iso.gz
