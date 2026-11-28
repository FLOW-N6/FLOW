"""locationd (iOS 26) cold storage fixture: mobile/Library/locationd/ColdStorage/cold_encryptedB.db.

Structure from `flowN6 inspect` of an iOS 26.3 device: MobilityBoutMetricsHistory (walking bouts: start/end in Cocoa
seconds, step count, walking speed, step length, …) and SmoothedGaitMetricsHistory (smoothed gait metrics per
interval). Only the tables/columns the descriptions read plus a few neighbours are created; values are invented.
"""

from seedlib import cocoa, sqlite_db_v, t, write_synth_truth

PACKAGES: list[str] = []          # no seed truth; value checks are written by generate()
PKG = "com.apple.locationd"
VER = "26.3"
DB = "private/var/mobile/Library/locationd/ColdStorage/cold_encryptedB.db"

DDL = """
CREATE TABLE TableInfo (TableName TEXT PRIMARY KEY, SoftwareVersion TEXT, SerialNumber TEXT);
CREATE TABLE MobilityBoutMetricsHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, startTime FLOAT, endTime FLOAT, stepCount INTEGER,
  workoutType INTEGER, terminationReason INTEGER, numGaitMetrics INTEGER, invalidGradePercentage FLOAT, deviceSide INTEGER,
  walkingSpeed FLOAT, doubleSupportPercentage FLOAT, stepLength FLOAT, asymmetryPercentage FLOAT, userHeight FLOAT,
  isHeightSet INTEGER, userWeight FLOAT, isWeightSet INTEGER, boundaryType INTEGER, cycleTimeMean FLOAT, recordID TEXT,
  systemFields BLOB);
CREATE TABLE SmoothedGaitMetricsHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, startTime FLOAT, walkingSpeed FLOAT, stepLength FLOAT,
  cycleTime FLOAT, distance FLOAT, doubleSupportPercentage FLOAT, asymmetryProbability FLOAT, numGaitMetrics INTEGER,
  recordID TEXT, systemFields BLOB);
"""


def generate() -> None:
    b1, b2 = t(12, 7, 30, 0, month=9), t(12, 18, 5, 10, month=9)
    sqlite_db_v(PKG, VER, DB, DDL, {
        "TableInfo": [{"TableName": "MobilityBoutMetricsHistory", "SoftwareVersion": "1.0", "SerialNumber": "SYNTH0001"}],
        "MobilityBoutMetricsHistory": [
            {"id": 41, "startTime": cocoa(b1), "endTime": cocoa(b1) + 312.5, "stepCount": 418, "workoutType": 0, "terminationReason": 1,
             "numGaitMetrics": 12, "invalidGradePercentage": 0.0, "deviceSide": 1, "walkingSpeed": 1.25, "doubleSupportPercentage": 28.5,
             "stepLength": 0.72, "asymmetryPercentage": 0.0, "userHeight": 1.8, "isHeightSet": 1, "userWeight": 70.0, "isWeightSet": 1,
             "boundaryType": 1, "cycleTimeMean": 1.05, "recordID": "00000000-0000-4000-8000-00000000b001"},
            {"id": 42, "startTime": cocoa(b2), "endTime": cocoa(b2) + 40.0, "stepCount": 37, "workoutType": 0, "terminationReason": 2,
             "numGaitMetrics": 0, "invalidGradePercentage": 100.0, "deviceSide": 0, "walkingSpeed": 0.0, "doubleSupportPercentage": 0.0,
             "stepLength": 0.0, "asymmetryPercentage": 0.0, "userHeight": 1.8, "isHeightSet": 1, "userWeight": 70.0, "isWeightSet": 1,
             "boundaryType": 0, "cycleTimeMean": 0.0, "recordID": "00000000-0000-4000-8000-00000000b002"},
        ],
        "SmoothedGaitMetricsHistory": [
            {"id": 7, "startTime": cocoa(t(12, 7, 0, 0, month=9)), "walkingSpeed": 1.3, "stepLength": 0.74, "cycleTime": 1.0,
             "distance": 1.2, "doubleSupportPercentage": 27.5, "asymmetryProbability": 0.125, "numGaitMetrics": 6,
             "recordID": "00000000-0000-4000-8000-00000000b101"},
            {"id": 8, "startTime": cocoa(t(12, 19, 0, 0, month=9)), "walkingSpeed": 0.9, "stepLength": 0.6, "cycleTime": 1.2,
             "distance": 0.8, "doubleSupportPercentage": 31.0, "asymmetryProbability": 0.5, "numGaitMetrics": 2,
             "recordID": "00000000-0000-4000-8000-00000000b102"},
        ],
    })
    bouts, gait = "ios/com.apple.locationd/mobility_bouts", "ios/com.apple.locationd/gait_metrics"
    write_synth_truth(PKG, VER, [bouts, gait], [
        {"artifact": bouts, "match": {"id": "41"}, "expect": {
            "start": "2026-09-12T07:30:00Z", "end": "2026-09-12T07:35:12Z", "step_count": 418, "walking_speed_mps": 1.25,
            "step_length_m": 0.72, "double_support_pct": 28.5, "gait_metric_count": 12, "termination_reason": 1, "device_side": 1}},
        {"artifact": bouts, "match": {"id": "42"}, "expect": {
            "start": "2026-09-12T18:05:10Z", "end": "2026-09-12T18:05:50Z", "step_count": 37, "invalid_grade_pct": 100.0}},
        {"artifact": gait, "match": {"id": "7"}, "expect": {
            "timestamp": "2026-09-12T07:00:00Z", "walking_speed_mps": 1.3, "step_length_m": 0.74, "cycle_time_s": 1.0,
            "distance_m": 1.2, "asymmetry_probability": 0.125, "gait_metric_count": 6}},
        {"artifact": gait, "match": {"id": "8"}, "expect": {"timestamp": "2026-09-12T19:00:00Z", "walking_speed_mps": 0.9}},
    ])


if __name__ == "__main__":
    generate()
