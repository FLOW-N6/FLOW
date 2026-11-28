"""Seed fixture for com.google.android.apps.wellbeing: app_usage (packages, events, components, component_events).

Columns after ALEAPP wellbeing.py (:94-111, :131-146). All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.google.android.apps.wellbeing"
DB = "data/data/com.google.android.apps.wellbeing/databases/app_usage"

SCHEMA = """
CREATE TABLE packages (_id INTEGER PRIMARY KEY AUTOINCREMENT, package_name TEXT NOT NULL UNIQUE);
CREATE TABLE events (_id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp INTEGER NOT NULL, package_id INTEGER NOT NULL,
  type INTEGER NOT NULL, instance_id INTEGER, task_root_package_id INTEGER);
CREATE TABLE components (_id INTEGER PRIMARY KEY AUTOINCREMENT, package_id INTEGER NOT NULL, component_name TEXT NOT NULL);
CREATE TABLE component_events (_id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp INTEGER NOT NULL,
  component_id INTEGER NOT NULL, type INTEGER NOT NULL);
"""


def main() -> None:
    packages = [dict(_id=1, package_name="com.android.chrome"), dict(_id=2, package_name="org.example.lanterns"),
                dict(_id=3, package_name="android")]
    events = [
        dict(timestamp=unix_ms(9, 1, 7, 30), package_id=3, type=27),
        dict(timestamp=unix_ms(9, 1, 7, 31), package_id=1, type=1),
        dict(timestamp=unix_ms(9, 1, 7, 45), package_id=1, type=2),
        dict(timestamp=unix_ms(9, 1, 7, 46), package_id=2, type=1),
        dict(timestamp=unix_ms(9, 1, 8, 2), package_id=2, type=23),
    ]
    components = [dict(_id=1, package_id=1, component_name="news.example.com"),
                  dict(_id=2, package_id=1, component_name="shop.example.org")]
    cevents = [
        dict(timestamp=unix_ms(9, 1, 7, 31, 5), component_id=1, type=1),
        dict(timestamp=unix_ms(9, 1, 7, 40), component_id=1, type=2),
        dict(timestamp=unix_ms(9, 1, 7, 40, 2), component_id=2, type=1),
        dict(timestamp=unix_ms(9, 1, 7, 45), component_id=2, type=2),
    ]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"packages": packages, "events": events, "components": components,
                                             "component_events": cevents})])


if __name__ == "__main__":
    main()
