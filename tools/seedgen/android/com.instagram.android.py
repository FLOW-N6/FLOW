"""Seed fixtures for com.instagram.android: direct.db, ig_msys_database_<id>, time_in_app_<id>.db.

Tables/columns as read by ALEAPP scripts/artifacts/instagram.py plus a few realistic extra columns.
The JSON in messages.message / threads.thread_info carries only the keys ALEAPP reads.
All values synthetic.
"""

import json

from _common import report, sqlite_fixture, unix_ms, unix_s, unix_us

PKG = "com.instagram.android"
BASE = "data/data/com.instagram.android/databases"
ME = "4000000001"

DIRECT_SCHEMA = """
CREATE TABLE session (user_id TEXT, last_seen INTEGER);
CREATE TABLE threads (_id INTEGER PRIMARY KEY AUTOINCREMENT, thread_id TEXT UNIQUE, thread_info TEXT,
  last_activity_time INTEGER);
CREATE TABLE messages (_id INTEGER PRIMARY KEY AUTOINCREMENT, user_id TEXT, server_item_id TEXT, client_item_id TEXT,
  thread_id TEXT, recipient_ids TEXT, timestamp INTEGER, message_type TEXT, text TEXT, message TEXT);
"""

MSYS_SCHEMA = """
CREATE TABLE contacts (id INTEGER PRIMARY KEY, name TEXT, first_name TEXT, last_name TEXT, username TEXT,
  phone_number TEXT, email_address TEXT, is_messenger_user INTEGER, contact_type INTEGER,
  blocked_by_viewer_status INTEGER, blocked_since_timestamp_ms INTEGER, work_company_name TEXT,
  work_job_title TEXT, profile_picture_url TEXT);
"""

TIA_SCHEMA = """
CREATE TABLE intervals (start_walltime INTEGER, end_walltime INTEGER, start_event TEXT, end_event TEXT,
  seq_num INTEGER);
"""


def main() -> None:
    t1, t2 = "340282366841710300949128100000000001", "340282366841710300949128100000000002"
    threads = [
        dict(thread_id=t1, last_activity_time=unix_us(8, 1, 12, 5),
             thread_info=json.dumps({"recipients": [{"pk": 4000000002, "username": "quilla.waves"}]})),
        dict(thread_id=t2, last_activity_time=unix_us(8, 2, 19, 0),
             thread_info=json.dumps({"thread_title": "Kite Crew",
                                     "recipients": [{"pk": 4000000003, "username": "borvin.t"},
                                                    {"pk": 4000000002, "username": "quilla.waves"}]})),
    ]

    def msg(uid, item, ct, thread):
        return json.dumps({"user_id": uid, "item_id": item, "content_type": ct, "thread_key": {"thread_id": thread}})

    messages = [
        dict(user_id="4000000002", thread_id=t1, timestamp=unix_us(8, 1, 12, 0, 0), message_type="text",
             text="Seen the new kite?", message=msg(4000000002, "i1", "text", t1)),
        dict(user_id=ME, thread_id=t1, timestamp=unix_us(8, 1, 12, 5, 0), message_type="text",
             text="Yes! Very orange.", message=msg(int(ME), "i2", "text", t1)),
        dict(user_id="4000000003", thread_id=t2, timestamp=unix_us(8, 2, 18, 55, 0), message_type="media",
             text=None, message=msg(4000000003, "i3", "media", t2)),
        dict(user_id="4000000002", thread_id=t2, timestamp=unix_us(8, 2, 19, 0, 0), message_type="text",
             text="Saturday at the dunes", message=msg(4000000002, "i4", "text", t2)),
        dict(user_id=ME, thread_id=t1, timestamp=unix_us(8, 3, 9, 0, 0), message_type="video_call_event",
             text=None, message=msg(int(ME), "i5", "video_call_event", t1)),
    ]
    contacts = [
        dict(id=4000000002, name="Quilla Marrowind", first_name="Quilla", last_name="Marrowind",
             username="quilla.waves", phone_number="+99912345601", email_address="quilla@example.org",
             is_messenger_user=1, contact_type=1, blocked_by_viewer_status=0, blocked_since_timestamp_ms=0),
        dict(id=4000000003, name="Borvin Taleck", first_name="Borvin", last_name="Taleck", username="borvin.t",
             phone_number=None, email_address=None, is_messenger_user=1, contact_type=1,
             blocked_by_viewer_status=1, blocked_since_timestamp_ms=unix_ms(8, 5, 10, 0, 0)),
    ]
    intervals = [
        dict(start_walltime=unix_s(8, 1, 11, 58, 0), end_walltime=unix_s(8, 1, 12, 9, 30), start_event="foreground",
             end_event="background", seq_num=1),
        dict(start_walltime=unix_s(8, 2, 18, 50, 0), end_walltime=unix_s(8, 2, 19, 2, 0), start_event="foreground",
             end_event="background", seq_num=2),
        dict(start_walltime=unix_s(8, 3, 8, 59, 0), end_walltime=unix_s(8, 3, 9, 10, 0), start_event="foreground",
             end_event="background", seq_num=3),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/direct.db", DIRECT_SCHEMA, {
            "session": [dict(user_id=ME, last_seen=unix_us(8, 3))], "threads": threads, "messages": messages}),
        sqlite_fixture(PKG, f"{BASE}/ig_msys_database_{ME}", MSYS_SCHEMA, {"contacts": contacts}),
        sqlite_fixture(PKG, f"{BASE}/time_in_app_{ME}.db", TIA_SCHEMA, {"intervals": intervals}),
    ])


if __name__ == "__main__":
    main()
