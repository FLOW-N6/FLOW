#!/usr/bin/env python3
"""Generates synthetic Proton Mail data (ch.protonmail.android) in two app generations.

seed   = current app: databases/db-mail (Room, tables MessageEntity, MessageLabelEntity,
         MessageBodyEntity, MessageAttachmentEntity, LabelEntity, AccountEntity, ContactEntity,
         ContactEmailEntity; columns as observed on real data).
legacy = older app: databases/<base64 address>-MessagesDatabase.db (messagev3, attachmentv3; older
         version without ConversationID/Flags) and -ContactsDatabase.db (fullContactsDetails,
         contact_emailsv3, contact_data), layout as in ALEAPP protonmail.py.

Message texts are OpenPGP-encrypted as in the original (made-up armor blocks here).
Usage: make_protonmail_fixtures.py <catalog-dir>. All values made up (user quorvin).
"""
import base64, sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path

PKG = "ch.protonmail.android"
DBDIR = "data/data/ch.protonmail.android/databases"
USER = "UserQuorvin000000000000000000000000000000000000000000000000000000000000000000000000000=="
ADDR = "AddrQuorvin00000000000000000000000000000000000000000000000000000000000000000000000000=="
PGP = "-----BEGIN PGP MESSAGE-----\n\nwV4DAAAAAAAAAAASAQdAc3ludGhldGljIGZpeHR1cmUgYm9keSBub3QgcmVhbA==\n=AAAA\n-----END PGP MESSAGE-----\n"


def unix(iso):
    return int(datetime.fromisoformat(iso).replace(tzinfo=timezone.utc).timestamp())


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    for s in ("", "-wal", "-shm", "-journal"):
        q = Path(str(p) + s)
        if q.exists():
            q.unlink()
    return sqlite3.connect(p)


def seed(cat):
    db = fresh(cat / "fixtures" / PKG / "seed" / DBDIR / "db-mail")
    db.executescript("""
    CREATE TABLE `AccountEntity` (`userId` TEXT NOT NULL, `username` TEXT, `email` TEXT, `state` TEXT NOT NULL, `sessionId` TEXT, `sessionState` TEXT, PRIMARY KEY(`userId`));
    CREATE TABLE `MessageEntity` (`userId` TEXT NOT NULL, `messageId` TEXT NOT NULL, `conversationId` TEXT NOT NULL, `order` INTEGER NOT NULL, `subject` TEXT NOT NULL, `unread` INTEGER NOT NULL, `toList` TEXT NOT NULL, `ccList` TEXT NOT NULL, `bccList` TEXT NOT NULL, `time` INTEGER NOT NULL, `size` INTEGER NOT NULL, `expirationTime` INTEGER NOT NULL, `isReplied` INTEGER NOT NULL, `isRepliedAll` INTEGER NOT NULL, `isForwarded` INTEGER NOT NULL, `addressId` TEXT NOT NULL, `externalId` TEXT, `numAttachments` INTEGER NOT NULL, `flags` INTEGER NOT NULL, `attachmentCount` TEXT NOT NULL, `sender_address` TEXT NOT NULL, `sender_name` TEXT NOT NULL, `sender_isProton` INTEGER NOT NULL, `sender_group` TEXT, PRIMARY KEY(`userId`, `messageId`));
    CREATE TABLE `MessageLabelEntity` (`userId` TEXT NOT NULL, `labelId` TEXT NOT NULL, `messageId` TEXT NOT NULL, PRIMARY KEY(`userId`, `messageId`, `labelId`));
    CREATE TABLE `MessageBodyEntity` (`userId` TEXT NOT NULL, `messageId` TEXT NOT NULL, `body` TEXT, `header` TEXT NOT NULL, `mimeType` TEXT NOT NULL, `spamScore` TEXT NOT NULL, `replyTo` TEXT NOT NULL, `replyTos` TEXT NOT NULL, `unsubscribeMethodsEntity` TEXT, PRIMARY KEY(`userId`, `messageId`));
    CREATE TABLE `MessageAttachmentEntity` (`userId` TEXT NOT NULL, `messageId` TEXT NOT NULL, `attachmentId` TEXT NOT NULL, `name` TEXT NOT NULL, `size` INTEGER NOT NULL, `mimeType` TEXT NOT NULL, `disposition` TEXT, `keyPackets` TEXT, `signature` TEXT, `encSignature` TEXT, `headers` TEXT NOT NULL, PRIMARY KEY(`userId`, `messageId`, `attachmentId`));
    CREATE TABLE `LabelEntity` (`userId` TEXT NOT NULL, `labelId` TEXT NOT NULL, `parentId` TEXT, `name` TEXT NOT NULL, `type` INTEGER NOT NULL, `path` TEXT NOT NULL, `color` TEXT NOT NULL, `order` INTEGER NOT NULL, `isNotified` INTEGER, `isExpanded` INTEGER, `isSticky` INTEGER, PRIMARY KEY(`userId`, `labelId`));
    CREATE TABLE `ContactEntity` (`userId` TEXT NOT NULL, `contactId` TEXT NOT NULL, `name` TEXT NOT NULL, PRIMARY KEY(`contactId`));
    CREATE TABLE `ContactEmailEntity` (`userId` TEXT NOT NULL, `contactEmailId` TEXT NOT NULL, `name` TEXT NOT NULL, `email` TEXT NOT NULL, `defaults` INTEGER NOT NULL, `order` INTEGER NOT NULL, `contactId` TEXT NOT NULL, `canonicalEmail` TEXT, `isProton` INTEGER, `lastUsedTime` INTEGER NOT NULL, PRIMARY KEY(`contactEmailId`));
    """)
    db.execute("INSERT INTO AccountEntity VALUES (?,?,?,?,?,?)",
               (USER, "quorvin@example.org", "quorvin@example.org", "Ready", "sess0001", "Authenticated"))
    db.execute("INSERT INTO LabelEntity VALUES (?,?,NULL,?,3,?,?,0,1,0,0)",
               (USER, "FolderKites0000000000==", "Kites", "Kites", "#8080FF"))
    me = '[{"address":"quorvin@example.org","name":"","group":""}]'
    msgs = [
        # id, conv, subject, unread, to, cc, time, size, flags, attachments, sender, name, labels
        ("MsgSeed0001==", "ConvSeed0001==", "Harbour kite festival schedule", 0, me, "[]", "2026-10-18T08:00:00",
         5120, 29, 1, "lumen.harbor@example.org", "Lumen Harbor", ["0", "5", "15"]),
        ("MsgSeed0002==", "ConvSeed0001==", "Re: Harbour kite festival schedule", 0,
         '[{"address":"lumen.harbor@example.org","name":"Lumen Harbor","group":""}]',
         '[{"address":"orrin@example.org","name":"Orrin","group":""}]', "2026-10-18T08:30:00", 2048, 8206, 0,
         "quorvin@example.org", "quorvin", ["2", "5", "7", "15"]),
        ("MsgSeed0003==", "ConvSeed0003==", "Spare line order", 1, me, "[]", "2026-10-19T12:15:00", 3300, 9245, 0,
         "shop@example.org", "Kite Shop", ["FolderKites0000000000==", "5", "10", "15"]),
    ]
    for (mid, conv, subj, unread, to, cc, t, size, flags, natt, sa, sn, labels) in msgs:
        db.execute("INSERT INTO MessageEntity VALUES (?,?,?,?,?,?,?,?,'[]',?,?,0,0,0,0,?,NULL,?,?,?,?,?,?,NULL)",
                   (USER, mid, conv, unix(t) * 1000, subj, unread, to, cc, unix(t), size, ADDR, natt, flags,
                    '{"calendar":0}', sa, sn, 1))
        for l in labels:
            db.execute("INSERT INTO MessageLabelEntity VALUES (?,?,?)", (USER, l, mid))
    db.execute("INSERT INTO MessageBodyEntity VALUES (?,?,?,?,?,?,?,?,NULL)",
               (USER, "MsgSeed0001==", PGP,
                "From: Lumen Harbor <lumen.harbor@example.org>\r\nTo: quorvin@example.org\r\n"
                "Subject: Harbour kite festival schedule\r\nDate: Sun, 18 Oct 2026 08:00:00 +0000\r\n",
                "text/html", "0", '{"address":"lumen.harbor@example.org","name":"Lumen Harbor","isProton":false}',
                '[{"address":"lumen.harbor@example.org","name":"Lumen Harbor","isProton":false}]'))
    db.execute("INSERT INTO MessageAttachmentEntity VALUES (?,?,?,?,?,?,?,?,NULL,NULL,?)",
               (USER, "MsgSeed0001==", "AttSeed0001==", "festival-plan.pdf", 48211, "application/pdf", "attachment",
                "c3ludGhldGljIGtleSBwYWNrZXQ=", '{"content-disposition":"attachment"}'))
    db.execute("INSERT INTO ContactEntity VALUES (?,?,?)", (USER, "ContactSeed01==", "Lumen Harbor"))
    db.execute("INSERT INTO ContactEmailEntity VALUES (?,?,?,?,1,1,?,?,0,?)",
               (USER, "CEmailSeed01==", "Lumen Harbor", "lumen.harbor@example.org", "ContactSeed01==",
                "lumen.harbor@example.org", unix("2026-10-18T08:30:00")))
    db.commit(); db.close()


def java_list(*addresses):
    """Base64 of a (made-up) Java-serialised recipient object as in messagev3.ToList."""
    raw = b"\xac\xed\x00\x05sr\x00\x13java.util.ArrayList" + b"".join(b"t\x00" + bytes([len(a)]) + a.encode() for a in addresses)
    return base64.encodebytes(raw).decode()


def legacy(cat):
    prefix = base64.b64encode(b"quorvin@example.org").decode()
    db = fresh(cat / "fixtures" / PKG / "legacy" / DBDIR / f"{prefix}-MessagesDatabase.db")
    db.executescript("""
    CREATE TABLE `messagev3` (`_id` INTEGER PRIMARY KEY AUTOINCREMENT, `ID` TEXT, `Subject` TEXT, `Unread` INTEGER NOT NULL, `Type` INTEGER NOT NULL, `Time` INTEGER NOT NULL, `Size` INTEGER NOT NULL, `Location` INTEGER NOT NULL, `FolderLocation` TEXT, `Starred` INTEGER, `NumAttachments` INTEGER NOT NULL, `IsEncrypted` INTEGER, `ExpirationTime` INTEGER NOT NULL, `IsReplied` INTEGER, `IsRepliedAll` INTEGER, `IsForwarded` INTEGER, `Body` TEXT, `IsDownloaded` INTEGER NOT NULL, `AddressID` TEXT, `InlineResponse` INTEGER NOT NULL, `NewServerId` TEXT, `MIMEType` TEXT, `SpamScore` INTEGER NOT NULL, `AccessTime` INTEGER NOT NULL, `Header` TEXT, `ParsedHeaders` TEXT, `LabelIDs` TEXT NOT NULL, `ToList` TEXT NOT NULL, `ReplyTos` TEXT NOT NULL, `CCList` TEXT NOT NULL, `BCCList` TEXT NOT NULL, `Deleted` INTEGER NOT NULL, `Sender_SenderName` TEXT, `Sender_SenderSerialized` TEXT);
    CREATE TABLE `attachmentv3` (`_id` INTEGER PRIMARY KEY AUTOINCREMENT, `attachment_id` TEXT, `file_name` TEXT, `mime_type` TEXT, `file_size` INTEGER NOT NULL, `key_packets` TEXT, `message_id` TEXT NOT NULL, `uploaded` INTEGER NOT NULL, `uploading` INTEGER NOT NULL, `signature` TEXT, `headers` TEXT, `is_inline` INTEGER NOT NULL, `file_path` TEXT, `mime_data` BLOB);
    """)
    empty = java_list()
    rows = [
        # ID, Subject, Unread, Type, Time, Size, Location, Starred, NumAtt, Body, IsDownloaded, AccessTime ms, Header, Labels, To, Sender name, sender
        ("MsgOld0001==", "Lantern workshop invitation", 0, 0, "2026-10-10T09:00:00", 4100, 0, 0, 1, PGP, 1,
         unix("2026-10-10T09:05:00") * 1000, "From: Vesta Lamp <vesta@example.org>\r\nSubject: Lantern workshop invitation\r\n",
         "0;5", java_list("quorvin@example.org"), "Vesta Lamp", "vesta@example.org"),
        ("MsgOld0002==", "Re: Lantern workshop invitation", 0, 2, "2026-10-10T10:00:00", 1900, 2, 1, 0, None, 0, 0,
         None, "2;5;7;10", java_list("vesta@example.org"), "quorvin", "quorvin@example.org"),
        ("MsgOld0003==", "Draft: wick sizes", 1, 1, "2026-10-11T18:20:00", 800, 1, 0, 0, None, 0, 0,
         None, "1;8", empty, "quorvin", "quorvin@example.org"),
    ]
    for (mid, subj, unread, typ, t, size, loc, star, natt, body, dl, acc, hdr, labels, to, sn, ss) in rows:
        db.execute("""INSERT INTO messagev3 (ID, Subject, Unread, Type, Time, Size, Location, FolderLocation, Starred,
                      NumAttachments, IsEncrypted, ExpirationTime, IsReplied, IsRepliedAll, IsForwarded, Body,
                      IsDownloaded, AddressID, InlineResponse, NewServerId, MIMEType, SpamScore, AccessTime, Header,
                      ParsedHeaders, LabelIDs, ToList, ReplyTos, CCList, BCCList, Deleted, Sender_SenderName,
                      Sender_SenderSerialized)
                      VALUES (?,?,?,?,?,?,?,NULL,?,?,0,0,0,0,0,?,?,?,0,NULL,'text/html',0,?,?,NULL,?,?,?,?,?,0,?,?)""",
                   (mid, subj, unread, typ, unix(t), size, loc, star, natt, body, dl, ADDR, acc, hdr, labels, to,
                    empty, empty, empty, sn, ss))
    db.execute("""INSERT INTO attachmentv3 (attachment_id, file_name, mime_type, file_size, key_packets, message_id,
                  uploaded, uploading, signature, headers, is_inline, file_path, mime_data)
                  VALUES ('AttOld0001==', 'workshop-map.png', 'image/png', 23456, 'c3ludGhldGlj', 'MsgOld0001==',
                  1, 0, NULL, NULL, 0, NULL, NULL)""")
    db.commit(); db.close()

    db = fresh(cat / "fixtures" / PKG / "legacy" / DBDIR / f"{prefix}-ContactsDatabase.db")
    db.executescript("""
    CREATE TABLE `fullContactsDetails` (`ID` TEXT NOT NULL, `Name` TEXT, `Uid` TEXT, `CreateTime` INTEGER NOT NULL, `ModifyTIme` INTEGER NOT NULL, `Size` INTEGER NOT NULL, `Defaults` INTEGER NOT NULL, `EncryptedData` TEXT, PRIMARY KEY(`ID`));
    CREATE TABLE `contact_emailsv3` (`ID` TEXT NOT NULL, `Email` TEXT NOT NULL, `Name` TEXT, `ContactID` TEXT, `LabelIDs` TEXT, `LastUsedTime` INTEGER NOT NULL, `selected` INTEGER NOT NULL, `pgpIcon` INTEGER NOT NULL, `pgpIconColor` INTEGER NOT NULL, `pgpDescription` INTEGER NOT NULL, `isPGP` INTEGER NOT NULL, PRIMARY KEY(`ID`));
    CREATE TABLE `contact_data` (`ID` TEXT, `Name` TEXT NOT NULL, `_id` INTEGER PRIMARY KEY AUTOINCREMENT);
    """)
    db.execute("INSERT INTO fullContactsDetails VALUES (?,?,?,?,?,?,?,?)",
               ("ContactOld01==", "Vesta Lamp", "proton-web-00000000-0000-4000-8000-000000000001",
                unix("2026-10-09T07:00:00"), unix("2026-10-10T08:00:00"), 310, 0, base64.b64encode(b"\xac\xed\x00\x05ur").decode()))
    db.execute("INSERT INTO contact_emailsv3 VALUES (?,?,?,?,?,?,0,0,0,0,0)",
               ("CEmailOld01==", "vesta@example.org", "Vesta Lamp", "ContactOld01==", "", unix("2026-10-10T10:00:00")))
    db.execute("INSERT INTO contact_data (ID, Name) VALUES ('ContactOld01==', 'Vesta Lamp')")
    db.commit(); db.close()


def main():
    cat = Path(sys.argv[1])
    seed(cat)
    legacy(cat)
    print("wrote", cat / "fixtures" / PKG)


if __name__ == "__main__":
    main()
