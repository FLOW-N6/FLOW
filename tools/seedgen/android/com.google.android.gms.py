"""Seed fixtures for com.google.android.gms: gass.db (app_info) and fitness.db.<suffix> (Sessions).

Columns after ALEAPP installedappsGass.py (:87-90) and googleFitGMS.py (:39-55). The fitness.db
suffix is an invented placeholder. SHA-256 values are hashes of invented strings. All values synthetic.
"""

import hashlib

from _common import report, sqlite_fixture, unix_ms

PKG = "com.google.android.gms"
BASE = "data/data/com.google.android.gms/databases"

GASS_SCHEMA = """
CREATE TABLE app_info (package_name TEXT NOT NULL, version_code INTEGER NOT NULL, digest_sha256 TEXT,
  last_updated INTEGER, PRIMARY KEY (package_name, version_code));
"""

FIT_SCHEMA = """
CREATE TABLE Sessions (_id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, identifier TEXT, description TEXT,
  start_time INTEGER NOT NULL, end_time INTEGER NOT NULL, app_package TEXT, activity INTEGER, active_time INTEGER);
"""


def sha(s: str) -> str:
    return hashlib.sha256(s.encode()).hexdigest()


def main() -> None:
    gass = [
        dict(package_name="org.example.lanterns", version_code=42, digest_sha256=sha("lanterns-42"), last_updated=unix_ms(4, 2, 3)),
        dict(package_name="org.example.lanterns", version_code=41, digest_sha256=sha("lanterns-41"), last_updated=unix_ms(1, 15, 11)),
        dict(package_name="net.example.tidecharts", version_code=7, digest_sha256=sha("tidecharts-7"), last_updated=unix_ms(2, 2, 19)),
    ]
    sessions = [
        dict(name="Morning walk", identifier="s1", description="along the canal", start_time=unix_ms(5, 4, 7),
             end_time=unix_ms(5, 4, 7, 40), app_package="com.google.android.apps.fitness", activity=7),
        dict(name="Evening run", identifier="s2", description=None, start_time=unix_ms(5, 6, 19),
             end_time=unix_ms(5, 6, 19, 32), app_package="com.google.android.apps.fitness", activity=8),
        dict(name="Sleep", identifier="s3", description=None, start_time=unix_ms(5, 6, 22, 30),
             end_time=unix_ms(5, 7, 6, 45), app_package="com.google.android.apps.fitness", activity=72),
        dict(name="Cycling", identifier="s4", description="to the market", start_time=unix_ms(5, 9, 10),
             end_time=unix_ms(5, 9, 10, 25), app_package="org.example.lanterns", activity=1),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/gass.db", GASS_SCHEMA, {"app_info": gass}),
        sqlite_fixture(PKG, f"{BASE}/fitness.db.seedaccount", FIT_SCHEMA, {"Sessions": sessions}),
    ])


if __name__ == "__main__":
    main()
