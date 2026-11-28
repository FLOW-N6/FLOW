"""Seed fixture for com.google.android.providers.media.module: external.db.

As in the MediaProvider module, `files` is the table and images/video/audio/downloads are views on it
(by media_type and is_download). Only columns ALEAPP emulatedSmeta.py reads plus a few neighbours.
Coordinates inside the PII test rectangle (lat 0..1, lon 0..1). All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms, unix_s

PKG = "com.google.android.providers.media.module"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE files (_id INTEGER PRIMARY KEY AUTOINCREMENT, _data TEXT UNIQUE COLLATE NOCASE, _size INTEGER,
  format INTEGER, parent INTEGER, date_added INTEGER, date_modified INTEGER, mime_type TEXT, title TEXT,
  description TEXT, _display_name TEXT, picasa_id TEXT, orientation INTEGER, latitude DOUBLE, longitude DOUBLE,
  datetaken INTEGER, mini_thumb_magic INTEGER, bucket_id TEXT, bucket_display_name TEXT, isprivate INTEGER,
  media_type INTEGER, duration INTEGER, artist TEXT, album TEXT, owner_package_name TEXT DEFAULT NULL,
  relative_path TEXT DEFAULT NULL, volume_name TEXT DEFAULT NULL, is_download INTEGER DEFAULT 0,
  download_uri TEXT DEFAULT NULL, referer_uri TEXT DEFAULT NULL, is_favorite INTEGER DEFAULT 0,
  is_trashed INTEGER DEFAULT 0, is_pending INTEGER DEFAULT 0, xmp BLOB DEFAULT NULL);
CREATE VIEW images AS SELECT * FROM files WHERE media_type = 1;
CREATE VIEW audio AS SELECT * FROM files WHERE media_type = 2;
CREATE VIEW video AS SELECT * FROM files WHERE media_type = 3;
CREATE VIEW downloads AS SELECT * FROM files WHERE is_download = 1;
"""

SD = "/storage/emulated/0"


def f(i, rel, name, mt, mime, size, added, taken, owner, bucket, lat=None, lon=None, orient=None,
      dl=0, dl_uri=None, ref=None, fav=0, trash=0, duration=None):
    return dict(_id=i, _data=f"{SD}/{rel}{name}", _size=size, date_added=added, date_modified=added - 5, mime_type=mime,
                title=name.rsplit(".", 1)[0], _display_name=name, orientation=orient, latitude=lat, longitude=lon,
                datetaken=taken, bucket_display_name=bucket, media_type=mt, duration=duration, owner_package_name=owner,
                relative_path=rel, volume_name="external_primary", is_download=dl, download_uri=dl_uri, referer_uri=ref,
                is_favorite=fav, is_trashed=trash)


def main() -> None:
    rows = [
        f(1, "DCIM/Camera/", "IMG_20260412_101500.jpg", 1, "image/jpeg", 2811422, unix_s(4, 12, 10, 15, 3),
          unix_ms(4, 12, 10, 15, 0), "com.example.camera", "Camera", lat=0.4123, lon=0.7781, orient=90, fav=1),
        f(2, "Pictures/Screenshots/", "Screenshot_20260413-083011.png", 1, "image/png", 402113, unix_s(4, 13, 8, 30, 12),
          unix_ms(4, 13, 8, 30, 11), "com.android.systemui", "Screenshots", orient=0),
        f(3, "DCIM/Camera/", "PXL_20260414_190002.mp4", 3, "video/mp4", 48211900, unix_s(4, 14, 19, 1, 0),
          unix_ms(4, 14, 19, 0, 2), "com.example.camera", "Camera", lat=0.4125, lon=0.7779, orient=0, duration=31000),
        f(4, "Recordings/", "Voice 004.m4a", 2, "audio/mp4", 812004, unix_s(4, 15, 7, 2, 0),
          None, "com.example.recorder", "Recordings", duration=52000),
        f(5, "Download/", "tidepool.jpg", 1, "image/jpeg", 91822, unix_s(5, 4, 16, 2, 30), unix_ms(5, 4, 16, 2, 30),
          "com.android.chrome", "Download", dl=1, dl_uri="https://cdn.example.net/media/tidepool.jpg",
          ref="https://www.example.net/gallery", trash=0),
        f(6, "Download/", "lantern-v2.pdf", 0, "application/pdf", 482113, unix_s(5, 3, 10, 14, 0), None,
          "com.android.chrome", "Download", dl=1, dl_uri="https://files.example.org/manuals/lantern-v2.pdf",
          ref="https://files.example.org/manuals/"),
    ]
    report([sqlite_fixture(PKG, f"data/data/{PKG}/databases/external.db", SCHEMA, {"files": rows})])


if __name__ == "__main__":
    main()
