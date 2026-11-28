"""Biome set App.Shortcut.Entity (iOS 26) fixtures: Biome/sets/Default/App.Shortcut.Entity/sourceIdentifier=<bundle>/Database/Set.db.

Structure from `flowN6 inspect` of iOS 26.3 Set.db files: provenance (one row per donated item, content_state 2 =
removed, then no content/instance), instance (modified = donation time, Unix microseconds), content (protobuf:
1 display name, 2 entity identifier, 3 entity type name, 4 type identifier). Values are invented.

iOS 26.5 layout (generate_265): no provenance/instance tables any more; metacontent_provenance holds one row per
donated item (written_date, deleted_date in Unix microseconds, content_hash -> content) plus run markers without
hashes; content of removed items is gone from content. Fixture under fixtures/com.apple.biome/26.5/.
"""

from seedlib import sqlite_db_v, t, unix_us, write_synth_truth

PACKAGES: list[str] = []
PKG = "com.apple.biome"
VER = "26.3"
VER2 = "26.5"
BASE = "private/var/mobile/Library/Biome/sets/Default/App.Shortcut.Entity"

DDL = """
CREATE TABLE "device" ("device_row_id" integer PRIMARY KEY, "device_uuid" blob NOT NULL, "ids_device_id" varchar NULLABLE,
  "device_platform" integer NOT NULL, "options" integer NOT NULL, "resource_generation" integer NOT NULL,
  "attestation_generation" integer NOT NULL, "delta_generation" integer NOT NULL, "expiration_date" integer NULLABLE);
CREATE TABLE "provenance" ("provenance_row_id" integer PRIMARY KEY, "device_row_id" integer NOT NULL, "instance_hash" integer NULLABLE,
  "content_hash" integer NULLABLE, "content_sequence_number" integer NOT NULL, "content_state" integer NOT NULL,
  "metacontent_sequence_number" integer NULLABLE, "metacontent_state" integer NULLABLE, "content_sequence_number_end_of_run" integer NULLABLE,
  "metacontent_sequence_number_end_of_run" integer NULLABLE);
CREATE TABLE "instance" ("source_item_id_hash" integer NOT NULL, "provenance_row_id" integer NOT NULL, "modified" integer NOT NULL,
  PRIMARY KEY ("source_item_id_hash"));
CREATE TABLE "content" ("content_hash" integer NOT NULL, "content" blob NOT NULL, PRIMARY KEY ("content_hash"));
CREATE TABLE "metacontent" ("instance_hash" integer NOT NULL, "metacontent" blob NOT NULL, PRIMARY KEY ("instance_hash"));
CREATE TABLE "keyvalue" ("key" varchar PRIMARY KEY, "string_value" varchar NULLABLE, "integer_value" integer NULLABLE, "data_value" blob NULLABLE);
"""


def ld(field: int, payload: bytes) -> bytes:
    return bytes([(field << 3) | 2, len(payload)]) + payload


def entity(name: str, ident: str, type_name: str, type_id: str) -> bytes:
    return ld(1, name.encode()) + ld(2, ident.encode()) + ld(3, type_name.encode()) + ld(4, type_id.encode())


def generate() -> None:
    donated = unix_us(t(6, 20, 15, month=10))
    items = [  # (provenance, instance hash, content hash, state, content)
        (1, 1001, 2001, 1, entity("Harbour Trip", "00000000-0000-4000-8000-00000000c001", "FolderEntity",
                                  "AppIntents.EntityTypeIdentifier<NotesFolderEntity>")),
        (2, 1002, 2002, 1, entity("Tide tables for the weekend", "00000000-0000-4000-8000-00000000c002", "NoteEntity",
                                  "AppIntents.EntityTypeIdentifier<NotesNoteEntity>")),
        (3, 1003, 2003, 2, None),
    ]
    prov, inst, cont, meta = [], [], [], []
    for pid, ih, ch, state, c in items:
        prov.append({"provenance_row_id": pid, "device_row_id": 1, "instance_hash": ih, "content_hash": ch, "content_sequence_number": pid,
                     "content_state": state, "metacontent_sequence_number": pid, "metacontent_state": state})
        if c is not None:
            inst.append({"source_item_id_hash": 3000 + pid, "provenance_row_id": pid, "modified": donated})
            cont.append({"content_hash": ch, "content": c})
            meta.append({"instance_hash": ih, "metacontent": ld(1, f"00000000-0000-4000-8000-00000000c00{pid}".encode())})
    sqlite_db_v(PKG, VER, f"{BASE}/sourceIdentifier=com.apple.mobilenotes/Database/Set.db", DDL, {
        "device": [{"device_row_id": 1, "device_uuid": bytes(16), "device_platform": 2, "options": 1, "resource_generation": 3,
                    "attestation_generation": 1, "delta_generation": 2}],
        "provenance": prov, "instance": inst, "content": cont, "metacontent": meta,
        "keyvalue": [{"key": "localHighestContent", "integer_value": 3}]})
    aid = "ios/com.apple.biome/app_shortcut_entities"
    write_synth_truth(PKG, VER, [aid], [
        {"artifact": aid, "match": {"id": "1"}, "expect": {
            "name": "Harbour Trip", "entity_id": "00000000-0000-4000-8000-00000000c001", "entity_type": "FolderEntity",
            "type_identifier": "AppIntents.EntityTypeIdentifier<NotesFolderEntity>", "donated": "2026-10-06T20:15:00Z",
            "deleted": False}},
        {"artifact": aid, "match": {"id": "2"}, "expect": {"name": "Tide tables for the weekend", "entity_type": "NoteEntity"}},
        {"artifact": aid, "match": {"id": "3"}, "expect": {"name": None, "donated": None, "deleted": True}},
    ])
    generate_265()


DDL_265 = """
CREATE TABLE "device" ("device_row_id" integer PRIMARY KEY, "device_uuid" blob NOT NULL, "ids_device_id" varchar NULLABLE,
  "device_platform" integer NOT NULL, "options" integer NOT NULL, "resource_generation" integer NOT NULL,
  "attestation_generation" integer NOT NULL, "delta_generation" integer NOT NULL, "expiration_date" integer NULLABLE);
CREATE TABLE "content_provenance" ("device_row_id" integer NOT NULL, "content_hash" integer NULLABLE, "sequence_number" integer NOT NULL,
  "deleted_run_length" integer NOT NULL, "deleted_date" integer NULLABLE);
CREATE TABLE "metacontent_provenance" ("device_row_id" integer NOT NULL, "source_item_id_hash" integer NULLABLE, "instance_hash" integer NULLABLE,
  "content_hash" integer NULLABLE, "sequence_number" integer NOT NULL, "deleted_run_length" integer NOT NULL, "written_date" integer NULLABLE,
  "deleted_date" integer NULLABLE);
CREATE TABLE "content" ("content_hash" integer NOT NULL, "content" blob NOT NULL, PRIMARY KEY ("content_hash"));
CREATE TABLE "metacontent" ("instance_hash" integer NOT NULL, "metacontent" blob NOT NULL, PRIMARY KEY ("instance_hash"));
CREATE TABLE "keyvalue" ("key" varchar PRIMARY KEY, "string_value" varchar NULLABLE, "integer_value" integer NULLABLE, "data_value" blob NULLABLE);
"""


def generate_265() -> None:
    first, second, removed_at = unix_us(t(2, 9, 30, month=11)), unix_us(t(4, 18, 0, month=11)), unix_us(t(4, 18, 0, month=11))
    items = [  # (sequence, content hash, written, deleted, content or None when removed)
        (12, 5001, first, removed_at, None),
        (13, 5002, second, None, entity("Lighthouse Walk", "00000000-0000-4000-8000-00000000c101", "AlbumEntity",
                                       "AppIntents.EntityTypeIdentifier<PhotosAlbumEntity>")),
        (14, 5003, second, None, entity("Tide Pools", "00000000-0000-4000-8000-00000000c102", "AlbumEntity",
                                       "AppIntents.EntityTypeIdentifier<PhotosAlbumEntity>")),
    ]
    mp = [{"device_row_id": 1, "sequence_number": 11, "deleted_run_length": 1}]          # run marker without hashes
    cp = [{"device_row_id": 1, "sequence_number": 11, "deleted_run_length": 1}]
    cont, meta = [], []
    for seq, ch, written, deleted, c in items:
        mp.append({"device_row_id": 1, "source_item_id_hash": 7000 + seq, "instance_hash": 6000 + seq, "content_hash": ch,
                   "sequence_number": seq, "deleted_run_length": 0, "written_date": written, "deleted_date": deleted})
        cp.append({"device_row_id": 1, "content_hash": ch, "sequence_number": seq, "deleted_run_length": 0, "deleted_date": deleted})
        if c is not None:
            cont.append({"content_hash": ch, "content": c})
            meta.append({"instance_hash": 6000 + seq, "metacontent": ld(1, f"00000000-0000-4000-8000-00000000c1{seq:02d}".encode())})
    sqlite_db_v(PKG, VER2, f"{BASE}/sourceIdentifier=com.apple.mobileslideshow/Database/Set.db", DDL_265, {
        "device": [{"device_row_id": 1, "device_uuid": bytes(16), "device_platform": 2, "options": 1, "resource_generation": 5,
                    "attestation_generation": 1, "delta_generation": 4}],
        "content_provenance": cp, "metacontent_provenance": mp, "content": cont, "metacontent": meta,
        "keyvalue": [{"key": "localHighestContent", "integer_value": 14}]})
    aid = "ios/com.apple.biome/app_shortcut_entities"
    write_synth_truth(PKG, VER2, [aid], [
        {"artifact": aid, "match": {"id": "13"}, "expect": {
            "name": "Lighthouse Walk", "entity_id": "00000000-0000-4000-8000-00000000c101", "entity_type": "AlbumEntity",
            "type_identifier": "AppIntents.EntityTypeIdentifier<PhotosAlbumEntity>", "donated": "2026-11-04T18:00:00Z",
            "deleted": False, "deleted_at": None, "content_state": None}},
        {"artifact": aid, "match": {"id": "14"}, "expect": {"name": "Tide Pools"}},
        {"artifact": aid, "match": {"id": "12"}, "expect": {"name": None, "donated": "2026-11-02T09:30:00Z", "deleted": True,
                                                          "deleted_at": "2026-11-04T18:00:00Z"}},
    ])


if __name__ == "__main__":
    generate()
