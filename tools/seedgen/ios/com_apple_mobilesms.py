"""sms.db fixture (Messages). Tables/columns as used by iLEAPP scripts/artifacts/sms.py (MIT)."""

from seedlib import EMAILS, PHONES, cocoa, cocoa_ns, sqlite_db, t

PACKAGES = ["com.apple.MobileSMS"]

DDL = """
CREATE TABLE handle (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL, country TEXT, service TEXT NOT NULL);
CREATE TABLE chat (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT UNIQUE NOT NULL, style INTEGER, chat_identifier TEXT,
  service_name TEXT, display_name TEXT, account_login TEXT);
CREATE TABLE message (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT UNIQUE NOT NULL, text TEXT, handle_id INTEGER DEFAULT 0,
  service TEXT, account TEXT, date INTEGER, date_read INTEGER, date_delivered INTEGER, is_from_me INTEGER DEFAULT 0,
  is_sent INTEGER DEFAULT 0, is_delivered INTEGER DEFAULT 0, is_read INTEGER DEFAULT 0, attributedBody BLOB,
  destination_caller_id TEXT);
CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER, message_date INTEGER DEFAULT 0, PRIMARY KEY (chat_id, message_id));
CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER, UNIQUE(chat_id, handle_id));
CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT UNIQUE NOT NULL, created_date INTEGER DEFAULT 0,
  filename TEXT, mime_type TEXT, transfer_name TEXT, total_bytes INTEGER DEFAULT 0);
CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER, UNIQUE(message_id, attachment_id));
"""


def generate() -> None:
    me = PHONES[4]
    handles = [
        {"ROWID": 1, "id": PHONES[0], "country": "00", "service": "SMS"},
        {"ROWID": 2, "id": EMAILS[1], "country": "00", "service": "iMessage"},
        {"ROWID": 3, "id": PHONES[2], "country": "00", "service": "iMessage"},
    ]
    chats = [
        {"ROWID": 1, "guid": f"SMS;-;{PHONES[0]}", "style": 45, "chat_identifier": PHONES[0], "service_name": "SMS", "display_name": None, "account_login": f"P:{me}"},
        {"ROWID": 2, "guid": "iMessage;+;chat100000000000000001", "style": 43, "chat_identifier": "chat100000000000000001",
         "service_name": "iMessage", "display_name": "Lantern Club", "account_login": f"E:{EMAILS[4]}"},
    ]
    texts = [
        (1, 1, 0, "Is the lantern ready?", t(2, 9, 15)),
        (2, 1, 1, "Ready by noon.", t(2, 9, 17)),
        (3, 2, 0, "Meeting moved to the boathouse.", t(3, 18, 0)),
        (4, 3, 0, "Bringing the maps.", t(3, 18, 5)),
        (5, None, 1, "See you there.", t(3, 18, 7)),
    ]
    messages, cmj = [], []
    for rowid, h, from_me, text, when in texts:
        chat = 1 if rowid <= 2 else 2
        messages.append({
            "ROWID": rowid, "guid": f"00000000-0000-4000-8000-0000000001{rowid:02d}", "text": text, "handle_id": h or 0,
            "service": "SMS" if chat == 1 else "iMessage", "account": f"P:{me}" if chat == 1 else f"E:{EMAILS[4]}",
            "date": cocoa_ns(when), "date_read": 0 if from_me else cocoa_ns(when) + 60_000_000_000,
            "date_delivered": cocoa_ns(when) + 2_000_000_000 if from_me else 0, "is_from_me": from_me,
            "is_sent": from_me, "is_delivered": 1, "is_read": 0 if from_me else 1, "attributedBody": None,
            "destination_caller_id": me,
        })
        cmj.append({"chat_id": chat, "message_id": rowid, "message_date": cocoa_ns(when)})
    # iOS 10 and older store the dates in Cocoa seconds, not nanoseconds.
    messages.append({
        "ROWID": 6, "guid": "00000000-0000-4000-8000-000000000106", "text": "Old phone, old dates.", "handle_id": 3,
        "service": "SMS", "date": 500_000_000, "date_read": 500_000_060, "date_delivered": 0, "is_from_me": 0,
    })
    cmj.append({"chat_id": 1, "message_id": 6, "message_date": 500_000_000})
    attachments = [
        {"ROWID": 1, "guid": "at_0_00000000-0000-4000-8000-000000000201", "created_date": int(cocoa(t(3, 18, 5))),
         "filename": "~/Library/SMS/Attachments/0a/10/at_0_00000000-0000-4000-8000-000000000201/IMG_0001.jpeg",
         "mime_type": "image/jpeg", "transfer_name": "IMG_0001.jpeg", "total_bytes": 2048},
        {"ROWID": 2, "guid": "at_0_00000000-0000-4000-8000-000000000202", "created_date": int(cocoa(t(3, 18, 6))),
         "filename": "~/Library/SMS/Attachments/0b/11/at_0_00000000-0000-4000-8000-000000000202/route.pdf",
         "mime_type": "application/pdf", "transfer_name": "route.pdf", "total_bytes": 4096},
    ]
    sqlite_db("com.apple.MobileSMS", "private/var/mobile/Library/SMS/sms.db", DDL, {
        "handle": handles,
        "chat": chats,
        "message": messages,
        "chat_message_join": cmj,
        "chat_handle_join": [{"chat_id": 1, "handle_id": 1}, {"chat_id": 2, "handle_id": 2}, {"chat_id": 2, "handle_id": 3}],
        "attachment": attachments,
        "message_attachment_join": [{"message_id": 4, "attachment_id": 1}, {"message_id": 4, "attachment_id": 2}],
    })
