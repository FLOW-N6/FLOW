"""Seed fixtures for com.viber.voip: viber_messages and viber_data (no file extension on device).

Tables/columns as read by ALEAPP scripts/artifacts/Viber.py (messages, participants, participants_info;
calls, phonebookcontact, phonebookdata) plus a few realistic extra columns. All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.viber.voip"
BASE = "data/data/com.viber.voip/databases"

MESSAGES_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE conversations (_id INTEGER PRIMARY KEY AUTOINCREMENT, conversation_type INTEGER, name TEXT, date INTEGER);
CREATE TABLE participants_info (_id INTEGER PRIMARY KEY AUTOINCREMENT, number TEXT, display_name TEXT,
  contact_name TEXT, member_id TEXT, participant_type INTEGER);
CREATE TABLE participants (_id INTEGER PRIMARY KEY AUTOINCREMENT, conversation_id INTEGER, participant_info_id INTEGER,
  active INTEGER);
CREATE TABLE messages (_id INTEGER PRIMARY KEY AUTOINCREMENT, msg_date INTEGER, conversation_id INTEGER,
  participant_id INTEGER, send_type INTEGER, unread INTEGER, body TEXT, extra_uri TEXT, extra_mime INTEGER,
  token INTEGER, deleted INTEGER DEFAULT 0);
"""

DATA_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE calls (_id INTEGER PRIMARY KEY AUTOINCREMENT, number TEXT, canonized_number TEXT, date INTEGER,
  duration INTEGER, type INTEGER, viber_call_type INTEGER, token INTEGER);
CREATE TABLE phonebookcontact (_id INTEGER PRIMARY KEY AUTOINCREMENT, native_id INTEGER, display_name TEXT,
  starred INTEGER, viber INTEGER);
CREATE TABLE phonebookdata (_id INTEGER PRIMARY KEY AUTOINCREMENT, contact_id INTEGER, data1 TEXT, data2 TEXT,
  data3 TEXT, mime_type INTEGER);
"""


def main() -> None:
    pinfo = [
        dict(_id=1, number="+99912340000", display_name="Me", participant_type=0),
        dict(_id=2, number="+99912345601", display_name="Quilla Marrowind", participant_type=1),
        dict(_id=3, number="+99912345602", display_name="Borvin Taleck", participant_type=1),
    ]
    parts = [
        dict(_id=1, conversation_id=1, participant_info_id=1, active=0),
        dict(_id=2, conversation_id=1, participant_info_id=2, active=0),
        dict(_id=3, conversation_id=2, participant_info_id=1, active=0),
        dict(_id=4, conversation_id=2, participant_info_id=3, active=0),
    ]
    convs = [dict(_id=1, conversation_type=0, date=unix_ms(5, 1)), dict(_id=2, conversation_type=0, date=unix_ms(5, 2))]
    msgs = [
        dict(msg_date=unix_ms(5, 1, 9, 0, 5), conversation_id=1, participant_id=2, send_type=0, unread=0,
             body="Did the ferry leave yet?", extra_uri=None),
        dict(msg_date=unix_ms(5, 1, 9, 1, 40), conversation_id=1, participant_id=1, send_type=1, unread=0,
             body="Not yet, ten more minutes.", extra_uri=None),
        dict(msg_date=unix_ms(5, 2, 14, 30, 0), conversation_id=2, participant_id=3, send_type=0, unread=1,
             body="Photo from the market", extra_uri="file:///storage/emulated/0/Viber/media/IMG-0001.jpg"),
        dict(msg_date=unix_ms(5, 2, 14, 35, 12), conversation_id=2, participant_id=1, send_type=1, unread=0,
             body="Lovely!", extra_uri=None),
    ]
    calls = [
        dict(number="+99912345601", canonized_number="+99912345601", date=unix_ms(5, 3, 18, 0, 0), duration=95,
             type=1, viber_call_type=1),
        dict(number="+99912345602", canonized_number="+99912345602", date=unix_ms(5, 4, 8, 20, 0), duration=310,
             type=2, viber_call_type=4),
        dict(number="+99912345602", canonized_number="+99912345602", date=unix_ms(5, 5, 22, 5, 0), duration=0,
             type=1, viber_call_type=1),
    ]
    pbc = [dict(_id=1, native_id=11, display_name="Quilla Marrowind", viber=1),
           dict(_id=2, native_id=12, display_name="Borvin Taleck", viber=1)]
    pbd = [dict(contact_id=1, data1="+99912345601", data2="+99912345601", mime_type=0),
           dict(contact_id=2, data1="+99912345602", data2=None, mime_type=0)]
    report([
        sqlite_fixture(PKG, f"{BASE}/viber_messages", MESSAGES_SCHEMA,
                       {"conversations": convs, "participants_info": pinfo, "participants": parts, "messages": msgs}),
        sqlite_fixture(PKG, f"{BASE}/viber_data", DATA_SCHEMA,
                       {"calls": calls, "phonebookcontact": pbc, "phonebookdata": pbd}),
    ])


if __name__ == "__main__":
    main()
