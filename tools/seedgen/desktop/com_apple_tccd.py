"""macOS TCC.db seed fixture. Schema: Plaso plaso/parsers/sqlite_plugins/macos_tcc.py lines 72-85, with auth_value
(macOS 11+) as read by iLEAPP scripts/artifacts/tcc.py lines 116-145."""

from seedlib import sqlite_db, t, unix

PACKAGES = ["com.apple.tccd"]

DDL = """
CREATE TABLE access ( service TEXT NOT NULL, client TEXT NOT NULL, client_type INTEGER NOT NULL, auth_value INTEGER NOT NULL,
  auth_reason INTEGER NOT NULL, auth_version INTEGER NOT NULL, csreq BLOB, policy_id INTEGER, indirect_object_identifier_type INTEGER,
  indirect_object_identifier TEXT NOT NULL DEFAULT 'UNUSED', indirect_object_code_identity BLOB, flags INTEGER,
  last_modified INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER)),
  PRIMARY KEY (service, client, client_type, indirect_object_identifier));
"""


def generate() -> None:
    rows = [("kTCCServiceCamera", "us.zoom.xos", 0, 2, 2, t(13, 10)), ("kTCCServiceMicrophone", "us.zoom.xos", 0, 0, 2, t(13, 10, 1)),
            ("kTCCServiceSystemPolicyAllFiles", "/usr/libexec/sshd-keygen-wrapper", 1, 2, 4, t(14, 8))]
    sqlite_db("com.apple.tccd", "Library/Application Support/com.apple.TCC/TCC.db", DDL, {"access": [
        {"service": s, "client": c, "client_type": ct, "auth_value": av, "auth_reason": ar, "auth_version": 1, "csreq": None,
         "policy_id": None, "indirect_object_identifier_type": 0, "indirect_object_identifier": "UNUSED", "flags": 0, "last_modified": unix(w)}
        for s, c, ct, av, ar, w in rows]})
