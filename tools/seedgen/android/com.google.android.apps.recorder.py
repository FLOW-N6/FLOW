"""Seed fixtures for com.google.android.apps.recorder (Google Recorder): databases/recording_database.

Room schema of the Android app (recording_meta, recent_search, label_meta), reduced to the columns the
description reads plus a few realistic extras, and a tiny stand-in audio file under files/recordings/
(an MP4 'ftyp' header only, not playable). All values synthetic.
"""

import json
import struct

from _common import bytes_fixture, report, sqlite_fixture, unix_ms

PKG = "com.google.android.apps.recorder"
APP = "data/data/com.google.android.apps.recorder"
DB = f"{APP}/databases/recording_database"

SCHEMA = """
CREATE TABLE `label_meta` (`label_id` TEXT NOT NULL, `account` TEXT NOT NULL DEFAULT 'RECORDER_DEFAULT_ACCOUNT',
  `type` INTEGER NOT NULL, `name` TEXT, `created_time` INTEGER NOT NULL, PRIMARY KEY(`label_id`, `account`));
CREATE TABLE `recording_meta` (`uuid` TEXT NOT NULL, `account` TEXT DEFAULT 'RECORDER_DEFAULT_ACCOUNT',
  `title` TEXT NOT NULL, `loc_lat` REAL, `loc_lng` REAL, `loc_name` TEXT, `loc_place_id` TEXT,
  `created_time` INTEGER NOT NULL, `duration` INTEGER NOT NULL, `file_path` TEXT NOT NULL,
  `recording_config` TEXT NOT NULL, `recording_state` INTEGER NOT NULL, `transcription_tags` BLOB,
  `transcription_sections` BLOB, `audio_tags` BLOB, `file_token` TEXT, `parent_uuid` TEXT, `share_link` TEXT,
  `backup_format` INTEGER NOT NULL, `share_state` INTEGER, `producer_type` INTEGER NOT NULL, `speakers` BLOB,
  `recording_labels` BLOB, PRIMARY KEY(`uuid`));
CREATE TABLE `recent_search` (`query` TEXT NOT NULL, `last_access_time` INTEGER NOT NULL,
  `account_name` TEXT NOT NULL DEFAULT 'RECORDER_DEFAULT_ACCOUNT', PRIMARY KEY(`query`));
"""

U1 = "00000000-0000-4000-8000-00000000f001"
U2 = "00000000-0000-4000-8000-00000000f002"


def m4a_stub() -> bytes:
    body = b"M4A " + struct.pack(">I", 0) + b"M4A mp42isom"
    return struct.pack(">I", 8 + len(body)) + b"ftyp" + body


def main() -> None:
    config = json.dumps({"bitrate": 128000, "channel-count": 1, "mime": "audio/mp4a-latm", "sample-rate": 48000})
    rows = [
        dict(uuid=U1, account="tamsin.vale@example.org", title="Workshop notes", loc_lat=0.5123, loc_lng=0.2456,
             loc_name="Lantern Hall, Brightmoor", loc_place_id=None, created_time=unix_ms(4, 12, 15, 26, 26),
             duration=44700, file_path=f"/data/user/0/{PKG}/files/recordings/{U1}.m4a", recording_config=config,
             recording_state=3, transcription_tags=b"", transcription_sections=b"", backup_format=5, share_state=0,
             producer_type=1),
        dict(uuid=U2, account="RECORDER_DEFAULT_ACCOUNT", title="Voice memo 2", loc_lat=None, loc_lng=None,
             loc_name=None, created_time=unix_ms(4, 13, 8, 0, 0), duration=5120,
             file_path=f"/data/user/0/{PKG}/files/recordings/{U2}.m4a", recording_config=config,
             recording_state=1, backup_format=5, share_state=None, producer_type=1,
             share_link="https://recorder.example.com/s/abc"),
    ]
    report([
        sqlite_fixture(PKG, DB, SCHEMA, {"recording_meta": rows}),
        bytes_fixture(PKG, f"{APP}/files/recordings/{U1}.m4a", m4a_stub()),
    ])


if __name__ == "__main__":
    main()
