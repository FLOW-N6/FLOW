"""Fixtures for no.nordicsemi.android.mcp (nRF Connect for Mobile): mcp.db.

devices (Bluetooth LE devices the user saved/connected), names_and_colors (user labels) and
advertising_packets (advertisers the user configured). Addresses are locally administered placeholders
(02:00:00:...). `added`/`last_seen` hold invented integers only: their unit is not confirmed (no real
rows were available). All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "no.nordicsemi.android.mcp"
DB = "data/data/no.nordicsemi.android.mcp/databases/mcp.db"

SCHEMA = """
CREATE TABLE devices(_id INTEGER PRIMARY KEY AUTOINCREMENT, address TEXT NOT NULL UNIQUE, name TEXT,
  appearance INTEGER NOT NULL DEFAULT(0), added INTEGER, last_seen INTEGER);
CREATE TABLE names_and_colors(_id INTEGER PRIMARY KEY AUTOINCREMENT, address TEXT UNIQUE NOT NULL, name TEXT, color INTEGER);
CREATE TABLE advertising_packets(_id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, connectible INTEGER NOT NULL,
  scannable INTEGER NOT NULL DEFAULT(1), anonymous INTEGER NOT NULL DEFAULT(0), legacy_mode INTEGER NOT NULL DEFAULT(1),
  interval INTEGER NOT NULL, tx_power_level INTEGER NOT NULL, include_tx_power INTEGER, primary_phy INTEGER,
  secondary_phy INTEGER, data BLOB, resp_data BLOB, periodic_data BLOB, periodic_interval INTEGER,
  periodic_include_tx_power INTEGER, deleted INTEGER NOT NULL DEFAULT(0), discoverable INTEGER NOT NULL DEFAULT(1));
"""


def main() -> None:
    devices = [
        dict(_id=1, address="02:00:00:00:00:21", name="Seed Thermo", appearance=768, added=unix_ms(3, 2, 10, 0, 0),
             last_seen=unix_ms(3, 3, 11, 0, 0)),
        dict(_id=2, address="02:00:00:00:00:22", name=None, appearance=0, added=None, last_seen=None),
    ]
    adv = [
        # flags (02 01 06) + complete local name "Seed" (05 09 'Seed')
        dict(_id=1, name="Seed beacon", connectible=1, scannable=1, anonymous=0, legacy_mode=1, interval=160,
             tx_power_level=-7, include_tx_power=0, primary_phy=1, secondary_phy=1,
             data=bytes.fromhex("020106") + bytes([5, 9]) + b"Seed", resp_data=b"", periodic_data=None,
             periodic_interval=None, periodic_include_tx_power=None, deleted=0, discoverable=1),
        dict(_id=2, name="Old advertiser", connectible=0, scannable=0, anonymous=0, legacy_mode=0, interval=1600,
             tx_power_level=1, include_tx_power=1, primary_phy=3, secondary_phy=2, data=bytes.fromhex("0201040303aafe"),
             resp_data=None, periodic_data=None, periodic_interval=None, periodic_include_tx_power=None, deleted=1,
             discoverable=0),
    ]
    names = [dict(_id=1, address="02:00:00:00:00:21", name="Kitchen sensor", color=-16711936)]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"devices": devices, "names_and_colors": names, "advertising_packets": adv})])


if __name__ == "__main__":
    main()
