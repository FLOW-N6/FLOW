"""Fixtures for com.android.settings (Android 14+ battery usage database in user_de).

battery-usage-db-v11: AppUsageEventEntity, BatteryEventEntity and BatteryState. The table layout
is the Room schema of the Settings app; BatteryState.batteryInformation is a base64 text (with line
breaks every 76 characters) of the BatteryInformation protobuf (AOSP packages/apps/Settings,
fuelgauge/protos/fuelgauge_usage_state.proto). All values synthetic.
"""

import base64

from _common import report, sqlite_fixture, unix_ms
from _protobuf import message

PKG = "com.android.settings"
DB = "data/user_de/0/com.android.settings/databases/battery-usage-db-v11"

SCHEMA = """
CREATE TABLE `AppUsageEventEntity` (`mId` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, `uid` INTEGER NOT NULL,
  `userId` INTEGER NOT NULL, `timestamp` INTEGER NOT NULL, `appUsageEventType` INTEGER NOT NULL, `packageName` TEXT,
  `instanceId` INTEGER NOT NULL, `taskRootPackageName` TEXT);
CREATE TABLE `BatteryEventEntity` (`mId` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, `timestamp` INTEGER NOT NULL,
  `batteryEventType` INTEGER NOT NULL, `batteryLevel` INTEGER NOT NULL);
CREATE TABLE `BatteryState` (`mId` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, `uid` INTEGER NOT NULL,
  `userId` INTEGER NOT NULL, `packageName` TEXT, `timestamp` INTEGER NOT NULL, `consumerType` INTEGER NOT NULL,
  `isFullChargeCycleStart` INTEGER NOT NULL, `batteryInformation` TEXT, `batteryInformationDebug` TEXT);
CREATE TABLE `BatteryUsageSlotEntity` (`mId` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, `timestamp` INTEGER NOT NULL,
  `batteryUsageSlot` TEXT);
CREATE TABLE `BatteryReattributeEntity` (`timestampStart` INTEGER NOT NULL, `timestampEnd` INTEGER NOT NULL,
  `reattributeData` TEXT NOT NULL, PRIMARY KEY(`timestampStart`));
"""


def battery_information(level, status, health, hidden, uptime_ms, zone, label, total, consume, percent,
                        drain_type, fg_ms, bg_ms, fgs_ms, fg_power, fgs_power, bg_power, cached_power) -> str:
    pb = message(
        (1, [(1, level), (2, status), (3, health)]),
        (2, hidden), (3, uptime_ms), (4, zone), (7, label),
        (10, total), (11, consume), (12, percent), (13, drain_type),
        (14, fg_ms), (15, bg_ms), (16, fg_power), (17, fgs_power), (18, bg_power), (19, cached_power), (20, fgs_ms),
    )
    return base64.encodebytes(pb).decode("ascii")


def main() -> None:
    usage = [
        dict(mId=1, uid=10123, userId=0, timestamp=unix_ms(3, 2, 9, 0, 0), appUsageEventType=1,
             packageName="com.example.chat", instanceId=4242, taskRootPackageName="com.example.chat"),
        dict(mId=2, uid=10123, userId=0, timestamp=unix_ms(3, 2, 9, 5, 30), appUsageEventType=2,
             packageName="com.example.chat", instanceId=4242, taskRootPackageName="com.example.chat"),
        dict(mId=3, uid=10200, userId=0, timestamp=unix_ms(3, 2, 9, 6, 0), appUsageEventType=1,
             packageName="com.example.maps.picker", instanceId=777, taskRootPackageName="com.example.chat"),
        dict(mId=4, uid=1000, userId=0, timestamp=unix_ms(3, 2, 23, 0, 0), appUsageEventType=3,
             packageName="android", instanceId=0, taskRootPackageName=None),
        dict(mId=5, uid=1000, userId=0, timestamp=unix_ms(3, 3, 7, 15, 0), appUsageEventType=4,
             packageName="android", instanceId=0, taskRootPackageName=None),
    ]
    events = [
        dict(mId=1, timestamp=unix_ms(3, 2, 8, 0, 0), batteryEventType=1, batteryLevel=35),
        dict(mId=2, timestamp=unix_ms(3, 2, 9, 40, 0), batteryEventType=3, batteryLevel=100),
        dict(mId=3, timestamp=unix_ms(3, 2, 10, 0, 0), batteryEventType=4, batteryLevel=100),
        dict(mId=4, timestamp=unix_ms(3, 2, 10, 12, 0), batteryEventType=2, batteryLevel=99),
        dict(mId=5, timestamp=unix_ms(3, 2, 11, 0, 0), batteryEventType=4, batteryLevel=-1),
    ]
    states = [
        dict(mId=1, uid=10123, userId=0, packageName="com.example.chat", timestamp=unix_ms(3, 2, 12, 0, 0),
             consumerType=1, isFullChargeCycleStart=0, batteryInformationDebug=None,
             batteryInformation=battery_information(96, 3, 2, False, 3_600_000, "Etc/UTC", "Example Chat",
                                                    1234.5, 12.25, 0.75, 0, 600_000, 120_000, 30_000,
                                                    10.0, 0.25, 2.0, 0.0)),
        dict(mId=2, uid=-1, userId=0, packageName=None, timestamp=unix_ms(3, 2, 12, 0, 0),
             consumerType=3, isFullChargeCycleStart=0, batteryInformationDebug=None,
             batteryInformation=battery_information(96, 3, 2, False, 3_600_000, "Etc/UTC", "Screen",
                                                    1234.5, 50.5, 4.0, 1, 0, 0, 0, 0.0, 0.0, 0.0, 0.0)),
        dict(mId=3, uid=10200, userId=0, packageName="com.example.maps", timestamp=unix_ms(3, 2, 14, 0, 0),
             consumerType=1, isFullChargeCycleStart=1, batteryInformationDebug=None,
             batteryInformation=battery_information(41, 2, 2, True, 10_800_000, "Etc/UTC", "Example Maps",
                                                    900.0, 3.5, 0.25, 0, 0, 1_800_000, 0,
                                                    0.0, 0.0, 3.5, 0.0)),
    ]
    report([
        sqlite_fixture(PKG, DB, SCHEMA, {"AppUsageEventEntity": usage, "BatteryEventEntity": events,
                                         "BatteryState": states}),
    ])


if __name__ == "__main__":
    main()
