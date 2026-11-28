"""Seed fixtures for com.snapchat.android: arroyo.db, main.db, memories.db.

Tables/columns as read by ALEAPP scripts/artifacts/snapchat.py plus a few realistic extra columns.
message_content is a minimal protobuf with the text at field path 4.4.2.1 (the path ALEAPP reads,
snapchat.py:1054). All values synthetic.

Also (described from the plain SQLite schemas of the Android app, not from ALEAPP):
simple_db_helper.db (PlaybackSnapView + DiscoverStorySnap: viewed Discover/Spotlight snaps) and
files/valdi_cache/sqlite/<uuid>/turn_db (Turn + TurnEvent: last send/receive/view per conversation).
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.snapchat.android"
BASE = "data/data/com.snapchat.android/databases"

ARROYO_SCHEMA = """
CREATE TABLE conversation (client_conversation_id TEXT PRIMARY KEY, conversation_metadata BLOB,
  creation_timestamp INTEGER, tombstoned_at_timestamp INTEGER, send_state_type TEXT, version INTEGER);
CREATE TABLE feed_entry (client_conversation_id TEXT PRIMARY KEY, last_updated_timestamp INTEGER,
  display_timestamp INTEGER, streak_expiration_timestamp_ms INTEGER, conversation_title TEXT,
  conversation_type INTEGER, streak_count INTEGER, feedItemCreator TEXT, last_chat_sender TEXT, tombstoned INTEGER);
CREATE TABLE conversation_message (client_conversation_id TEXT NOT NULL, client_message_id INTEGER NOT NULL,
  server_message_id INTEGER, message_content BLOB, sender_id TEXT, creation_timestamp INTEGER,
  read_timestamp INTEGER, content_type INTEGER, message_state_type TEXT, is_saved INTEGER,
  is_viewed_by_user INTEGER, created_on_device INTEGER, remote_media_count INTEGER, replies_count INTEGER,
  quoted_server_message_id INTEGER, PRIMARY KEY (client_conversation_id, client_message_id));
"""

MAIN_SCHEMA = """
CREATE TABLE Friend (_id INTEGER PRIMARY KEY AUTOINCREMENT, userId TEXT, username TEXT, displayName TEXT,
  phone TEXT, birthday TEXT, addedTimestamp INTEGER, reverseAddedTimestamp INTEGER, friendLinkType INTEGER,
  streakLength INTEGER);
"""

MEMORIES_SCHEMA = """
CREATE TABLE memories_entry (_id TEXT PRIMARY KEY, snap_ids BLOB, create_time INTEGER, is_private INTEGER,
  cached_servlet_media_formats BLOB, title TEXT);
"""


def _varint(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | (0x80 if n else 0))
        if not n:
            return bytes(out)


def _ld(field: int, payload: bytes) -> bytes:
    return _varint(field << 3 | 2) + _varint(len(payload)) + payload


def text_content(text: str) -> bytes:
    return _ld(4, _ld(4, _ld(2, _ld(1, text.encode("utf-8")))))


C1 = "6f1d2a40-0000-4000-8000-000000000001"
C2 = "6f1d2a40-0000-4000-8000-000000000002"
ME = "a1b2c3d4-0000-4000-8000-0000000000aa"
U1 = "a1b2c3d4-0000-4000-8000-0000000000b1"
U2 = "a1b2c3d4-0000-4000-8000-0000000000b2"

SIMPLE_SCHEMA = """
CREATE TABLE PlaybackSnapView(_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT, type INTEGER NOT NULL,
  snapId TEXT NOT NULL, viewStartTimestampMillis INTEGER NOT NULL, viewDurationMillis INTEGER,
  snapExpirationTimestampMillis INTEGER NOT NULL DEFAULT 0, storyId TEXT, isFullyViewed INTEGER DEFAULT 0 NOT NULL,
  UNIQUE (snapId, storyId));
CREATE TABLE DiscoverStorySnap (_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT, storyId TEXT NOT NULL,
  storyRowId INTEGER NOT NULL, rawSnapId TEXT NOT NULL, creationTimestampMs INTEGER NOT NULL,
  expirationTimestampMs INTEGER NOT NULL, title TEXT, mediaType INTEGER NOT NULL, mediaUrl TEXT,
  duration INTEGER NOT NULL, featureType INTEGER NOT NULL, displayName TEXT, timestamp INTEGER NOT NULL DEFAULT 0,
  creatorUserId TEXT DEFAULT NULL, UNIQUE (rawSnapId, featureType, storyId));
"""

TURN_SCHEMA = """
CREATE TABLE Turn (_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT, conversationId TEXT NOT NULL UNIQUE,
  lastUpdatedAt INTEGER NOT NULL, secondToLastUpdatedAt INTEGER);
CREATE TABLE TurnEvent (_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT, turnId INTEGER NOT NULL, type TEXT NOT NULL,
  updatedAt INTEGER NOT NULL, FOREIGN KEY(turnId) REFERENCES Turn(_id) ON DELETE CASCADE, UNIQUE(type, turnId));
"""


def extra_fixtures() -> list:
    views = [
        dict(_id=3, type=2, snapId="SNAP_spotlight_0003", viewStartTimestampMillis=unix_ms(9, 20, 21, 5, 0),
             viewDurationMillis=7400, snapExpirationTimestampMillis=unix_ms(12, 20), storyId="11::story-aa01::1",
             isFullyViewed=1),
        dict(_id=4, type=2, snapId="SNAP_spotlight_0004", viewStartTimestampMillis=unix_ms(9, 20, 21, 5, 9),
             viewDurationMillis=1200, snapExpirationTimestampMillis=0, storyId=None, isFullyViewed=0),
    ]
    story_snaps = [
        dict(_id=50, storyId="11::story-aa01::1", storyRowId=7, rawSnapId="SNAP_spotlight_0003",
             creationTimestampMs=unix_ms(9, 18, 10), expirationTimestampMs=unix_ms(12, 20), title="Kite festival",
             mediaType=1, mediaUrl="https://media.example.com/s/0003", duration=8, featureType=1,
             displayName="Windy Hollow", timestamp=unix_ms(9, 18, 10), creatorUserId="creator-0001"),
    ]
    turns = [
        dict(_id=5, conversationId="00000000-0000-4000-8000-0000000000c1", lastUpdatedAt=unix_ms(9, 21, 8, 0, 0),
             secondToLastUpdatedAt=unix_ms(9, 20, 22, 0, 0)),
        dict(_id=6, conversationId="00000000-0000-4000-8000-0000000000c2", lastUpdatedAt=unix_ms(9, 22, 9, 30, 0),
             secondToLastUpdatedAt=None),
    ]
    turn_events = [
        dict(_id=9, turnId=5, type="MessageReceive", updatedAt=unix_ms(9, 20, 22, 0, 0)),
        dict(_id=10, turnId=5, type="ViewSend", updatedAt=unix_ms(9, 21, 8, 0, 0)),
        dict(_id=11, turnId=6, type="MessageSend", updatedAt=unix_ms(9, 22, 9, 30, 0)),
    ]
    return [
        sqlite_fixture(PKG, f"{BASE}/simple_db_helper.db", SIMPLE_SCHEMA,
                       {"PlaybackSnapView": views, "DiscoverStorySnap": story_snaps}),
        sqlite_fixture(PKG, "data/data/com.snapchat.android/files/valdi_cache/sqlite/"
                       "00000000-0000-4000-8000-0000000000aa/turn_db", TURN_SCHEMA,
                       {"Turn": turns, "TurnEvent": turn_events}),
    ]


def main() -> None:
    conv = [
        dict(client_conversation_id=C1, conversation_metadata=b"\x1a\x00", creation_timestamp=unix_ms(9, 1, 8),
             tombstoned_at_timestamp=0, send_state_type="SENT", version=3),
        dict(client_conversation_id=C2, conversation_metadata=b"\x1a\x00", creation_timestamp=unix_ms(9, 2, 8),
             tombstoned_at_timestamp=0, send_state_type="SENT", version=5),
    ]
    feed = [
        dict(client_conversation_id=C1, last_updated_timestamp=unix_ms(9, 1, 9, 10), display_timestamp=unix_ms(9, 1, 9, 10),
             streak_expiration_timestamp_ms=unix_ms(9, 2, 9, 10), conversation_title=None, conversation_type=0,
             streak_count=4, feedItemCreator=U1, last_chat_sender=ME, tombstoned=0),
        dict(client_conversation_id=C2, last_updated_timestamp=unix_ms(9, 2, 20, 0), display_timestamp=unix_ms(9, 2, 20, 0),
             streak_expiration_timestamp_ms=0, conversation_title="Dune Walkers", conversation_type=1,
             streak_count=0, feedItemCreator=ME, last_chat_sender=U2, tombstoned=0),
    ]
    msgs = [
        dict(client_conversation_id=C1, client_message_id=1, server_message_id=5001,
             message_content=text_content("Snap me the sunset"), sender_id=U1,
             creation_timestamp=unix_ms(9, 1, 9, 0), read_timestamp=unix_ms(9, 1, 9, 2), content_type=1,
             message_state_type="COMMITTED", is_saved=0, is_viewed_by_user=1, created_on_device=0,
             remote_media_count=0, replies_count=0, quoted_server_message_id=0),
        dict(client_conversation_id=C1, client_message_id=2, server_message_id=5002,
             message_content=text_content("On it"), sender_id=ME,
             creation_timestamp=unix_ms(9, 1, 9, 10), read_timestamp=0, content_type=1,
             message_state_type="COMMITTED", is_saved=1, is_viewed_by_user=1, created_on_device=1,
             remote_media_count=0, replies_count=0, quoted_server_message_id=5001),
        dict(client_conversation_id=C2, client_message_id=1, server_message_id=6001,
             message_content=b"\x22\x02\x08\x01", sender_id=U2,
             creation_timestamp=unix_ms(9, 2, 20, 0), read_timestamp=unix_ms(9, 2, 20, 5), content_type=2,
             message_state_type="COMMITTED", is_saved=0, is_viewed_by_user=1, created_on_device=0,
             remote_media_count=1, replies_count=0, quoted_server_message_id=0),
    ]
    friends = [
        dict(userId=ME, username="orrin_v", displayName="Orrin Vasselby", addedTimestamp=0, reverseAddedTimestamp=0,
             friendLinkType=0),
        dict(userId=U1, username="quilla_m", displayName="Quilla Marrowind", phone="+99912345601",
             birthday="03-14", addedTimestamp=unix_ms(2, 10, 15), reverseAddedTimestamp=unix_ms(2, 10, 16),
             friendLinkType=0),
        dict(userId=U2, username="borvin_t", displayName="Borvin Taleck", phone=None, birthday=None,
             addedTimestamp=unix_ms(3, 5, 11), reverseAddedTimestamp=0, friendLinkType=1),
    ]
    memories = [
        dict(_id="mem-0001", snap_ids=b"\x00" * 28 + b"\x09\x00\x00\x00snap-0001", create_time=unix_ms(9, 3, 17),
             is_private=0, cached_servlet_media_formats=None),
        dict(_id="mem-0002", snap_ids=b"\x00" * 28 + b"\x09\x00\x00\x00snap-0002", create_time=unix_ms(9, 4, 12),
             is_private=1, cached_servlet_media_formats=None),
        dict(_id="mem-0003", snap_ids=b"\x00" * 28 + b"\x09\x00\x00\x00snap-0003", create_time=unix_ms(9, 5, 7),
             is_private=0, cached_servlet_media_formats=None),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/arroyo.db", ARROYO_SCHEMA,
                       {"conversation": conv, "feed_entry": feed, "conversation_message": msgs}),
        sqlite_fixture(PKG, f"{BASE}/main.db", MAIN_SCHEMA, {"Friend": friends}),
        sqlite_fixture(PKG, f"{BASE}/memories.db", MEMORIES_SCHEMA, {"memories_entry": memories}),
        *extra_fixtures(),
    ])


if __name__ == "__main__":
    main()
