"""voicemail.db fixture. Columns as used by iLEAPP voicemail.py (MIT)."""

from seedlib import PHONES, sqlite_db, t, unix

PACKAGES = ["com.apple.voicemail"]

DDL = """
CREATE TABLE voicemail (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, remote_uid INTEGER, date INTEGER, token TEXT, sender TEXT,
  callback_num TEXT, duration INTEGER, expiration INTEGER, trashed_date INTEGER, flags INTEGER, receiver TEXT, uuid TEXT, label TEXT);
CREATE TABLE map (account TEXT, label TEXT);
"""


def generate() -> None:
    # date values are written as Unix seconds in 2026 (iLEAPP reports them raw; epoch not asserted by the description).
    rows = [
        {"ROWID": 1, "remote_uid": 101, "date": unix(t(16, 10, 2, month=4)), "token": "Complete", "sender": PHONES[0], "callback_num": PHONES[0],
         "duration": 23, "expiration": 0, "trashed_date": 0, "flags": 3, "receiver": PHONES[4], "uuid": "00000000-0000-4000-8000-000000000601", "label": "1"},
        {"ROWID": 2, "remote_uid": 102, "date": unix(t(17, 15, 40, month=4)), "token": "Complete", "sender": PHONES[1], "callback_num": PHONES[1],
         "duration": 51, "expiration": 0, "trashed_date": 0, "flags": 67, "receiver": PHONES[4], "uuid": "00000000-0000-4000-8000-000000000602", "label": "1"},
        {"ROWID": 3, "remote_uid": 103, "date": unix(t(18, 8, 5, month=4)), "token": "Complete", "sender": PHONES[2], "callback_num": PHONES[2],
         "duration": 9, "expiration": 0, "trashed_date": unix(t(19, 9, month=4)), "flags": 75, "receiver": PHONES[4],
         "uuid": "00000000-0000-4000-8000-000000000603", "label": "1"},
    ]
    sqlite_db("com.apple.voicemail", "private/var/mobile/Library/Voicemail/voicemail.db", DDL,
              {"voicemail": rows, "map": [{"account": "8999000000000000001", "label": "1"}]})
