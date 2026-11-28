"""Google Photos (iOS) fixtures: Library/Application Support/store/photos-<account id>.db (ServerPhotos + ExtendedPhotos)
and photos-shared.db (LocalAssets). Status: tested, value checks in truth/com.google.photos/26.3.

Structure from `flowN6 inspect` of a real iOS 26.3 app container. ExtendedPhotos.mcMediaItem is zlib-compressed
protobuf; field 2 is the media item: 2.4 file name, 2.7 capture time (= ServerPhotos.timestampMs, Unix ms),
2.9 a later Unix-ms time (>= capture time). ServerPhotos.latitudeLongitudeE7 packs latitude*1e7 in the high and
longitude*1e7 (signed 32 bit) in the low 32 bits.
"""

import zlib

from seedlib import UUID1, sqlite_db_v, t, unix_ms, write_synth_truth

PACKAGES: list[str] = []
PKG = "com.google.photos"
VER = "26.3"
STORE = f"private/var/mobile/Containers/Data/Application/{UUID1}/Library/Application Support/store"

PHOTOS = """
CREATE TABLE ServerPhotos (autoAwesomeType INTEGER, mediaKey TEXT PRIMARY KEY, widthAndHeight INTEGER, flags INTEGER, localDedupKey TEXT,
  timestampMs INTEGER, subSecTime INTEGER, timeZoneOffsetHoursTimes4 INTEGER, clientCreationTimestampMs INTEGER, fileOrdering INTEGER,
  collectionPosition INTEGER, size INTEGER, latitudeLongitudeE7 INTEGER, contentVersion INTEGER, videoDurationMs INTEGER, burstId TEXT,
  burstScore INTEGER, groupId TEXT, groupPrimaryScore INTEGER, showcaseScore INTEGER, clusterIndexKeys TEXT, clusterVideoData BLOB,
  collectionMediaKey TEXT, quotaChargedBytes INTEGER, storagePolicy INTEGER, favoriteLastModTimeSecs INTEGER);
CREATE TABLE ExtendedPhotos (mediaKey TEXT PRIMARY KEY, mcMediaItem BLOB);
CREATE TABLE ServerTombstones (mediaKey TEXT PRIMARY KEY, localDedupKey TEXT, tombstoneFlag INTEGER);
"""

SHARED = """
CREATE TABLE LocalAssets (assetID TEXT PRIMARY KEY, localDedupKey TEXT, size INTEGER, localDedupKeyTimeMs INTEGER, editListVersionId INTEGER,
  flags INTEGER, viewCount INTEGER, shareCount INTEGER, caption TEXT);
CREATE TABLE LocalAssetState (blob BLOB);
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


def _ld(field: int, payload: bytes) -> bytes:
    return _varint(field << 3 | 2) + _varint(len(payload)) + payload


def _vi(field: int, value: int) -> bytes:
    return _varint(field << 3) + _varint(value)


def media_item(key: str, name: str, taken_ms: int, later_ms: int) -> bytes:
    item = _ld(1, key.encode()) + _ld(4, name.encode()) + _vi(7, taken_ms) + _vi(9, later_ms)
    return zlib.compress(_ld(1, key.encode()) + _ld(2, item), 9)


def e7(lat: float, lon: float) -> int:
    la, lo = round(lat * 1e7), round(lon * 1e7)
    return (la << 32) | (lo & 0xFFFFFFFF)


def generate() -> None:
    k1, k2, k3 = "AF1QipSyntheticMediaKey0000000000000001", "AF1QipSyntheticMediaKey0000000000000002", "AF1QipSyntheticMediaKey0000000000000003"
    w1, w2, w3 = t(9, 14, 20, month=9), t(10, 6, 5, month=9), t(11, 22, 40, month=9)
    sqlite_db_v(PKG, VER, f"{STORE}/photos-100000000000000000001.db", PHOTOS, {
        "ServerPhotos": [
            {"mediaKey": k1, "autoAwesomeType": 0, "widthAndHeight": (3024 << 16) | 4032, "flags": 0, "localDedupKey": "dedupAAAAAAAAAAAAAAAAAAAAAA1",
             "timestampMs": unix_ms(w1), "subSecTime": 0, "timeZoneOffsetHoursTimes4": 8, "clientCreationTimestampMs": unix_ms(w1) + 1500,
             "size": 2457600, "latitudeLongitudeE7": e7(0.4512345, 0.2345678), "contentVersion": 52, "videoDurationMs": None,
             "collectionMediaKey": None, "quotaChargedBytes": 2457600, "storagePolicy": 2},
            {"mediaKey": k2, "autoAwesomeType": 0, "widthAndHeight": (720 << 16) | 1280, "flags": 0, "localDedupKey": "dedupAAAAAAAAAAAAAAAAAAAAAA2",
             "timestampMs": unix_ms(w2), "subSecTime": 0, "timeZoneOffsetHoursTimes4": -28, "clientCreationTimestampMs": 0,
             "size": 15728640, "latitudeLongitudeE7": None, "contentVersion": 60, "videoDurationMs": 12345,
             "collectionMediaKey": "AF1QipSyntheticAlbumKey00000000000001", "quotaChargedBytes": 15728640, "storagePolicy": 1},
            {"mediaKey": k3, "autoAwesomeType": 0, "widthAndHeight": (1080 << 16) | 1920, "flags": 0, "localDedupKey": None,
             "timestampMs": unix_ms(w3), "subSecTime": 0, "timeZoneOffsetHoursTimes4": 0, "clientCreationTimestampMs": unix_ms(w3),
             "size": 524288, "latitudeLongitudeE7": e7(0.9, 0.1), "contentVersion": 70, "videoDurationMs": None,
             "collectionMediaKey": None, "quotaChargedBytes": 0, "storagePolicy": 2},
        ],
        "ExtendedPhotos": [{"mediaKey": k1, "mcMediaItem": media_item(k1, "IMG_0412.HEIC", unix_ms(w1), unix_ms(w1) + 3_600_000)},
                           {"mediaKey": k2, "mcMediaItem": media_item(k2, "harbour_walk.MOV", unix_ms(w2), unix_ms(w2) + 60_000)}],
    })
    sqlite_db_v(PKG, VER, f"{STORE}/photos-shared.db", SHARED, {
        "LocalAssets": [
            {"assetID": "00000000-0000-4000-8000-0000000000A1/L0/001", "localDedupKey": "dedupAAAAAAAAAAAAAAAAAAAAAA1", "size": 2457600,
             "localDedupKeyTimeMs": unix_ms(w1) + 90_000, "editListVersionId": None, "flags": 4096, "viewCount": None, "shareCount": None,
             "caption": None},
            {"assetID": "00000000-0000-4000-8000-0000000000A2/L0/001", "localDedupKey": "dedupAAAAAAAAAAAAAAAAAAAAAA2", "size": 15728640,
             "localDedupKeyTimeMs": unix_ms(w2) + 30_000, "editListVersionId": 2, "flags": 4096, "viewCount": 3, "shareCount": 1,
             "caption": "Harbour at dawn"},
        ],
        "LocalAssetState": [{"blob": b"bplist00"}],
    })
    sp, la = "ios/com.google.photos/server_photos", "ios/com.google.photos/local_assets"
    write_synth_truth(PKG, VER, [sp, la], [
        {"artifact": sp, "match": {"id": k1}, "expect": {
            "timestamp": "2026-09-09T14:20:00Z", "file_name": "IMG_0412.HEIC", "item_time_2": "2026-09-09T15:20:00Z",
            "tz_offset_min": 120, "latitude": 0.4512345, "longitude": 0.2345678, "size": 2457600, "video_duration_s": None,
            "client_created": "2026-09-09T14:20:01Z", "local_dedup_key": "dedupAAAAAAAAAAAAAAAAAAAAAA1"}},
        {"artifact": sp, "match": {"id": k2}, "expect": {
            "file_name": "harbour_walk.MOV", "tz_offset_min": -420, "latitude": None, "longitude": None, "video_duration_s": 12.345,
            "client_created": None, "album_key": "AF1QipSyntheticAlbumKey00000000000001"}},
        {"artifact": sp, "match": {"id": k3}, "expect": {"file_name": None, "item_time_2": None, "latitude": 0.9, "longitude": 0.1,
                                                         "local_dedup_key": None}},
        {"artifact": la, "match": {"id": "00000000-0000-4000-8000-0000000000A1/L0/001"}, "expect": {
            "timestamp": "2026-09-09T14:21:30Z", "size": 2457600, "local_dedup_key": "dedupAAAAAAAAAAAAAAAAAAAAAA1", "caption": None,
            "view_count": None}},
        {"artifact": la, "match": {"id": "00000000-0000-4000-8000-0000000000A2/L0/001"}, "expect": {
            "caption": "Harbour at dawn", "view_count": 3, "share_count": 1, "edit_version": 2}},
    ])


if __name__ == "__main__":
    generate()
