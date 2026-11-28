"""Seed fixture for com.android.bluetooth: btopp.db (table btopp), 14-column schema (user_version 1)
as listed in ALEAPP bluetoothOpp.py notes. Bluetooth addresses use a locally administered prefix.
All values synthetic."""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.android.bluetooth"

SCHEMA = """
PRAGMA user_version = 1;
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE btopp (_id INTEGER PRIMARY KEY AUTOINCREMENT, uri TEXT, hint TEXT, _data TEXT, mimetype TEXT,
  direction INTEGER, destination TEXT, visibility INTEGER, confirm INTEGER, status INTEGER, total_bytes INTEGER,
  current_bytes INTEGER, timestamp INTEGER, scanned INTEGER);
"""


def main() -> None:
    rows = [
        dict(uri=None, hint="harbour.jpg", _data="/storage/emulated/0/Download/harbour.jpg", mimetype="image/jpeg",
             direction=1, destination="02:00:5E:10:00:01", visibility=0, confirm=1, status=200, total_bytes=204811,
             current_bytes=204811, timestamp=unix_ms(4, 9, 16, 40, 0), scanned=1),
        dict(uri="content://media/external/file/42", hint="Voice 004.m4a", _data=None, mimetype="audio/mp4",
             direction=0, destination="02:00:5E:10:00:02", visibility=0, confirm=1, status=200, total_bytes=812004,
             current_bytes=812004, timestamp=unix_ms(4, 15, 7, 10, 0), scanned=0),
        dict(uri="content://media/external/file/43", hint="lantern-v2.pdf", _data=None, mimetype="application/pdf",
             direction=0, destination="02:00:5E:10:00:02", visibility=0, confirm=3, status=403, total_bytes=482113,
             current_bytes=0, timestamp=unix_ms(5, 3, 11, 0, 0), scanned=0),
    ]
    report([sqlite_fixture(PKG, "data/user_de/0/com.google.android.bluetooth/databases/btopp.db", SCHEMA, {"btopp": rows})])


if __name__ == "__main__":
    main()
