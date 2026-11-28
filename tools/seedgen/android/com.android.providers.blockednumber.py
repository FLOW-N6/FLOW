"""Seed fixture for com.android.providers.blockednumber: blockednumbers.db (table blocked).

Schema per ALEAPP blockedNumbers.py notes (blocked: _id INTEGER PRIMARY KEY AUTOINCREMENT,
original_number, e164_number; user_version 2). Synthetic values.
"""

from _common import report, sqlite_fixture

PKG = "com.android.providers.blockednumber"

SCHEMA = """
PRAGMA user_version = 2;
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE blocked (_id INTEGER PRIMARY KEY AUTOINCREMENT, original_number TEXT NOT NULL UNIQUE, e164_number TEXT);
"""


def main() -> None:
    rows = [
        dict(_id=1, original_number="+99977700101", e164_number="+99977700101"),
        dict(_id=2, original_number="099977700202", e164_number="+99977700202"),
        dict(_id=4, original_number="44177", e164_number=""),
    ]
    report([sqlite_fixture(PKG, "data/user_de/0/com.android.providers.blockednumber/databases/blockednumbers.db",
                           SCHEMA, {"blocked": rows})])


if __name__ == "__main__":
    main()
