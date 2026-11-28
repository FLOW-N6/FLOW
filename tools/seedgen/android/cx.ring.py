#!/usr/bin/env python3
"""Synthetic Jami conversation (git repository, loose objects) for android/cx.ring/messages.

Writes catalog/fixtures/cx.ring/seed/…/.git with four commits on the main branch and one
commit no reference leads to (in_history = false), plus catalog/truth/cx.ring/seed/truth.jsonl.
Deterministic: fixed times, no git binary needed.
"""
import hashlib, json, os, sys, zlib

ROOT = os.path.join(os.path.dirname(__file__), "..", "..", "..", "catalog")
REPO = os.path.join(ROOT, "fixtures/cx.ring/seed/data/data/cx.ring/files/0123456789abcdef/conversations",
                    "1111111111111111111111111111111111111111", ".git")
TRUTH = os.path.join(ROOT, "truth/cx.ring/seed/truth.jsonl")
EMPTY_TREE = "4b825dc642cb6eb9a060e54bf8d69288fbee4904"


def obj(kind, body):
    raw = f"{kind} {len(body)}\0".encode() + body
    sha = hashlib.sha1(raw).hexdigest()
    d = os.path.join(REPO, "objects", sha[:2])
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, sha[2:]), "wb") as f:
        f.write(zlib.compress(raw))
    return sha


def commit(parent, name, device, t, msg):
    head = f"tree {EMPTY_TREE}\n" + (f"parent {parent}\n" if parent else "")
    who = f"{name} <{device}> {t} +0000"
    body = f"{head}author {who}\ncommitter {who}\n\n{json.dumps(msg, separators=(',', ':'))}\n"
    return obj("commit", body.encode())


def main():
    obj("tree", b"")
    a, b = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    c1 = commit(None, "Alice Example", a, 1767261600, {"type": "initial", "mode": "0", "invited": "jami:999"})
    c2 = commit(c1, "Alice Example", a, 1767261660, {"type": "text/plain", "body": "Hello from the test device"})
    c3 = commit(c2, "Bob Example", b, 1767261720, {"type": "application/data-transfer+json", "displayName": "photo.jpg",
                                                   "totalSize": "12345", "sha3sum": "00" * 64, "tid": "1"})
    c4 = commit(c3, "Bob Example", b, 1767261780, {"type": "text/plain", "body": "Edited text", "edit": c2})
    stray = commit(c3, "Bob Example", b, 1767261790, {"type": "text/plain", "body": "Rewritten away"})
    os.makedirs(os.path.join(REPO, "refs", "heads"), exist_ok=True)
    with open(os.path.join(REPO, "HEAD"), "w") as f:
        f.write("ref: refs/heads/main\n")
    with open(os.path.join(REPO, "refs", "heads", "main"), "w") as f:
        f.write(c4 + "\n")
    os.makedirs(os.path.dirname(TRUTH), exist_ok=True)
    art = "android/cx.ring/messages"
    rows = [
        {"artifact": art, "match": {"id": c2}, "expect": {"timestamp": "2026-01-01T10:01:00Z", "sender": "Alice Example",
         "sender_device": a, "message_type": "text/plain", "body": "Hello from the test device", "in_history": True}},
        {"artifact": art, "match": {"id": c3}, "expect": {"message_type": "application/data-transfer+json",
         "file_name": "photo.jpg", "file_size": 12345, "sender": "Bob Example"}},
        {"artifact": art, "match": {"id": c4}, "expect": {"body": "Edited text", "edit_of": c2}},
        {"artifact": art, "match": {"id": stray}, "expect": {"body": "Rewritten away", "in_history": False}},
        {"artifact": art, "match": {"id": c1}, "expect": {"message_type": "initial", "parents": ""}},
    ]
    with open(TRUTH, "w") as f:
        for r in rows:
            r["origin"] = "synthesized"
            f.write(json.dumps(r) + "\n")


if __name__ == "__main__":
    sys.exit(main())
