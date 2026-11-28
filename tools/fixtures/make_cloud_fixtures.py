#!/usr/bin/env python3
"""Generates synthetic data of cloud sync clients on Windows (ADR 0056): Google Drive
“Backup and Sync” (snapshot.db, sync_config.db), Google Drive for desktop (DriveFS), Dropbox (info.json), OneDrive (<cid>.ini), Box Sync
(item_status.db). Usage: make_cloud_fixtures.py <catalog-dir>. All values made up (user quorvin,
addresses under example.org).
"""
import json, sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path


def unix(iso):
    return int(datetime.fromisoformat(iso).replace(tzinfo=timezone.utc).timestamp())


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    if p.exists():
        p.unlink()
    return sqlite3.connect(p)


def main():
    cat = Path(sys.argv[1]) / "fixtures"
    local = "Users/quorvin/AppData/Local"
    # Google Drive (Backup and Sync)
    g = cat / "com.google.drive/seed" / local / "Google/Drive/user_default"
    db = fresh(g / "snapshot.db")
    db.executescript("""
    CREATE TABLE cloud_entry (doc_id TEXT NOT NULL, filename TEXT, modified INTEGER, created INTEGER, acl_role INTEGER, doc_type INTEGER, removed INTEGER, size INTEGER, checksum TEXT, shared INTEGER, resource_type TEXT, original_size INTEGER, original_checksum TEXT, down_sample_status INTEGER, PRIMARY KEY (doc_id));
    CREATE TABLE cloud_relations (child_doc_id TEXT NOT NULL, parent_doc_id TEXT NOT NULL, UNIQUE (child_doc_id, parent_doc_id));
    CREATE TABLE local_entry (inode INTEGER NOT NULL, volume TEXT NOT NULL, filename TEXT, modified INTEGER, checksum TEXT, size INTEGER, is_folder INTEGER, PRIMARY KEY (inode, volume));
    CREATE TABLE mapping (inode INTEGER NOT NULL, volume TEXT NOT NULL, doc_id TEXT NOT NULL, UNIQUE (inode, volume));
    """)
    rows = [
        ("root", "root", None, None, None, 0, 0, None, None, 0, None),
        ("dKiteFolder01", "Kites", unix("2026-10-18T09:00:00"), None, 0, 0, 0, None, None, 0, "folder"),
        ("dKitePlan0002", "plan.docx", unix("2026-10-19T08:10:00"), None, 0, 1, 0, 14060, "0f3c9a8b7e6d5c4b3a291807f6e5d4c3", 1, "file"),
        ("dKiteOld00003", "old-draft.txt", unix("2026-10-17T12:00:00"), None, 0, 1, 1, 210, "aa11bb22cc33dd44ee55ff6600778899", 0, "file"),
    ]
    db.executemany("INSERT INTO cloud_entry VALUES (?,?,?,?,?,?,?,?,?,?,?,NULL,NULL,0)", rows)
    db.executemany("INSERT INTO cloud_relations VALUES (?,?)",
                   [("dKiteFolder01", "root"), ("dKitePlan0002", "dKiteFolder01"), ("dKiteOld00003", "root")])
    db.commit(); db.close()
    db = fresh(g / "sync_config.db")
    db.execute("CREATE TABLE data (entry_key TEXT, data_key TEXT, data_value TEXT, UNIQUE (entry_key, data_key, data_value))")
    db.executemany("INSERT INTO data VALUES (?,?,?)", [
        ("user_email", "value", "quorvin@example.org"),
        ("local_sync_root_path", "value", "\\\\?\\C:\\Users\\quorvin\\Google Drive"),
        ("highest_app_version", "value", "3.40.8921.5350"),
        ("machine_folder_name", "value", "Lantern Laptop"),
        ("upgrade_number", "value", "44"),
    ])
    db.commit(); db.close()
    # Google Drive for desktop (DriveFS): account folder with 21-digit ID, metadata_sqlite_db.
    for prof in ["Users/quorvin/AppData/Local/Google/DriveFS",
                 "Users/quorvin/Library/Application Support/Google/DriveFS"]:
        root = cat / "com.google.drivefs/seed" / prof
        db = fresh(root / "100000000000000000042" / "metadata_sqlite_db")
        db.executescript("""
        CREATE TABLE items (stable_id INTEGER PRIMARY KEY, id TEXT, trashed INTEGER, is_folder INTEGER,
          is_owner INTEGER, local_title TEXT, mime_type TEXT, file_size INTEGER, modified_date INTEGER,
          viewed_by_me_date INTEGER, shared_with_me_date INTEGER, proto BLOB, starred INTEGER DEFAULT 0,
          is_tombstone INTEGER DEFAULT 0);
        CREATE TABLE stable_parents (item_stable_id INTEGER, parent_stable_id INTEGER);
        CREATE TABLE properties (property TEXT PRIMARY KEY, value BLOB);
        """)
        ms = lambda iso: unix(iso) * 1000
        db.executemany("INSERT INTO items VALUES (?,?,?,?,?,?,?,?,?,?,?,NULL,0,0)", [
            (1, "rootKite0000000000000001", 0, 1, 1, "My Drive", "application/vnd.google-apps.folder", 0, ms("2026-10-01T08:00:00"), None, 0),
            (2, "folderKite00000000000002", 0, 1, 1, "Kites", "application/vnd.google-apps.folder", 0, ms("2026-10-18T09:00:00"), None, 0),
            (3, "fileKite0000000000000003", 0, 0, 1, "plan.docx",
             "application/vnd.openxmlformats-officedocument.wordprocessingml.document", 14060,
             ms("2026-10-19T08:10:00"), ms("2026-10-19T08:15:00"), 0),
            (4, "fileKite0000000000000004", 1, 0, 1, "old-draft.txt", "text/plain", 210, ms("2026-10-17T12:00:00"), None, 0),
            (5, "fileKite0000000000000005", 0, 0, 0, "harbour-map.pdf", "application/pdf", 88000,
             ms("2026-10-16T10:00:00"), ms("2026-10-19T08:20:00"), 1),
        ])
        db.executemany("INSERT INTO stable_parents VALUES (?,?)", [(2, 1), (3, 2), (4, 1)])
        db.commit(); db.close()
        db = fresh(root / "root_preference_sqlite.db")
        db.executescript("""
        CREATE TABLE roots (account_token TEXT, root_id INTEGER, media_id TEXT, title TEXT, root_path TEXT,
          sync_type INTEGER, destination INTEGER, last_seen_absolute_path TEXT);
        CREATE TABLE media (media_id TEXT, name TEXT, last_mount_point TEXT, capacity INTEGER, ignored INTEGER);
        """)
        db.executemany("INSERT INTO media VALUES (?,?,?,?,?)", [
            ("5e0c7a1d-0000-4000-8000-0000000000a1", "Windows", "C:\\", 498768801792, 0),
            ("5e0c7a1d-0000-4000-8000-0000000000a2", "KITE_USB", "E:\\", 31914983424, 0)])
        db.execute("INSERT INTO roots VALUES ('100000000000000000042', 1, 'm1', 'Documents',"
                   " 'C:\\Users\\quorvin\\Documents', 1, 1, 'C:\\Users\\quorvin\\Documents')")
        db.commit(); db.close()
    # Dropbox
    d = cat / "com.dropbox.Dropbox/seed" / local / "Dropbox"
    d.mkdir(parents=True, exist_ok=True)
    (d / "info.json").write_text(json.dumps({"personal": {"path": "C:\\Users\\quorvin\\Dropbox", "host": 11122233344,
                                                         "is_team": False, "subscription_type": "Basic"}}))
    # OneDrive
    o = cat / "com.microsoft.OneDrive/seed" / local / "Microsoft/OneDrive/settings/Personal"
    o.mkdir(parents=True, exist_ok=True)
    ini = ('library = 1 4 0A1B2C3D4E5F6789!101 1792396800 "SkyDrive" Me personal "C:\\Users\\quorvin\\OneDrive" 1 '
           '00000000-0000-0000-0000-000000000000\r\ninstallName = LANTERN-PC\r\nlastRefreshTime = 1792404000\r\n')
    (o / "0a1b2c3d4e5f6789.ini").write_bytes(ini.encode("utf-16-le"))
    # Box Sync
    b = cat / "com.box.sync/seed" / local / "Box Sync"
    db = fresh(b / "item_status.db")
    db.executescript("""
    CREATE TABLE item_status (status INTEGER, last_updated INTEGER, source_file_system VARCHAR, timestamp INTEGER, lock_owner INTEGER, reason VARCHAR, path VARCHAR, PRIMARY KEY (path));
    CREATE TABLE item_status_configuration (last_updated INTEGER, name VARCHAR, value VARCHAR, PRIMARY KEY (name));
    """)
    db.execute("INSERT INTO item_status_configuration VALUES (2, 'sync_root_sys_path', 'C:\\Users\\quorvin\\Box Sync')")
    db.commit(); db.close()
    print("wrote", cat)


if __name__ == "__main__":
    main()
