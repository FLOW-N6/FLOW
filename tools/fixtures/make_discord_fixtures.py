#!/usr/bin/env python3
"""Generates a synthetic Discord kv-storage database (com.discord, Android) in the layout observed
on real data: files/kv-storage/@account.<id>/a with the tables meta, kv0, kv_cache0, messages0
(columns a..f, data, generation without types). Every value carries a type prefix byte (0x07 text,
0x08 JSON); messages0.data is thus 0x08 + JSON of the message (keys id, channelId, message.*,
users, members, connectionId). ALEAPP discordChats.py strips non-printable characters before parsing.
The older seed fixture without prefix (tools/seedgen/android/com.discord.py) remains alongside.
Usage: make_discord_fixtures.py <catalog-dir>. All values made up (user quorvin).
"""
import json, sqlite3, sys
from pathlib import Path

PKG = "com.discord"
ME = "300000000000000009"
DB = f"data/data/com.discord/files/kv-storage/@account.{ME}/a"
CH = "310000000000000077"


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    for s in ("", "-wal", "-shm", "-journal"):
        q = Path(str(p) + s)
        if q.exists():
            q.unlink()
    return sqlite3.connect(p)


def author(uid, name, glob=None):
    return {"id": uid, "username": name, "avatar": None, "discriminator": "0", "public_flags": 0, "flags": 0,
            "banner": None, "accent_color": None, "global_name": glob, "avatar_decoration_data": None,
            "banner_color": None, "clan": None}


def msg(mid, ts, who, content, mtype=0, attachments=None, reference=None, edited=None, pinned=False):
    m = {"type": mtype, "content": content, "mentions": [], "mention_roles": [], "attachments": attachments or [],
         "embeds": [], "timestamp": ts, "edited_timestamp": edited, "flags": 0, "components": [], "id": mid,
         "channel_id": CH, "author": who, "pinned": pinned, "mention_everyone": False, "tts": False}
    if reference:
        m["message_reference"] = {"type": 0, "channel_id": CH, "message_id": reference}
        m["position"] = 0
    return {"id": mid, "channelId": CH, "message": m, "members": [], "users": [], "connectionId": 1}


def main():
    cat = Path(sys.argv[1])
    db = fresh(cat / "fixtures" / PKG / "kv-prefixed" / DB)
    db.executescript("""
    CREATE TABLE meta (key primary key, value);
    CREATE TABLE kv0 (a, b, c, d, e, f, data, generation);
    CREATE TABLE kv_cache0 (a, b, c, d, e, f, data, generation);
    CREATE TABLE messages0 (a, b, c, d, e, f, data, generation);
    CREATE UNIQUE INDEX kv0_by_key on kv0 (a, b, c, d, e, f);
    CREATE UNIQUE INDEX kv_cache0_by_key on kv_cache0 (a, b, c, d, e, f);
    CREATE UNIQUE INDEX messages0_by_key on messages0 (a, b, c, d, e, f);
    CREATE INDEX kv0_by_generation on kv0 (generation);
    CREATE INDEX kv_cache0_by_generation on kv_cache0 (generation);
    CREATE INDEX messages0_by_generation on messages0 (generation);
    """)
    db.execute("INSERT INTO meta VALUES (?, ?)", ("generation", b"\x07" + b"330000000000000001"))
    me = author(ME, "quorvin", "Quorvin")
    pal = author("300000000000000010", "lumenkite", "Lumen")
    rows = [
        msg("330000000000000001", "2026-10-18T19:00:00.123000+00:00", pal, "kites at the pier tomorrow?"),
        msg("330000000000000002", "2026-10-18T19:01:30.000000+00:00", me, "yes, bringing the red one",
            reference="330000000000000001"),
        msg("330000000000000003", "2026-10-18T19:03:00.000000+00:00", pal, "", attachments=[{
            "id": "340000000000000001", "filename": "pier.jpg", "size": 51234,
            "url": "https://cdn.example.org/attachments/1/2/pier.jpg",
            "proxy_url": "https://media.example.org/attachments/1/2/pier.jpg", "width": 640, "height": 480,
            "content_type": "image/jpeg"}]),
        msg("330000000000000004", "2026-10-18T19:10:00.000000+00:00", me, "", mtype=3),
        msg("330000000000000005", "2026-10-18T19:12:00.000000+00:00", me, "see you at 9",
            edited="2026-10-18T19:13:00.000000+00:00", pinned=True),
    ]
    for r in rows:
        mid = r["id"].encode()
        db.execute("INSERT INTO messages0 VALUES (?,?,?,?,?,?,?,?)",
                   (b"\x07messages", "", b"\x07" + CH.encode(), b"\x07" + mid, b"\x00", b"\x00",
                    b"\x08" + json.dumps(r).encode("utf-8"), b"\x07" + mid))
    db.commit(); db.close()
    print("wrote", cat / "fixtures" / PKG / "kv-prefixed")


if __name__ == "__main__":
    main()
