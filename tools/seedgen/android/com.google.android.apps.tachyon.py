"""Seed fixture for com.google.android.apps.tachyon (Google Duo): tachyon.db (activity_history, duo_users).

Columns after ALEAPP googleDuo.py (:147-153, :165-167). Ids are "<number>|<type>". All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms, unix_us

PKG = "com.google.android.apps.tachyon"
DB = "data/data/com.google.android.apps.tachyon/databases/tachyon.db"

SCHEMA = """
CREATE TABLE duo_users (user_id TEXT, id_type INTEGER, contact_id TEXT, contact_display_name TEXT,
  system_contact_last_update_millis INTEGER, PRIMARY KEY (user_id, id_type));
CREATE TABLE activity_history (_id INTEGER PRIMARY KEY AUTOINCREMENT, self_id TEXT, other_id TEXT,
  timestamp_usec INTEGER, activity_type INTEGER DEFAULT 0, call_state INTEGER DEFAULT 0, outgoing INTEGER DEFAULT 0);
CREATE TABLE messages (_id INTEGER PRIMARY KEY AUTOINCREMENT, sender_id TEXT, recipient_id TEXT,
  sent_timestamp_millis INTEGER, received_timestamp_millis INTEGER, seen_timestamp_millis INTEGER,
  content_uri TEXT, content_size_bytes INTEGER);
"""


def main() -> None:
    users = [dict(user_id="+99912345601", id_type=1, contact_id="1", contact_display_name="Quilla Marrowind",
                  system_contact_last_update_millis=unix_ms(2, 1)),
             dict(user_id="+99912345603", id_type=1, contact_id="2", contact_display_name="Borvin Taleck",
                  system_contact_last_update_millis=unix_ms(2, 3))]
    history = [
        dict(self_id="+99912340000|1", other_id="+99912345601|1", timestamp_usec=unix_us(6, 10, 20), activity_type=1, call_state=2, outgoing=1),
        dict(self_id="+99912340000|1", other_id="+99912345603|1", timestamp_usec=unix_us(6, 11, 8, 15), activity_type=1, call_state=3, outgoing=0),
        dict(self_id="+99912340000|1", other_id="+99912345609|1", timestamp_usec=unix_us(6, 12, 22), activity_type=2, call_state=0, outgoing=0),
    ]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"duo_users": users, "activity_history": history})])


if __name__ == "__main__":
    main()
