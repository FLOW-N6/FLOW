"""Seed fixtures for com.google.android.apps.photos: gphotos0.db (local_media, remote_media) and local_trash.db.

Columns after ALEAPP googlePhotos.py (:233-238, :270-274, :395-397). Coordinates in the PII test
rectangle with three decimals. All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.google.android.apps.photos"
BASE = "data/data/com.google.android.apps.photos/databases"

GPHOTOS_SCHEMA = """
CREATE TABLE local_media (_id INTEGER PRIMARY KEY AUTOINCREMENT, filepath TEXT UNIQUE NOT NULL, filename TEXT,
  bucket_id TEXT, folder_name TEXT, media_store_id INTEGER, utc_timestamp INTEGER NOT NULL, capture_timestamp INTEGER,
  timezone_offset INTEGER, width INTEGER, height INTEGER, size_bytes INTEGER, duration INTEGER, latitude REAL,
  longitude REAL, is_video INTEGER, trash_timestamp INTEGER, purge_timestamp INTEGER, content_uri TEXT);
CREATE TABLE remote_media (_id INTEGER PRIMARY KEY AUTOINCREMENT, media_key TEXT UNIQUE, filename TEXT,
  utc_timestamp INTEGER NOT NULL, capture_timestamp INTEGER, timezone_offset INTEGER, duration INTEGER,
  remote_url TEXT, latitude REAL, longitude REAL, inferred_latitude REAL, inferred_longitude REAL, upload_status INTEGER);
CREATE TABLE backup_folders (bucket_id TEXT PRIMARY KEY);
"""

TRASH_SCHEMA = """
CREATE TABLE local (_id INTEGER PRIMARY KEY AUTOINCREMENT, local_path TEXT, content_uri TEXT, trash_file_name TEXT,
  media_store_id INTEGER, deleted_time INTEGER NOT NULL, is_video INTEGER, dedup_key TEXT);
"""


def main() -> None:
    cam = "/storage/emulated/0/DCIM/Camera"
    local = [
        dict(filepath=f"{cam}/IMG_20260302_101500.jpg", filename="IMG_20260302_101500.jpg", bucket_id="-1739773001",
             folder_name="Camera", media_store_id=1001, utc_timestamp=unix_ms(3, 2, 10, 15), capture_timestamp=unix_ms(3, 2, 10, 15),
             timezone_offset=3600000, width=4032, height=3024, size_bytes=2_811_004, duration=0, latitude=0.512, longitude=0.623,
             is_video=0, trash_timestamp=None, purge_timestamp=None),
        dict(filepath=f"{cam}/VID_20260305_181200.mp4", filename="VID_20260305_181200.mp4", bucket_id="-1739773001",
             folder_name="Camera", media_store_id=1002, utc_timestamp=unix_ms(3, 5, 18, 12), capture_timestamp=unix_ms(3, 5, 18, 12),
             timezone_offset=3600000, width=1920, height=1080, size_bytes=15_220_400, duration=12500, latitude=0.534,
             longitude=0.611, is_video=1, trash_timestamp=None, purge_timestamp=None),
        dict(filepath="/storage/emulated/0/Pictures/Screenshots/Screenshot_20260306.png", filename="Screenshot_20260306.png",
             bucket_id="1028075469", folder_name="Screenshots", media_store_id=1003, utc_timestamp=unix_ms(3, 6, 7, 1),
             capture_timestamp=unix_ms(3, 6, 7, 1), timezone_offset=3600000, width=1080, height=2400, size_bytes=402_118,
             duration=0, latitude=None, longitude=None, is_video=0, trash_timestamp=unix_ms(3, 8, 9), purge_timestamp=unix_ms(4, 7, 9)),
    ]
    remote = [
        dict(media_key="AF1QipSeedKey0001", filename="IMG_20260302_101500.jpg", utc_timestamp=unix_ms(3, 2, 10, 20),
             capture_timestamp=unix_ms(3, 2, 10, 15), timezone_offset=3600000, duration=0,
             remote_url="https://photos.example.com/lh/seed0001=s0-d", latitude=0.512, longitude=0.623,
             inferred_latitude=None, inferred_longitude=None, upload_status=100),
        dict(media_key="AF1QipSeedKey0002", filename="IMG_20260110_090000.jpg", utc_timestamp=unix_ms(1, 10, 9, 5),
             capture_timestamp=unix_ms(1, 10, 9), timezone_offset=3600000, duration=0,
             remote_url="https://photos.example.com/lh/seed0002=s0-d", latitude=None, longitude=None,
             inferred_latitude=0.498, inferred_longitude=0.587, upload_status=100),
        dict(media_key="AF1QipSeedKey0003", filename="VID_20260305_181200.mp4", utc_timestamp=unix_ms(3, 5, 18, 30),
             capture_timestamp=unix_ms(3, 5, 18, 12), timezone_offset=3600000, duration=12500,
             remote_url="https://photos.example.com/lh/seed0003=s0-d", latitude=0.534, longitude=0.611,
             inferred_latitude=None, inferred_longitude=None, upload_status=100),
    ]
    trash = [
        dict(local_path="/storage/emulated/0/Pictures/Screenshots/Screenshot_20260306.png",
             content_uri="content://media/external/images/media/1003", trash_file_name="a1b2c3d4e5.png",
             media_store_id=1003, deleted_time=unix_ms(3, 8, 9), is_video=0, dedup_key="dk1"),
        dict(local_path="/storage/emulated/0/DCIM/Camera/IMG_20260220_120000.jpg",
             content_uri="content://media/external/images/media/990", trash_file_name="f6e7d8c9b0.jpg",
             media_store_id=990, deleted_time=unix_ms(3, 9, 11, 30), is_video=0, dedup_key="dk2"),
        dict(local_path="/storage/emulated/0/DCIM/Camera/VID_20260221_080000.mp4",
             content_uri="content://media/external/video/media/991", trash_file_name="0a9b8c7d6e.mp4",
             media_store_id=991, deleted_time=unix_ms(3, 9, 11, 31), is_video=1, dedup_key="dk3"),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/gphotos0.db", GPHOTOS_SCHEMA,
                       {"local_media": local, "remote_media": remote, "backup_folders": [dict(bucket_id="-1739773001")]}),
        sqlite_fixture(PKG, f"{BASE}/local_trash.db", TRASH_SCHEMA, {"local": trash}),
    ])


if __name__ == "__main__":
    main()
