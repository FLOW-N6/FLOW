"""healthdb_secure.sqlite fixture. Tables/columns as used by iLEAPP scripts/artifacts/health.py (MIT)."""

from seedlib import cocoa, sqlite_db, t

PACKAGES = ["com.apple.Health"]

DDL = """
CREATE TABLE samples (data_id INTEGER PRIMARY KEY, start_date REAL, end_date REAL, data_type INTEGER);
CREATE TABLE quantity_samples (data_id INTEGER PRIMARY KEY, quantity REAL, original_quantity REAL, original_unit INTEGER);
CREATE TABLE objects (data_id INTEGER PRIMARY KEY AUTOINCREMENT, uuid BLOB UNIQUE, provenance INTEGER NOT NULL, type INTEGER, creation_date REAL);
CREATE TABLE data_provenances (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, sync_provenance INTEGER, origin_product_type TEXT,
  origin_build TEXT, local_product_type TEXT, local_build TEXT, source_id INTEGER, device_id INTEGER, source_version TEXT, tz_name TEXT);
CREATE TABLE metadata_keys (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT UNIQUE);
CREATE TABLE metadata_values (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, key_id INTEGER, object_id INTEGER, value_type INTEGER,
  string_value TEXT, numerical_value REAL, date_value REAL, data_value BLOB);
CREATE TABLE workouts (data_id INTEGER PRIMARY KEY, total_distance REAL, goal_type INTEGER, goal REAL, condenser_version INTEGER);
CREATE TABLE workout_activities (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, uuid BLOB UNIQUE, owner_id INTEGER, is_primary_activity INTEGER,
  activity_type INTEGER, location_type INTEGER, swimming_location_type INTEGER, lap_length BLOB, start_date REAL, end_date REAL,
  duration REAL, metadata BLOB);
CREATE TABLE workout_statistics (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, workout_activity_id INTEGER, data_type INTEGER,
  quantity REAL, min REAL, max REAL);
"""


def generate() -> None:
    samples, qs, objs = [], [], []
    did = 0

    def sample(dtype, start, secs, q, otype=1):
        nonlocal did
        did += 1
        samples.append({"data_id": did, "start_date": cocoa(start), "end_date": cocoa(start) + secs, "data_type": dtype})
        if q is not None:
            qs.append({"data_id": did, "quantity": q, "original_quantity": q, "original_unit": None})
        objs.append({"data_id": did, "uuid": did.to_bytes(16, "big"), "provenance": 1 if dtype != 79 else 2, "type": otype,
                     "creation_date": cocoa(start) + secs + 5})
        return did

    for i, steps in enumerate((412.0, 1034.0, 87.0)):
        sample(7, t(25, 8 + i), 600, steps)
    for i, metres in enumerate((310.5, 820.0, 64.2)):
        sample(8, t(25, 8 + i), 600, metres)
    hr = [sample(5, t(25, 14, 5 * i), 1, bpm / 60.0) for i, bpm in enumerate((62, 75, 118))]
    w1 = sample(79, t(26, 7, 0), 1800, None)
    w2 = sample(79, t(27, 18, 30), 2700, None)
    sqlite_db("com.apple.Health", "private/var/mobile/Library/Health/healthdb_secure.sqlite", DDL, {
        "samples": samples,
        "quantity_samples": qs,
        "objects": objs,
        "data_provenances": [
            {"ROWID": 1, "sync_provenance": 0, "origin_product_type": "iPhone99,1", "origin_build": "26A100", "local_product_type": "iPhone99,1",
             "local_build": "26A100", "source_id": 1, "device_id": 1, "source_version": "26.0", "tz_name": "Etc/UTC"},
            {"ROWID": 2, "sync_provenance": 0, "origin_product_type": "Watch99,1", "origin_build": "23R100", "local_product_type": "iPhone99,1",
             "local_build": "26A100", "source_id": 2, "device_id": 2, "source_version": "12.0", "tz_name": "Etc/UTC"},
        ],
        "metadata_keys": [{"ROWID": 1, "key": "_HKPrivateHeartRateContext"}],
        "metadata_values": [{"key_id": 1, "object_id": hr[0], "value_type": 1, "numerical_value": 3.0},
                            {"key_id": 1, "object_id": hr[2], "value_type": 1, "numerical_value": 6.0}],
        "workouts": [{"data_id": w1, "total_distance": 5.1}, {"data_id": w2, "total_distance": None}],
        "workout_activities": [
            {"uuid": b"\x01" * 16, "owner_id": w1, "is_primary_activity": 1, "activity_type": 37, "location_type": 3,
             "start_date": cocoa(t(26, 7, 0)), "end_date": cocoa(t(26, 7, 30)), "duration": 1800.0},
            {"uuid": b"\x02" * 16, "owner_id": w2, "is_primary_activity": 1, "activity_type": 13, "location_type": 2,
             "start_date": cocoa(t(27, 18, 30)), "end_date": cocoa(t(27, 19, 15)), "duration": 2700.0},
        ],
        "workout_statistics": [
            {"workout_activity_id": 1, "data_type": 10, "quantity": 312.4}, {"workout_activity_id": 1, "data_type": 9, "quantity": 88.1},
            {"workout_activity_id": 2, "data_type": 10, "quantity": 401.0},
        ],
    })
