"""Gmail (iOS) fixtures: per-account searchsqlitedb (offline_search_content) and sqlitedb (label_counts),
as read by iLEAPP scripts/artifacts/gmail.py (MIT). offline_search_content is created as a plain table
with the positional FTS shadow columns. Receiver/CC values use the '"Name" <addr>' form, so the byte
after each address is '>' and the PII gate's domain scan stops there."""

from seedlib import EMAILS, NAMES, UUID1, sqlite_db, t, unix_ms

PACKAGES = ["com.google.Gmail"]
ACC = f"private/var/mobile/Containers/Data/Application/{UUID1}/Library/Application Support/data/{EMAILS[4]}"


def generate() -> None:
    def addr(i: int) -> str:
        return f'"{NAMES[i]}" <{EMAILS[i]}>'

    rows = [
        {"docid": 1, "c0": unix_ms(t(23, 7, 30)), "c1": "thread-f:1800000000000000001", "c2": "msg-f:1800000000000000001",
         "c3": f"{NAMES[0]},{EMAILS[0]}", "c4": addr(4), "c5": None, "c6": None, "c7": "Harvest festival", "c8": "Stalls open at nine."},
        {"docid": 2, "c0": unix_ms(t(23, 9, 0)), "c1": "thread-f:1800000000000000001", "c2": "msg-f:1800000000000000002",
         "c3": f"{NAMES[4]},{EMAILS[4]}", "c4": addr(0), "c5": addr(1), "c6": None, "c7": "Re: Harvest festival", "c8": "I will bring apples."},
        {"docid": 3, "c0": unix_ms(t(24, 18, 15)), "c1": "thread-f:1800000000000000003", "c2": "msg-f:1800000000000000003",
         "c3": f"{NAMES[2]},{EMAILS[2]}", "c4": addr(4), "c5": None, "c6": None, "c7": "Invoice 0042", "c8": "Attached the invoice."},
    ]
    sqlite_db("com.google.Gmail", f"{ACC}/searchsqlitedb",
              "CREATE TABLE offline_search_content (docid INTEGER PRIMARY KEY, c0, c1, c2, c3, c4, c5, c6, c7, c8);",
              {"offline_search_content": rows})
    labels = [{"label_server_perm_id": lbl, "unread_count": u, "total_count": tot, "unseen_count": s}
              for lbl, u, tot, s in [("^i", 2, 31, 1), ("^f", 0, 12, 0), ("^t", 0, 4, 0)]]
    sqlite_db("com.google.Gmail", f"{ACC}/sqlitedb",
              "CREATE TABLE label_counts (label_server_perm_id TEXT PRIMARY KEY, unread_count INTEGER, total_count INTEGER, unseen_count INTEGER);",
              {"label_counts": labels})
