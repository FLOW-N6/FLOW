"""Seed fixture for kik.android: databases/<core id>kikDatabase.db.

Tables messagesTable and KIKcontactsTable reduced to the columns ALEAPP
scripts/artifacts/kikMessenger.py reads. Real jids end in @talk.kik.com / @groups.kik.com and look
like e-mail addresses to the PII gate; the fixture keeps the structure with the reserved .test
suffix (talk.kik.test, groups.kik.test). All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "kik.android"
PATH = "data/data/kik.android/databases/7f3a9c21kikDatabase.db"

SCHEMA = """
CREATE TABLE KIKcontactsTable (_id INTEGER PRIMARY KEY AUTOINCREMENT, jid TEXT UNIQUE, display_name TEXT,
  user_name TEXT, local_name TEXT, is_group INTEGER, group_size INTEGER, group_hashtag TEXT, in_roster INTEGER,
  is_blocked INTEGER, is_ignored INTEGER, is_stub INTEGER, verified INTEGER, user_type INTEGER,
  user_permission_level INTEGER, is_user_admin INTEGER, is_user_removed INTEGER, description TEXT,
  photo_url TEXT, photo_timestamp INTEGER);
CREATE TABLE messagesTable (_id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT, partner_jid TEXT, was_me INTEGER,
  read_state INTEGER, uid TEXT, timestamp INTEGER, bin_id TEXT, length INTEGER, sys_msg TEXT, stat_msg TEXT,
  content_id TEXT, app_id TEXT);
"""

Q = "quillam_x1y@talk.kik.test"
G = "1100200300400_g@groups.kik.test"


def main() -> None:
    contacts = [
        dict(jid=Q, display_name="✦ Quilla M", user_name="quillam", local_name=None, is_group=0, group_size=0,
             in_roster=1, is_blocked=0, is_ignored=0, is_stub=0, verified=0, user_type=0,
             user_permission_level=0, is_user_admin=0, is_user_removed=0,
             photo_url="https://profilepics.example.com/quillam", photo_timestamp=unix_ms(1, 20, 10)),
        dict(jid=G, display_name="✦ Lantern Club", user_name=None, is_group=1, group_size=3,
             group_hashtag="#lanternclub", in_roster=1, is_blocked=0, is_ignored=0, is_stub=0, verified=0,
             user_type=0, user_permission_level=1, is_user_admin=1, is_user_removed=0, photo_timestamp=0),
    ]
    msgs = [
        dict(body="hey, you around?", partner_jid=Q, was_me=0, read_state=500, uid="k-1",
             timestamp=unix_ms(10, 15, 21, 0, 0), bin_id=Q, length=16),
        dict(body="yep, what's up", partner_jid=Q, was_me=1, read_state=400, uid="k-2",
             timestamp=unix_ms(10, 15, 21, 1, 0), bin_id=Q, length=14),
        dict(body=None, partner_jid=G, was_me=0, read_state=500, uid="k-3", timestamp=unix_ms(10, 16, 8, 0, 0),
             bin_id=G, length=0, stat_msg="\u2192 joined the group"),
        dict(body="welcome!", partner_jid=G, was_me=1, read_state=400, uid="k-4",
             timestamp=unix_ms(10, 16, 8, 1, 0), bin_id=G, length=8, content_id="c0ffee00-0000-4000-8000-000000000001",
             app_id="com.kik.ext.gallery"),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {"KIKcontactsTable": contacts, "messagesTable": msgs})])


if __name__ == "__main__":
    main()
