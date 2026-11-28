"""Seed fixture for com.enflick.android.TextNow: databases/textnow_data.db.

Tables messages, groups, group_members and contacts reduced to the columns ALEAPP
scripts/artifacts/textnow.py reads. Call rows (message_type 100/102) carry the duration in
message_text, as ALEAPP reads it. All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.enflick.android.TextNow"
PATH = "data/data/com.enflick.android.TextNow/databases/textnow_data.db"

SCHEMA = """
CREATE TABLE contacts (_id INTEGER PRIMARY KEY AUTOINCREMENT, contact_value TEXT, contact_type INTEGER,
  contact_name TEXT, contact_uri TEXT);
CREATE TABLE groups (_id INTEGER PRIMARY KEY AUTOINCREMENT, contact_value TEXT, title TEXT);
CREATE TABLE group_members (_id INTEGER PRIMARY KEY AUTOINCREMENT, contact_value TEXT, member_contact_value TEXT,
  member_display_name TEXT);
CREATE TABLE messages (_id INTEGER PRIMARY KEY AUTOINCREMENT, message_id INTEGER, contact_value TEXT,
  contact_type INTEGER, contact_name TEXT, message_direction INTEGER, message_type INTEGER, message_text TEXT,
  read INTEGER, date INTEGER, attach TEXT, state INTEGER);
"""


def main() -> None:
    contacts = [dict(contact_value="+99912345601", contact_type=2, contact_name="Quilla Marrowind"),
                dict(contact_value="+99912345602", contact_type=2, contact_name="")]
    groups = [dict(contact_value="grp-7001", title="Pier Crew")]
    members = [dict(contact_value="grp-7001", member_contact_value="+99912345601"),
               dict(contact_value="grp-7001", member_contact_value="+99912345602")]
    msgs = [
        dict(message_id=1, contact_value="+99912345601", contact_type=2, message_direction=1, message_type=1,
             message_text="Boat leaves at six", read=1, date=unix_ms(10, 8, 17, 0)),
        dict(message_id=2, contact_value="+99912345601", contact_type=2, message_direction=2, message_type=1,
             message_text="See you there", read=1, date=unix_ms(10, 8, 17, 2)),
        dict(message_id=3, contact_value="grp-7001", contact_type=5, message_direction=2, message_type=2,
             message_text=None, read=1, date=unix_ms(10, 9, 9, 0),
             attach="/storage/emulated/0/TextNow/IMG_0007.jpg"),
        dict(message_id=4, contact_value="+99912345602", contact_type=2, message_direction=1, message_type=100,
             message_text="74", read=1, date=unix_ms(10, 9, 12, 0)),
        dict(message_id=5, contact_value="+99912345601", contact_type=2, message_direction=2, message_type=102,
             message_text="0", read=1, date=unix_ms(10, 10, 8, 30)),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {"contacts": contacts, "groups": groups, "group_members": members,
                                               "messages": msgs})])


if __name__ == "__main__":
    main()
