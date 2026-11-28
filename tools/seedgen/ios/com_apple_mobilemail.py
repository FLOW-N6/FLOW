"""Apple Mail (iOS 26) fixture: Envelope Index + Protected Index with message_global_data and generated summaries.

Structure from `flowN6 inspect` of an iOS 26.3 Mail store: messages.global_message_id -> message_global_data.ROWID;
message_global_data.generated_summary -> Protected Index generated_summaries.ROWID, whose `summary` is an
NSKeyedArchiver plist with $top keys "generatedSummary.topLine" and "generatedSummary.synopsis" (NSAttributedString).
Only the iOS 26 variant of ios/com.apple.mobilemail/messages is covered here; the 18.0/ios13/noprotected fixtures
are older hand-made files and stay as they are.
"""

import plistlib

from seedlib import sqlite_db_v, t, unix, write_synth_truth

PACKAGES: list[str] = []          # no seed truth; value checks are written by generate()
PKG = "com.apple.mobilemail"
VER = "26.3"
MAIL = "private/var/mobile/Library/Mail"

ENVELOPE = """
CREATE TABLE mailboxes (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, url TEXT COLLATE BINARY NOT NULL, total_count INTEGER NOT NULL DEFAULT 0,
  unread_count INTEGER NOT NULL DEFAULT 0, deleted_count INTEGER NOT NULL DEFAULT 0, sequence_identifier TEXT,
  flagged_count INTEGER NOT NULL DEFAULT 0, attachment_count INTEGER NOT NULL DEFAULT 0, UNIQUE(url) ON CONFLICT ABORT);
CREATE TABLE messages (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, message_id INTEGER NOT NULL DEFAULT 0, global_message_id INTEGER NOT NULL,
  remote_id INTEGER, document_id TEXT COLLATE BINARY, sender INTEGER, subject_prefix TEXT COLLATE BINARY, subject INTEGER NOT NULL,
  summary INTEGER, date_sent INTEGER, date_received INTEGER, mailbox INTEGER NOT NULL, remote_mailbox INTEGER, flags INTEGER NOT NULL DEFAULT 0,
  read INTEGER NOT NULL DEFAULT 0, flagged INTEGER NOT NULL DEFAULT 0, deleted INTEGER NOT NULL DEFAULT 0, size INTEGER NOT NULL DEFAULT 0,
  conversation_id INTEGER NOT NULL DEFAULT 0, date_last_viewed INTEGER, display_date INTEGER, is_urgent INTEGER NOT NULL DEFAULT 0,
  external_id TEXT);
CREATE TABLE recipients (ROWID INTEGER PRIMARY KEY, message INTEGER NOT NULL, address INTEGER NOT NULL, type INTEGER, position INTEGER);
CREATE TABLE message_global_data (ROWID INTEGER PRIMARY KEY, message_id INTEGER, follow_up_start_date INTEGER, follow_up_end_date INTEGER,
  follow_up_jsonstringformodelevaluationforsuggestions TEXT, download_state INTEGER NOT NULL DEFAULT 0, read_later_date INTEGER,
  send_later_date INTEGER, validation_state INTEGER NOT NULL DEFAULT 0, model_category INTEGER, model_subcategory INTEGER,
  category_model_version INTEGER, category_is_temporary INTEGER, model_analytics TEXT, model_high_impact INTEGER NOT NULL DEFAULT 0,
  generated_summary INTEGER, urgent INTEGER, message_id_header TEXT);
"""

PROTECTED = """
CREATE TABLE addresses (ROWID INTEGER PRIMARY KEY, address TEXT NOT NULL, comment TEXT NOT NULL);
CREATE TABLE subjects (ROWID INTEGER PRIMARY KEY, subject TEXT NOT NULL);
CREATE TABLE summaries (ROWID INTEGER PRIMARY KEY, summary TEXT NOT NULL);
CREATE TABLE generated_summaries (ROWID INTEGER PRIMARY KEY, summary BLOB NOT NULL, status INTEGER NOT NULL);
"""


def attributed_archive(top: dict[str, str]) -> bytes:
    """NSKeyedArchiver plist: $top key -> NSAttributedString (NSString + empty NSAttributes dictionary)."""
    objects: list = ["$null"]
    cls_as = len(objects)
    objects.append({"$classname": "NSAttributedString", "$classes": ["NSAttributedString", "NSObject"]})
    cls_dict = len(objects)
    objects.append({"$classname": "NSDictionary", "$classes": ["NSDictionary", "NSObject"]})
    empty = len(objects)
    objects.append({"NS.keys": [], "NS.objects": [], "$class": plistlib.UID(cls_dict)})
    tops = {}
    for key, text in top.items():
        s = len(objects)
        objects.append(text)
        a = len(objects)
        objects.append({"NSString": plistlib.UID(s), "NSAttributes": plistlib.UID(empty), "$class": plistlib.UID(cls_as)})
        tops[key] = plistlib.UID(a)
    archive = {"$version": 100000, "$archiver": "NSKeyedArchiver", "$top": tops, "$objects": objects}
    return plistlib.dumps(archive, fmt=plistlib.FMT_BINARY, sort_keys=True)


def generate() -> None:
    inbox = "imap://synth%40example.org@imap.example.org/INBOX"
    w1, w2, w3 = t(4, 8, 15, month=10), t(4, 9, 40, month=10), t(5, 17, 5, month=10)
    sqlite_db_v(PKG, VER, f"{MAIL}/Envelope Index", ENVELOPE, {
        "mailboxes": [{"ROWID": 1, "url": inbox, "total_count": 3, "unread_count": 1}],
        "messages": [
            {"ROWID": 101, "message_id": 4100001, "global_message_id": 101, "remote_id": 501, "sender": 1, "subject": 1, "summary": 1,
             "date_sent": unix(w1) - 20, "date_received": unix(w1), "mailbox": 1, "read": 1, "size": 18211, "conversation_id": 9001,
             "display_date": unix(w1)},
            {"ROWID": 102, "message_id": 4100002, "global_message_id": 102, "remote_id": 502, "sender": 2, "subject": 2, "summary": 2,
             "date_sent": unix(w2) - 4, "date_received": unix(w2), "mailbox": 1, "read": 0, "flagged": 1, "size": 9120,
             "conversation_id": 9002, "display_date": unix(w2)},
            {"ROWID": 103, "message_id": 4100003, "global_message_id": 103, "remote_id": 503, "sender": 1, "subject_prefix": "Re: ",
             "subject": 1, "summary": None, "date_sent": unix(w3), "date_received": unix(w3) + 2, "mailbox": 1, "read": 1,
             "deleted": 1, "size": 4096, "conversation_id": 9001, "display_date": unix(w3) + 2},
        ],
        "recipients": [{"ROWID": 1, "message": 101, "address": 3, "type": 0, "position": 0},
                       {"ROWID": 2, "message": 102, "address": 3, "type": 0, "position": 0},
                       {"ROWID": 3, "message": 103, "address": 3, "type": 0, "position": 0}],
        "message_global_data": [
            {"ROWID": 101, "message_id": 4100001, "model_category": 1, "model_subcategory": 2, "category_model_version": 2,
             "category_is_temporary": 0, "model_high_impact": 0, "generated_summary": 1, "urgent": 0,
             "message_id_header": "<lantern-1@mail.example.org>"},
            {"ROWID": 102, "message_id": 4100002, "model_category": 3, "model_subcategory": 5, "category_model_version": 2,
             "category_is_temporary": 0, "model_high_impact": 1, "generated_summary": None, "urgent": 1,
             "message_id_header": "<order-77@shop.example.com>"},
            {"ROWID": 103, "message_id": 4100003, "model_category": 1, "model_subcategory": 2, "category_model_version": 2,
             "category_is_temporary": 0, "model_high_impact": 0, "generated_summary": 2, "urgent": 0,
             "message_id_header": "<lantern-2@mail.example.org>"},
        ],
    })
    sqlite_db_v(PKG, VER, f"{MAIL}/Protected Index", PROTECTED, {
        "addresses": [{"ROWID": 1, "address": "brindle.oakhart@example.org", "comment": "Brindle Oakhart"},
                      {"ROWID": 2, "address": "orders@shop.example.com", "comment": "Mossgrove Store"},
                      {"ROWID": 3, "address": "synth@example.org", "comment": ""}],
        "subjects": [{"ROWID": 1, "subject": "Lantern workshop on Friday"}, {"ROWID": 2, "subject": "Your order 77 has shipped"}],
        "summaries": [{"ROWID": 1, "summary": "We meet at the old boathouse at six, bring gloves."},
                      {"ROWID": 2, "summary": "Parcel 77 left the depot and arrives tomorrow."}],
        "generated_summaries": [
            {"ROWID": 1, "status": 0, "summary": attributed_archive({
                "generatedSummary.topLine": "Lantern workshop Friday at six at the boathouse.",
                "generatedSummary.synopsis": "Brindle invites you to the lantern workshop on Friday at six; bring gloves."})},
            {"ROWID": 2, "status": 0, "summary": attributed_archive({
                "generatedSummary.topLine": "Reply confirms attendance.",
                "generatedSummary.synopsis": "The reply confirms you will attend the workshop."})},
        ],
    })
    aid = "ios/com.apple.mobilemail/messages"
    write_synth_truth(PKG, VER, [aid], [
        {"artifact": aid, "match": {"id": "101"}, "expect": {
            "date_received": "2026-10-04T08:15:00Z", "date_sent": "2026-10-04T08:14:40Z", "sender_address": "brindle.oakhart@example.org",
            "sender": "Brindle Oakhart", "recipient_address": "synth@example.org", "recipient": None,
            "title": "Lantern workshop on Friday", "body": "We meet at the old boathouse at six, bring gloves.",
            "message_id_header": "<lantern-1@mail.example.org>", "model_category": 1, "model_subcategory": 2,
            "summary_top_line": "Lantern workshop Friday at six at the boathouse.",
            "summary_synopsis": "Brindle invites you to the lantern workshop on Friday at six; bring gloves.",
            "urgent": False, "deleted": False, "mailbox": "imap://synth%40example.org@imap.example.org/INBOX"}},
        {"artifact": aid, "match": {"id": "102"}, "expect": {
            "title": "Your order 77 has shipped", "sender": "Mossgrove Store", "flagged": True, "read": False,
            "model_category": 3, "model_subcategory": 5, "high_impact": True, "urgent": True,
            "summary_top_line": None, "summary_synopsis": None, "message_id_header": "<order-77@shop.example.com>"}},
        {"artifact": aid, "match": {"id": "103"}, "expect": {
            "subject_prefix": "Re: ", "title": "Lantern workshop on Friday", "body": None, "deleted": True,
            "date_received": "2026-10-05T17:05:02Z", "summary_top_line": "Reply confirms attendance.",
            "summary_synopsis": "The reply confirms you will attend the workshop."}},
    ])


if __name__ == "__main__":
    generate()
