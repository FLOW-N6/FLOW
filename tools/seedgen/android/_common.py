"""Shared helpers for the deterministic Android seed-fixture generators.

Stdlib only. Every generator writes synthetic data that passes the PII gate
(docs/description-format.md, "Synthetic values"): e-mail only @example.org/.com/.net
or .test, phone numbers with prefix +999, coordinates inside lat 0..1 / lon 0..1,
invented fantasy names (not in catalog/schema/pii-names.txt), timestamps in 2026.

Fixtures land in catalog/fixtures/<package>/seed/<device path>; the directory mirrors
the device path so that the description's path_glob matches.
"""

from __future__ import annotations

import datetime as _dt
import json
import sqlite3
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
FIXTURES = ROOT / "catalog" / "fixtures"

_UTC = _dt.timezone.utc
_EPOCH = _dt.datetime(1970, 1, 1, tzinfo=_UTC)
_WEBKIT_EPOCH = _dt.datetime(1601, 1, 1, tzinfo=_UTC)


def _t(month: int, day: int, hour: int = 12, minute: int = 0, second: int = 0) -> _dt.datetime:
    return _dt.datetime(2026, month, day, hour, minute, second, tzinfo=_UTC)


def unix_s(month: int, day: int, hour: int = 12, minute: int = 0, second: int = 0) -> int:
    return int((_t(month, day, hour, minute, second) - _EPOCH).total_seconds())


def unix_ms(month: int, day: int, hour: int = 12, minute: int = 0, second: int = 0) -> int:
    return unix_s(month, day, hour, minute, second) * 1000


def unix_us(month: int, day: int, hour: int = 12, minute: int = 0, second: int = 0) -> int:
    return unix_s(month, day, hour, minute, second) * 1_000_000


def webkit_us(month: int, day: int, hour: int = 12, minute: int = 0, second: int = 0) -> int:
    return int((_t(month, day, hour, minute, second) - _WEBKIT_EPOCH).total_seconds()) * 1_000_000


def iso(month: int, day: int, hour: int = 12, minute: int = 0, second: int = 0) -> str:
    return _t(month, day, hour, minute, second).strftime("%Y-%m-%dT%H:%M:%SZ")


def fixture_path(package: str, device_path: str) -> Path:
    device_path = device_path.lstrip("/")
    if ".." in Path(device_path).parts:
        raise ValueError(device_path)
    return FIXTURES / package / "seed" / device_path


def sqlite_fixture(package: str, device_path: str, schema: str, rows: dict[str, list[dict]]) -> Path:
    """Create a fresh SQLite file from `schema` (DDL script) and insert `rows`.

    rows: {table: [ {column: value, ...}, ... ]}, inserted in the given order.
    """
    p = fixture_path(package, device_path)
    p.parent.mkdir(parents=True, exist_ok=True)
    for suffix in ("", "-journal", "-wal", "-shm"):
        Path(str(p) + suffix).unlink(missing_ok=True)
    con = sqlite3.connect(p)
    try:
        con.executescript(schema)
        for table, table_rows in rows.items():
            for r in table_rows:
                cols = list(r)
                sql = 'INSERT INTO "{}" ({}) VALUES ({})'.format(
                    table, ", ".join(f'"{c}"' for c in cols), ", ".join("?" for _ in cols)
                )
                con.execute(sql, [r[c] for c in cols])
        con.commit()
    finally:
        con.close()
    return p


def text_fixture(package: str, device_path: str, text: str) -> Path:
    p = fixture_path(package, device_path)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text, encoding="utf-8", newline="\n")
    return p


def bytes_fixture(package: str, device_path: str, data: bytes) -> Path:
    p = fixture_path(package, device_path)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_bytes(data)
    return p


def json_fixture(package: str, device_path: str, obj) -> Path:
    return text_fixture(package, device_path, json.dumps(obj, indent=2, sort_keys=False, ensure_ascii=False) + "\n")


def report(paths: list[Path]) -> None:
    for p in paths:
        print(f"wrote {p.relative_to(ROOT)}")
