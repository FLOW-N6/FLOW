"""applicationState.db fixture. Tables as used by iLEAPP applicationStateDB.py (MIT); values are binary plists."""

import plistlib

from seedlib import UUID1, sqlite_db

PACKAGES = ["com.apple.frontboard"]

DDL = """
CREATE TABLE application_identifier_tab (id INTEGER PRIMARY KEY, application_identifier TEXT UNIQUE NOT NULL);
CREATE TABLE key_tab (id INTEGER PRIMARY KEY, key TEXT UNIQUE NOT NULL);
CREATE TABLE kvs (id INTEGER PRIMARY KEY, application_identifier INTEGER, key INTEGER, value BLOB);
"""


def generate() -> None:
    apps = ["com.apple.mobilesafari", "net.example.lanternlog", "com.apple.Maps"]
    kvs = []
    for i, app in enumerate(apps, 1):
        info = {"bundleIdentifier": app, "bundlePath": f"/private/var/containers/Bundle/Application/{UUID1}/{app.split('.')[-1]}.app",
                "sandboxPath": f"/private/var/mobile/Containers/Data/Application/{UUID1}"}
        kvs.append({"id": i, "application_identifier": i, "key": 1, "value": plistlib.dumps(info, fmt=plistlib.FMT_BINARY, sort_keys=True)})
    sqlite_db("com.apple.frontboard", "private/var/mobile/Library/FrontBoard/applicationState.db", DDL, {
        "application_identifier_tab": [{"id": i, "application_identifier": a} for i, a in enumerate(apps, 1)],
        "key_tab": [{"id": 1, "key": "compatibilityInfo"}, {"id": 2, "key": "XBApplicationSnapshotManifest"}],
        "kvs": kvs,
    })
