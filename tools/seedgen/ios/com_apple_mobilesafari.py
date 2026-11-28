"""Safari (iOS) fixtures: History.db, Bookmarks.db, BrowserState.db, SafariTabs.db, CloudTabs.db,
com.apple.mobilesafari.plist, Downloads.plist. Columns/keys as used by iLEAPP safari*.py (MIT)."""

from seedlib import UUID1, UUID2, cocoa, plist_file, sqlite_db, t, unix

PACKAGES = ["com.apple.mobilesafari"]
PKG = "com.apple.mobilesafari"
APP = f"private/var/mobile/Containers/Data/Application/{UUID1}/Library"


def generate() -> None:
    urls = ["https://lanterns.example.org/repair", "https://maps.example.com/harbour", "https://news.example.net/tide-tables",
            "https://search.example.org/?q=brass+compass"]
    sqlite_db(PKG, f"{APP}/Safari/History.db", """
CREATE TABLE history_items (id INTEGER PRIMARY KEY AUTOINCREMENT, url TEXT NOT NULL UNIQUE, domain_expansion TEXT NULL,
  visit_count INTEGER NOT NULL, daily_visit_counts BLOB NOT NULL, weekly_visit_counts BLOB NULL, autocomplete_triggers BLOB NULL,
  should_recompute_derived_visit_counts INTEGER NOT NULL, visit_count_score INTEGER NOT NULL);
CREATE TABLE history_visits (id INTEGER PRIMARY KEY AUTOINCREMENT, history_item INTEGER NOT NULL REFERENCES history_items(id),
  visit_time REAL NOT NULL, title TEXT NULL, load_successful BOOLEAN NOT NULL DEFAULT 1, http_non_get BOOLEAN NOT NULL DEFAULT 0,
  synthesized BOOLEAN NOT NULL DEFAULT 0, redirect_source INTEGER NULL UNIQUE, redirect_destination INTEGER NULL UNIQUE,
  origin INTEGER NOT NULL DEFAULT 0, generation INTEGER NOT NULL DEFAULT 0, attributes INTEGER NOT NULL DEFAULT 0, score INTEGER NOT NULL DEFAULT 0);
""", {
        "history_items": [{"id": i + 1, "url": u, "domain_expansion": None, "visit_count": i + 1, "daily_visit_counts": b"",
                           "should_recompute_derived_visit_counts": 0, "visit_count_score": 100} for i, u in enumerate(urls)],
        "history_visits": [
            {"id": 1, "history_item": 1, "visit_time": cocoa(t(7, 10, 0)), "title": "Lantern repair guide", "origin": 0},
            {"id": 2, "history_item": 2, "visit_time": cocoa(t(7, 10, 5)), "title": "Harbour map", "origin": 0, "redirect_destination": 3},
            {"id": 3, "history_item": 3, "visit_time": cocoa(t(7, 10, 6)), "title": "Tide tables", "origin": 1, "redirect_source": 2},
            # iOS 26 style Unix-seconds visit time (safariHistory.py:271-274)
            {"id": 4, "history_item": 4, "visit_time": float(unix(t(8, 21, 30))), "title": "brass compass - Search", "origin": 0},
        ],
    })
    sqlite_db(PKG, "private/var/mobile/Library/Safari/Bookmarks.db", """
CREATE TABLE bookmarks (id INTEGER PRIMARY KEY, special_id INTEGER DEFAULT 0, parent INTEGER, type INTEGER, title TEXT, url TEXT,
  num_children INTEGER DEFAULT 0, editable INTEGER DEFAULT 1, deletable INTEGER DEFAULT 1, hidden INTEGER DEFAULT 0, order_index INTEGER NOT NULL);
""", {"bookmarks": [
        {"id": 1, "parent": 0, "type": 1, "title": "BookmarksBar", "url": None, "hidden": 0, "order_index": 0},
        {"id": 2, "parent": 1, "type": 0, "title": "Lantern repair guide", "url": urls[0], "hidden": 0, "order_index": 0},
        {"id": 3, "parent": 1, "type": 0, "title": "Harbour map", "url": urls[1], "hidden": 0, "order_index": 1},
    ]})
    sqlite_db(PKG, f"{APP}/Safari/BrowserState.db", """
CREATE TABLE tabs (id INTEGER PRIMARY KEY AUTOINCREMENT, uuid TEXT UNIQUE NOT NULL, title TEXT, url TEXT, user_visible_url TEXT,
  last_viewed_time REAL, order_index INTEGER, opened_from_link INTEGER DEFAULT 0, private_browsing INTEGER DEFAULT 0);
""", {"tabs": [
        {"uuid": "00000000-0000-4000-8000-000000000301", "title": "Tide tables", "url": urls[2], "user_visible_url": urls[2],
         "last_viewed_time": cocoa(t(7, 10, 7)), "order_index": 0, "opened_from_link": 1, "private_browsing": 0},
        {"uuid": "00000000-0000-4000-8000-000000000302", "title": "Harbour map", "url": urls[1], "user_visible_url": urls[1],
         "last_viewed_time": cocoa(t(7, 11, 0)), "order_index": 1, "opened_from_link": 0, "private_browsing": 1},
    ]})
    sqlite_db(PKG, f"{APP}/Safari/SafariTabs.db", """
CREATE TABLE bookmarks (id INTEGER PRIMARY KEY AUTOINCREMENT, special_id INTEGER DEFAULT 0, parent INTEGER, type INTEGER,
  title TEXT, url TEXT, num_children INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0, order_index INTEGER NOT NULL DEFAULT 0,
  external_uuid TEXT, deleted INTEGER DEFAULT 0, last_modified REAL, date_closed REAL);
""", {"bookmarks": [
        {"id": 1, "parent": 0, "type": 1, "title": "Local", "url": None, "order_index": 0, "external_uuid": "LocalProfile"},
        {"id": 2, "parent": 1, "type": 0, "title": "Lantern repair guide", "url": urls[0], "order_index": 0, "last_modified": cocoa(t(9, 8, 0))},
        {"id": 3, "parent": 1, "type": 0, "title": "Tide tables", "url": urls[2], "order_index": 1, "last_modified": float(unix(t(9, 9, 0))),
         "date_closed": float(unix(t(9, 9, 30)))},
        {"id": 4, "parent": 1, "type": 0, "title": "closed and purged", "url": urls[1], "order_index": 2, "deleted": 1},
    ]})
    sqlite_db(PKG, f"{APP}/Safari/CloudTabs.db", """
CREATE TABLE cloud_tab_devices (device_uuid TEXT PRIMARY KEY, system_fields BLOB, device_name TEXT, has_duplicate_device_name BOOLEAN DEFAULT 0);
CREATE TABLE cloud_tabs (tab_uuid TEXT PRIMARY KEY, system_fields BLOB, device_uuid TEXT, position BLOB, title TEXT, url TEXT, is_showing_reader BOOLEAN DEFAULT 0, is_pinned BOOLEAN DEFAULT 0);
""", {
        "cloud_tab_devices": [{"device_uuid": UUID2, "system_fields": None, "device_name": "Workshop Mac"}],
        "cloud_tabs": [
            {"tab_uuid": "00000000-0000-4000-8000-000000000311", "device_uuid": UUID2, "title": "Harbour map", "url": urls[1]},
            {"tab_uuid": "00000000-0000-4000-8000-000000000312", "device_uuid": UUID2, "title": "Tide tables", "url": urls[2]},
        ],
    })
    plist_file(PKG, f"{APP}/Preferences/com.apple.mobilesafari.plist", {
        "RecentWebSearches": [
            {"Date": t(8, 21, 30).replace(tzinfo=None), "SearchString": "brass compass"},
            {"Date": t(8, 21, 45).replace(tzinfo=None), "SearchString": "tide tables lumen bay"},
        ],
    })
    plist_file(PKG, f"{APP}/Safari/Downloads/Downloads.plist", {
        "DownloadHistory": [
            {"DownloadEntryIdentifier": "00000000-0000-4000-8000-000000000321", "DownloadEntryURL": "https://files.example.org/tide-tables.pdf",
             "DownloadEntryPath": "/private/var/mobile/Containers/Shared/AppGroup/00000000-0000-4000-8000-000000000003/File Provider Storage/Downloads/tide-tables.pdf",
             "DownloadEntryProgressBytesSoFar": 52311, "DownloadEntryProgressTotalToLoad": 52311,
             "DownloadEntrySandboxIdentifier": "00000000-0000-4000-8000-000000000322", "DownloadEntryRemoveWhenDoneKey": False,
             "DownloadEntryDateAddedKey": t(9, 12, 0).replace(tzinfo=None)},
            {"DownloadEntryIdentifier": "00000000-0000-4000-8000-000000000323", "DownloadEntryURL": "https://files.example.net/lantern.zip",
             "DownloadEntryPath": "/private/var/mobile/Containers/Shared/AppGroup/00000000-0000-4000-8000-000000000003/File Provider Storage/Downloads/lantern.zip",
             "DownloadEntryProgressBytesSoFar": 1024, "DownloadEntryProgressTotalToLoad": 8192,
             "DownloadEntrySandboxIdentifier": "00000000-0000-4000-8000-000000000324", "DownloadEntryRemoveWhenDoneKey": False,
             "DownloadEntryDateAddedKey": t(9, 12, 5).replace(tzinfo=None)},
        ],
    })
