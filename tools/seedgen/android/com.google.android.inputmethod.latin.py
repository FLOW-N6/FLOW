"""Seed fixture for com.google.android.inputmethod.latin (Gboard): gboard_clipboard.db (clips).

Columns after ALEAPP gboard.py (:218-225). Clip with an image has a content uri whose last segment
names the file under files/clipboard_image/ (not generated). All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.google.android.inputmethod.latin"
DB = "data/data/com.google.android.inputmethod.latin/databases/gboard_clipboard.db"

SCHEMA = """
CREATE TABLE clips (_id INTEGER PRIMARY KEY, text TEXT, html_text TEXT, item_type INTEGER, entity_type INTEGER,
  timestamp INTEGER, uri TEXT, clip_item_type INTEGER);
"""


def main() -> None:
    clips = [
        dict(_id=1, text="Hall 3, Testtown", html_text=None, item_type=0, entity_type=0, timestamp=unix_ms(8, 1, 9, 12),
             uri=None),
        dict(_id=2, text="https://shop.example.com/lanterns", html_text="<a href=\"https://shop.example.com/lanterns\">lanterns</a>",
             item_type=0, entity_type=3, timestamp=unix_ms(8, 2, 14), uri=None),
        dict(_id=3, text=None, html_text=None, item_type=1, entity_type=0, timestamp=unix_ms(8, 3, 20, 45),
             uri="content://com.google.android.inputmethod.latin.inputcontent/clipboard_image/1754230000123.png"),
    ]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"clips": clips})])


if __name__ == "__main__":
    main()
