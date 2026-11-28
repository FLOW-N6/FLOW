#!/usr/bin/env python3
"""Generates synthetic Gallery Vault data (com.thinkyeah.galleryvault, Android): databases/galleryvault.db
with file_v1, folder_v1, recycle_bin_v1 and change_actions in the columns observed on real devices.
Only the list of hidden files; encrypted contents are not covered here.
Usage: make_galleryvault_fixtures.py <catalog-dir>. All values made up (user quorvin).
"""
import json, sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path

PKG = "com.thinkyeah.galleryvault"
DB = "data/data/com.thinkyeah.galleryvault/databases/galleryvault.db"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE file_v1 (_id INTEGER PRIMARY KEY, uuid TEXT NOT NULL, profile_id INTEGER NOT NULL, name TEXT NOT NULL, folder_id INTEGER NOT NULL, file_type INTEGER NOT NULL, mime_type TEXT NOT NULL, original_path TEXT, image_orientation INTEGER NOT NULL, image_width INTEGER NOT NULL, image_height INTEGER NOT NULL, encrypt_state INTEGER NOT NULL, added_time_utc INTEGER NOT NULL, file_last_modified_time_utc INTEGER NOT NULL, file_size INTEGER NOT NULL, source TEXT, complete_state INTEGER NOT NULL, storage_type INTEGER NOT NULL);
CREATE TABLE folder_v1 (_id INTEGER PRIMARY KEY, uuid TEXT NOT NULL, profile_id INTEGER NOT NULL, name TEXT, child_file_count INTEGER NOT NULL, folder_cover_file_id INTEGER NOT NULL, folder_cover_use_first_enabled INTEGER NOT NULL, folder_type INTEGER NOT NULL, create_time_utc INTEGER, child_file_order_by INTEGER NOT NULL, folder_sort_index INTEGER NOT NULL, child_display_mode INTEGER NOT NULL, parent_folder_id INTEGER NOT NULL, password_hash TEXT, misc TEXT);
CREATE TABLE recycle_bin_v1 (_id INTEGER PRIMARY KEY, file_id INTEGER NOT NULL, delete_time TEXT NOT NULL, folder_info_id INTEGER NOT NULL);
CREATE TABLE change_actions (_id INTEGER PRIMARY KEY, uuid TEXT NOT NULL, profile_id INTEGER NOT NULL, is_folder INTEGER NOT NULL, change_action_type INTEGER NOT NULL, timestamp INTEGER NOT NULL);
"""


def ms(iso):
    return int(datetime.fromisoformat(iso).replace(tzinfo=timezone.utc).timestamp() * 1000)


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    for s in ("", "-wal", "-shm", "-journal"):
        q = Path(str(p) + s)
        if q.exists():
            q.unlink()
    return sqlite3.connect(p)


def ins(db, table, **vals):
    """Insert a row; NOT NULL columns without a value get 0 or ''."""
    for _, name, typ, notnull, _, pk in db.execute(f"PRAGMA table_info({table})"):
        if name not in vals and notnull and not pk:
            vals[name] = "" if any(t in typ.upper() for t in ("TEXT", "STRING", "CHAR")) else 0
    cols = list(vals)
    db.execute(f"INSERT INTO {table} ({', '.join(cols)}) VALUES ({', '.join('?' * len(cols))})", [vals[c] for c in cols])


def write_truth(cat, pkg, sub, truth):
    out = cat / "truth" / pkg / sub / "truth.jsonl"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("".join(json.dumps(dict(t, origin="seed"), ensure_ascii=False) + "\n" for t in truth), encoding="utf-8")


def main():
    cat = Path(sys.argv[1])
    db = fresh(cat / "fixtures" / PKG / "seed" / DB)
    db.executescript(SCHEMA + "INSERT INTO android_metadata VALUES ('en_US');")
    setup = ms("2026-10-10T09:00:00")
    folders = [(1, "00000000-0000-4000-8000-0000000000f1", 1, "Camera", 2, 2), (2, "00000000-0000-4000-8000-0000000000f2", 1,
               "Harbour", 1, 3), (3, "00000000-0000-4000-8000-0000000000f3", 2, "Camera", 0, 2)]
    for fid, uuid, prof, name, count, ftype in folders:
        ins(db, "folder_v1", _id=fid, uuid=uuid, profile_id=prof, name=name, child_file_count=count, folder_type=ftype,
            create_time_utc=setup + fid, child_file_order_by=1, folder_sort_index=10000, parent_folder_id=0)
    files = [
        (1, "00000000-0000-4000-8000-0000000000a1", "IMG_20261009_181500.jpg", 1, 0, "image/jpeg",
         "/storage/emulated/0/DCIM/Camera/IMG_20261009_181500.jpg", 1280, 960, 1, "2026-10-10T09:05:00", "2026-10-09T18:15:00", 206145),
        (2, "00000000-0000-4000-8000-0000000000a2", "VID_20261009_182000.mp4", 1, 1, "video/mp4",
         "/storage/emulated/0/DCIM/Camera/VID_20261009_182000.mp4", 0, 0, 0, "2026-10-10T09:05:30", "2026-10-09T18:20:00", 19629487),
        (3, "00000000-0000-4000-8000-0000000000a3", "lantern.png", 2, 0, "image/png",
         "/storage/emulated/0/Download/lantern.png", 640, 480, 1, "2026-10-10T09:06:00", "2026-10-08T12:00:00", 141838),
    ]
    for fid, uuid, name, folder, ftype, mime, path, w, h, enc, added, mod, size in files:
        ins(db, "file_v1", _id=fid, uuid=uuid, profile_id=1, name=name, folder_id=folder, file_type=ftype, mime_type=mime,
            original_path=path, image_width=w, image_height=h, encrypt_state=enc, added_time_utc=ms(added),
            file_last_modified_time_utc=ms(mod), file_size=size)
    ins(db, "recycle_bin_v1", _id=1, file_id=3, delete_time="1760087400000", folder_info_id=2)
    for i, (uuid, folder) in enumerate([(f[1], 0) for f in files] + [(f[1], 1) for f in folders]):
        ins(db, "change_actions", _id=i + 1, uuid=uuid, profile_id=1, is_folder=folder, change_action_type=1,
            timestamp=setup + 1000 * i)
    db.commit(); db.close()
    write_truth(cat, PKG, "seed", [
        {"artifact": "android/com.thinkyeah.galleryvault/hidden_files", "match": {"id": 1},
         "expect": {"name": "IMG_20261009_181500.jpg", "original_path": "/storage/emulated/0/DCIM/Camera/IMG_20261009_181500.jpg",
                    "folder_name": "Camera", "mime_type": "image/jpeg", "added": "2026-10-10T09:05:00Z",
                    "file_modified": "2026-10-09T18:15:00Z", "encrypt_state": 1, "in_recycle_bin": False}},
        {"artifact": "android/com.thinkyeah.galleryvault/hidden_files", "match": {"id": 2},
         "expect": {"file_size": 19629487, "file_type": 1, "uuid": "00000000-0000-4000-8000-0000000000a2"}},
        {"artifact": "android/com.thinkyeah.galleryvault/hidden_files", "match": {"id": 3},
         "expect": {"folder_name": "Harbour", "in_recycle_bin": True, "recycle_deleted": "1760087400000"}},
        {"artifact": "android/com.thinkyeah.galleryvault/folders", "match": {"id": 2},
         "expect": {"name": "Harbour", "file_count": 1, "profile_id": 1, "created": "2026-10-10T09:00:00Z"}},
        {"artifact": "android/com.thinkyeah.galleryvault/folders", "match": {"id": 3},
         "expect": {"name": "Camera", "profile_id": 2}},
    ])


if __name__ == "__main__":
    main()
