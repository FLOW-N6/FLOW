"""Seed fixture for jp.naver.line.android: databases/naver_line.

Tables chat_history (column spelling "attachement_*" as in the app's schema, see ALEAPP line.py),
membership and contacts, reduced to the columns ALEAPP scripts/artifacts/line.py reads plus a few
realistic extra columns. All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "jp.naver.line.android"
PATH = "data/data/jp.naver.line.android/databases/naver_line"

SCHEMA = """
CREATE TABLE contacts (m_id TEXT PRIMARY KEY, contact_id TEXT, server_name TEXT, name TEXT, status INTEGER,
  created_time INTEGER);
CREATE TABLE membership (id TEXT, m_id TEXT, is_accepted INTEGER, created_time INTEGER);
CREATE TABLE chat_history (id INTEGER PRIMARY KEY AUTOINCREMENT, server_id TEXT, type INTEGER, chat_id TEXT,
  from_mid TEXT, content TEXT, created_time TEXT, delivered_time TEXT, status INTEGER, sent_count INTEGER,
  read_count INTEGER, location_name TEXT, location_address TEXT, location_phone TEXT, location_latitude INTEGER,
  location_longitude INTEGER, attachement_image INTEGER, attachement_image_height INTEGER,
  attachement_image_width INTEGER, attachement_image_size INTEGER, attachement_type INTEGER,
  attachement_local_uri TEXT, parameter TEXT, chunks BLOB);
"""

U1 = "u0a1b2c3d4e5f60718293a4b5c6d7e8f1"
U2 = "u0a1b2c3d4e5f60718293a4b5c6d7e8f2"
G1 = "c0a1b2c3d4e5f60718293a4b5c6d7e8f9"


def main() -> None:
    contacts = [dict(m_id=U1, server_name="Quilla Marrowind", name="Quilla", status=0),
                dict(m_id=U2, server_name="Borvin Taleck", name="Borvin", status=0)]
    members = [dict(id=G1, m_id=U1, is_accepted=1), dict(id=G1, m_id=U2, is_accepted=1)]
    msgs = [
        dict(server_id="9001", type=1, chat_id=U1, from_mid=U1, content="Lunch at the noodle bar?",
             created_time=str(unix_ms(10, 12, 11, 30)), status=1, attachement_type=0),
        dict(server_id="9002", type=1, chat_id=U1, from_mid=None, content="Yes, 12:30",
             created_time=str(unix_ms(10, 12, 11, 32)), status=2, attachement_type=0),
        dict(server_id="9003", type=1, chat_id=G1, from_mid=None, content="Photos from the hike",
             created_time=str(unix_ms(10, 13, 18, 0)), status=2, attachement_type=1,
             attachement_local_uri=None),
        dict(server_id="9004", type=1, chat_id=U2, from_mid=U2, content=None,
             created_time=str(unix_ms(10, 14, 9, 0)), status=1, attachement_type=6),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {"contacts": contacts, "membership": members, "chat_history": msgs})])


if __name__ == "__main__":
    main()
