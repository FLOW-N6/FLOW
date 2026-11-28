"""Seed fixture for com.samsung.android.app.notes: sdoc.db (table sdoc), columns ALEAPP SamsungNotes.py reads
plus a few neighbours. Times in Unix ms, 0 = not set. All values synthetic."""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.samsung.android.app.notes"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE sdoc (_id INTEGER PRIMARY KEY AUTOINCREMENT, UUID TEXT, filePath TEXT, title TEXT, content TEXT,
  createdAt INTEGER, lastModifiedAt INTEGER, isDeleted INTEGER DEFAULT 0, recycle_bin_time_moved INTEGER DEFAULT 0,
  firstOpendAt INTEGER DEFAULT 0, secondOpenedAt INTEGER DEFAULT 0, lastOpenedAt INTEGER DEFAULT 0, isFavorite INTEGER DEFAULT 0);
"""


def main() -> None:
    base = "/data/user/0/com.samsung.android.app.notes/SDocData/"
    rows = [
        dict(UUID="3f0c1a2b-0001", filePath=base + "3f0c1a2b-0001.sdocx", title="Packing list", content="tent, lantern, rope",
             createdAt=unix_ms(4, 1, 9, 0, 0), lastModifiedAt=unix_ms(4, 2, 18, 5, 0), isDeleted=0,
             firstOpendAt=unix_ms(4, 1, 9, 0, 0), secondOpenedAt=unix_ms(4, 2, 18, 0, 0), lastOpenedAt=unix_ms(4, 2, 18, 0, 0)),
        dict(UUID="3f0c1a2b-0002", filePath=base + "3f0c1a2b-0002.sdocx", title="Meeting notes", content="Agenda: harbour festival budget",
             createdAt=unix_ms(4, 5, 14, 30, 0), lastModifiedAt=unix_ms(4, 5, 15, 10, 0), isDeleted=0,
             firstOpendAt=unix_ms(4, 5, 14, 30, 0)),
        dict(UUID="3f0c1a2b-0003", filePath=base + "3f0c1a2b-0003.sdocx", title="Old draft", content="to be removed",
             createdAt=unix_ms(3, 1, 8, 0, 0), lastModifiedAt=unix_ms(3, 1, 8, 2, 0), isDeleted=1,
             recycle_bin_time_moved=unix_ms(4, 20, 21, 0, 0), firstOpendAt=unix_ms(3, 1, 8, 0, 0)),
    ]
    report([sqlite_fixture(PKG, f"data/user/0/{PKG}/databases/sdoc.db", SCHEMA, {"sdoc": rows})])


if __name__ == "__main__":
    main()
