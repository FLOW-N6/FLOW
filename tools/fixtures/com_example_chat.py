#!/usr/bin/env python3
"""Generates the synthetic reference fixture for android/com.example.chat/* (deterministic).

All values are made up and pass the PII gate (fantasy names, +999, example.org).
Run from the repo root: python3 tools/fixtures/com_example_chat.py
"""
import os
import sqlite3
import struct
import zlib

ROOT = "catalog/fixtures/com.example.chat/14.3.2"
DB = f"{ROOT}/data/data/com.example.chat/databases/msgstore.db"
MEDIA = f"{ROOT}/data/data/com.example.chat/files/Media"

CHATS = [(1, "Bergtour Planung"), (2, "Zorbak Quell")]
MESSAGES = [
    # id, chat, ts (unix ms), sender, body, media
    (101, 1, 1792504992000, "zorbak@chat.example.org", "hallo", None),
    (102, 1, 1792505052000, "quillon@chat.example.org", "Treffpunkt um 7?", None),
    (103, 1, 1792505112500, "zorbak@chat.example.org", "passt, bis morgen", "Media/IMG-0001.png"),
    (104, 2, 1792591392000, "quillon@chat.example.org", "Foto vom Gipfel", "Media/IMG-0002.png"),
    (105, 2, 1792591452000, "+999 5550 1234", None, None),
]


def png(w, h, seed):
    """A small, valid PNG without external libraries."""
    raw = b"".join(b"\x00" + bytes(c for x in range(w) for c in ((x * seed + y * 7) % 256, (y * seed) % 256, (x + y) % 256)) for y in range(h))

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def main():
    os.makedirs(os.path.dirname(DB), exist_ok=True)
    os.makedirs(MEDIA, exist_ok=True)
    if os.path.exists(DB):
        os.remove(DB)
    con = sqlite3.connect(DB)
    con.executescript(
        """
        PRAGMA page_size = 4096;
        CREATE TABLE chats (id INTEGER PRIMARY KEY, subject TEXT);
        CREATE TABLE messages (id INTEGER PRIMARY KEY, chat_id INTEGER REFERENCES chats(id), ts INTEGER NOT NULL,
                               sender_jid TEXT, body TEXT, media_path TEXT, status INTEGER DEFAULT 0);
        CREATE INDEX messages_chat ON messages(chat_id, ts);
        """
    )
    con.executemany("INSERT INTO chats VALUES (?, ?)", CHATS)
    con.executemany("INSERT INTO messages(id, chat_id, ts, sender_jid, body, media_path) VALUES (?,?,?,?,?,?)", MESSAGES)
    con.commit()
    con.execute("VACUUM")
    con.close()
    for i, seed in ((1, 3), (2, 11)):
        with open(f"{MEDIA}/IMG-000{i}.png", "wb") as f:
            f.write(png(48, 32, seed))


if __name__ == "__main__":
    main()
