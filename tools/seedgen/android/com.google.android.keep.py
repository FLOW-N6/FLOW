"""Seed fixture for com.google.android.keep: keep.db (tree_entity, list_item, FTS content table).

Columns after ALEAPP keepNotes.py (:43-53) and googleKeepNotes.py (:88-94). The FTS4 content table
text_search_note_content_content is created as a plain table with the same columns (docid, c0text),
since only its content is read. All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.google.android.keep"
DB = "data/data/com.google.android.keep/databases/keep.db"

SCHEMA = """
CREATE TABLE account (_id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL);
CREATE TABLE tree_entity (_id INTEGER PRIMARY KEY AUTOINCREMENT, account_id INTEGER, uuid TEXT, type INTEGER,
  title TEXT, last_modifier_email TEXT, time_created INTEGER, time_last_updated INTEGER, user_edited_timestamp INTEGER,
  is_deleted INTEGER DEFAULT 0, is_archived INTEGER DEFAULT 0, shared_timestamp INTEGER);
CREATE TABLE list_item (_id INTEGER PRIMARY KEY AUTOINCREMENT, account_id INTEGER, list_parent_id INTEGER,
  text TEXT, synced_text TEXT, is_checked INTEGER DEFAULT 0, time_created INTEGER, time_last_updated INTEGER,
  is_deleted INTEGER DEFAULT 0);
CREATE TABLE text_search_note_content_content (docid INTEGER PRIMARY KEY, c0text TEXT);
"""

MAIL = "orin.vasko@example.org"


def main() -> None:
    tree = [
        dict(_id=1, account_id=1, uuid="note-0001", type=0, title="Shopping", last_modifier_email=MAIL,
             time_created=unix_ms(4, 1, 9), time_last_updated=unix_ms(4, 2, 10), user_edited_timestamp=unix_ms(4, 2, 10)),
        dict(_id=2, account_id=1, uuid="note-0002", type=0, title="Lantern ideas", last_modifier_email=MAIL,
             time_created=unix_ms(4, 5, 21), time_last_updated=unix_ms(4, 5, 21, 30), user_edited_timestamp=unix_ms(4, 5, 21, 30)),
        dict(_id=3, account_id=1, uuid="note-0003", type=1, title="Packing list", last_modifier_email=MAIL,
             time_created=unix_ms(5, 11, 7), time_last_updated=unix_ms(5, 12, 7), user_edited_timestamp=unix_ms(5, 12, 7)),
    ]
    items = [
        dict(account_id=1, list_parent_id=1, text="flour, eggs, lamp oil", time_created=unix_ms(4, 1, 9), time_last_updated=unix_ms(4, 2, 10)),
        dict(account_id=1, list_parent_id=2, text="paper shades in three colours", time_created=unix_ms(4, 5, 21), time_last_updated=unix_ms(4, 5, 21, 30)),
        dict(account_id=1, list_parent_id=3, text="rain coat", time_created=unix_ms(5, 11, 7), time_last_updated=unix_ms(5, 12, 7)),
    ]
    fts = [
        dict(docid=1, c0text="flour, eggs, lamp oil"),
        dict(docid=2, c0text="paper shades in three colours"),
        dict(docid=3, c0text="rain coat\nboots\nmap"),
    ]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"account": [dict(_id=1, name=MAIL)], "tree_entity": tree,
                                             "list_item": items, "text_search_note_content_content": fts})])


if __name__ == "__main__":
    main()
