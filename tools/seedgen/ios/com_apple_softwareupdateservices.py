"""installHistory.db fixture. Columns as used by iLEAPP installHistory.py (MIT)."""

from seedlib import UUID1, sqlite_db

PACKAGES = ["com.apple.SoftwareUpdateServices"]


def generate() -> None:
    sqlite_db("com.apple.SoftwareUpdateServices", f"private/var/containers/Data/System/{UUID1}/history/installHistory.db",
              "CREATE TABLE logs (id INTEGER PRIMARY KEY AUTOINCREMENT, date TEXT, operationType INTEGER, name TEXT, build TEXT);", {
        "logs": [
            {"id": 1, "date": "2026-02-10 03:12:40", "operationType": 304, "name": "iOS 26.3", "build": "23D100"},
            {"id": 2, "date": "2026-04-02 02:58:11", "operationType": 304, "name": "iOS 26.4", "build": "23E100"},
            {"id": 3, "date": "2026-04-03 21:05:09", "operationType": 303, "name": "iOS 26.4", "build": "23E100"},
        ]})
