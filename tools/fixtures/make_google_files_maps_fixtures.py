#!/usr/bin/env python3
"""Synthetic fixtures for Android user dictionary, Google DocumentsUI ("Files" picker), Files by Google
and Google Maps (saved places, recent search history). Tables use the column layout observed in real
databases (DocumentsUI lastAccess.db user_version 6 / search_history.db user_version 1, Files by Google
files_master_database user_version 104-107, gmm_myplaces.db user_version 5, user_dict.db user_version 2).
The DocumentsUI `stack` blob and the Maps `.cs` file follow the observed binary layout with invented
content. Usage: make_google_files_maps_fixtures.py <catalog-dir>. All values invented (user quorvin,
example.org, coordinates inside 0..1).
"""
import json, sqlite3, struct, sys
from datetime import datetime, timezone
from pathlib import Path


def ms(iso):
    return int(datetime.fromisoformat(iso).replace(tzinfo=timezone.utc).timestamp() * 1000)


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    for suffix in ("", "-wal", "-shm", "-journal"):
        q = Path(str(p) + suffix)
        if q.exists():
            q.unlink()
    db = sqlite3.connect(p)
    db.execute("CREATE TABLE android_metadata (locale TEXT)")
    db.execute("INSERT INTO android_metadata VALUES ('en_US')")
    return db


def write_truth(cat, pkg, version, rows):
    td = cat / "truth" / pkg / version
    td.mkdir(parents=True, exist_ok=True)
    with (td / "truth.jsonl").open("w") as f:
        for r in rows:
            f.write(json.dumps(dict(r, origin="synthesized"), ensure_ascii=False) + "\n")
    print("wrote", td / "truth.jsonl")


# --- protobuf (wire format) ------------------------------------------------------------------
def varint(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def pb(*fields):
    """fields: (number, value); int -> varint, float -> double, str/bytes -> length-delimited."""
    out = bytearray()
    for num, val in fields:
        if isinstance(val, bool) or isinstance(val, int):
            out += varint(num << 3 | 0) + varint(val)
        elif isinstance(val, float):
            out += varint(num << 3 | 1) + struct.pack("<d", val)
        else:
            data = val.encode() if isinstance(val, str) else val
            out += varint(num << 3 | 2) + varint(len(data)) + data
    return bytes(out)


# --- DocumentsUI DocumentStack (DataOutputStream, big endian) --------------------------------
def nstr(s):
    if s is None:
        return b"\x00"
    b = s.encode()
    return b"\x01" + struct.pack(">H", len(b)) + b


def root_info(authority, root_id, title, document_id):
    return (struct.pack(">iii", 4, 1, 0)
            + nstr("android:query-arg-display-name\nandroid:query-arg-mime-types")
            + nstr(authority) + nstr(root_id) + struct.pack(">ii", 0x1B, 0)
            + nstr(title) + b"\x00" + nstr(document_id)
            + struct.pack(">q", -1) + b"\x00")


def doc_info(authority, doc_id, display_name, modified_ms):
    return (struct.pack(">iii", 3, 1, 0)
            + nstr(authority) + nstr(doc_id) + nstr("vnd.android.document/directory") + nstr(display_name)
            + struct.pack(">qi", modified_ms, 0xC14C) + b"\x00" + struct.pack(">qi", 0, 0))


def stack(root, docs):
    return struct.pack(">i", 2) + b"\x01" + root + struct.pack(">i", len(docs)) + b"".join(docs) + b"\x00\x00\x00\x01"


def main():
    cat = Path(sys.argv[1])
    fx = cat / "fixtures"

    # --- user dictionary -------------------------------------------------------------------
    pkg = "com.android.providers.userdictionary"
    db = fresh(fx / pkg / "synth/data/data" / pkg / "databases/user_dict.db")
    db.execute("CREATE TABLE words (_id INTEGER PRIMARY KEY,word TEXT,frequency INTEGER,locale TEXT,"
               "appid INTEGER,shortcut TEXT)")
    db.executemany("INSERT INTO words VALUES (?,?,?,?,?,?)", [
        (1, "quorvinish", 250, "en_US", 0, "qv"),
        (2, "Kitebrook", 128, "de_CH", 0, None),
        (3, "harbourlight", 255, None, 0, "hl"),
    ])
    db.commit(); db.close()
    write_truth(cat, pkg, "synth", [
        {"artifact": "android/com.android.providers.userdictionary/user_dictionary", "match": {"word": "quorvinish"},
         "expect": {"id": 1, "frequency": 250, "locale": "en_US", "app_id": 0, "shortcut": "qv"}},
        {"artifact": "android/com.android.providers.userdictionary/user_dictionary", "match": {"word": "Kitebrook"},
         "expect": {"id": 2, "locale": "de_CH", "shortcut": None}},
        {"artifact": "android/com.android.providers.userdictionary/user_dictionary", "match": {"word": "harbourlight"},
         "expect": {"id": 3, "locale": None}},
    ])

    # --- DocumentsUI -----------------------------------------------------------------------
    pkg = "com.google.android.documentsui"
    base = fx / pkg / "seed/data/data" / pkg / "databases"
    db = fresh(base / "search_history.db")
    db.execute("CREATE TABLE search_history (keyword TEXT NOT NULL, last_updated_time INTEGER)")
    db.executemany("INSERT INTO search_history VALUES (?,?)", [
        ("kite plan", ms("2026-10-19T08:12:00")),
        ("harbour invoice", ms("2026-10-20T17:45:30")),
    ])
    db.commit(); db.close()
    db = fresh(base / "lastAccess.db")
    db.execute("CREATE TABLE lastAccessed (package_name TEXT NOT NULL PRIMARY KEY, stack BLOB, "
               "timestamp INTEGER, external INTEGER NOT NULL)")
    ext = "com.android.externalstorage.documents"
    st1 = stack(root_info(ext, "primary", "Test Phone", "primary:"), [
        doc_info(ext, "primary:", "0", ms("2026-10-01T07:00:00")),
        doc_info(ext, "primary:Download", "Download", ms("2026-10-19T08:00:00")),
        doc_info(ext, "primary:Download/Kites", "Kites", ms("2026-10-19T08:05:00")),
    ])
    dl = "com.android.providers.downloads.documents"
    st2 = stack(root_info(dl, "downloads", "Downloads", "downloads"), [
        doc_info(dl, "downloads", "Downloads", ms("2026-10-20T17:00:00")),
    ])
    db.executemany("INSERT INTO lastAccessed VALUES (?,?,?,?)", [
        ("org.example.kitenotes", st1, ms("2026-10-19T08:06:10"), 0),
        ("org.example.harbourscan", st2, ms("2026-10-20T17:46:00"), 0),
    ])
    db.commit(); db.close()
    write_truth(cat, pkg, "seed", [
        {"artifact": "android/com.google.android.documentsui/search_history", "match": {"keyword": "kite plan"},
         "expect": {"last_updated": "2026-10-19T08:12:00Z"}},
        {"artifact": "android/com.google.android.documentsui/search_history", "match": {"keyword": "harbour invoice"},
         "expect": {"last_updated": "2026-10-20T17:45:30Z"}},
        {"artifact": "android/com.google.android.documentsui/last_accessed", "match": {"package": "org.example.kitenotes"},
         "expect": {"timestamp": "2026-10-19T08:06:10Z", "external": 0,
                    "stack_strings": "android:query-arg-display-name\nandroid:query-arg-mime-types | "
                                     f"{ext} | primary | Test Phone | primary: | {ext} | primary: | "
                                     "vnd.android.document/directory | 0 | "
                                     f"{ext} | primary:Download | vnd.android.document/directory | Download | "
                                     f"{ext} | primary:Download/Kites | vnd.android.document/directory | Kites"}},
        {"artifact": "android/com.google.android.documentsui/last_accessed", "match": {"package": "org.example.harbourscan"},
         "expect": {"timestamp": "2026-10-20T17:46:00Z"}},
    ])

    # --- Files by Google -------------------------------------------------------------------
    pkg = "com.google.android.apps.nbu.files"
    master_ddl = ("CREATE TABLE files_master_table (id INTEGER PRIMARY KEY, media_store_id INTEGER, "
                  "root_path TEXT NOT NULL, root_relative_file_path TEXT NOT NULL, file_name TEXT NOT NULL, "
                  "size INTEGER NOT NULL, file_date_modified_ms INTEGER NOT NULL, storage_location INTEGER NOT NULL, "
                  "mime_type TEXT, media_type INTEGER, uri TEXT NOT NULL, is_hidden INTEGER NOT NULL, title TEXT, "
                  "artist TEXT, album TEXT, parent_folder_name TEXT)")
    master_rows = [
        (4, 1000000071, "/storage/emulated/0", "DCIM/Camera/IMG_20261019_081000.jpg", "IMG_20261019_081000.jpg",
         2483120, ms("2026-10-19T08:10:00"), 0, "image/jpeg", 1,
         "content://media/external/images/media/1000000071", 0, "IMG_20261019_081000", None, None, "Camera"),
        (5, 1000000072, "/storage/emulated/0", "Download/kite-plan.pdf", "kite-plan.pdf",
         88000, ms("2026-10-19T08:20:00"), 0, "application/pdf", 0,
         "content://media/external/file/1000000072", 0, "kite-plan", None, None, "Download"),
        (6, None, "/storage/emulated/0", "Music/.hidden/tide.mp3", "tide.mp3",
         3100000, 0, 0, "audio/mpeg", 2, "file:///storage/emulated/0/Music/.hidden/tide.mp3", 1,
         "Tide", "Quorvin Band", "Harbour", ".hidden"),
    ]
    meta_ddl = ("CREATE TABLE files_metadata_table (file_id INTEGER NOT NULL, title TEXT, artist TEXT, album TEXT, "
                "is_drm_protected INTEGER NOT NULL, latitude REAL, longitude REAL, width_px INTEGER, height_px INTEGER, "
                "duration_px INTEGER, track_number INTEGER, file_hash TEXT, taken_date_ms INTEGER, "
                "device_description TEXT, aperture DOUBLE, focal_length DOUBLE, exposure_time DOUBLE, iso_speed INTEGER, "
                "address TEXT, location TEXT)")
    for version, with_meta in (("seed", True), ("nometa", False)):
        base = fx / pkg / version / "data/data" / pkg / "databases"
        db = fresh(base / "files_master_database")
        db.execute(master_ddl)
        off = 0 if with_meta else 100   # distinct ids per fixture keep truth matches unique
        db.executemany("INSERT INTO files_master_table VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                       [(r[0] + off,) + r[1:] for r in master_rows])
        if with_meta:   # "nometa" = older layout: no files_metadata_table, no file_open_info_table (the
            # latter is also missing in real user_version 92 databases)
            db.execute("CREATE TABLE file_open_info_table (file_id INTEGER NOT NULL, file_open_time_stamp_ms INTEGER NOT NULL)")
            db.executemany("INSERT INTO file_open_info_table VALUES (?,?)", [
                (5, ms("2026-10-19T08:21:30")), (5, ms("2026-10-20T09:00:00")), (4, ms("2026-10-19T08:11:00"))])
            db.execute(meta_ddl)
            db.execute("INSERT INTO files_metadata_table VALUES (4,NULL,NULL,NULL,0,0.512345,0.623456,4000,3000,"
                       "NULL,NULL,NULL,?,'Test Phone',1.8,5.43,0.002,100,NULL,NULL)", (ms("2026-10-19T08:09:58"),))
        db.commit(); db.close()
    base = fx / pkg / "seed/data/data" / pkg / "databases"
    db = fresh(base / "search_history_database")
    db.execute("CREATE TABLE search_history_content (timestamp INTEGER, searched_term TEXT)")
    db.executemany("INSERT INTO search_history_content VALUES (?,?)", [
        (ms("2026-10-19T08:19:00"), "kite plan"), (0, "tide")])
    db.commit(); db.close()
    write_truth(cat, pkg, "seed", [
        {"artifact": "android/com.google.android.apps.nbu.files/files", "match": {"id": 4},
         "expect": {"modified": "2026-10-19T08:10:00Z", "root_path": "/storage/emulated/0",
                    "relative_path": "DCIM/Camera/IMG_20261019_081000.jpg", "file_name": "IMG_20261019_081000.jpg",
                    "size": 2483120, "mime_type": "image/jpeg", "media_type": "picture", "hidden": False,
                    "parent_folder": "Camera", "latitude": 0.512345, "longitude": 0.623456,
                    "taken": "2026-10-19T08:09:58Z", "device_description": "Test Phone"}},
        {"artifact": "android/com.google.android.apps.nbu.files/files", "match": {"id": 6},
         "expect": {"modified": None, "media_type": "audio", "hidden": True, "artist": "Quorvin Band",
                    "latitude": None, "media_store_id": None}},
        {"artifact": "android/com.google.android.apps.nbu.files/file_opens", "match": {"opened": "2026-10-20T09:00:00Z"},
         "expect": {"file_id": 5, "file_name": "kite-plan.pdf", "relative_path": "Download/kite-plan.pdf"}},
        {"artifact": "android/com.google.android.apps.nbu.files/search_history", "match": {"term": "kite plan"},
         "expect": {"timestamp": "2026-10-19T08:19:00Z"}},
        {"artifact": "android/com.google.android.apps.nbu.files/search_history", "match": {"term": "tide"},
         "expect": {"timestamp": None}},
    ])
    write_truth(cat, pkg, "nometa", [
        {"artifact": "android/com.google.android.apps.nbu.files/files", "match": {"id": 104},
         "expect": {"file_name": "IMG_20261019_081000.jpg", "latitude": None, "taken": None}},
    ])

    # --- Google Maps -----------------------------------------------------------------------
    pkg = "com.google.android.apps.maps"
    base = fx / pkg / "synth/data/data" / pkg
    db = fresh(base / "databases/gmm_myplaces.db")
    db.executescript("""
    CREATE TABLE sync_corpus (corpus INTEGER PRIMARY KEY, last_sync_time BIGINT);
    CREATE TABLE sync_item (corpus INTEGER, key_string TEXT, timestamp BIGINT, merge_key BIGINT,
      feature_fprint BIGINT, latitude INTEGER, longitude INTEGER, is_local BOOLEAN, sync_item BLOB,
      PRIMARY KEY (corpus, key_string));
    """)
    db.execute("INSERT INTO sync_corpus VALUES (8, ?)", (ms("2026-10-21T07:00:00") * 1000,))

    def place(key, label, address, url, t):
        inner = [(1, pb((1, 1), (2, 0))), (2, address), (3, "0x1a2b3c:0x4d5e6f"),
                 (4, pb((1, 5123450), (2, 6234560))), (5, t), (6, url)]
        if label is not None:
            inner.append((7, label))
        return pb((2, key), (6, pb(*inner)))

    db.executemany("INSERT INTO sync_item VALUES (?,?,?,?,?,?,?,?,?)", [
        (8, "0:0", ms("2026-10-18T10:00:00"), 0, None, 512345, 623456, 0,
         place("0:0", None, "1 Flour Lane, Testtown", "https://maps.example.org/?cid=1", ms("2026-10-18T10:00:00"))),
        (8, "7:2", ms("2026-10-19T12:30:00"), 0, None, 534000, 611000, 0,
         place("7:2", "Kite shop", "22 Quay Road, Testtown", "https://maps.example.org/?cid=2", ms("2026-10-19T12:30:00"))),
    ])
    db.commit(); db.close()

    entries = [
        pb((2, ms("2026-10-19T08:30:00") * 1000),
           (4, pb((1, "Harbour Library"), (2, "Harbour Library"), (3, "22 Quay Road, Testtown"),
                  (4, "0x1a2b3c:0x4d5e6f"), (5, pb((3, 0.534), (4, 0.611))), (12, 1)))),
        pb((1, "tokenquorvin0001"), (2, ms("2026-10-20T16:05:00") * 1000), (9, 3),
           (11, "/complete/deleteitems?client&delq=kite+shop&delfid")),
    ]
    body = pb(*[(1, e) for e in entries], (2, "100000000000000000042_WAA"))
    cs = base / "files/new_recent_history_cache_search.cs"
    cs.parent.mkdir(parents=True, exist_ok=True)
    cs.write_bytes(b"\x00\x00\x00\x00\x1a\x2b\x3c\x4d" + body)
    print("wrote", cs)
    write_truth(cat, pkg, "synth", [
        {"artifact": "android/com.google.android.apps.maps/saved_places", "match": {"key": "7:2"},
         "expect": {"latitude": 0.534, "longitude": 0.611, "timestamp": "2026-10-19T12:30:00Z",
                    "label": "Kite shop", "address": "22 Quay Road, Testtown", "url": "https://maps.example.org/?cid=2"}},
        {"artifact": "android/com.google.android.apps.maps/saved_places", "match": {"key": "0:0"},
         "expect": {"label": None, "address": "1 Flour Lane, Testtown", "latitude": 0.512345}},
        {"artifact": "android/com.google.android.apps.maps/search_history", "match": {"place": "Harbour Library"},
         "expect": {"timestamp": "2026-10-19T08:30:00Z", "address": "22 Quay Road, Testtown",
                    "feature_id": "0x1a2b3c:0x4d5e6f", "latitude": 0.534, "longitude": 0.611, "url": None}},
    ])


if __name__ == "__main__":
    main()
