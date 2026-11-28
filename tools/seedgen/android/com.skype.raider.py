"""Seed fixture for com.skype.raider: databases/live*.db.

Tables chatitem, particiapnt (spelled as in the app's schema, see ALEAPP skype.py:100) and person,
reduced to the columns ALEAPP scripts/artifacts/skype.py reads. The exact live*.db file name on a
device is not documented by the source; a neutral name is used. Group ids (real form
19:<id>@thread.skype) use the reserved .test suffix so the PII gate does not read them as e-mail.
All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.skype.raider"
PATH = "data/data/com.skype.raider/databases/live_orrin.db"

SCHEMA = """
CREATE TABLE person (entry_id TEXT PRIMARY KEY, first_name TEXT, last_name TEXT, display_name TEXT, mood TEXT);
CREATE TABLE particiapnt (conversation_id TEXT, person_id TEXT, role INTEGER);
CREATE TABLE chatitem (conversation_link TEXT, person_id TEXT, time INTEGER, duration INTEGER, content TEXT,
  device_gallery_path TEXT, is_sender_me INTEGER, message_type INTEGER, message_id TEXT);
"""


def main() -> None:
    persons = [
        dict(entry_id="8:live.quilla", first_name="Quilla", last_name="Marrowind"),
        dict(entry_id="8:live.borvin", first_name="Borvin", last_name=None),
        dict(entry_id="8:live.anon7", first_name=None, last_name=None),
    ]
    parts = [
        dict(conversation_id="19:lanternclub@thread.skype.test", person_id="8:live.quilla", role=1),
        dict(conversation_id="19:lanternclub@thread.skype.test", person_id="8:live.borvin", role=1),
    ]
    items = [
        dict(conversation_link="8:live.quilla", person_id="8:live.quilla", time=unix_ms(10, 1, 9, 0), duration=None,
             content="Are we still on for Friday?", is_sender_me=0, message_type=1, message_id="m1"),
        dict(conversation_link="8:live.quilla", person_id="8:live.orrin", time=unix_ms(10, 1, 9, 2), duration=None,
             content="Yes, 7 pm.", is_sender_me=1, message_type=1, message_id="m2"),
        dict(conversation_link="19:lanternclub@thread.skype.test", person_id="8:live.borvin", time=unix_ms(10, 2, 14, 0),
             duration=None, content=None, device_gallery_path="/storage/emulated/0/Pictures/Skype/IMG_0001.jpg",
             is_sender_me=0, message_type=2, message_id="m3"),
        dict(conversation_link="8:live.quilla", person_id="8:live.orrin", time=unix_ms(10, 3, 20, 0), duration=312,
             content=None, is_sender_me=1, message_type=3, message_id="m4"),
        dict(conversation_link="8:live.borvin", person_id="8:live.borvin", time=unix_ms(10, 4, 7, 30), duration=45,
             content=None, is_sender_me=0, message_type=3, message_id="m5"),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {"person": persons, "particiapnt": parts, "chatitem": items})])


if __name__ == "__main__":
    main()
