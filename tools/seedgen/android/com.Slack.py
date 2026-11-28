"""Seed fixture for com.Slack: databases/org_<team id>.

Tables messages, conversation and users reduced to the columns ALEAPP scripts/artifacts/slack.py
reads; message_json carries text/edited/reactions. ts is text seconds with a fraction.
A small integer column follows profile_email so the PII gate does not join the address with
the next text cell. All values synthetic.
"""

import json

from _common import report, sqlite_fixture, unix_s

PKG = "com.Slack"
PATH = "data/data/com.Slack/databases/org_T0000TEST1"

SCHEMA = """
CREATE TABLE users (id TEXT PRIMARY KEY, team_id TEXT, name TEXT, profile_real_name TEXT, profile_phone TEXT,
  profile_email TEXT, profile_fields_count INTEGER, profile_title TEXT, tz TEXT, tz_label TEXT, is_admin INTEGER, is_owner INTEGER,
  is_primary_owner INTEGER, is_bot INTEGER, is_restricted INTEGER, deleted INTEGER, is_suspended INTEGER,
  updated INTEGER);
CREATE TABLE conversation (conversation_id TEXT PRIMARY KEY, name_or_user TEXT, type TEXT, is_member INTEGER,
  is_open INTEGER, is_starred INTEGER, lastRead TEXT, latest TEXT);
CREATE TABLE messages (_id INTEGER PRIMARY KEY AUTOINCREMENT, ts TEXT, channel_id TEXT, user_id TEXT, subtype TEXT,
  thread_ts TEXT, message_json TEXT);
"""


def ts(*a, frac="000100"):
    return f"{unix_s(*a)}.{frac}"


def main() -> None:
    users = [
        dict(id="U0000TEST1", team_id="T0000TEST1", name="orrin", profile_real_name="Orrin Vasselby",
             profile_phone="+99912340000", profile_email="orrin@example.com", profile_fields_count=4, profile_title="Harbourmaster",
             tz="Etc/UTC", tz_label="UTC", is_admin=1, is_owner=1, is_primary_owner=1, is_bot=0, is_restricted=0,
             deleted=0, is_suspended=0, updated=unix_s(10, 1)),
        dict(id="U0000TEST2", team_id="T0000TEST1", name="quilla", profile_real_name="Quilla Marrowind",
             profile_phone="+99912345601", profile_email="quilla@example.com", profile_fields_count=3, profile_title="Rigger",
             tz="Etc/UTC", tz_label="UTC", is_admin=0, is_owner=0, is_primary_owner=0, is_bot=0, is_restricted=0,
             deleted=0, is_suspended=0, updated=unix_s(10, 2)),
    ]
    convs = [
        dict(conversation_id="C0000TEST1", name_or_user="dock-crew", type="channel", is_member=1, is_open=1),
        dict(conversation_id="D0000TEST1", name_or_user="U0000TEST2", type="im", is_member=1, is_open=1),
    ]
    msgs = [
        dict(ts=ts(10, 25, 9, 0), channel_id="C0000TEST1", user_id="U0000TEST2", subtype=None, thread_ts=None,
             message_json=json.dumps({"type": "message", "text": "Crane B is back online", "reactions": [
                 {"name": "tada", "count": 2}]})),
        dict(ts=ts(10, 25, 9, 5, frac="000200"), channel_id="C0000TEST1", user_id="U0000TEST1", subtype=None,
             thread_ts=ts(10, 25, 9, 0), message_json=json.dumps({"type": "message", "text": "Great news",
                                                                  "edited": {"user": "U0000TEST1"}})),
        dict(ts=ts(10, 26, 14, 30), channel_id="D0000TEST1", user_id="U0000TEST2", subtype=None, thread_ts=None,
             message_json=json.dumps({"type": "message", "text": "Can you sign the manifest?"})),
        dict(ts=ts(10, 26, 14, 31), channel_id="C0000TEST1", user_id="U0000TEST2", subtype="channel_join",
             thread_ts=None, message_json=json.dumps({"type": "message", "subtype": "channel_join",
                                                      "text": "joined the channel"})),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {"users": users, "conversation": convs, "messages": msgs})])


if __name__ == "__main__":
    main()
