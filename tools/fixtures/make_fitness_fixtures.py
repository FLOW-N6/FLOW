#!/usr/bin/env python3
"""Synthetic fixtures for fitness apps on Android: Fitbit (activity_db, device_database,
exercise_db, heart_rate_db, sleep, social_db, mobile_track_db) and Zepp Life / Mi Fit (origin_db_*).
Tables with the column layout of real databases (shortened to the columns read and a few more
columns). Usage: make_fitness_fixtures.py <catalog-dir>. All values made up (user quorvin,
addresses under example.org, coordinates in the range 0..1).
"""
import json, sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path

T = int(datetime(2026, 10, 21, 8, 0, tzinfo=timezone.utc).timestamp())
FB = "com.fitbit.FitbitMobile"
ZP = "com.xiaomi.hm.health"


def iso(s):
    return datetime.fromtimestamp(s, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def ms(s):
    return s * 1000


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    if p.exists():
        p.unlink()
    return sqlite3.connect(p)


TRUTH = {}


def truth(pkg, artifact, match, expect):
    TRUTH.setdefault(pkg, []).append({"artifact": artifact, "match": match, "expect": expect, "origin": "synthesized"})


def fb_db(cat, name):
    return fresh(cat / f"fixtures/{FB}/seed/data/data/{FB}/databases/{name}")


SESSION = "5e551011-0000-4000-8000-00000000c0de"


def activity(cat):
    db = fb_db(cat, "activity_db")
    db.executescript("""
    CREATE TABLE ACTIVITY_LOG_ENTRY (_id INTEGER PRIMARY KEY AUTOINCREMENT, SERVER_ID INTEGER, UUID TEXT,
      TIME_CREATED INTEGER, TIME_UPDATED INTEGER, ENTITY_STATUS INTEGER, VALUE REAL, TRACKER_TYPE TEXT,
      LOG_DATE INTEGER, CALORIES INTEGER, DISTANCE REAL, DISTANCE_UNIT TEXT, DURATION INTEGER, START_TIME INTEGER,
      STEPS INTEGER, CALORIES_ON_SERVER INTEGER, MANUAL_CALORIES_POPULATED INTEGER, ACTIVITY_ITEM_SERVER_ID INTEGER,
      DETAILS_ID TEXT, DETAILS_TYPE TEXT, HAS_DETAILS INTEGER, LAST_MODIFIED INTEGER, VERY_ACTIVE_MINUTES INTEGER,
      MODERATELY_ACTIVE_MINUTES INTEGER, AVERAGE_HEART_RATE INTEGER, NAME TEXT NOT NULL, LOG_TYPE TEXT,
      ACTIVE_DURATION INTEGER NOT NULL, SPEED REAL NOT NULL, PACE REAL NOT NULL, SWIM_LENGTHS INTEGER,
      POOL_LENGTH REAL, POOL_LENGTH_UNIT TEXT, HAS_GPS INTEGER, ELEVATION_GAIN REAL, SOURCE_NAME TEXT,
      SOURCE_TYPE TEXT, OUT_OF_RANGE_HEART_RATE_ZONE TEXT, FAT_BURN_HEART_RATE_ZONE TEXT,
      CARDIO_HEART_RATE_ZONE TEXT, PEAK_HEART_RATE_ZONE TEXT, AZM_TOTAL_MINUTES INTEGER, ACTIVITY_ITEM_ID INTEGER);
    """)
    fat = json.dumps({"max": 129, "min": 98, "minutes": 12, "name": "Fat Burn", "caloriesOut": 88.5})
    cardio = json.dumps({"max": 156, "min": 129, "minutes": 20, "name": "Cardio", "caloriesOut": 190.25})
    peak = json.dumps({"max": 220, "min": 156, "minutes": 3, "name": "Peak", "caloriesOut": 30.0})
    rows = [
        (1, 9000000001, "a0000000-0000-4000-8000-000000000001", ms(T + 3600), ms(T + 3600), 0, None, None,
         ms(T + 3590), 274, 5.25, "Kilometer", 1800, 30000000, 4840, 274, 0, 90009, SESSION, "exercise_event_location",
         1, 30000000, 26, 1, 152, "Run", "tracker", 1795, 10.5, 342.86, 0, None, None, 1, 54.86, "Kite Tracker",
         "tracker", None, fat, cardio, peak, 35, 1),
        (2, 9000000002, "a0000000-0000-4000-8000-000000000002", ms(T + 7200), ms(T + 7200), 0, None, None,
         ms(T + 7100), -1, None, None, 900, 33000000, 0, 120, 1, 1071, None, None,
         0, 33000000, 0, 0, 88, "Treadmill Walk", "manual", 900, 0.0, 0.0, 0, None, None, 0, 3.05, None,
         None, None, None, None, None, 0, 3),
    ]
    db.executemany("INSERT INTO ACTIVITY_LOG_ENTRY VALUES (" + ",".join("?" * 43) + ")", rows)
    db.commit(); db.close()
    a = "android/com.fitbit.FitbitMobile/activities"
    truth(FB, a, {"id": 1}, {"log_date": iso(T + 3590), "time_created": iso(T + 3600), "name": "Run",
                             "log_type": "tracker", "duration_s": 1800, "active_duration_s": 1795, "distance": 5.25,
                             "distance_unit": "Kilometer", "steps": 4840, "calories": 274, "average_heart_rate": 152,
                             "elevation_gain": 54.86, "has_gps": True, "source_name": "Kite Tracker",
                             "details_id": SESSION, "very_active_minutes": 26, "cardio_zone": cardio})
    truth(FB, a, {"id": 2}, {"name": "Treadmill Walk", "log_type": "manual", "manual_calories": True, "distance": None,
                             "has_gps": False, "source_name": None, "fat_burn_zone": None})


def devices(cat):
    db = fb_db(cat, "device_database")
    db.executescript("""
    CREATE TABLE core_device (wireId TEXT NOT NULL PRIMARY KEY, product_id INTEGER NOT NULL, tracker_info_id INTEGER NOT NULL,
      encodedId TEXT NOT NULL, lastSyncTime INTEGER, batteryLevel INTEGER NOT NULL, batteryPercent INTEGER NOT NULL,
      deviceType BLOB NOT NULL, commsVersion INTEGER NOT NULL, deviceName TEXT NOT NULL, deviceEdition TEXT,
      bleMacAddress TEXT, updatedBluetoothAddress TEXT, encrypted INTEGER NOT NULL, isDisabled INTEGER NOT NULL);
    """)
    db.execute("INSERT INTO core_device VALUES ('A1B2C3D4E5F6', 59, 0, '9900000001', ?, 1, 15, 'TRACKER', 0,"
               " 'Kite Tracker', 'kite-tracker-edition', '02:00:00:00:00:A1', NULL, 1, 0)", (ms(T + 600),))
    # Newer app versions store the type as a BLOB (UTF-8 bytes).
    db.execute("INSERT INTO core_device VALUES ('F6E5D4C3B2A1', 59, 0, '9900000002', ?, 0, 80, ?, 0,"
               " 'Kite Watch', NULL, NULL, '02:00:00:00:00:B2', 0, 0)", (ms(T + 1200), b"WEAR_OS"))
    db.commit(); db.close()
    a = "android/com.fitbit.FitbitMobile/devices"
    truth(FB, a, {"wire_id": "A1B2C3D4E5F6"}, {"last_sync": iso(T + 600), "device_name": "Kite Tracker",
                                               "bluetooth_mac": "02:00:00:00:00:A1", "battery_percent": 15,
                                               "device_type": "TRACKER"})
    truth(FB, a, {"wire_id": "F6E5D4C3B2A1"}, {"last_sync": iso(T + 1200), "device_type": "WEAR_OS",
                                               "bluetooth_mac": "02:00:00:00:00:B2", "battery_percent": 80})


def exercise(cat):
    db = fb_db(cat, "exercise_db")
    db.executescript("""
    CREATE TABLE EXERCISE_EVENT (_id INTEGER PRIMARY KEY AUTOINCREMENT, SERVER_ID INTEGER, UUID TEXT, TIME_CREATED INTEGER,
      TIME_UPDATED INTEGER, ENTITY_STATUS INTEGER, TIME INTEGER, LATITUDE REAL, LONGITUDE REAL, ACCURACY REAL,
      ALTITUDE REAL, BEARING REAL, SPEED REAL, PACE REAL, LABEL TEXT NOT NULL, SESSION_ID TEXT);
    CREATE TABLE EXERCISE_SEGMENT (_id INTEGER PRIMARY KEY AUTOINCREMENT, SERVER_ID INTEGER, UUID TEXT, TIME_CREATED INTEGER,
      TIME_UPDATED INTEGER, ENTITY_STATUS INTEGER, START_TIME INTEGER, STOP_TIME INTEGER, SESSION_ID TEXT,
      START_EVENT_ID INTEGER, END_EVENT_ID INTEGER);
    """)
    db.executemany("INSERT INTO EXERCISE_EVENT VALUES (?,NULL,NULL,NULL,NULL,NULL,?,?,?,?,?,?,?,?,?,?)", [
        (1, ms(T + 1790), 0.5012, 0.2501, 5.25, 120.5, 0.0, 0.0, 7200.0, "started", SESSION),
        (2, ms(T + 1800), 0.5014, 0.2504, 2.5, 121.0, 35.9, 3.2, 312.5, "pulse", SESSION),
        (3, ms(T + 3590), 0.5021, 0.2511, 1.3, 119.75, 4.3, 0.0, 7200.0, "finished", SESSION),
    ])
    db.execute("INSERT INTO EXERCISE_SEGMENT VALUES (1,NULL,NULL,NULL,NULL,NULL,?,?,?,1,3)",
               (ms(T + 1790), ms(T + 3590), SESSION))
    db.commit(); db.close()
    a = "android/com.fitbit.FitbitMobile/exercise_gps"
    truth(FB, a, {"id": 2}, {"timestamp": iso(T + 1800), "label": "pulse", "latitude": 0.5014, "longitude": 0.2504,
                             "accuracy": 2.5, "altitude": 121.0, "speed": 3.2, "pace": 312.5, "session_id": SESSION})
    truth(FB, a, {"id": 1}, {"label": "started", "timestamp": iso(T + 1790)})


def heart(cat):
    db = fb_db(cat, "heart_rate_db")
    db.executescript("""
    CREATE TABLE HEART_RATE_DAILY_SUMMARY (_id INTEGER PRIMARY KEY AUTOINCREMENT, DATE_TIME INTEGER,
      AVERAGE_HEART_RATE INTEGER, RESTING_HEART_RATE INTEGER);
    CREATE TABLE HEART_RATE_ZONE (_id INTEGER PRIMARY KEY AUTOINCREMENT, HIGH_VALUE INTEGER, LOW_VALUE INTEGER,
      NAME TEXT, TIME_IN_ZONE INTEGER, TYPE TEXT, CALORIES_OUT REAL, SUMMARY_ID INTEGER);
    """)
    day = T - 8 * 3600  # start of day (local midnight, stored as UTC)
    db.executemany("INSERT INTO HEART_RATE_DAILY_SUMMARY VALUES (?,?,?,?)",
                   [(1, ms(day - 86400), 0, 61), (2, ms(day), 74, 58)])
    db.execute("INSERT INTO HEART_RATE_ZONE VALUES (1, 98, 30, 'Out of Range', 1380, 'OUT_OF_RANGE', 1900.5, 2)")
    db.commit(); db.close()
    a = "android/com.fitbit.FitbitMobile/heart_rate_daily"
    truth(FB, a, {"id": 2}, {"date": iso(day), "average_heart_rate": 74, "resting_heart_rate": 58})
    truth(FB, a, {"id": 1}, {"date": iso(day - 86400), "average_heart_rate": 0, "resting_heart_rate": 61})


def sleep(cat):
    db = fb_db(cat, "sleep")
    db.executescript("""
    CREATE TABLE SLEEP_LEVEL_DATA (_id INTEGER PRIMARY KEY AUTOINCREMENT, LOG_ID INTEGER NOT NULL, DATE_TIME INTEGER,
      SECONDS INTEGER NOT NULL, LEVEL_STRING TEXT);
    CREATE TABLE SLEEP_LOG (_id INTEGER PRIMARY KEY AUTOINCREMENT, SYNC_STATUS_STRING TEXT, DATE_OF_SLEEP INTEGER,
      LOG_TYPE_STRING TEXT, DURATION INTEGER NOT NULL, EFFICIENCY INTEGER, IS_MAIN_SLEEP INTEGER, LOG_ID INTEGER,
      MINUTES_AFTER_WAKEUP INTEGER NOT NULL, MINUTES_ASLEEP INTEGER NOT NULL, MINUTES_AWAKE INTEGER NOT NULL,
      MINUTES_TO_FALL_ASLEEP INTEGER NOT NULL, START_TIME INTEGER, VERSION INTEGER NOT NULL, RAW_INFO_CODE INTEGER NOT NULL);
    CREATE TABLE SLEEP_LEVEL_SUMMARY (_id INTEGER PRIMARY KEY AUTOINCREMENT, LOG_ID INTEGER NOT NULL, LEVEL_STRING TEXT,
      THIRTY_DAY_AVG_MINUTES INTEGER, COUNT INTEGER, MINUTES INTEGER);
    """)
    start = T - 8 * 3600 - 2 * 3600  # 22:00 UTC on the previous evening
    log_id = 77000000001
    db.executemany("INSERT INTO SLEEP_LEVEL_DATA VALUES (?,?,?,?,?)", [
        (11, log_id, ms(start), 300, "wake"), (12, log_id, ms(start + 300), 1800, "light"),
        (13, log_id, ms(start + 2100), 5400, "deep"), (14, log_id, ms(start + 7500), 2700, "rem")])
    db.execute("INSERT INTO SLEEP_LOG VALUES (1, 'SYNCED', ?, 'stages', ?, 96, 1, ?, 2, 417, 43, 0, ?, 0, 0)",
               (ms(T - 8 * 3600), 27600000, log_id, ms(start)))
    db.commit(); db.close()
    a = "android/com.fitbit.FitbitMobile/sleep_levels"
    truth(FB, a, {"id": 13}, {"timestamp": iso(start + 2100), "seconds": 5400, "level": "deep", "log_id": log_id})
    truth(FB, a, {"id": 11}, {"timestamp": iso(start), "seconds": 300, "level": "wake"})
    a = "android/com.fitbit.FitbitMobile/sleep_logs"
    truth(FB, a, {"id": 1}, {"date_of_sleep": iso(T - 8 * 3600), "start_time": iso(start), "sync_status": "SYNCED",
                             "duration_ms": 27600000, "duration_min": 460, "minutes_after_wakeup": 2,
                             "minutes_asleep": 417, "minutes_awake": 43, "minutes_to_fall_asleep": 0,
                             "log_id": log_id, "efficiency": 96, "is_main_sleep": True, "log_type": "stages"})


def social(cat):
    db = fb_db(cat, "social_db")
    db.executescript("""
    CREATE TABLE FRIEND (_id INTEGER PRIMARY KEY AUTOINCREMENT, OWNING_USER_ID TEXT NOT NULL, ENCODED_ID TEXT NOT NULL,
      DISPLAY_NAME TEXT NOT NULL, AVATAR_URL TEXT NOT NULL, FRIEND INTEGER NOT NULL, CHILD INTEGER NOT NULL);
    CREATE TABLE USER_PROFILE (_id INTEGER PRIMARY KEY AUTOINCREMENT, ENCODED_ID TEXT NOT NULL, DISPLAY_NAME TEXT NOT NULL,
      FULL_NAME TEXT, ABOUT_ME TEXT, AVATAR_URL TEXT NOT NULL, COVER_PHOTO_URL TEXT, CITY TEXT, STATE TEXT, COUNTRY TEXT,
      TIMEZONE_OFFSET INTEGER, TIMEZONE TEXT, JOINED_DATE INTEGER, DATE_OF_BIRTH INTEGER, STEPS_AVERAGE INTEGER NOT NULL,
      STEPS_SUMMARY INTEGER NOT NULL, HEIGHT REAL NOT NULL, WEIGHT REAL NOT NULL, LAST_UPDATED INTEGER NOT NULL,
      AMBASSADOR INTEGER NOT NULL, CHILD INTEGER NOT NULL, GENDER TEXT NOT NULL, COACH INTEGER NOT NULL);
    """)
    db.executemany("INSERT INTO FRIEND VALUES (?,?,?,?,?,?,?)", [
        (1, "9QRV01", "9KITE2", "Kite Buddy", "https://static.example.org/avatar/9KITE2.png", 1, 0),
        (2, "9QRV01", "9KITE3", "Little Kite", "https://static.example.org/avatar/9KITE3.png", 0, 1)])
    joined = T - 400 * 86400
    dob = int(datetime(1990, 5, 17, tzinfo=timezone.utc).timestamp())
    db.execute("INSERT INTO USER_PROFILE VALUES (1, '9QRV01', 'quorvin', 'Quorvin Example', 'kites and runs',"
               " 'https://static.example.org/avatar/9QRV01.png', NULL, 'Exampletown', 'EX', 'XX', 0, 'UTC', ?, ?,"
               " 105, 0, 177.0, 77.1, ?, 0, 0, 'MALE', 0)", (ms(joined), ms(dob), ms(T + 60)))
    db.commit(); db.close()
    a = "android/com.fitbit.FitbitMobile/friends"
    truth(FB, a, {"id": 1}, {"owning_user_id": "9QRV01", "encoded_id": "9KITE2", "display_name": "Kite Buddy",
                             "avatar_url": "https://static.example.org/avatar/9KITE2.png", "friend": True, "child": False})
    truth(FB, a, {"id": 2}, {"display_name": "Little Kite", "friend": False, "child": True})
    a = "android/com.fitbit.FitbitMobile/user_profile"
    truth(FB, a, {"id": 1}, {"last_updated": iso(T + 60), "encoded_id": "9QRV01", "display_name": "quorvin",
                             "full_name": "Quorvin Example", "about_me": "kites and runs", "city": "Exampletown",
                             "state": "EX", "country": "XX", "joined": iso(joined), "date_of_birth": iso(dob),
                             "height": 177.0, "weight": 77.1, "gender": "MALE", "coach": False,
                             "cover_photo_url": None})


def steps(cat):
    db = fb_db(cat, "mobile_track_db")
    db.executescript("""
    CREATE TABLE PEDOMETER_MINUTE_DATA (_id INTEGER PRIMARY KEY AUTOINCREMENT, TIMESTAMP INTEGER, STEPS_COUNT INTEGER,
      METS_COUNT INTEGER, TIME_CREATED INTEGER, TIME_UPDATED INTEGER);
    """)
    db.executemany("INSERT INTO PEDOMETER_MINUTE_DATA VALUES (?,?,?,?,?,?)", [
        (1, ms(T), 96, 31, ms(T + 65), ms(T + 65)), (2, ms(T + 60), 104, 33, ms(T + 125), ms(T + 185))])
    db.commit(); db.close()
    a = "android/com.fitbit.FitbitMobile/steps_minute"
    truth(FB, a, {"id": 2}, {"timestamp": iso(T + 60), "steps": 104, "mets": 33, "time_created": iso(T + 125),
                             "time_updated": iso(T + 185)})


def zepp(cat):
    db = fresh(cat / f"fixtures/{ZP}/seed/data/data/{ZP}/databases/origin_db_00000000000000000000000000c0ffee")
    db.executescript("""
    CREATE TABLE HEART_RATE (TYPE INTEGER, DEVICE_TYPE INTEGER, DEVICE_SOURCE INTEGER, TIME INTEGER PRIMARY KEY,
      HR INTEGER, STATE INTEGER, TIME_ZONE INTEGER, DEVICE_ID TEXT);
    CREATE TABLE HM_PROPERTY (KEY TEXT, VALUE TEXT, STATUS INTEGER);
    """)
    db.executemany("INSERT INTO HEART_RATE VALUES (2, -1, 212, ?, ?, 1, 0, 'KITEBAND00000001')",
                   [(T + 60, 72), (T + 120, 99), (T + 180, 131)])
    db.commit(); db.close()
    # Empty second database (before sign-in), as it lies next to the account database.
    db = fresh(cat / f"fixtures/{ZP}/seed/data/data/{ZP}/databases/origin_db_default")
    db.execute("CREATE TABLE HEART_RATE (TYPE INTEGER, DEVICE_TYPE INTEGER, DEVICE_SOURCE INTEGER, TIME INTEGER PRIMARY KEY,"
               " HR INTEGER, STATE INTEGER, TIME_ZONE INTEGER, DEVICE_ID TEXT)")
    db.commit(); db.close()
    a = "android/com.xiaomi.hm.health/heart_rate"
    truth(ZP, a, {"id": T + 120}, {"timestamp": iso(T + 120), "heart_rate": 99, "device_id": "KITEBAND00000001", "device_source": 212,
                                              "type": 2, "time_zone": 0})
    truth(ZP, a, {"id": T + 180}, {"heart_rate": 131})


def main():
    cat = Path(sys.argv[1])
    for f in (activity, devices, exercise, heart, sleep, social, steps, zepp):
        f(cat)
    for pkg, rows in TRUTH.items():
        p = cat / "truth" / pkg / "seed" / "truth.jsonl"
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text("".join(json.dumps(r) + "\n" for r in rows))
    print("wrote", cat)


main()
