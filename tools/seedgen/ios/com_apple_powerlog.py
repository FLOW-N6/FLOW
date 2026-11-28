"""CurrentPowerlog.PLSQL fixture. Tables/columns as used by iLEAPP scripts/artifacts/powerlog.py (MIT)."""

from seedlib import UUID1, sqlite_db, t, unix

PACKAGES = ["com.apple.powerlog"]

DDL = """
CREATE TABLE PLStorageOperator_EventForward_TimeOffset (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, system REAL, kernel REAL, baseband REAL);
CREATE TABLE PLAppTimeService_Aggregate_AppRunTime (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, timeInterval REAL, BundleID TEXT,
  BackgroundTime REAL, ScreenOnTime REAL, InCallBackgroundTime REAL, InCallScreenOnTime REAL);
CREATE TABLE PLBatteryAgent_EventBackward_BatteryUI (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, Level REAL, IsCharging INTEGER);
CREATE TABLE PLApplicationAgent_EventForward_Application (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, Identifier TEXT, pid INTEGER, State INTEGER, Reason INTEGER);
CREATE TABLE PLSpringBoardAgent_EventForward_SBLock (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, Locked INTEGER);
"""


def generate() -> None:
    base = unix(t(24, 8))
    sqlite_db("com.apple.powerlog",
              f"private/var/containers/Shared/SystemGroup/{UUID1}/Library/BatteryLife/CurrentPowerlog.PLSQL", DDL, {
        "PLStorageOperator_EventForward_TimeOffset": [
            {"timestamp": base - 3600.0, "system": 12.5, "kernel": 0.0, "baseband": 0.0},
            {"timestamp": base + 3 * 3600.0, "system": 14.0, "kernel": 0.0, "baseband": 0.0},
        ],
        "PLAppTimeService_Aggregate_AppRunTime": [
            {"timestamp": base + 600.0, "timeInterval": 3600.0, "BundleID": "com.apple.MobileSMS", "BackgroundTime": 12.0, "ScreenOnTime": 300.0},
            {"timestamp": base + 4 * 3600.0, "timeInterval": 3600.0, "BundleID": "com.apple.mobilesafari", "BackgroundTime": 0.0, "ScreenOnTime": 840.5},
            {"timestamp": base + 5 * 3600.0, "timeInterval": 3600.0, "BundleID": "com.apple.Maps", "BackgroundTime": 95.0, "ScreenOnTime": 61.0},
        ],
        "PLBatteryAgent_EventBackward_BatteryUI": [
            {"timestamp": base + 60.0 * i, "Level": 90.0 - i, "IsCharging": 1 if i == 2 else 0} for i in range(3)
        ],
        "PLApplicationAgent_EventForward_Application": [
            {"timestamp": base + 100.0, "Identifier": "com.apple.MobileSMS", "pid": 412, "State": 8, "Reason": 0},
            {"timestamp": base + 400.0, "Identifier": "com.apple.MobileSMS", "pid": 412, "State": 4, "Reason": 0},
            {"timestamp": base + 410.0, "Identifier": "com.apple.mobilesafari", "pid": 413, "State": 8, "Reason": 0},
        ],
        "PLSpringBoardAgent_EventForward_SBLock": [
            {"timestamp": base + 30.0, "Locked": 0}, {"timestamp": base + 900.0, "Locked": 1}, {"timestamp": base - 7200.0, "Locked": 0},
        ],
    })
