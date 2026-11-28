"""Seed fixtures for com.google.android.apps.turbo (Device Health Services): turbo.db, bluetooth.db and battery_event.db.

Columns after ALEAPP deviceHealthServices_Battery.py (:78-89, :123-133). Bluetooth addresses are
locally administered placeholders (02:00:00:...). All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.google.android.apps.turbo"
BASE = "data/data/com.google.android.apps.turbo/databases"

TURBO_SCHEMA = """
CREATE TABLE battery_event (timestamp_millis INTEGER PRIMARY KEY, battery_level INTEGER, charge_type INTEGER,
  battery_saver INTEGER, timezone TEXT, timezone_offset INTEGER);
"""

BT_SCHEMA = """
CREATE TABLE device_address (device_idx INTEGER PRIMARY KEY, bd_addr TEXT, device_identifier TEXT);
CREATE TABLE battery_event (timestamp_millis INTEGER NOT NULL, device_idx INTEGER NOT NULL, battery_level INTEGER,
  volume_level INTEGER, time_zone TEXT, PRIMARY KEY (timestamp_millis, device_idx));
"""

BATTERY_EVENT_SCHEMA = """
CREATE TABLE `dnd_events` (`_id` INTEGER PRIMARY KEY AUTOINCREMENT, `timestamp_millis` INTEGER NOT NULL, `state` INTEGER NOT NULL,
  `timezone` INTEGER NOT NULL);
CREATE TABLE `airplane_events` (`_id` INTEGER PRIMARY KEY AUTOINCREMENT, `timestamp_millis` INTEGER NOT NULL,
  `state` INTEGER NOT NULL, `timezone` INTEGER NOT NULL);
CREATE TABLE `screen_events` (`_id` INTEGER PRIMARY KEY AUTOINCREMENT, `timestamp_millis` INTEGER NOT NULL,
  `state` INTEGER NOT NULL, `timezone` INTEGER NOT NULL);
"""


def battery_event_db():
    """battery_event.db: screen, airplane mode and do-not-disturb state changes; timezone = UTC offset in ms."""
    screen = [
        dict(_id=1, timestamp_millis=unix_ms(3, 2, 7, 30, 0), state=1, timezone=7_200_000),
        dict(_id=2, timestamp_millis=unix_ms(3, 2, 7, 42, 10), state=0, timezone=7_200_000),
        dict(_id=3, timestamp_millis=unix_ms(3, 2, 21, 5, 0), state=1, timezone=-14_400_000),
    ]
    airplane = [
        dict(_id=1, timestamp_millis=unix_ms(3, 2, 22, 0, 0), state=1, timezone=-14_400_000),
        dict(_id=2, timestamp_millis=unix_ms(3, 3, 6, 30, 0), state=0, timezone=-14_400_000),
    ]
    dnd = [
        dict(_id=1, timestamp_millis=unix_ms(3, 2, 23, 0, 0), state=1, timezone=0),
        dict(_id=2, timestamp_millis=unix_ms(3, 3, 7, 0, 0), state=0, timezone=0),
    ]
    return sqlite_fixture(PKG, f"{BASE}/battery_event.db", BATTERY_EVENT_SCHEMA,
                          {"screen_events": screen, "airplane_events": airplane, "dnd_events": dnd})


def main() -> None:
    battery = [
        dict(timestamp_millis=unix_ms(10, 1, 7), battery_level=94, charge_type=0, battery_saver=2, timezone="Etc/UTC", timezone_offset=0),
        dict(timestamp_millis=unix_ms(10, 1, 12), battery_level=61, charge_type=0, battery_saver=2, timezone="Etc/UTC", timezone_offset=0),
        dict(timestamp_millis=unix_ms(10, 1, 18), battery_level=23, charge_type=1, battery_saver=2, timezone="Etc/UTC", timezone_offset=0),
        dict(timestamp_millis=unix_ms(10, 1, 19), battery_level=48, charge_type=2, battery_saver=2, timezone="Etc/UTC", timezone_offset=0),
    ]
    devices = [dict(device_idx=1, bd_addr="02:00:00:00:00:01", device_identifier="Seed Earbuds"),
               dict(device_idx=2, bd_addr="02:00:00:00:00:02", device_identifier="Seed Watch")]
    bt = [
        dict(timestamp_millis=unix_ms(10, 2, 8), device_idx=1, battery_level=80, volume_level=9, time_zone="Etc/UTC"),
        dict(timestamp_millis=unix_ms(10, 2, 9), device_idx=1, battery_level=70, volume_level=11, time_zone="Etc/UTC"),
        dict(timestamp_millis=unix_ms(10, 2, 9), device_idx=2, battery_level=55, volume_level=0, time_zone="Etc/UTC"),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/turbo.db", TURBO_SCHEMA, {"battery_event": battery}),
        sqlite_fixture(PKG, f"{BASE}/bluetooth.db", BT_SCHEMA, {"device_address": devices, "battery_event": bt}),
        battery_event_db(),
    ])


if __name__ == "__main__":
    main()
