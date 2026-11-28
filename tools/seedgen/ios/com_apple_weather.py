"""Weather (iOS 26) fixture: mobile/Library/Weather/weather-data.db, table lastFetch.

Structure from `flowN6 inspect` of an iOS 26.3 weather-data.db: one row per requested coordinate (rounded, id
"<lat>,<lon>") with the Unix-seconds time of the last weather fetch and the fetched products. Only lastFetch is
filled; the forecast tables of the real file are caches. Coordinates are inside the PII test rectangle.
"""

from seedlib import COORDS, sqlite_db_v, t, unix, write_synth_truth

PACKAGES: list[str] = []          # existing com.apple.weather descriptions are seeds with their own fixtures
PKG = "com.apple.weather"
VER = "26.3"
DB = "private/var/mobile/Library/Weather/weather-data.db"

DDL = """
CREATE TABLE lastFetch (latitude DOUBLE NOT NULL, longitude DOUBLE NOT NULL, id TEXT NOT NULL, timestamp DOUBLE NOT NULL,
  products TEXT NOT NULL, PRIMARY KEY (latitude, longitude, id));
CREATE TABLE locationInfo (latitude DOUBLE NOT NULL, longitude DOUBLE NOT NULL, id TEXT NOT NULL, modified DOUBLE NOT NULL,
  expires DOUBLE NOT NULL, model BLOB NOT NULL, diagnosticsModel BLOB, PRIMARY KEY (latitude, longitude, id));
"""


def generate() -> None:
    (la1, lo1), (la2, lo2) = COORDS[0], COORDS[1]
    rows = [
        {"latitude": round(la1, 3), "longitude": round(lo1, 3), "id": f"{la1:.3f},{lo1:.3f}", "timestamp": unix(t(3, 7, 45, month=10)) + 0.5,
         "products": "currentWeather,hourForecast,dayForecast,airQuality"},
        {"latitude": round(la2, 3), "longitude": round(lo2, 3), "id": f"{la2:.3f},{lo2:.3f}", "timestamp": unix(t(9, 21, 10, month=10)),
         "products": "currentWeather,weatherAlerts"},
    ]
    sqlite_db_v(PKG, VER, DB, DDL, {"lastFetch": rows})
    aid = "ios/com.apple.weather/fetched_locations"
    write_synth_truth(PKG, VER, [aid], [
        {"artifact": aid, "match": {"location_id": f"{la1:.3f},{lo1:.3f}"}, "expect": {
            "latitude": round(la1, 3), "longitude": round(lo1, 3), "timestamp": "2026-10-03T07:45:00Z",
            "products": "currentWeather,hourForecast,dayForecast,airQuality"}},
        {"artifact": aid, "match": {"location_id": f"{la2:.3f},{lo2:.3f}"}, "expect": {
            "timestamp": "2026-10-09T21:10:00Z", "products": "currentWeather,weatherAlerts"}},
    ])


if __name__ == "__main__":
    generate()
