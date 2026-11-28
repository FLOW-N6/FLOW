"""Seed fixture for com.samsung.android.forest: dwbCommon.db (usageEvents with pkgId + foundPackages, Logging).
Synthetic values."""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.samsung.android.forest"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE foundPackages (pkgId INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE);
CREATE TABLE usageEvents (eventId INTEGER PRIMARY KEY AUTOINCREMENT, pkgId INTEGER NOT NULL, timeStamp INTEGER NOT NULL,
  eventType INTEGER NOT NULL, className TEXT);
CREATE TABLE Logging (_id INTEGER PRIMARY KEY AUTOINCREMENT, timeStamp INTEGER, key TEXT, Value TEXT);
"""


def main() -> None:
    pk = [dict(pkgId=1, name="com.example.chat"), dict(pkgId=2, name="com.android.chrome"), dict(pkgId=3, name="android")]
    ev = [
        dict(pkgId=1, timeStamp=unix_ms(4, 6, 8, 1, 0), eventType=1, className="com.example.chat.MainActivity"),
        dict(pkgId=1, timeStamp=unix_ms(4, 6, 8, 6, 12), eventType=2, className="com.example.chat.MainActivity"),
        dict(pkgId=2, timeStamp=unix_ms(4, 6, 8, 7, 0), eventType=1, className="org.chromium.chrome.browser.ChromeTabbedActivity"),
        dict(pkgId=3, timeStamp=unix_ms(4, 6, 8, 0, 30), eventType=18, className=None),
        dict(pkgId=3, timeStamp=unix_ms(4, 6, 23, 0, 0), eventType=99, className=None),
    ]
    log = [dict(timeStamp=unix_ms(4, 7, 6, 0, 0), key="UsageDataManager::timeZoneChanged()", Value="UTC -> Etc/GMT-1")]
    report([sqlite_fixture(PKG, f"data/data/{PKG}/databases/dwbCommon.db", SCHEMA,
                           {"foundPackages": pk, "usageEvents": ev, "Logging": log})])


if __name__ == "__main__":
    main()
