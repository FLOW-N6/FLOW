"""Seed fixture for com.imo.android.imous: databases/imofriends.db.

messages table reduced to the columns ALEAPP scripts/artifacts/imo.py reads; timestamp in
nanoseconds (whole milliseconds, as ALEAPP observed). All values synthetic.
"""

import json

from _common import report, sqlite_fixture, unix_ms

PKG = "com.imo.android.imous"
PATH = "data/data/com.imo.android.imous/databases/imofriends.db"

SCHEMA = """
CREATE TABLE friends (buid TEXT PRIMARY KEY, name TEXT, icon TEXT);
CREATE TABLE messages (_id INTEGER PRIMARY KEY AUTOINCREMENT, buid TEXT, imdata TEXT, last_message TEXT,
  timestamp INTEGER, message_type INTEGER, message_read INTEGER, message_state INTEGER, author TEXT);
"""


def ns(*a):
    return unix_ms(*a) * 1_000_000


def main() -> None:
    friends = [dict(buid="1a2b3c4d5e", name="Quilla Marrowind"), dict(buid="6f7a8b9c0d", name="Borvin Taleck")]
    msgs = [
        dict(buid="1a2b3c4d5e", imdata=None, last_message="Call you after dinner", timestamp=ns(10, 18, 19, 0),
             message_type=1, message_read=1),
        dict(buid="1a2b3c4d5e", imdata=None, last_message="ok!", timestamp=ns(10, 18, 19, 1), message_type=2,
             message_read=1),
        dict(buid="6f7a8b9c0d", imdata=json.dumps({"type": "photo", "original_path": "",
                                                   "local_path": "/storage/emulated/0/imo/IMG_0042.jpg"}),
             last_message="[photo]", timestamp=ns(10, 19, 7, 30), message_type=1, message_read=0),
        dict(buid="6f7a8b9c0d", imdata=None, last_message="system note", timestamp=ns(10, 19, 7, 31),
             message_type=0, message_read=1),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {"friends": friends, "messages": msgs})])


if __name__ == "__main__":
    main()
