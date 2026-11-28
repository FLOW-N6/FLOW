"""Safari (macOS) History.db and Downloads.plist seed fixtures.

Schema: Plaso plaso/parsers/sqlite_plugins/safari.py lines 79-120; plist keys:
plaso/parsers/plist_plugins/safari_downloads.py lines 56-74.
"""

from seedlib import cocoa, plist_file, sqlite_db, t

PACKAGES = ["com.apple.Safari"]

DDL = """
CREATE TABLE history_items (id INTEGER PRIMARY KEY AUTOINCREMENT,url TEXT NOT NULL UNIQUE,domain_expansion TEXT NULL,
  visit_count INTEGER NOT NULL,daily_visit_counts BLOB NOT NULL,weekly_visit_counts BLOB NULL,autocomplete_triggers BLOB NULL,
  should_recompute_derived_visit_counts INTEGER NOT NULL,visit_count_score INTEGER NOT NULL);
CREATE TABLE history_visits (id INTEGER PRIMARY KEY AUTOINCREMENT,history_item INTEGER NOT NULL REFERENCES history_items(id) ON DELETE CASCADE,
  visit_time REAL NOT NULL,title TEXT NULL,load_successful BOOLEAN NOT NULL DEFAULT 1,http_non_get BOOLEAN NOT NULL DEFAULT 0,
  synthesized BOOLEAN NOT NULL DEFAULT 0,redirect_source INTEGER NULL UNIQUE REFERENCES history_visits(id) ON DELETE CASCADE,
  redirect_destination INTEGER NULL UNIQUE REFERENCES history_visits(id) ON DELETE CASCADE,origin INTEGER NOT NULL DEFAULT 0,
  generation INTEGER NOT NULL DEFAULT 0,attributes INTEGER NOT NULL DEFAULT 0,score INTEGER NOT NULL DEFAULT 0);
CREATE TABLE metadata (key TEXT NOT NULL UNIQUE, value);
"""


def generate() -> None:
    items = [
        {"id": 1, "url": "https://www.example.org/lanterns", "domain_expansion": "example", "visit_count": 2},
        {"id": 2, "url": "http://example.net/", "domain_expansion": "example", "visit_count": 1},
        {"id": 3, "url": "https://example.net/", "domain_expansion": "example", "visit_count": 1},
    ]
    for i in items:
        i.update({"daily_visit_counts": b"\x01", "weekly_visit_counts": None, "autocomplete_triggers": None,
                  "should_recompute_derived_visit_counts": 0, "visit_count_score": 100})
    visits = [
        {"id": 1, "history_item": 1, "visit_time": cocoa(t(9, 16, 0)), "title": "Lanterns of the North", "load_successful": 1, "http_non_get": 0, "redirect_source": None, "redirect_destination": None},
        {"id": 2, "history_item": 2, "visit_time": cocoa(t(9, 16, 5)), "title": None, "load_successful": 1, "http_non_get": 0, "redirect_source": None, "redirect_destination": 3},
        {"id": 3, "history_item": 3, "visit_time": cocoa(t(9, 16, 5)) + 0.25, "title": "Example net", "load_successful": 1, "http_non_get": 0, "redirect_source": 2, "redirect_destination": None},
        {"id": 4, "history_item": 1, "visit_time": cocoa(t(10, 8, 30)), "title": "Lanterns of the North", "load_successful": 1, "http_non_get": 0, "redirect_source": None, "redirect_destination": None},
    ]
    sqlite_db("com.apple.Safari", "Users/quorvin/Library/Safari/History.db", DDL,
              {"history_items": items, "history_visits": visits, "metadata": [{"key": "version", "value": 20}]})
    plist_file("com.apple.Safari", "Users/quorvin/Library/Safari/Downloads.plist", {"DownloadHistory": [
        {"DownloadEntryURL": "https://files.example.net/catalog.pdf", "DownloadEntryPath": "~/Downloads/catalog.pdf",
         "DownloadEntryDateAddedKey": t(9, 16, 10).replace(tzinfo=None), "DownloadEntryDateFinishedKey": t(9, 16, 11).replace(tzinfo=None),
         "DownloadEntryProgressBytesSoFar": 20480, "DownloadEntryProgressTotalToLoad": 20480, "DownloadEntryRemoveWhenDoneKey": False,
         "DownloadEntryIdentifier": "00000000-0000-4000-8000-00000000e001"},
        {"DownloadEntryURL": "https://www.example.org/map.png", "DownloadEntryPath": "~/Downloads/map.png",
         "DownloadEntryDateAddedKey": t(10, 8, 31).replace(tzinfo=None),
         "DownloadEntryProgressBytesSoFar": 1024, "DownloadEntryProgressTotalToLoad": 8192, "DownloadEntryRemoveWhenDoneKey": False,
         "DownloadEntryIdentifier": "00000000-0000-4000-8000-00000000e002"},
    ]})
