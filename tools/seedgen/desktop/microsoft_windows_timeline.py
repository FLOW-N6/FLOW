"""Windows Timeline ActivitiesCache.db seed fixture. Activity schema: Plaso
plaso/parsers/sqlite_plugins/windows_timeline.py lines 104-118."""

import json

from seedlib import sqlite_db, t, unix

PACKAGES = ["Microsoft.Windows.Timeline"]

DDL = """
CREATE TABLE [Activity]([Id] GUID PRIMARY KEY NOT NULL, [AppId] TEXT NOT NULL, [PackageIdHash] TEXT, [AppActivityId] TEXT,
  [ActivityType] INT NOT NULL, [ActivityStatus] INT NOT NULL, [ParentActivityId] GUID, [Tag] TEXT, [Group] TEXT, [MatchId] TEXT,
  [LastModifiedTime] DATETIME NOT NULL, [ExpirationTime] DATETIME, [Payload] BLOB, [Priority] INT, [IsLocalOnly] INT,
  [PlatformDeviceId] TEXT, [CreatedInCloud] DATETIME, [StartTime] DATETIME, [EndTime] DATETIME, [LastModifiedOnClient] DATETIME,
  [GroupAppActivityId] TEXT, [ClipboardPayload] BLOB, [EnterpriseId] TEXT, [OriginalPayload] BLOB,
  [OriginalLastModifiedOnClient] DATETIME, [ETag] INT NOT NULL);
"""


def _j(o) -> str:
    return json.dumps(o, separators=(",", ":"), sort_keys=True)


def generate() -> None:
    rows = []
    specs = [
        (1, 5, [{"application": "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App", "platform": "packageId"}],
         {"appDisplayName": "Notepad", "displayText": "lanterns.txt", "description": "C:\\Users\\quorvin\\Documents\\lanterns.txt"}, t(23, 9, 0), t(23, 9, 20)),
        (2, 6, [{"application": "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App", "platform": "packageId"}],
         {"type": "UserEngaged", "reportingApp": "ShellActivityMonitor", "activeDurationSeconds": 840}, t(23, 9, 1), t(23, 9, 15)),
        (3, 5, [{"application": "{6D809377-6AF0-444B-8957-A3773F02200E}\\Example\\Viewer\\viewer.exe", "platform": "x_exe_path"}],
         {"displayText": "viewer.exe", "description": "map.png"}, t(24, 14, 0), None),
    ]
    for n, atype, appid, payload, start, end in specs:
        rows.append({"Id": bytes.fromhex(f"0000000000004000800000000000a{n:03d}"), "AppId": _j(appid), "PackageIdHash": None,
                     "AppActivityId": f"ECB32AF3-1440-4086-94E3-5311F97F89C{n}", "ActivityType": atype, "ActivityStatus": 1,
                     "LastModifiedTime": unix(end or start), "ExpirationTime": unix(t(23, 0, month=4)), "Payload": _j(payload).encode(),
                     "Priority": 1, "IsLocalOnly": 0, "PlatformDeviceId": "wGAJBZFvHw0=", "CreatedInCloud": 0, "StartTime": unix(start),
                     "EndTime": unix(end) if end else 0, "LastModifiedOnClient": unix(end or start), "ETag": n})
    sqlite_db("Microsoft.Windows.Timeline", "Users/quorvin/AppData/Local/ConnectedDevicesPlatform/L.quorvin/ActivitiesCache.db", DDL, {"Activity": rows})
