"""Seed fixture for com.discord: files/kv-storage/@account.<id>/a (SQLite, table messages0).

messages0.data holds the JSON keys ALEAPP scripts/artifacts/discordChats.py reads
(id, channelId, message.{timestamp, edited_timestamp, content, author, attachments, pinned}).
The real table has further key columns (a..f, ALEAPP notes); they are reproduced as plain
columns. All values synthetic.
"""

import json

from _common import iso, report, sqlite_fixture

PKG = "com.discord"
PATH = "data/data/com.discord/files/kv-storage/@account.300000000000000001/a"

SCHEMA = """
CREATE TABLE messages0 (a TEXT, b TEXT, c TEXT, d TEXT, e TEXT, f TEXT, data BLOB);
CREATE TABLE kv_cache0 (key TEXT PRIMARY KEY, value BLOB);
"""

ME = "300000000000000001"
CH = "310000000000000042"


def rec(mid, ts, author_id, username, content, attachments=None, edited=None):
    data = {"id": mid, "channelId": CH, "message": {
        "id": mid, "channel_id": CH, "timestamp": ts, "edited_timestamp": edited, "content": content,
        "author": {"id": author_id, "username": username, "avatar": None},
        "attachments": attachments or [], "mentions": [], "mention_roles": [], "pinned": False}}
    return dict(a=CH, b=mid, c="0", d="0", e="0", f="0", data=json.dumps(data).encode("utf-8"))


def main() -> None:
    rows = [
        rec("320000000000000001", iso(10, 5, 18, 0, 0).replace("Z", ".000000+00:00"), "300000000000000002",
            "quillawave", "anyone up for a raid tonight?"),
        rec("320000000000000002", iso(10, 5, 18, 2, 10).replace("Z", ".000000+00:00"), ME, "orrinv",
            "count me in"),
        rec("320000000000000003", iso(10, 5, 18, 5, 0).replace("Z", ".000000+00:00"), "300000000000000003",
            "borvint", "", attachments=[{"filename": "map.png",
                                         "url": "https://cdn.discordapp.example.com/attachments/1/2/map.png"}]),
        rec("320000000000000004", iso(10, 6, 9, 0, 0).replace("Z", ".000000+00:00"), ME, "orrinv",
            "gg everyone", edited=iso(10, 6, 9, 1, 0).replace("Z", ".000000+00:00")),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {"messages0": rows})])


if __name__ == "__main__":
    main()
