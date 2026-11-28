"""Seed fixtures for com.duckduckgo.mobile.android (DuckDuckGo browser).

history.db (history_entries, visits_list) after ALEAPP DuckDuckGo.py:353-364; visit timestamps are
zone-less local wall-clock strings yyyy-MM-ddTHH:mm:ss (DuckDuckGo.py:46-55).
app.db (entities, relations) after ALEAPP DuckDuckGo.py:241-289. All values synthetic.
"""

from _common import iso, report, sqlite_fixture

PKG = "com.duckduckgo.mobile.android"
BASE = "data/data/com.duckduckgo.mobile.android/databases"

HISTORY_SCHEMA = """
CREATE TABLE history_entries (id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, url TEXT NOT NULL, title TEXT NOT NULL,
  query TEXT, isSerp INTEGER NOT NULL);
CREATE TABLE visits_list (historyEntryId INTEGER NOT NULL, timestamp TEXT NOT NULL,
  PRIMARY KEY(historyEntryId, timestamp), FOREIGN KEY(historyEntryId) REFERENCES history_entries(id) ON DELETE CASCADE);
"""

APP_SCHEMA = """
CREATE TABLE entities (entityId TEXT NOT NULL, title TEXT NOT NULL, url TEXT, type TEXT NOT NULL,
  lastModified TEXT, deleted INTEGER NOT NULL, PRIMARY KEY(entityId));
CREATE TABLE relations (relationId INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, folderId TEXT NOT NULL,
  entityId TEXT NOT NULL);
"""


def main() -> None:
    entries = [
        dict(id=1, url="https://duckduckgo.com/?q=lantern+wick+sizes", title="lantern wick sizes at DuckDuckGo",
             query="lantern wick sizes", isSerp=1),
        dict(id=2, url="https://www.example.org/wicks/", title="Wick size chart", query=None, isSerp=0),
        dict(id=3, url="https://tides.example.com/testport", title="Tide tables", query=None, isSerp=0),
    ]
    visits = [
        dict(historyEntryId=1, timestamp="2026-06-01T08:15:02"),
        dict(historyEntryId=2, timestamp="2026-06-01T08:15:40"),
        dict(historyEntryId=2, timestamp="2026-06-02T19:03:11"),
        dict(historyEntryId=3, timestamp="2026-06-03T06:40:00"),
    ]
    ents = [
        dict(entityId="bookmarks_root", title="Bookmarks", url=None, type="FOLDER", lastModified=iso(1, 3), deleted=0),
        dict(entityId="favorites_root", title="Favorites", url=None, type="FOLDER", lastModified=iso(1, 3), deleted=0),
        dict(entityId="f-workshop", title="Workshop", url=None, type="FOLDER", lastModified=iso(6, 1, 8, 20), deleted=0),
        dict(entityId="b-wicks", title="Wick size chart", url="https://www.example.org/wicks/", type="BOOKMARK",
             lastModified=iso(6, 1, 8, 16), deleted=0),
        dict(entityId="b-tides", title="Tide tables", url="https://tides.example.com/testport", type="BOOKMARK",
             lastModified=iso(6, 3, 6, 41), deleted=0),
        dict(entityId="b-old", title="Old forum", url="https://forum.example.net/", type="BOOKMARK",
             lastModified=iso(6, 4, 22, 0), deleted=1),
    ]
    rels = [
        dict(folderId="bookmarks_root", entityId="f-workshop"),
        dict(folderId="f-workshop", entityId="b-wicks"),
        dict(folderId="bookmarks_root", entityId="b-tides"),
        dict(folderId="favorites_root", entityId="b-tides"),
        dict(folderId="bookmarks_root", entityId="b-old"),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/history.db", HISTORY_SCHEMA, {"history_entries": entries, "visits_list": visits}),
        sqlite_fixture(PKG, f"{BASE}/app.db", APP_SCHEMA, {"entities": ents, "relations": rels}),
    ])


if __name__ == "__main__":
    main()
