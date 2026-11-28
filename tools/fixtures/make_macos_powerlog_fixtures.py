#!/usr/bin/env python3
"""Generates the macOS PowerLog descriptions (ADR 0058), their synthetic fixture and the ground
truth. macOS writes PowerLog to private/var/db/powerlog/Library/BatteryLife/ – same file as
on iOS, but other tables (foreground app, app lifecycle, network per process, sleep/wake,
time zone). Tables and columns as seen in real macOS 11 files. Usage:
make_macos_powerlog_fixtures.py <catalog-dir>. All values made up.
"""
import json, sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path

BASE = "private/var/db/powerlog/Library/BatteryLife"
OFFSET = """COALESCE(
        (SELECT o.system FROM PLStorageOperator_EventForward_TimeOffset o
          WHERE o.timestamp IS NOT NULL AND o.system IS NOT NULL AND o.timestamp <= t.timestamp
          ORDER BY o.timestamp DESC LIMIT 1),
        (SELECT o.system FROM PLStorageOperator_EventForward_TimeOffset o
          WHERE o.timestamp IS NOT NULL AND o.system IS NOT NULL
          ORDER BY o.timestamp LIMIT 1), 0)"""

T0 = int(datetime(2026, 10, 20, 9, 0, tzinfo=timezone.utc).timestamp())
SHIFT = 2.0  # offset 'system' in seconds


def iso(ts):
    return datetime.fromtimestamp(ts, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


DESCS = {
    "frontmost_app": dict(
        title="PowerLog (macOS): frontmost application",
        category="app_usage",
        comment="Which application was in front (focus) and when – one row per change.",
        table="PLApplicationAgent_EventForward_FrontmostApp",
        cols="t.BundleID AS bundle_id, t.ApplicationType AS app_type, t.ASN AS asn",
        fields={
            "bundle_id": "{ from: bundle_id, type: string, nullable: true }",
            "app_type": "{ from: app_type, type: integer, nullable: true }   # as stored (1 = regular app, 3 = system UI seen)",
            "asn": "{ from: asn, type: integer, nullable: true }        # application serial number (links to app_lifecycle)",
        },
    ),
    "app_lifecycle": dict(
        title="PowerLog (macOS): application lifecycle",
        category="app_usage",
        comment="Application start/exit events with process ID. The event code is kept as stored (meaning not asserted).",
        table="PLApplicationAgent_EventForward_AppLifecycle",
        cols="t.BundleID AS bundle_id, t.Event AS event, t.PID AS pid, t.ASN AS asn, t.ParentASN AS parent_asn",
        fields={
            "bundle_id": "{ from: bundle_id, type: string, nullable: true }",
            "event": "{ from: event, type: integer, nullable: true }     # as stored",
            "pid": "{ from: pid, type: integer, nullable: true }",
            "asn": "{ from: asn, type: integer, nullable: true }",
            "parent_asn": "{ from: parent_asn, type: integer, nullable: true }",
        },
    ),
    "network_usage": dict(
        title="PowerLog (macOS): network usage per process",
        category="network",
        comment="Bytes received/sent per process and interval over Wi-Fi, wired and cellular.",
        table="PLProcessNetworkAgent_EventInterval_UsageDiff",
        cols=("t.ProcessName AS process, t.BundleName AS bundle_id, t.WifiIn AS wifi_in, t.WifiOut AS wifi_out, "
              "t.WiredIn AS wired_in, t.WiredOut AS wired_out, t.CellIn AS cell_in, t.CellOut AS cell_out, "
              f"t.timestampEnd + {OFFSET} AS end_timestamp"),
        fields={
            "process": "{ from: process, type: string, nullable: true }",
            "bundle_id": "{ from: bundle_id, type: string, nullable: true }",
            "end": "{ from: end_timestamp, type: datetime, format: unix_s, tz: utc, nullable: true }",
            "wifi_in": "{ from: wifi_in, type: integer, nullable: true }",
            "wifi_out": "{ from: wifi_out, type: integer, nullable: true }",
            "wired_in": "{ from: wired_in, type: integer, nullable: true }",
            "wired_out": "{ from: wired_out, type: integer, nullable: true }",
            "cell_in": "{ from: cell_in, type: integer, nullable: true }",
            "cell_out": "{ from: cell_out, type: integer, nullable: true }",
        },
    ),
    "sleep_wake": dict(
        title="PowerLog (macOS): sleep and wake",
        category="power",
        comment="Power state changes (sleep, wake) with trigger such as \"Idle Sleep\"; codes kept as stored.",
        table="PLSleepWakeAgent_EventForward_PowerState",
        cols="t.SleepTriggers AS sleep_trigger, t.State AS state, t.Event AS event, t.WakeType AS wake_type, t.UUID AS sleep_uuid",
        fields={
            "trigger": "{ from: sleep_trigger, type: string, nullable: true }",
            "state": "{ from: state, type: integer, nullable: true }     # as stored",
            "event": "{ from: event, type: integer, nullable: true }     # as stored",
            "wake_type": "{ from: wake_type, type: integer, nullable: true }",
            "sleep_uuid": "{ from: sleep_uuid, type: string, nullable: true } # same UUID = same sleep/wake cycle",
        },
    ),
    "timezone": dict(
        title="PowerLog (macOS): time zone",
        category="device_info",
        comment="Time zone of the computer over time (name, offset to UTC, daylight saving).",
        table="PLLocaleAgent_EventForward_TimeZone",
        cols="t.TimeZoneName AS tz_name, t.SecondsFromGMT AS utc_offset_s, t.TimeZoneIsInDST AS dst, t.CountryCode AS country",
        fields={
            "tz_name": "{ from: tz_name, type: string, nullable: true }",
            "utc_offset_s": "{ from: utc_offset_s, type: integer, nullable: true }",
            "dst": "{ from: dst, type: boolean, nullable: true }",
            "country": "{ from: country, type: string, nullable: true }",
        },
    ),
}


def yaml(name, d):
    fields = "\n".join(f"  {k}: {v}" for k, v in d["fields"].items())
    return f'''# PowerLog on macOS ({BASE}/CurrentPowerlog.PLSQL, archived days as *.PLSQL.gz):
# table {d["table"]}. {d["comment"]}
# Time: 'timestamp' plus the 'system' offset of PLStorageOperator_EventForward_TimeOffset at or before it
# (same rule as the iOS PowerLog descriptions); raw value kept. A raw value of 0 is empty.
schema: 1
id: macos/com.apple.powerlog/{name}
version: 1
title: "{d["title"]}"
status: tested
app:
  package: com.apple.powerlog
  name: PowerLog
  versions: []
platform: macos
category: {d["category"]}
source:
  kind: sqlite
  path_glob: "{BASE}/**/*.{{PLSQL,PLSQL.gz}}"
  query: |
    SELECT
      t.rowid AS row_id,
      t.timestamp AS raw_timestamp,
      CASE WHEN t.timestamp > 0 THEN t.timestamp + {OFFSET.replace(chr(10), chr(10) + "    ")} END AS corrected_timestamp,
      {d["cols"].replace(chr(10), chr(10) + "  ")}
    FROM "{d["table"]}" t
fields:
  id:            {{ from: row_id, type: integer, key: true }}
  timestamp:     {{ from: corrected_timestamp, type: datetime, format: unix_s, tz: utc, nullable: true }}  # raw 0 = not set
  raw_timestamp: {{ from: raw_timestamp, type: datetime, format: unix_s, tz: utc, nullable: true }}
{fields}
views:
  timeline: [timestamp]
maps_to:
  case: uco-observable:Event
fixtures:
  - fixtures/com.apple.powerlog/macos/{BASE}/CurrentPowerlog.PLSQL
ground_truth:
  - truth/com.apple.powerlog/macos/truth.jsonl
generated_by: "claude-code/claude-opus-5-5"
'''


def main():
    cat = Path(sys.argv[1])
    for name, d in DESCS.items():
        p = cat / "descriptions/macos/com.apple.powerlog" / f"{name}.yaml"
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(yaml(name, d))
    db_path = cat / "fixtures/com.apple.powerlog/macos" / BASE / "CurrentPowerlog.PLSQL"
    db_path.parent.mkdir(parents=True, exist_ok=True)
    if db_path.exists():
        db_path.unlink()
    db = sqlite3.connect(db_path)
    db.executescript("""
    CREATE TABLE PLStorageOperator_EventForward_TimeOffset (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, baseband REAL, kernel REAL, system REAL);
    CREATE TABLE PLApplicationAgent_EventForward_FrontmostApp (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, ASN INTEGER, ApplicationType INTEGER, BundleID TEXT);
    CREATE TABLE PLApplicationAgent_EventForward_AppLifecycle (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, ASN INTEGER, BundleID TEXT, Event INTEGER, PID INTEGER, ParentASN INTEGER);
    CREATE TABLE PLProcessNetworkAgent_EventInterval_UsageDiff (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, BundleName TEXT, CellIn INTEGER, CellOut INTEGER, ProcessName TEXT, WifiIn INTEGER, WifiOut INTEGER, WiredIn INTEGER, WiredOut INTEGER, timestampEnd REAL);
    CREATE TABLE PLSleepWakeAgent_EventForward_PowerState (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, timestampLogged REAL, Capabilities INTEGER, CurrentKernelWakeTime INTEGER, DriverWakeReason INTEGER, Event INTEGER, KernelSleepDate REAL, Reason INTEGER, SleepTriggers TEXT, State INTEGER, UUID TEXT, WakeType INTEGER);
    CREATE TABLE PLLocaleAgent_EventForward_TimeZone (ID INTEGER PRIMARY KEY AUTOINCREMENT, timestamp REAL, CountryCode TEXT, LocaleId TEXT, SecondsFromGMT INTEGER, TimeZoneIsInDST INTEGER, TimeZoneName TEXT, Trigger TEXT);
    """)
    db.execute("INSERT INTO PLStorageOperator_EventForward_TimeOffset (timestamp, kernel, system) VALUES (?,?,?)", (T0 - 60, -T0, SHIFT))
    db.executemany("INSERT INTO PLApplicationAgent_EventForward_FrontmostApp (timestamp, ASN, ApplicationType, BundleID) VALUES (?,?,?,?)", [
        (T0 + 10, 4101, 3, "com.apple.loginwindow"), (T0 + 30, 8202, 1, "com.apple.finder"), (T0 + 95, 9303, 1, "com.example.kitenotes")])
    db.executemany("INSERT INTO PLApplicationAgent_EventForward_AppLifecycle (timestamp, ASN, BundleID, Event, PID, ParentASN) VALUES (?,?,?,?,?,?)", [
        (T0 + 5, 4101, "com.apple.loginwindow", 0, 137, 0), (T0 + 90, 9303, "com.example.kitenotes", 0, 812, 0), (T0 + 400, 9303, "com.example.kitenotes", 2, 812, 0)])
    db.executemany("INSERT INTO PLProcessNetworkAgent_EventInterval_UsageDiff (timestamp, BundleName, CellIn, CellOut, ProcessName, WifiIn, WifiOut, WiredIn, WiredOut, timestampEnd) VALUES (?,?,?,?,?,?,?,?,?,?)", [
        (T0 + 600, "com.example.kitenotes", 0, 0, "com.example.kitenotes", 52000, 3100, 0, 0, T0 + 1800),
        (T0 + 600, None, 0, 0, "syncd", 0, 0, 1200, 900, T0 + 1800)])
    db.executemany("INSERT INTO PLSleepWakeAgent_EventForward_PowerState (timestamp, timestampLogged, Event, SleepTriggers, State, UUID, WakeType) VALUES (?,?,?,?,?,?,?)", [
        (T0 + 2000, T0 + 2000, 1, "Idle Sleep", 1, "00000000-0000-4000-8000-0000000000a1", None),
        (T0 + 5000, T0 + 5000, 5, None, 2, "00000000-0000-4000-8000-0000000000a1", 1)])
    db.execute("INSERT INTO PLLocaleAgent_EventForward_TimeZone (timestamp, CountryCode, SecondsFromGMT, TimeZoneIsInDST, TimeZoneName, Trigger) VALUES (?,?,?,?,?,?)",
               (T0 + 1, "Unavailable", 3600, 0, "Europe/Zurich", "powerlog"))
    db.commit(); db.close()
    A = lambda n: f"macos/com.apple.powerlog/{n}"
    truth = [
        (A("frontmost_app"), {"id": 3}, {"bundle_id": "com.example.kitenotes", "app_type": 1, "asn": 9303, "timestamp": iso(T0 + 95 + SHIFT), "raw_timestamp": iso(T0 + 95)}),
        (A("frontmost_app"), {"id": 1}, {"bundle_id": "com.apple.loginwindow", "app_type": 3}),
        (A("app_lifecycle"), {"id": 3}, {"bundle_id": "com.example.kitenotes", "event": 2, "pid": 812, "timestamp": iso(T0 + 400 + SHIFT)}),
        (A("network_usage"), {"id": 1}, {"process": "com.example.kitenotes", "wifi_in": 52000, "wifi_out": 3100, "end": iso(T0 + 1800 + SHIFT)}),
        (A("network_usage"), {"id": 2}, {"process": "syncd", "bundle_id": None, "wired_in": 1200}),
        (A("sleep_wake"), {"id": 1}, {"trigger": "Idle Sleep", "state": 1, "sleep_uuid": "00000000-0000-4000-8000-0000000000a1", "timestamp": iso(T0 + 2000 + SHIFT)}),
        (A("sleep_wake"), {"id": 2}, {"trigger": None, "wake_type": 1}),
        (A("timezone"), {"id": 1}, {"tz_name": "Europe/Zurich", "utc_offset_s": 3600, "dst": False}),
    ]
    tp = cat / "truth/com.apple.powerlog/macos/truth.jsonl"
    tp.parent.mkdir(parents=True, exist_ok=True)
    tp.write_text("".join(json.dumps({"artifact": a, "match": m, "expect": e, "origin": "synthesized"}) + "\n" for a, m, e in truth))


main()
