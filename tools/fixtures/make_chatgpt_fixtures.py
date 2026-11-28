#!/usr/bin/env python3
"""Generates synthetic ChatGPT data (com.openai.chatgpt, Android): <user>_conversations.db in two
generations. seed = current app (DBMessage only with id/conversationId, message nodes as JSON in
DBMessageChunk.chunk, BLOB, to be concatenated by chunkIndex; keys as observed on real
data). legacy = older app (DBMessage.messageNode, format from ALEAPP chatgpt.py:101-137).
Usage: make_chatgpt_fixtures.py <catalog-dir>. All values made up (user quorvin).
"""
import json, sqlite3, sys
from pathlib import Path

PKG = "com.openai.chatgpt"
DBDIR = "data/data/com.openai.chatgpt/databases"
DBNAME = "user-QuorvinTest00000000000001__00000000-0000-4000-8000-0000000000a1_conversations.db"
CONV = "00000000-0000-4000-8000-00000000c001"
CONV2 = "00000000-0000-4000-8000-00000000c002"
TXT = "com.openai.feature.conversations.domain.message.Content."


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    for s in ("", "-wal", "-shm", "-journal"):
        q = Path(str(p) + s)
        if q.exists():
            q.unlink()
    return sqlite3.connect(p)


def conversation(created, modified, title, conv=CONV, **extra):
    c = {"id": conv, "remote_id": "00000000-0000-4000-8000-00000000c0ff", "creation_date": created,
         "modification_date": modified, "title": title}
    c.update(extra)
    return json.dumps(c)


def node(mid, parent, role, ctype, text, created, model=None, recipient="All", parts=None, **flags):
    content = {"type": TXT + ctype, "transcription_unavailable": False}
    if text is not None:
        content.update({"content": text, "audio_transcription": False, "references": []})
    if parts is not None:
        content["parts"] = parts
    c = {"id": mid, "parent_id": parent, "conversation_id": CONV, "group_id": mid, "role": role,
         "content": content, "recipient": recipient, "is_user_system_message": False,
         "is_visually_hidden_in_conversation": role == "System", "attachments": [],
         "is_complete": True, "is_blocked": False, "is_flagged": False, "is_interrupted": False}
    if model:
        c["model"] = model
    if created:
        c["created_date"] = created
        c["modification_date"] = created
    c.update(flags)
    return {"id": mid, "parent": parent, "children": [], "content": c}


def seed(cat):
    db = fresh(cat / "fixtures" / PKG / "seed" / DBDIR / DBNAME)
    db.executescript("""
    CREATE TABLE android_metadata (locale TEXT);
    CREATE TABLE DBConversation (id TEXT NOT NULL, conversation TEXT NOT NULL, PRIMARY KEY(id));
    CREATE TABLE DBMessage (id TEXT NOT NULL, conversationId TEXT NOT NULL, PRIMARY KEY(id));
    CREATE TABLE DBMessageChunk (messageId TEXT NOT NULL, chunkIndex INTEGER NOT NULL, chunk BLOB NOT NULL,
      PRIMARY KEY(messageId, chunkIndex));
    CREATE INDEX conversation_id ON DBConversation (id);
    CREATE INDEX message_conversation_id ON DBMessage (conversationId);
    CREATE INDEX message_chunk_id ON DBMessageChunk (messageId);
    INSERT INTO android_metadata VALUES ('en_US');
    """)
    db.execute("INSERT INTO DBConversation VALUES (?,?)", (CONV, conversation(
        "2026-10-18T09:00:00.120Z", "2026-10-18T09:02:30.500Z", "Kite festival packing list",
        current_leaf_node_id="00000000-0000-4000-8000-00000000a004", default_model_slug="auto",
        async_status=0, is_do_not_remember=False, contains_unsent_messages=False)))
    nodes = [
        node("00000000-0000-4000-8000-00000000a000", None, "System", "PlainText", "", None),
        node("00000000-0000-4000-8000-00000000a001", "00000000-0000-4000-8000-00000000a000", "User", "Markdown",
             "What should quorvin pack for a kite festival at the harbour?", "2026-10-18T09:00:00.500Z"),
        node("00000000-0000-4000-8000-00000000a002", "00000000-0000-4000-8000-00000000a001", "Assistant", "Markdown",
             "Bring a spare line, a ground stake, sunscreen and a windbreaker.", "2026-10-18T09:00:04.250Z",
             model="gpt-4o"),
        node("00000000-0000-4000-8000-00000000a003", "00000000-0000-4000-8000-00000000a002", "User", "Markdown",
             "Draw a red kite over the pier.", "2026-10-18T09:02:00.000Z"),
        node("00000000-0000-4000-8000-00000000a004", "00000000-0000-4000-8000-00000000a003", "ImageGen", "Multimodal",
             None, "2026-10-18T09:02:30.500Z", model="gpt-4o", recipient="ImageGen",
             parts=[{"type": TXT + "Image", "transcription_unavailable": False, "content": {
                 "asset_pointer": "sediment://file_00000000000000000000000000kite01", "size_bytes": 812345,
                 "width": 1024, "height": 1024, "content_type": "image_asset_pointer"}}]),
    ]
    for n in nodes:
        db.execute("INSERT INTO DBMessage VALUES (?,?)", (n["id"], CONV))
        raw = json.dumps(n).encode("utf-8")
        # The second user question split over two chunks (order via chunkIndex).
        pieces = [raw[:60], raw[60:]] if n["id"].endswith("a003") else [raw]
        for i, p in reversed(list(enumerate(pieces))):
            db.execute("INSERT INTO DBMessageChunk VALUES (?,?,?)", (n["id"], i, p))
    db.commit(); db.close()


def legacy(cat):
    db = fresh(cat / "fixtures" / PKG / "legacy" / DBDIR / DBNAME)
    db.executescript("""
    CREATE TABLE android_metadata (locale TEXT);
    CREATE TABLE DBConversation (id TEXT NOT NULL, conversation TEXT NOT NULL, PRIMARY KEY(id));
    CREATE TABLE DBMessage (id TEXT NOT NULL, conversationId TEXT NOT NULL, messageNode TEXT NOT NULL, PRIMARY KEY(id));
    INSERT INTO android_metadata VALUES ('en_US');
    """)
    db.execute("INSERT INTO DBConversation VALUES (?,?)", (CONV2, conversation(
        "2026-10-17T15:00:00.000Z", "2026-10-17T15:01:10.000Z", "Lantern repair", conv=CONV2, has_title=True,
        gizmo_id=None, moderation_results=[])))
    msgs = [
        ("00000000-0000-4000-8000-00000000b001", "user", "How do I fix a flickering lantern?", "2026-10-17T15:00:00Z", None),
        ("00000000-0000-4000-8000-00000000b002", "assistant", "Check the wick and clean the burner.",
         "2026-10-17T15:01:10Z", "text-davinci-002-render-sha"),
    ]
    for mid, role, text, date, model in msgs:
        c = {"role": role, "content": {"content": text}, "date": date, "is_complete": True, "is_blocked": False,
             "is_flagged": False, "is_interrupted": False, "is_user_system_message": False, "is_voice_message": False,
             "attachments": []}
        if model:
            c["model"] = model
        db.execute("INSERT INTO DBMessage VALUES (?,?,?)", (mid, CONV2, json.dumps({"id": mid, "content": c})))
    db.commit(); db.close()


def main():
    cat = Path(sys.argv[1])
    seed(cat)
    legacy(cat)
    print("wrote", cat / "fixtures" / PKG)


if __name__ == "__main__":
    main()
