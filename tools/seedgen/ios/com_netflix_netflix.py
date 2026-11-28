"""Netflix (iOS) fixture: the GraphQL normalized cache Library/gqlData/<profile guid>-<app version>-gql1.3.db
(status: tested value checks in truth/com.netflix.Netflix/26.5).

Structure from `flowN6 inspect` of an iOS 26.5 app container (app versions 18.39-18.48): one table
records(_id, key UNIQUE, record JSON). key is the cache key: "UnifiedEntity:Video:<video id>" for titles (record
__typename Movie/Show/Season/Episode), "<that key>.bookmark" for the watch position of a video (VideoBookmark:
position = seconds, lastModified = ISO 8601 UTC), "<show key>.seasons(first:50).edges.<n>" for the season list,
"QUERY_ROOT.account.profiles.<n>" for the account's profiles and "QUERY_ROOT.currentProfile" for the profile the
file belongs to. References between records are {"$reference": "<key>"}. All values are invented.
"""

import json

from seedlib import sqlite_db_v, write_synth_truth

PACKAGES: list[str] = []          # value checks are written by generate()
PKG = "com.netflix.Netflix"
VER = "26.5"
APP = "private/var/mobile/Containers/Data/Application/00000000-0000-4000-8000-0000000000b1"
PROFILE = "QQQQTESTPROFILE0000000000A"
KIDS = "QQQQTESTPROFILE0000000000B"

DDL = """
CREATE TABLE IF NOT EXISTS "records" ("_id" INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, "key" TEXT NOT NULL UNIQUE, "record" TEXT NOT NULL);
CREATE UNIQUE INDEX "index_records_on_key" ON "records" ("key");
"""


def ref(key: str) -> dict:
    return {"$reference": key}


def video(vid: int) -> str:
    return f"UnifiedEntity:Video:{vid}"


def generate() -> None:
    show, season1, season2, ep1, ep2, ep3, movie, other = 90000001, 90000010, 90000020, 90000011, 90000012, 90000021, 90000100, 90000200
    recs: list[tuple[str, dict]] = [
        ("QUERY_ROOT", {"__typename": "Query", "currentProfile": ref("QUERY_ROOT.currentProfile"), "account": ref("QUERY_ROOT.account")}),
        ("QUERY_ROOT.currentProfile", {"__typename": "Profile", "guid": PROFILE}),
        ("QUERY_ROOT.account", {"__typename": "Account", "memberSince": "2025-02-01T10:00:00.000Z",
                                "profiles": [ref("QUERY_ROOT.account.profiles.0"), ref("QUERY_ROOT.account.profiles.1")]}),
        ("QUERY_ROOT.account.profiles.0", {
            "__typename": "Profile", "guid": PROFILE, "name": "Brambleton", "isKids": False, "isAccountOwner": True,
            "createdAt": "2025-02-01T10:05:00.000Z", "primaryLanguage": "en-GB", "secondaryLanguages": ["fr"],
            "isPinLocked": False, "lockPin": None, "maturityRating": ref("QUERY_ROOT.account.profiles.0.maturityRating")}),
        ("QUERY_ROOT.account.profiles.0.maturityRating", {"__typename": "ProfileMaturityRating", "labels": ["16+"], "value": 3,
                                                          "level": 1000000, "isHighest": True, "isLowest": False}),
        ("QUERY_ROOT.account.profiles.1", {
            "__typename": "Profile", "guid": KIDS, "name": "Kiddo Cove", "isKids": True, "isAccountOwner": False,
            "createdAt": "2026-03-14T16:20:00.000Z", "primaryLanguage": "en-GB", "secondaryLanguages": [],
            "isPinLocked": True, "lockPin": None, "maturityRating": ref("QUERY_ROOT.account.profiles.1.maturityRating")}),
        ("QUERY_ROOT.account.profiles.1.maturityRating", {"__typename": "ProfileMaturityRating", "labels": ["7+"], "value": 1,
                                                          "level": 70, "isHighest": False, "isLowest": False}),
        # a show with two seasons, three episodes, one movie, one title in My List without a bookmark
        (video(show), {"__typename": "Show", "videoId": show, "unifiedEntityId": f"Video:{show}", "title": "The Quiet Harbour",
                       "isInPlaylist": True, "isAvailable": True, "currentEpisode": ref(video(ep3)),
                       "seasons(first:50)": ref(f"{video(show)}.seasons(first:50)")}),
        (f"{video(show)}.seasons(first:50)", {"__typename": "SeasonsConnection",
                                              "edges": [ref(f"{video(show)}.seasons(first:50).edges.0"), ref(f"{video(show)}.seasons(first:50).edges.1")]}),
        (f"{video(show)}.seasons(first:50).edges.0", {"__typename": "SeasonEdge", "node": ref(video(season1))}),
        (f"{video(show)}.seasons(first:50).edges.1", {"__typename": "SeasonEdge", "node": ref(video(season2))}),
        (video(season1), {"__typename": "Season", "videoId": season1, "unifiedEntityId": f"Video:{season1}", "number": 1,
                          "numberLabelV2": "Season 1"}),
        (video(season2), {"__typename": "Season", "videoId": season2, "unifiedEntityId": f"Video:{season2}", "number": 2,
                          "numberLabelV2": "Season 2"}),
        (video(ep1), {"__typename": "Episode", "videoId": ep1, "unifiedEntityId": f"Video:{ep1}", "title": "Low Tide", "number": 1,
                      "runtimeSec": 2700, "hasWatchedToEnd": False, "hasNeverBeenWatched": False, "parentSeason": ref(video(season1)),
                      "bookmark": ref(f"{video(ep1)}.bookmark")}),
        (f"{video(ep1)}.bookmark", {"__typename": "VideoBookmark", "position": 2650, "lastModified": "2026-11-01T20:45:10.000Z",
                                    "interactivePlaybackProgressPercentage": None}),
        (video(ep2), {"__typename": "Episode", "videoId": ep2, "unifiedEntityId": f"Video:{ep2}", "title": "Fog Signals", "number": 2,
                      "runtimeSec": 2820, "hasWatchedToEnd": False, "hasNeverBeenWatched": False, "parentSeason": ref(video(season1)),
                      "bookmark": ref(f"{video(ep2)}.bookmark")}),
        (f"{video(ep2)}.bookmark", {"__typename": "VideoBookmark", "position": 1210, "lastModified": "2026-11-02T21:03:44.000Z",
                                    "interactivePlaybackProgressPercentage": None}),
        (video(ep3), {"__typename": "Episode", "videoId": ep3, "unifiedEntityId": f"Video:{ep3}", "title": "Second Light", "number": 1,
                      "runtimeSec": 3000, "hasWatchedToEnd": False, "hasNeverBeenWatched": True, "parentSeason": ref(video(season2)),
                      "bookmark": ref(f"{video(ep3)}.bookmark")}),
        (f"{video(ep3)}.bookmark", {"__typename": "VideoBookmark", "position": 0, "lastModified": "2026-11-02T21:50:00.000Z",
                                    "interactivePlaybackProgressPercentage": None}),
        (video(movie), {"__typename": "Movie", "videoId": movie, "unifiedEntityId": f"Video:{movie}", "title": "Paper Lanterns",
                        "isInPlaylist": False, "runtimeSec": 6000, "bookmark": ref(f"{video(movie)}.bookmark")}),
        (f"{video(movie)}.bookmark", {"__typename": "VideoBookmark", "position": 5400, "lastModified": "2026-10-28T19:30:00.000Z",
                                      "interactivePlaybackProgressPercentage": 90}),
        (video(other), {"__typename": "Movie", "videoId": other, "unifiedEntityId": f"Video:{other}", "title": "Northern Kites",
                        "isInPlaylist": True}),
    ]
    rows = [{"_id": i + 1, "key": k, "record": json.dumps(v, separators=(",", ":"))} for i, (k, v) in enumerate(recs)]
    sqlite_db_v(PKG, VER, f"{APP}/Library/gqlData/{PROFILE}-18.48.1-gql1.3.db", DDL, {"records": rows})

    pr, va, ml = "ios/com.netflix.Netflix/profiles", "ios/com.netflix.Netflix/viewing_activity", "ios/com.netflix.Netflix/my_list"
    write_synth_truth(PKG, VER, [pr, va, ml], [
        {"artifact": pr, "match": {"id": PROFILE}, "expect": {
            "name": "Brambleton", "kids": False, "account_owner": True, "created": "2025-02-01T10:05:00Z", "language": "en-GB",
            "pin_locked": False, "maturity": "16+", "current": True}},
        {"artifact": pr, "match": {"id": KIDS}, "expect": {"name": "Kiddo Cove", "kids": True, "current": False, "maturity": "7+",
                                                         "created": "2026-03-14T16:20:00Z"}},
        {"artifact": va, "match": {"id": str(ep1)}, "expect": {
            "last_watched": "2026-11-01T20:45:10Z", "title": "Low Tide", "kind": "Episode", "show": "The Quiet Harbour",
            "show_id": str(show), "season": 1, "episode": 1, "position_s": 2650, "runtime_s": 2700, "watched_to_end": False,
            "profile_guid": PROFILE, "profile": "Brambleton"}},
        {"artifact": va, "match": {"id": str(ep3)}, "expect": {"season": 2, "episode": 1, "position_s": 0, "title": "Second Light"}},
        {"artifact": va, "match": {"id": str(movie)}, "expect": {
            "kind": "Movie", "title": "Paper Lanterns", "show": None, "season": None, "position_s": 5400, "progress_pct": 90,
            "last_watched": "2026-10-28T19:30:00Z"}},
        {"artifact": ml, "match": {"id": str(show)}, "expect": {"title": "The Quiet Harbour", "kind": "Show", "profile": "Brambleton"}},
        {"artifact": ml, "match": {"id": str(other)}, "expect": {"title": "Northern Kites", "kind": "Movie"}},
    ])


if __name__ == "__main__":
    generate()
