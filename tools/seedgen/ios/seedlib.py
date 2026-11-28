"""Shared helpers for the deterministic seed-fixture generators (iOS and desktop).

Python stdlib only. Every generator module exposes `generate()`; `run_all.py` calls them.
All values are synthetic and chosen to pass the PII gate (docs/description-format.md,
"Synthetic values"): emails @example.org/.com/.net, phones +999..., coordinates in
lat 0..1 / lon 0..1, invented names, timestamps in 2026.
"""

from __future__ import annotations

import datetime as _dt
import json
import plistlib
import sqlite3
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
CATALOG = REPO / "catalog"
SEED = "seed"

# Fixed fake container UUIDs (docs: "use a fixed fake UUID for container dirs").
UUID1 = "00000000-0000-4000-8000-000000000001"
UUID2 = "00000000-0000-4000-8000-000000000002"
UUID3 = "00000000-0000-4000-8000-000000000003"

UTC = _dt.timezone.utc
_COCOA = _dt.datetime(2001, 1, 1, tzinfo=UTC)
_UNIX = _dt.datetime(1970, 1, 1, tzinfo=UTC)
_WEBKIT = _dt.datetime(1601, 1, 1, tzinfo=UTC)

# Invented names (checked against catalog/schema/pii-names.txt by the PII gate of `flowN6 validate`).
NAMES = ["Quorvin Zeltrax", "Ylsabet Morrowind", "Taddeo Fennwick", "Orsolya Brightwater", "Kestrin Valloway"]
FIRST = [n.split()[0] for n in NAMES]
LAST = [n.split()[1] for n in NAMES]
EMAILS = ["quorvin@example.org", "ylsabet@example.com", "taddeo@example.net", "orsolya@example.org", "kestrin@example.com"]
PHONES = ["+99955501001", "+99955501002", "+99955501003", "+99955501004", "+99955501005"]
# (lat, lon) pairs inside the test rectangle.
COORDS = [(0.123456, 0.654321), (0.234567, 0.765432), (0.345678, 0.876543), (0.456789, 0.987654), (0.567891, 0.198765)]


def t(day: int, hour: int = 12, minute: int = 0, second: int = 0, month: int = 3) -> _dt.datetime:
    """A UTC timestamp in 2026."""
    return _dt.datetime(2026, month, day, hour, minute, second, tzinfo=UTC)


def cocoa(d: _dt.datetime) -> float:
    return (d - _COCOA).total_seconds()


def cocoa_ns(d: _dt.datetime) -> int:
    return int(round(cocoa(d))) * 1_000_000_000


def unix(d: _dt.datetime) -> int:
    return int((d - _UNIX).total_seconds())


def unix_ms(d: _dt.datetime) -> int:
    return unix(d) * 1000


def unix_us(d: _dt.datetime) -> int:
    return unix(d) * 1_000_000


def webkit_us(d: _dt.datetime) -> int:
    return int((d - _WEBKIT).total_seconds()) * 1_000_000


def fixture_path(package: str, device_path: str) -> Path:
    """catalog/fixtures/<package>/seed/<device path>; parent dirs created, old file removed."""
    p = CATALOG / "fixtures" / package / SEED / device_path
    p.parent.mkdir(parents=True, exist_ok=True)
    for suffix in ("", "-wal", "-shm", "-journal"):
        q = p.with_name(p.name + suffix)
        if q.exists():
            q.unlink()
    return p


def sqlite_db(package: str, device_path: str, ddl: str, rows: dict[str, list[dict]] | None = None) -> Path:
    """Create a SQLite fixture: `ddl` is executed as a script, then `rows` inserted per table."""
    p = fixture_path(package, device_path)
    con = sqlite3.connect(p)
    try:
        con.execute("PRAGMA journal_mode=DELETE")
        con.executescript(ddl)
        for table, items in (rows or {}).items():
            for r in items:
                cols = list(r.keys())
                q = 'INSERT INTO "{}" ({}) VALUES ({})'.format(table, ", ".join(f'"{c}"' for c in cols), ", ".join("?" for _ in cols))
                con.execute(q, [r[c] for c in cols])
        con.commit()
        con.execute("VACUUM")
    finally:
        con.close()
    return p


def plist_file(package: str, device_path: str, obj, binary: bool = True) -> Path:
    p = fixture_path(package, device_path)
    with open(p, "wb") as f:
        plistlib.dump(obj, f, fmt=plistlib.FMT_BINARY if binary else plistlib.FMT_XML, sort_keys=True)
    return p


def json_file(package: str, device_path: str, obj) -> Path:
    p = fixture_path(package, device_path)
    p.write_text(json.dumps(obj, indent=2, sort_keys=True, ensure_ascii=False) + "\n", encoding="utf-8")
    return p


def bytes_file(package: str, device_path: str, data: bytes) -> Path:
    p = fixture_path(package, device_path)
    p.write_bytes(data)
    return p


def keyed_archive(root) -> bytes:
    """Hand-built NSKeyedArchiver archive (binary plist) for dict/list/str/int/float/bool/bytes/datetime.

    dict -> NSDictionary (NS.keys/NS.objects), list -> NSArray (NS.objects), str -> plain string
    object, datetime -> NSDate (NS.time, Cocoa seconds), bytes -> NSData (NS.data).
    """
    objects: list = ["$null"]
    classes: dict[str, int] = {}

    def cls(name: str, chain: list[str]) -> plistlib.UID:
        if name not in classes:
            objects.append({"$classname": name, "$classes": chain})
            classes[name] = len(objects) - 1
        return plistlib.UID(classes[name])

    def enc(v) -> plistlib.UID:
        if v is None:
            return plistlib.UID(0)
        if isinstance(v, (str, int, float, bool)):
            objects.append(v)
            return plistlib.UID(len(objects) - 1)
        idx = len(objects)
        objects.append(None)
        if isinstance(v, dict):
            keys = [enc(k) for k in v.keys()]
            vals = [enc(x) for x in v.values()]
            objects[idx] = {"NS.keys": keys, "NS.objects": vals, "$class": cls("NSDictionary", ["NSDictionary", "NSObject"])}
        elif isinstance(v, (list, tuple)):
            items = [enc(x) for x in v]
            objects[idx] = {"NS.objects": items, "$class": cls("NSArray", ["NSArray", "NSObject"])}
        elif isinstance(v, _dt.datetime):
            objects[idx] = {"NS.time": cocoa(v), "$class": cls("NSDate", ["NSDate", "NSObject"])}
        elif isinstance(v, (bytes, bytearray)):
            objects[idx] = {"NS.data": bytes(v), "$class": cls("NSData", ["NSData", "NSObject"])}
        else:
            raise TypeError(type(v))
        return plistlib.UID(idx)

    top = enc(root)
    archive = {"$version": 100000, "$archiver": "NSKeyedArchiver", "$top": {"root": top}, "$objects": objects}
    return plistlib.dumps(archive, fmt=plistlib.FMT_BINARY, sort_keys=True)


_PLATFORM_DIRS = ("ios", "macos", "windows", "linux")


def write_truth(package: str) -> Path:
    """Seed ground truth for every description of `package` on ios/macos/windows/linux.

    One line per description: field existence and type for every non-nullable field
    (docs: seeds check types, not values). Lines of other platforms (e.g. an Android
    description sharing the package name) already in the file are kept.
    """
    import yaml  # PyYAML; only needed for truth generation

    lines: dict[str, str] = {}
    for plat in _PLATFORM_DIRS:
        d = CATALOG / "descriptions" / plat / package
        if not d.is_dir():
            continue
        for f in sorted(d.glob("*.yaml")):
            desc = yaml.safe_load(f.read_text(encoding="utf-8"))
            types = {k: v["type"] for k, v in desc["fields"].items() if not v.get("nullable")}
            entry = {"artifact": desc["id"], "match": {}, "expect_types": types, "origin": "seed"}
            lines[desc["id"]] = json.dumps(entry, ensure_ascii=False)
    p = CATALOG / "truth" / package / SEED / "truth.jsonl"
    p.parent.mkdir(parents=True, exist_ok=True)
    # Hand-written value checks (origin != "seed", e.g. "synthesized") are kept;
    # only the type lines are regenerated.
    kept: list[str] = []
    if p.exists():
        for line in p.read_text(encoding="utf-8").splitlines():
            if not line.strip():
                continue
            entry = json.loads(line)
            aid = entry["artifact"]
            if entry.get("origin") != "seed":
                if line not in kept:
                    kept.append(line)
            elif aid.split("/")[0] not in _PLATFORM_DIRS and aid not in lines:
                lines[aid] = line
    p.write_text("".join(lines[k] + "\n" for k in sorted(lines)) + "".join(l + "\n" for l in kept), encoding="utf-8")
    return p


# --- Versioned fixtures with synthesized value checks (status: tested descriptions) ---------------------------

def versioned_path(package: str, version: str, device_path: str) -> Path:
    """catalog/fixtures/<package>/<version>/<device path>; parent dirs created, old file (+ -wal/-shm) removed."""
    p = CATALOG / "fixtures" / package / version / device_path
    p.parent.mkdir(parents=True, exist_ok=True)
    for suffix in ("", "-wal", "-shm", "-journal"):
        q = p.with_name(p.name + suffix)
        if q.exists():
            q.unlink()
    return p


def sqlite_db_v(package: str, version: str, device_path: str, ddl: str, rows: dict[str, list[dict]] | None = None) -> Path:
    """Like sqlite_db, but under fixtures/<package>/<version>/ (no WAL, VACUUMed, deterministic)."""
    p = versioned_path(package, version, device_path)
    con = sqlite3.connect(p)
    try:
        con.execute("PRAGMA journal_mode=DELETE")
        con.executescript(ddl)
        for table, items in (rows or {}).items():
            for r in items:
                cols = list(r.keys())
                q = 'INSERT INTO "{}" ({}) VALUES ({})'.format(table, ", ".join(f'"{c}"' for c in cols), ", ".join("?" for _ in cols))
                con.execute(q, [r[c] for c in cols])
        con.commit()
        con.execute("VACUUM")
    finally:
        con.close()
    return p


def write_synth_truth(package: str, version: str, artifact_ids: list[str], lines: list[dict]) -> Path:
    """Value checks for synthesized fixtures: catalog/truth/<package>/<version>/truth.jsonl.

    Lines of `artifact_ids` are replaced by `lines` (each gets "origin": "synthesized");
    lines of other artifacts already in the file are kept, so several generators can share one file.
    """
    p = CATALOG / "truth" / package / version / "truth.jsonl"
    p.parent.mkdir(parents=True, exist_ok=True)
    kept: list[str] = []
    if p.exists():
        for line in p.read_text(encoding="utf-8").splitlines():
            if line.strip() and json.loads(line).get("artifact") not in artifact_ids:
                kept.append(line)
    new = [json.dumps({**ln, "origin": "synthesized"}, ensure_ascii=False) for ln in lines]
    p.write_text("".join(x + "\n" for x in kept + new), encoding="utf-8")
    return p
