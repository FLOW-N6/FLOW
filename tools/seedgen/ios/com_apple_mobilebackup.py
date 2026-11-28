"""MobileBackup (iOS 26) local snapshot fixture: mobile/Library/Caches/Backup/snapshots/<uuid>/<domain>/<domain>.db.

Structure from `flowN6 inspect` of an iOS 26.3 device: one SQLite per backup domain with FileMetadata (relativePath,
inode, size, birth/modified/statusChanged in Unix seconds, mode, protectionClass, …), Assets (per inode) and
SymlinkTargets. Values are invented; two domains in one snapshot.
"""

from seedlib import sqlite_db_v, t, unix, write_synth_truth

PACKAGES: list[str] = []          # no seed truth; value checks are written by generate()
PKG = "com.apple.MobileBackup"
VER = "26.3"
SNAP = "private/var/mobile/Library/Caches/Backup/snapshots/00000000-0000-4000-8000-0000000000b1"

DDL = """
CREATE TABLE Properties (key TEXT NOT NULL PRIMARY KEY, value BLOB);
CREATE TABLE FileMetadata (relativePath TEXT NOT NULL PRIMARY KEY, inode INTEGER NOT NULL, size INTEGER NOT NULL, birth INTEGER NOT NULL,
  modified INTEGER NOT NULL, statusChanged INTEGER NOT NULL, userID INTEGER NOT NULL, groupID INTEGER NOT NULL, mode INTEGER NOT NULL,
  flags INTEGER NOT NULL, protectionClass INTEGER NOT NULL, xattrs BLOB);
CREATE TABLE Assets (inode INTEGER NOT NULL PRIMARY KEY, genCount INTEGER NOT NULL, recordIDSuffix TEXT, assetType INTEGER NOT NULL,
  compressionMethod INTEGER NOT NULL, encryptionKey BLOB, assetSignature BLOB, assetSize INTEGER NOT NULL);
CREATE TABLE SymlinkTargets (inode INTEGER NOT NULL PRIMARY KEY, targetPath TEXT NOT NULL);
"""


def fm(path, inode, size, born, mod, mode, pclass):
    return {"relativePath": path, "inode": inode, "size": size, "birth": unix(born), "modified": unix(mod), "statusChanged": unix(mod) + 1,
            "userID": 501, "groupID": 501, "mode": mode, "flags": 0, "protectionClass": pclass, "xattrs": None}


def generate() -> None:
    dom1 = "AppDomain-org.example.lanternnotes"
    sqlite_db_v(PKG, VER, f"{SNAP}/{dom1}/{dom1}.db", DDL, {
        "Properties": [{"key": "snapshotFormat", "value": b"\x01"}],
        "FileMetadata": [
            fm("Documents", 7001, 0, t(2, 9, 0, month=8), t(3, 10, 0, month=8), 16877, 0),
            fm("Documents/harbour-sketch.png", 7002, 48211, t(3, 10, 0, month=8), t(3, 10, 5, month=8), 33188, 3),
            fm("Library/Preferences/org.example.lanternnotes.plist", 7003, 512, t(2, 9, 0, month=8), t(4, 21, 30, month=8), 33188, 4),
            fm("Library/latest", 7004, 0, t(4, 21, 31, month=8), t(4, 21, 31, month=8), 41453, 0),
        ],
        "Assets": [{"inode": 7002, "genCount": 3, "recordIDSuffix": "synthetic-asset-1", "assetType": 3, "compressionMethod": 2,
                    "assetSize": 47002}],
        "SymlinkTargets": [{"inode": 7004, "targetPath": "Preferences/org.example.lanternnotes.plist"}],
    })
    dom2 = "HomeDomain"
    sqlite_db_v(PKG, VER, f"{SNAP}/{dom2}/{dom2}.db", DDL, {
        "FileMetadata": [fm("Library/Preferences/com.example.dock.plist", 8001, 1024, t(1, 8, 0, month=7), t(5, 12, 0, month=8), 33152, 4)],
    })
    aid = "ios/com.apple.MobileBackup/snapshot_files"
    write_synth_truth(PKG, VER, [aid], [
        {"artifact": aid, "match": {"path": "Documents/harbour-sketch.png"}, "expect": {
            "domain": dom1, "size": 48211, "modified": "2026-08-03T10:05:00Z", "created": "2026-08-03T10:00:00Z",
            "status_changed": "2026-08-03T10:05:01Z", "protection_class": 3, "mode": 33188, "inode": 7002,
            "asset_size": 47002, "asset_type": 3, "symlink_target": None}},
        {"artifact": aid, "match": {"path": "Library/latest"}, "expect": {
            "symlink_target": "Preferences/org.example.lanternnotes.plist", "asset_size": None}},
        {"artifact": aid, "match": {"path": "Library/Preferences/com.example.dock.plist"}, "expect": {
            "domain": "HomeDomain", "modified": "2026-08-05T12:00:00Z", "size": 1024}},
    ])


if __name__ == "__main__":
    generate()
