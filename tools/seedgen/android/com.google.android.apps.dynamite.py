"""Seed fixture for com.google.android.apps.dynamite (Google Chat): dynamite.db (Groups, users, topic_messages).

Columns after ALEAPP googleChat.py (:302-310, :345-350, :383-386). Times in microseconds.
In users, email is followed by the 8-byte microsecond timestamp so record bytes never glue it to text.
All values synthetic.
"""

from _common import report, sqlite_fixture, unix_us

PKG = "com.google.android.apps.dynamite"
DB = "data/data/com.google.android.apps.dynamite/databases/dynamite.db"

SCHEMA = """
CREATE TABLE Groups (group_id TEXT PRIMARY KEY, name TEXT, creator_id TEXT, create_time INTEGER, last_view_time INTEGER,
  group_type INTEGER);
CREATE TABLE users (user_id TEXT PRIMARY KEY, name TEXT, avatar_url TEXT, dasher_customer_id TEXT, email TEXT,
  last_updated_time_micros INTEGER, user_type INTEGER);
CREATE TABLE topic_messages (row_id INTEGER PRIMARY KEY AUTOINCREMENT, group_id TEXT NOT NULL, topic_id TEXT NOT NULL,
  id TEXT NOT NULL, creator_id TEXT, create_time INTEGER, update_time INTEGER, text_body TEXT, annotation BLOB,
  message_state INTEGER);
CREATE UNIQUE INDEX IDXU_topic_messages ON topic_messages (group_id, topic_id, id);
CREATE TABLE drafts (group_id TEXT, topic_id TEXT, text TEXT, group_type INTEGER);
"""


def main() -> None:
    users = [
        dict(user_id="100000000000000000001", name="Orin Vasko", avatar_url="https://avatars.example.com/u1.png",
             dasher_customer_id=None, email="orin.vasko@example.org", last_updated_time_micros=unix_us(6, 1, 9), user_type=0),
        dict(user_id="100000000000000000002", name="Quilla Marrowind", avatar_url="https://avatars.example.com/u2.png",
             dasher_customer_id="C0seed", email="quilla@example.org", last_updated_time_micros=unix_us(6, 2, 9), user_type=0),
    ]
    groups = [dict(group_id="space/AAAAseed01", name="Lantern guild", creator_id="100000000000000000001",
                   create_time=unix_us(6, 1, 10), last_view_time=unix_us(6, 3, 18), group_type=1),
              dict(group_id="dm/AAAAseed02", name=None, creator_id="100000000000000000002",
                   create_time=unix_us(6, 2, 11), last_view_time=unix_us(6, 3, 18), group_type=2)]
    msgs = [
        dict(group_id="space/AAAAseed01", topic_id="t1", id="m1", creator_id="100000000000000000001",
             create_time=unix_us(6, 3, 9, 0, 1), text_body="Agenda for Friday is in the doc", annotation=None),
        dict(group_id="space/AAAAseed01", topic_id="t1", id="m2", creator_id="100000000000000000002",
             create_time=unix_us(6, 3, 9, 4), text_body="Thanks, will read it", annotation=None),
        dict(group_id="dm/AAAAseed02", topic_id="t2", id="m3", creator_id="100000000000000000002",
             create_time=unix_us(6, 3, 17, 30), text_body="Photo of the stall", annotation=b"\x0a\x04seed"),
    ]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"users": users, "Groups": groups, "topic_messages": msgs})])


if __name__ == "__main__":
    main()
