#!/usr/bin/env python3
"""Fixtures for older iOS schemas (ADR 0059), derived from existing fixtures: copy, then
drop a table or rename a column. Ground truth: the source's rows without expectations for
fields the older schema does not know. Usage: make_ios_legacy_fixtures.py <catalog-dir>.
"""
import json, shutil, sqlite3, sys
from pathlib import Path

# (package, source variant, path, SQL, artifacts, fields without expectation)
DERIVED = [
    ("com.apple.Passbook", "18.0", "private/var/mobile/Library/Passes/passes23.sqlite",
     ["DROP TABLE pass_annotations", "UPDATE pass SET pid = pid - 9000",
      "UPDATE pass_location_source SET pass_pid = pass_pid - 9000", "UPDATE relevant_pass_dates SET pass_pid = pass_pid - 9000",
      "ALTER TABLE pass DROP COLUMN signing_date"],
     ["ios/com.apple.Passbook/passes"], {"archived", "signing_date"}),
    ("com.apple.mobilenotes", "seed",
     "private/var/mobile/Containers/Shared/AppGroup/00000000-0000-4000-8000-000000000001/NoteStore.sqlite",
     ["ALTER TABLE ZICCLOUDSYNCINGOBJECT DROP COLUMN ZCREATIONDATE3"], ["ios/com.apple.mobilenotes/notes"], set()),
]


def main():
    cat = Path(sys.argv[1])
    for pkg, src_var, rel, sqls, arts, unset in DERIVED:
        src = cat / "fixtures" / pkg / src_var / rel
        dst = cat / "fixtures" / pkg / "legacy" / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)
        db = sqlite3.connect(dst)
        for q in sqls:
            db.execute(q)
        db.commit(); db.execute("VACUUM"); db.close()
        out = []
        for line in (cat / "truth" / pkg / src_var / "truth.jsonl").read_text().splitlines():
            r = json.loads(line)
            if r["artifact"] not in arts:
                continue
            for k in ("expect", "expect_types"):
                if k in r:
                    r[k] = {f: v for f, v in r[k].items() if f not in unset}
            if pkg == "com.apple.Passbook" and "id" in r.get("match", {}):
                r["match"]["id"] = str(int(r["match"]["id"]) - 9000)
            if r.get("expect") or r.get("expect_types"):
                out.append(r)
        p = cat / "truth" / pkg / "legacy" / "truth.jsonl"
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text("".join(json.dumps(r) + "\n" for r in out))


main()


def mail_without_protected(cat):
    """Envelope Index without a readable Protected Index (placeholder of a file that was not decrypted)."""
    src = cat / "fixtures/com.apple.mobilemail/18.0/private/var/mobile/Library/Mail"
    dst = cat / "fixtures/com.apple.mobilemail/noprotected/private/var/mobile/Library/Mail"
    dst.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src / "Envelope Index", dst / "Envelope Index")
    (dst / "Protected Index").write_bytes(b"\x07" + b"\x00" * 7)
    db = sqlite3.connect(dst / "Envelope Index")
    db.execute("UPDATE recipients SET message = message + 5000")
    db.execute("UPDATE messages SET ROWID = ROWID + 5000")
    db.commit(); db.execute("VACUUM"); db.close()
    empty = {"sender_address", "sender", "recipient_address", "recipient", "title", "body"}
    out = []
    for line in (cat / "truth/com.apple.mobilemail/18.0/truth.jsonl").read_text().splitlines():
        r = json.loads(line)
        if r["artifact"] != "ios/com.apple.mobilemail/messages":
            continue
        if "id" in r.get("match", {}):
            r["match"]["id"] = str(int(r["match"]["id"]) + 5000)
        for k in ("expect", "expect_types"):
            if k in r:
                r[k] = {f: v for f, v in r[k].items() if f not in empty}
        if r.get("expect") or r.get("expect_types"):
            out.append(r)
    p = cat / "truth/com.apple.mobilemail/noprotected/truth.jsonl"
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text("".join(json.dumps(r) + "\n" for r in out))


mail_without_protected(Path(sys.argv[1]))
