#!/usr/bin/env bash
# Full SHACL check of the CASE export (section 6, check 4) with pyshacl via `case_validate`
# (casework/CASE-Utilities-Python, Apache-2.0) against the pinned CASE version and – additionally –
# against the vendored shapes in crates/flown6-export/case/shapes/.
#
#   tools/case-validate.sh <flown6-binary> [<description.yaml>…]
#
# Without description files: the reference example. For each file `flowN6 run` runs against its
# fixtures (directory above the first fixture, like a directory image), then
# `flowN6 export --format case` and `case_validate`. Warnings and infos count as errors.
# Python dependencies are installed into a venv under $CASE_VENV (default: .venv-case).
set -euo pipefail
CASE_VERSION=1.5.0
CASE_UTILS_VERSION=0.18.0   # case-utils 0.18.0 ships CASE/UCO 1.5.0
BIN=$(realpath "$1"); shift
cd "$(dirname "$0")/.."
VENV=${CASE_VENV:-.venv-case}
if [ ! -x "$VENV/bin/case_validate" ]; then
  python3 -m venv "$VENV"
  "$VENV/bin/pip" install --quiet "case-utils==$CASE_UTILS_VERSION"
fi
SHAPES=()
while IFS= read -r f; do SHAPES+=(--ontology-graph "$f"); done < <(find crates/flown6-export/case/shapes -name '*.ttl' | sort)

FILES=("$@")
[ ${#FILES[@]} -eq 0 ] && FILES=(catalog/descriptions/android/com.example.chat/messages.yaml)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail=0
for desc in "${FILES[@]}"; do
  id=$(python3 -c 'import sys,re; t=open(sys.argv[1]).read(); print(re.search(r"^id:\s*(\S+)", t, re.M).group(1))' "$desc")
  fixture=$(python3 -c 'import sys,re; t=open(sys.argv[1]).read(); m=re.search(r"^fixtures:\s*\n\s*-\s*\"?([^\"\n]+)", t, re.M); print(m.group(1).strip() if m else "")' "$desc")
  [ -n "$fixture" ] || { echo "SKIP $id: no fixture"; continue; }
  # Encoded fixtures (ADR 0055) are only decoded by `validate`, never by a run: without a plain
  # fixture the export would be empty and the check would say nothing.
  python3 -c 'import os,re,sys; t=open(sys.argv[1], encoding="utf-8").read(); fs=["catalog/"+f for f in re.findall(r"^\s*-\s*\"?(fixtures/.+?)\"?\s*$", t, re.M)]; sys.exit(any(os.path.exists(f+".flown6-fixture.json") for f in fs) and not any(map(os.path.exists, fs)))' "$desc" \
    || { echo "SKIP $id: only encoded fixtures (checked by flowN6 validate)"; continue; }
  # image root = catalog/fixtures/<package>/<version>
  root=$(echo "catalog/$fixture" | cut -d/ -f1-4)
  name=$(echo "$id" | tr '/' '_')
  SOURCE_DATE_EPOCH=946684800 "$BIN" run --image "$root" --catalog catalog --out "$TMP/$name.db" --only "$id" --no-image-hash >/dev/null 2>&1 \
    || { echo "FAIL $id: flowN6 run"; fail=1; continue; }
  "$BIN" export "$TMP/$name.db" --format case --out "$TMP/$name.jsonld" >/dev/null
  if "$VENV/bin/case_validate" --built-version "case-$CASE_VERSION" "$TMP/$name.jsonld" > "$TMP/$name.txt" 2>&1 \
     && "$VENV/bin/case_validate" --built-version none "${SHAPES[@]}" "$TMP/$name.jsonld" >> "$TMP/$name.txt" 2>&1; then
    echo "PASS $id"
  else
    echo "FAIL $id"; cat "$TMP/$name.txt"; fail=1
  fi
done
exit $fail
