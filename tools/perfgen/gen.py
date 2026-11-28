#!/usr/bin/env python3
"""Large synthetic Android image (FFS directory) for load tests of processing and viewer.

    python3 tools/perfgen/gen.py <target-directory> [--scale 1.0] [--seed 7]

With `--scale 1.0` creates about 3.3 M artifacts via the catalog's real description files:

- WhatsApp (`com.whatsapp`): 1.2 M messages in 6,000 chats (direct and group chats, skewed
  distribution), plus receive times (second time field of the timeline), media references (some of them
  as real picture files in the image), 60,000 location messages (map), 20,000 calls, 20,000 contacts.
- Chrome (`com.android.chrome`): 300,000 URLs, 1.5 M visits, 50,000 search terms, 2,000 downloads.
- Example Chat (`com.example.chat`): 200,000 messages in 500 chats.

All contents are made up and deterministic (same seed → same files). The table
schemas come from the catalog's synthetic fixtures (`catalog/fixtures/...`), so that the
queries of the description files apply unchanged.
"""

import argparse
import os
import random
import shutil
import sqlite3
import struct
import sys
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIX = ROOT / "catalog" / "fixtures"

WORDS = (
    "anker berg bohne dach eimer fahrt garten hafen insel jacke kiste lampe mantel nebel "
    "ofen pfad quelle regen sattel tasche ufer vogel wagen zelt brot milch kaffee termin "
    "bahnhof treffen morgen abend heute gestern bald danke bitte gerne okay vielleicht "
    "nordtor proviant seil karte schlüssel paket rechnung wetter konzert kino training"
).split()
DOMAINS = [f"{w}.example" for w in ("news", "shop", "video", "forum", "wiki", "mail", "maps", "bank", "blog", "travel")]
T0_MS = 1_704_067_200_000  # 2024-01-01T00:00:00Z
SPAN_MS = 2 * 365 * 86_400_000


def schema_of(db: Path, tables: list[str]) -> list[str]:
    con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    out = []
    for t in tables:
        row = con.execute("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?", (t,)).fetchone()
        if row is None:
            sys.exit(f"{db}: table {t} missing")
        out.append(row[0])
    con.close()
    return out


def new_db(path: Path, statements: list[str]) -> sqlite3.Connection:
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists():
        path.unlink()
    con = sqlite3.connect(path)
    con.execute("PRAGMA journal_mode = OFF")
    con.execute("PRAGMA synchronous = OFF")
    for s in statements:
        con.execute(s)
    return con


def sentence(r: random.Random, lo: int = 2, hi: int = 14) -> str:
    return " ".join(r.choice(WORDS) for _ in range(r.randint(lo, hi))).capitalize()


def png(width: int, height: int, rgb: tuple[int, int, int]) -> bytes:
    """Small single-colour PNG without dependencies."""
    raw = b"".join(b"\x00" + bytes(rgb) * width for _ in range(height))

    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")


def skewed_sizes(r: random.Random, total: int, parts: int) -> list[int]:
    """Splits `total` skewed into `parts` (few large, many small chats), each part ≥ 1."""
    weights = [1.0 / (i + 1) ** 0.8 * r.uniform(0.5, 1.5) for i in range(parts)]
    s = sum(weights)
    sizes = [max(1, int(total * w / s)) for w in weights]
    sizes[0] += total - sum(sizes)
    r.shuffle(sizes)
    return sizes


def whatsapp(base: Path, r: random.Random, scale: float) -> None:
    src = FIX / "com.whatsapp" / "seed" / "data" / "data" / "com.whatsapp" / "databases"
    dbdir = base / "data" / "data" / "com.whatsapp" / "databases"
    media_dir = base / "data" / "media" / "0" / "Android" / "media" / "com.whatsapp" / "WhatsApp" / "Media" / "WhatsApp Images"
    n_contacts = int(20_000 * scale)
    n_chats = max(10, int(6_000 * scale))
    n_msgs = int(1_200_000 * scale)
    n_files = int(3_000 * scale)

    con = new_db(dbdir / "msgstore.db", schema_of(src / "msgstore.db", ["jid", "chat", "message", "message_media", "message_location", "call_log"]))
    jids = [(i + 1, f"4179{i:07d}", "s.whatsapp.net", None, None, 0, f"4179{i:07d}@s.whatsapp.net") for i in range(n_contacts)]
    groups = int(n_chats * 0.25)
    for g in range(groups):
        jids.append((n_contacts + g + 1, f"120363{g:09d}", "g.us", None, None, 1, f"120363{g:09d}@g.us"))
    con.executemany("INSERT INTO jid VALUES (?,?,?,?,?,?,?)", jids)
    chats = []
    members = {}
    for c in range(n_chats):
        if c < groups:
            jid = n_contacts + c + 1
            subject = f"{r.choice(WORDS).capitalize()} {r.choice(WORDS)} #{c}"
            members[c + 1] = r.sample(range(1, n_contacts + 1), r.randint(3, 25))
        else:
            jid = r.randint(1, n_contacts)
            while any(x[1] == jid for x in chats[-3:]):
                jid = r.randint(1, n_contacts)
            subject = None
            members[c + 1] = [jid]
        chats.append((c + 1, jid, 0, subject, T0_MS + r.randrange(SPAN_MS // 4), None, None, 0, None))
    # jid_row_id is UNIQUE: direct chats with a duplicate contact get a free contact.
    used = set()
    fixed = []
    free = iter(x for x in range(1, n_contacts + 1))
    for ch in chats:
        jid = ch[1]
        if jid in used:
            jid = next(j for j in free if j not in used)
            members[ch[0]] = [jid]
        used.add(jid)
        fixed.append((ch[0], jid) + ch[2:])
    con.executemany("INSERT INTO chat VALUES (?,?,?,?,?,?,?,?,?)", fixed)

    files = []
    media_dir.mkdir(parents=True, exist_ok=True)
    for i in range(n_files):
        name = f"IMG-{20240101 + i // 50:08d}-WA{i:05d}.png"
        data = png(48, 32, (r.randrange(256), r.randrange(256), r.randrange(256)))
        (media_dir / name).write_bytes(data)
        files.append((f"Media/WhatsApp Images/{name}", len(data)))

    sizes = skewed_sizes(r, n_msgs, n_chats)
    msg_id = 0
    batch, media, locs = [], [], []
    for chat_id, size in enumerate(sizes, start=1):
        t = T0_MS + r.randrange(SPAN_MS // 2)
        step = max(1_000, (T0_MS + SPAN_MS - t) // max(size, 1))
        for _ in range(size):
            msg_id += 1
            t += r.randrange(1, 2 * step)
            from_me = 1 if r.random() < 0.4 else 0
            sender = None if from_me else r.choice(members[chat_id])
            kind = 0
            text = sentence(r)
            roll = r.random()
            if roll < 0.03:
                kind = 1
                text = None
                if r.random() < 0.3 and files:
                    path, size_b = files[r.randrange(len(files))]
                else:
                    path, size_b = f"Media/WhatsApp Images/IMG-{20240101 + msg_id % 700:08d}-WA9{msg_id:06d}.jpg", r.randint(20_000, 900_000)
                media.append((msg_id, chat_id, path, size_b, "image/jpeg", None, None, None))
            elif roll < 0.03 + 0.05 * scale and len(locs) < int(60_000 * scale):
                kind = 5
                text = None
                lat, lon = 46.0 + r.random() * 2, 6.5 + r.random() * 3.5
                live = r.random() < 0.2
                locs.append((msg_id, chat_id, lat, lon, None, None, None, 900 if live else None, None,
                             lat + 0.01 if live else None, lon + 0.01 if live else None, t + 900_000 if live else 0, None))
            received = 0 if from_me else t + r.randrange(200, 8_000)
            batch.append((msg_id, chat_id, from_me, f"3EB0{msg_id:012X}", sender, 13, 0, None, None, t, received, None, kind, text, 0, None, msg_id))
            if len(batch) >= 50_000:
                con.executemany("INSERT INTO message VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)", batch)
                batch.clear()
    con.executemany("INSERT INTO message VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)", batch)
    con.executemany("INSERT INTO message_media VALUES (?,?,?,?,?,?,?,?)", media)
    con.executemany("INSERT INTO message_location VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)", locs)
    calls = [(i + 1, r.randint(1, n_contacts), r.randint(0, 1), f"call-{i}", i, T0_MS + r.randrange(SPAN_MS), r.randint(0, 1), r.randint(0, 3600), r.randint(0, 5), r.randint(0, 10**7), 0, 0, 0, None) for i in range(int(20_000 * scale))]
    con.executemany("INSERT INTO call_log VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)", calls)
    con.commit()
    con.close()

    wa = new_db(dbdir / "wa.db", schema_of(src / "wa.db", ["wa_contacts"]))
    rows = []
    for i in range(n_contacts):
        given, family = r.choice(WORDS).capitalize(), r.choice(WORDS).capitalize()
        rows.append((i + 1, f"4179{i:07d}@s.whatsapp.net", 1, sentence(r, 1, 4), T0_MS + r.randrange(SPAN_MS), f"+4179{i:07d}", i, f"{given} {family}", 2, None, 0, None, None, None, given, family, None, f"{given} {family}", None, None, None))
    wa.executemany("INSERT INTO wa_contacts VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)", rows)
    wa.commit()
    wa.close()


def chrome(base: Path, r: random.Random, scale: float) -> None:
    src = FIX / "com.android.chrome" / "seed" / "data" / "data" / "com.android.chrome" / "app_chrome" / "Default" / "History"
    dst = base / "data" / "data" / "com.android.chrome" / "app_chrome" / "Default" / "History"
    con = new_db(dst, schema_of(src, ["meta", "urls", "visits", "keyword_search_terms", "downloads"]))
    webkit = lambda ms: (ms + 11_644_473_600_000) * 1000  # noqa: E731
    n_urls = int(300_000 * scale)
    n_visits = int(1_500_000 * scale)
    urls = []
    for i in range(n_urls):
        dom = r.choice(DOMAINS)
        urls.append((i + 1, f"https://{dom}/{r.choice(WORDS)}/{i}", sentence(r, 1, 6), 0, r.randint(0, 3), 0, 0))
    visits = []
    counts = [0] * n_urls
    last = [0] * n_urls
    t = T0_MS
    step = SPAN_MS // max(n_visits, 1)
    for v in range(n_visits):
        t += r.randrange(1, 2 * step)
        u = min(n_urls - 1, int(r.paretovariate(1.2)) - 1 + r.randrange(n_urls) // 7) if r.random() < 0.5 else r.randrange(n_urls)
        counts[u] += 1
        last[u] = t
        visits.append((v + 1, u + 1, webkit(t), v if v and r.random() < 0.5 else 0, r.choice([0, 1, 805306368, 838860801]), 0, r.randint(0, 10**8)))
        if len(visits) >= 100_000:
            con.executemany("INSERT INTO visits VALUES (?,?,?,?,?,?,?)", visits)
            visits.clear()
    con.executemany("INSERT INTO visits VALUES (?,?,?,?,?,?,?)", visits)
    con.executemany(
        "INSERT INTO urls VALUES (?,?,?,?,?,?,?)",
        [(u[0], u[1], u[2], counts[i], u[4], webkit(last[i] or T0_MS), u[6]) for i, u in enumerate(urls)],
    )
    terms = [(1, r.randint(1, n_urls), w.lower(), w) for w in (sentence(r, 1, 4) for _ in range(int(50_000 * scale)))]
    con.executemany("INSERT INTO keyword_search_terms VALUES (?,?,?,?)", terms)
    dl = []
    for i in range(int(2_000 * scale)):
        p = f"/storage/emulated/0/Download/{r.choice(WORDS)}-{i}.pdf"
        st = webkit(T0_MS + r.randrange(SPAN_MS))
        dl.append((i + 1, f"guid-{i}", p, p, st, 1000, 1000, 1, 0, 0, b"", st + 5_000_000, 0, st, 0, "", "", "", "", "GET", "", "", "", "", "application/pdf", "application/pdf"))
    con.executemany("INSERT INTO downloads VALUES (" + ",".join("?" * 26) + ")", dl)
    con.commit()
    con.close()


def example_chat(base: Path, r: random.Random, scale: float) -> None:
    src = FIX / "com.example.chat" / "14.3.2" / "data" / "data" / "com.example.chat" / "databases" / "msgstore.db"
    dst = base / "data" / "data" / "com.example.chat" / "databases" / "msgstore.db"
    con = new_db(dst, schema_of(src, ["chats", "messages"]))
    n_chats = max(5, int(500 * scale))
    con.executemany("INSERT INTO chats VALUES (?,?)", [(i + 1, f"{r.choice(WORDS).capitalize()} {i}") for i in range(n_chats)])
    rows = []
    mid = 0
    for chat_id, size in enumerate(skewed_sizes(r, int(200_000 * scale), n_chats), start=1):
        t = T0_MS + r.randrange(SPAN_MS // 2)
        for _ in range(size):
            mid += 1
            t += r.randrange(1_000, 4_000_000)
            rows.append((mid, chat_id, t, f"user{r.randrange(400)}@chat.example", sentence(r), None, 0))
    con.executemany("INSERT INTO messages VALUES (?,?,?,?,?,?,?)", rows)
    con.commit()
    con.close()


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("out", type=Path)
    ap.add_argument("--scale", type=float, default=1.0)
    ap.add_argument("--seed", type=int, default=7)
    a = ap.parse_args()
    if a.out.exists():
        shutil.rmtree(a.out)
    a.out.mkdir(parents=True)
    for name, f in (("whatsapp", whatsapp), ("chrome", chrome), ("example-chat", example_chat)):
        print(f"{name} …", flush=True)
        f(a.out, random.Random(f"{a.seed}-{name}"), a.scale)
    total = sum(p.stat().st_size for p in a.out.rglob("*") if p.is_file())
    print(f"done: {a.out} ({total / 1e6:.0f} MB)")


if __name__ == "__main__":
    os.umask(0o022)
    main()
