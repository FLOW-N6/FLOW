"""Discord (iOS) fixture: a cached API response in Library/Caches/com.hammerandchisel.discord/fsCachedData/<uuid>,
a JSON array of message objects with the keys read by iLEAPP scripts/artifacts/discordChats.py (MIT)."""

from seedlib import UUID1, json_file

PACKAGES = ["com.hammerandchisel.discord"]


def generate() -> None:
    chan = "1300000000000000001"
    users = [{"id": "1100000000000000001", "username": "quorvin_z", "global_name": "Quorvin", "bot": False},
             {"id": "1100000000000000002", "username": "ylsabet_m", "global_name": None, "bot": False}]
    msgs = [
        {"id": "1400000000000000003", "channel_id": chan, "type": 19, "content": "Count me in for the raid.", "author": users[0],
         "timestamp": "2026-04-10T20:05:00.000000+00:00", "edited_timestamp": None, "attachments": []},
        {"id": "1400000000000000002", "channel_id": chan, "type": 0, "content": "Map of the dungeon", "author": users[1],
         "timestamp": "2026-04-10T20:01:00.000000+00:00", "edited_timestamp": "2026-04-10T20:02:30.000000+00:00",
         "attachments": [{"id": "1500000000000000001", "filename": "dungeon.png", "width": 800, "height": 600,
                          "proxy_url": "https://media.discordapp.example/attachments/1300000000000000001/1500000000000000001/dungeon.png"}]},
        {"id": "1400000000000000001", "channel_id": chan, "type": 0, "content": "Raid tonight at eight.", "author": users[1],
         "timestamp": "2026-04-10T19:55:00.000000+00:00", "edited_timestamp": None, "attachments": []},
    ]
    json_file("com.hammerandchisel.discord", f"private/var/mobile/Containers/Data/Application/{UUID1}/Library/Caches/"
              "com.hammerandchisel.discord/fsCachedData/00000000-0000-4000-8000-000000000a51", msgs)
