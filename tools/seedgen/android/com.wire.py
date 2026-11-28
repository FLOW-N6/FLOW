"""Seed fixture for com.wire: databases/<user uuid> (per-user store, no extension).

Tables Messages and Users reduced to the columns ALEAPP scripts/artifacts/wireMessenger.py reads
plus a few realistic extra columns. Messages.content is a JSON list of parts. All values synthetic.
"""

import json

from _common import report, sqlite_fixture, unix_ms

PKG = "com.wire"
SELF = "2b1f0c7e-0000-4000-8000-00000000c0de"
PATH = f"data/data/com.wire/databases/{SELF}"

SCHEMA = """
CREATE TABLE Users (_id TEXT PRIMARY KEY, teamId TEXT, name TEXT, email TEXT, phone TEXT, handle TEXT,
  connection TEXT, conn_timestamp INTEGER, picture TEXT, accent INTEGER);
CREATE TABLE Messages (_id TEXT PRIMARY KEY, conv_id TEXT, msg_type TEXT, user_id TEXT, content TEXT, time INTEGER,
  duration INTEGER, asset_id TEXT, edit_time INTEGER);
CREATE TABLE Likings (message_id TEXT, user_id TEXT, timestamp INTEGER, action INTEGER);
CREATE TABLE MsgDeletion (message_id TEXT PRIMARY KEY, timestamp INTEGER);
"""

U1 = "5c3d2e1f-0000-4000-8000-0000000000a1"
U2 = "5c3d2e1f-0000-4000-8000-0000000000a2"
CONV = "9e8d7c6b-0000-4000-8000-0000000000f1"


def text(t):
    return json.dumps([{"type": "Text", "content": t}])


def main() -> None:
    users = [
        dict(_id=SELF, name="Orrin Vasselby", handle="orrinv", connection="self", conn_timestamp=0, accent=2),
        dict(_id=U1, name="Quilla Marrowind", handle="quillam", connection="accepted",
             conn_timestamp=unix_ms(3, 3, 10), picture="3-1-0f0f0f0f-0000-4000-8000-000000000001", accent=4),
        dict(_id=U2, name="Borvin Taleck", handle="borvint", connection="pending", conn_timestamp=unix_ms(4, 4, 11),
             picture=None, accent=5),
    ]
    msgs = [
        dict(_id="m-0001", conv_id=CONV, msg_type="Text", user_id=U1, content=text("Docs are ready for review"),
             time=unix_ms(10, 27, 10, 0), duration=0),
        dict(_id="m-0002", conv_id=CONV, msg_type="Text", user_id=SELF, content=text("Thanks, on it"),
             time=unix_ms(10, 27, 10, 3), duration=0),
        dict(_id="m-0003", conv_id=CONV, msg_type="MissedCall", user_id=U1, content=None,
             time=unix_ms(10, 27, 18, 0), duration=0),
        dict(_id="m-0004", conv_id=CONV, msg_type="SuccessfulCall", user_id=SELF, content=None,
             time=unix_ms(10, 28, 8, 0), duration=95000),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {"Users": users, "Messages": msgs,
                                               "MsgDeletion": [dict(message_id="m-0000", timestamp=unix_ms(10, 26))]})])


if __name__ == "__main__":
    main()
