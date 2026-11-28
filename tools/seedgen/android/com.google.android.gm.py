"""Seed fixtures for com.google.android.gm (Gmail): bigTopDataDB.<id> label_counts, downloader.db, Gmail.xml.

Columns after ALEAPP gmailEmails.py (:407-415, :436-447) and gmail.py (:81-84). The store suffix is
the Java String.hashCode of the synthetic account address (gmailEmails.py:192-197).
All values synthetic.

item_messages / items carry synthetic messages for android/com.google.android.gm/messages: zipped_message_proto
is one marker byte (0x00) + zlib + protobuf with the field numbers documented in that description
(same layout as the iOS Gmail store).
"""

import zlib

from _common import report, sqlite_fixture, text_fixture, unix_ms

PKG = "com.google.android.gm"
BASE = "data/data/com.google.android.gm"
ACCOUNT = "orin.vasko@example.org"


def java_hash(text: str) -> int:
    v = 0
    for ch in text:
        v = (31 * v + ord(ch)) & 0xFFFFFFFF
    return v - 0x100000000 if v >= 0x80000000 else v


LABELS_SCHEMA = """
CREATE TABLE label_counts (label_server_perm_id TEXT PRIMARY KEY, unread_count INTEGER, total_count INTEGER,
  unseen_count INTEGER);
CREATE TABLE items (row_id INTEGER PRIMARY KEY AUTOINCREMENT, server_perm_id TEXT, item_summary_proto BLOB,
  recurrence_id TEXT, hidden INTEGER, write_sequence_id INTEGER, server_version INTEGER, parent_server_perm_id TEXT,
  legacy_storage_id INTEGER, legacy_first_message_storage_id INTEGER);
CREATE TABLE item_messages (row_id INTEGER PRIMARY KEY AUTOINCREMENT, server_perm_id TEXT,
  items_row_id INTEGER REFERENCES items(row_id), message_proto BLOB, zipped_message_proto BLOB,
  is_missing_details INTEGER, write_sequence_id INTEGER, message_details_external_storage_id TEXT,
  is_invalidated INTEGER, legacy_storage_id INTEGER);
"""


def _varint(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def pb(*fields) -> bytes:
    """fields: (number, value) with value int (varint), str/bytes (length-delimited)."""
    out = bytearray()
    for num, val in fields:
        if isinstance(val, int):
            out += _varint(num << 3) + _varint(val)
        else:
            data = val.encode("utf-8") if isinstance(val, str) else val
            out += _varint((num << 3) | 2) + _varint(len(data)) + data
    return bytes(out)


def zipped(proto: bytes) -> bytes:
    return b"\x00" + zlib.compress(proto)


def gmail_messages() -> tuple[list, list]:
    items = [dict(row_id=1, server_perm_id="thread-f:1800000000000000001", hidden=0, server_version=10),
             dict(row_id=2, server_perm_id="thread-f:1800000000000000002", hidden=0, server_version=11)]
    m1 = pb(
        (1, pb((1, 1), (2, ACCOUNT), (3, "Orin Vasko"))),
        (2, pb((1, 1), (2, "pell.drummond@example.net"))),
        (4, pb((1, 1), (2, "harbor-office@example.com"), (3, "Harbor Office"))),
        (5, "Mooring invoice March"),
        (6, pb((2, pb((1, 1), (3, pb((2, "<p>Please find the invoice attached.</p>")))))) + pb((3, 1))),
        (7, "Please find the invoice attached."),
        (8, "<msg-0001@mail.example.com>"),
        (11, pb((17, "harbor-office@example.com"))),
        (12, pb((1, 1), (2, ACCOUNT))),
        (14, pb((5, pb((1, "invoice-march.pdf"), (6, "application/pdf"))))),
        (15, pb((1, pb((1, "^i"))), (1, pb((1, "^smartlabel_finance"))))),
        (17, unix_ms(3, 14, 9, 30, 0)),
    )
    m2 = pb(
        (1, pb((1, 1), (2, ACCOUNT))),
        (5, "Re: Mooring invoice March"),
        (6, pb((2, pb((1, 1), (3, pb((2, "Thanks, paid today.")))))) + pb((3, 1))),
        (7, "Thanks, paid today."),
        (8, "<msg-0002@mail.example.com>"),
        (9, "<msg-0001@mail.example.com>"),
        (11, pb((17, "pell.drummond@example.net"))),
        (12, pb((1, 1), (2, ACCOUNT))),
        (17, unix_ms(3, 15, 11, 0, 0)),
    )
    msgs = [dict(row_id=1, server_perm_id="msg-f:1800000000000000011", items_row_id=1, zipped_message_proto=zipped(m1),
                 is_missing_details=0, is_invalidated=0),
            dict(row_id=2, server_perm_id="msg-f:1800000000000000012", items_row_id=2, zipped_message_proto=zipped(m2),
                 is_missing_details=0, is_invalidated=0)]
    return items, msgs

DOWNLOADER_SCHEMA = """
CREATE TABLE download_requests (id INTEGER PRIMARY KEY, account_name TEXT, request_time_ms INTEGER, type TEXT,
  caller_id TEXT, url TEXT, target_file_path TEXT, target_file_size INTEGER, priority INTEGER);
"""


def main() -> None:
    labels = [
        dict(label_server_perm_id="^i", unread_count=3, total_count=41, unseen_count=1),
        dict(label_server_perm_id="^f", unread_count=0, total_count=12, unseen_count=0),
        dict(label_server_perm_id="^smartlabel_promo", unread_count=7, total_count=19, unseen_count=4),
    ]
    downloads = [
        dict(account_name=ACCOUNT, request_time_ms=unix_ms(5, 6, 10, 2), type="attachment", caller_id="gmail_att",
             url="https://mail.example.com/att/0001", target_file_path="files/downloads/1/attachments/1/ledger.pdf",
             target_file_size=48211, priority=2),
        dict(account_name=ACCOUNT, request_time_ms=unix_ms(5, 7, 16, 45), type="attachment", caller_id="gmail_att",
             url="https://mail.example.com/att/0002", target_file_path="files/downloads/1/attachments/2/map.png",
             target_file_size=120330, priority=2),
        dict(account_name=ACCOUNT, request_time_ms=unix_ms(5, 9, 8, 0), type="image", caller_id="gmail_img",
             url="https://mail.example.com/img/0003", target_file_path="files/downloads/1/images/banner.png",
             target_file_size=9012, priority=3),
    ]
    prefs = f"""<?xml version='1.0' encoding='utf-8' standalone='yes' ?>
<map>
    <string name="active-account">{ACCOUNT}</string>
    <string name="{ACCOUNT}-account-alias">Orin</string>
    <string name="last-seen-version">2026.03.01</string>
    <boolean name="conversation-mode" value="true" />
</map>
"""
    items, item_messages = gmail_messages()
    report([
        sqlite_fixture(PKG, f"{BASE}/databases/bigTopDataDB.{java_hash(ACCOUNT)}", LABELS_SCHEMA,
                       {"label_counts": labels, "items": items, "item_messages": item_messages}),
        sqlite_fixture(PKG, f"{BASE}/databases/downloader.db", DOWNLOADER_SCHEMA, {"download_requests": downloads}),
        text_fixture(PKG, f"{BASE}/shared_prefs/Gmail.xml", prefs),
    ])


if __name__ == "__main__":
    main()
