"""NoteStore.sqlite fixture. Columns as used by iLEAPP notes.py (MIT) and Plaso ios_notes.py (Apache-2.0)."""

import gzip
import json

from seedlib import CATALOG, UUID1, cocoa, sqlite_db, t

PACKAGES = ["com.apple.mobilenotes"]

DDL = """
CREATE TABLE ZICCLOUDSYNCINGOBJECT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZISPASSWORDPROTECTED INTEGER,
  ZMARKEDFORDELETION INTEGER, ZISPINNED INTEGER, ZFOLDER INTEGER, ZACCOUNT7 INTEGER, ZNOTEDATA INTEGER,
  ZCREATIONDATE1 TIMESTAMP, ZCREATIONDATE3 TIMESTAMP, ZMODIFICATIONDATE1 TIMESTAMP, ZPASSWORDHINT VARCHAR,
  ZSNIPPET VARCHAR, ZTITLE1 VARCHAR, ZTITLE2 VARCHAR, ZNAME VARCHAR);
CREATE TABLE ZICNOTEDATA (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZNOTE INTEGER, ZDATA BLOB);
"""


def _varint(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | (0x80 if n else 0))
        if not n:
            return bytes(out)


def _ld(num: int, payload: bytes) -> bytes:
    """Length-delimited protobuf field."""
    return _varint(num << 3 | 2) + _varint(len(payload)) + payload


def note_proto(text: str) -> bytes:
    """NoteStoreProto: document (2) { version (2) = 1, note (3) { note_text (2) } }, gzip-compressed like ZICNOTEDATA.ZDATA."""
    note = _ld(2, text.encode())
    document = _varint(2 << 3) + _varint(1) + _ld(3, note)
    return gzip.compress(_ld(2, document), mtime=0)


def generate() -> None:
    objs = [
        {"Z_PK": 1, "Z_ENT": 14, "Z_OPT": 1, "ZNAME": "iCloud"},
        {"Z_PK": 2, "Z_ENT": 15, "Z_OPT": 1, "ZTITLE2": "Harbour", "ZACCOUNT7": None},
    ]
    notes = [
        (3, "Lantern parts", "wick, brass collar, two screws", 0, 1, None),
        (4, "Tide log", "high water 06:40, low 12:55", 0, 0, None),
        (5, "Locked plans", None, 1, 0, "the old boathouse"),
    ]
    data = []
    for pk, title, snippet, locked, pinned, hint in notes:
        objs.append({"Z_PK": pk, "Z_ENT": 12, "Z_OPT": 1, "ZISPASSWORDPROTECTED": locked, "ZMARKEDFORDELETION": 0, "ZISPINNED": pinned,
                     "ZFOLDER": 2, "ZACCOUNT7": 1, "ZNOTEDATA": pk, "ZCREATIONDATE1": None, "ZCREATIONDATE3": cocoa(t(10, 9, pk, month=4)),
                     "ZMODIFICATIONDATE1": cocoa(t(11, 9, pk, month=4)), "ZPASSWORDHINT": hint, "ZSNIPPET": snippet, "ZTITLE1": title})
        data.append({"Z_PK": pk, "Z_ENT": 13, "Z_OPT": 1, "ZNOTE": pk,
                     "ZDATA": gzip.compress(b"\x00encrypted-example", mtime=0)[:12] if locked else note_proto(f"{title}\n{snippet}")})
    sqlite_db("com.apple.mobilenotes", f"private/var/mobile/Containers/Shared/AppGroup/{UUID1}/NoteStore.sqlite", DDL,
              {"ZICCLOUDSYNCINGOBJECT": objs, "ZICNOTEDATA": data})
    _value_truth()


def _value_truth() -> None:
    """Value checks for the note body (origin "synthesized"; seed type lines are left to seedlib.write_truth)."""
    a = "ios/com.apple.mobilenotes/notes"
    lines = [
        {"artifact": a, "match": {"id": 3, "created": "2026-04-10T09:03:00Z"}, "expect": {"title": "Lantern parts", "body": "Lantern parts\nwick, brass collar, two screws",
                                                       "pinned": True, "folder": "Harbour"}, "origin": "synthesized"},
        {"artifact": a, "match": {"id": 4, "created": "2026-04-10T09:04:00Z"}, "expect": {"body": "Tide log\nhigh water 06:40, low 12:55"},
         "origin": "synthesized"},
        {"artifact": a, "match": {"id": 5, "created": "2026-04-10T09:05:00Z"}, "expect": {"password_protected": True, "body": None, "password_hint": "the old boathouse"},
         "origin": "synthesized"},
    ]
    p = CATALOG / "truth" / "com.apple.mobilenotes" / "seed" / "truth.jsonl"
    p.parent.mkdir(parents=True, exist_ok=True)
    kept = []
    if p.exists():
        for line in p.read_text(encoding="utf-8").splitlines():
            if line.strip() and not (json.loads(line).get("artifact") == a and json.loads(line).get("origin") == "synthesized"):
                kept.append(line)
    p.write_text("".join(x + "\n" for x in kept) + "".join(json.dumps(x) + "\n" for x in lines), encoding="utf-8")
