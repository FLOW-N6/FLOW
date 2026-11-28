"""Fixtures for com.google.android.apps.scone (Pixel connectivity services): nimbus_database.

Table connectivity_event (Room). The three BLOB columns hold protobuf messages without a public schema;
the fixture uses invented field layouts of the same kind (nested messages, varints, strings). All values
synthetic.
"""

from _common import report, sqlite_fixture, unix_ms
from _protobuf import message

PKG = "com.google.android.apps.scone"
DB = "data/user_de/0/com.google.android.apps.scone/databases/nimbus_database"

SCHEMA = """
CREATE TABLE `connectivity_event` (`id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, `creation_timestamp_ms` INTEGER NOT NULL,
  `expiration_timestamp_ms` INTEGER NOT NULL, `event_timestamp_ms` INTEGER NOT NULL DEFAULT 0, `source` INTEGER,
  `type` INTEGER, `subtype` INTEGER, `tags` TEXT, `connectivity_monitor_proto` BLOB, `connectivity_event_data` BLOB,
  `build_metadata` BLOB DEFAULT NULL);
"""


def main() -> None:
    day = 86_400_000
    rows = [
        dict(id=1, creation_timestamp_ms=unix_ms(3, 2, 8, 0, 0), expiration_timestamp_ms=unix_ms(3, 2, 8, 0, 0) + 28 * day,
             event_timestamp_ms=unix_ms(3, 2, 8, 0, 0), source=1, type=1003, subtype=0, tags="subId:1|slotId:0",
             connectivity_monitor_proto=None,
             connectivity_event_data=message((1, [(1, "Seed Mobile"), (2, 29)]), (2, 2), (6, 13), (8, 1)),
             build_metadata=None),
        dict(id=2, creation_timestamp_ms=unix_ms(3, 2, 8, 5, 0), expiration_timestamp_ms=unix_ms(3, 2, 8, 5, 0) + 28 * day,
             event_timestamp_ms=unix_ms(3, 2, 8, 4, 59), source=1, type=16, subtype=0, tags=None,
             connectivity_monitor_proto=message((1, 16), (2, unix_ms(3, 2, 8, 4, 59)), (15, 0)),
             connectivity_event_data=None, build_metadata=None),
        dict(id=3, creation_timestamp_ms=unix_ms(3, 3, 12, 0, 0), expiration_timestamp_ms=unix_ms(3, 3, 12, 0, 0) + 28 * day,
             event_timestamp_ms=0, source=8, type=7000, subtype=0, tags=None, connectivity_monitor_proto=None,
             connectivity_event_data=message((1, [(1, 2), (9, 8)])),
             build_metadata=message((1, "seed.000001.001"), (2, "seed-build-0001"))),
    ]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"connectivity_event": rows})])


if __name__ == "__main__":
    main()
