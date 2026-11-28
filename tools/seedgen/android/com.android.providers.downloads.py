"""Seed fixture for com.android.providers.downloads: downloads.db (table downloads).

Schema after Plaso android_native_downloads.py (SCHEMAS) plus the columns ALEAPP downloads.py reads
(errorMsg, is_visible_in_downloads_ui, deleted). Synthetic values.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.android.providers.downloads"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE downloads(_id INTEGER PRIMARY KEY AUTOINCREMENT, uri TEXT, method INTEGER, entity TEXT,
  no_integrity BOOLEAN, hint TEXT, otaupdate BOOLEAN, _data TEXT, mimetype TEXT, destination INTEGER,
  no_system BOOLEAN, visibility INTEGER, control INTEGER, status INTEGER, numfailed INTEGER, lastmod BIGINT,
  notificationpackage TEXT, notificationclass TEXT, notificationextras TEXT, cookiedata TEXT, useragent TEXT,
  referer TEXT, total_bytes INTEGER, current_bytes INTEGER, etag TEXT, uid INTEGER, otheruid INTEGER,
  title TEXT, description TEXT, scanned BOOLEAN, is_public_api INTEGER NOT NULL DEFAULT 0,
  allow_roaming INTEGER NOT NULL DEFAULT 0, allowed_network_types INTEGER NOT NULL DEFAULT 0,
  is_visible_in_downloads_ui INTEGER NOT NULL DEFAULT 1, bypass_recommended_size_limit INTEGER NOT NULL DEFAULT 0,
  mediaprovider_uri TEXT, deleted BOOLEAN NOT NULL DEFAULT 0, errorMsg TEXT, allow_metered INTEGER NOT NULL DEFAULT 1);
"""


def main() -> None:
    rows = [
        dict(_id=1, uri="https://files.example.org/manuals/lantern-v2.pdf", _data="/storage/emulated/0/Download/lantern-v2.pdf",
             mimetype="application/pdf", destination=4, visibility=1, status=200, lastmod=unix_ms(5, 3, 10, 14, 0),
             notificationpackage="com.android.chrome", total_bytes=482113, current_bytes=482113, etag='"a1b2c3"',
             title="lantern-v2.pdf", description="files.example.org", is_visible_in_downloads_ui=1, deleted=0, errorMsg=None),
        dict(_id=2, uri="https://cdn.example.net/media/tidepool.jpg", _data="/storage/emulated/0/Download/tidepool.jpg",
             mimetype="image/jpeg", destination=4, visibility=1, status=200, lastmod=unix_ms(5, 4, 16, 2, 30),
             notificationpackage="com.android.chrome", total_bytes=91822, current_bytes=91822, etag=None,
             title="tidepool.jpg", description="cdn.example.net", is_visible_in_downloads_ui=1, deleted=0, errorMsg=None),
        dict(_id=3, uri="https://updates.example.com/app/release-7.apk", _data=None,
             mimetype="application/vnd.android.package-archive", destination=2, visibility=0, status=495,
             lastmod=unix_ms(5, 6, 22, 45, 10), notificationpackage="com.example.updater", total_bytes=20971520,
             current_bytes=1048576, etag=None, title="release-7.apk", description="", is_visible_in_downloads_ui=0,
             deleted=1, errorMsg="Connection reset"),
    ]
    report([sqlite_fixture(PKG, "data/data/com.android.providers.downloads/databases/downloads.db",
                           SCHEMA, {"downloads": rows})])


if __name__ == "__main__":
    main()
