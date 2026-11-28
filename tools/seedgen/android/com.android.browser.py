"""Seed fixture for com.android.browser: app_geolocation/CachedGeoposition.db (table CachedPosition).
Coordinates inside the PII test rectangle. Synthetic values."""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.android.browser"

SCHEMA = """
CREATE TABLE CachedPosition (latitude DOUBLE, longitude DOUBLE, altitude DOUBLE, accuracy DOUBLE,
  altitudeAccuracy DOUBLE, heading DOUBLE, speed DOUBLE, timestamp INTEGER);
"""


def main() -> None:
    rows = [dict(latitude=0.5123, longitude=0.3377, altitude=None, accuracy=24.0, altitudeAccuracy=None,
                 heading=None, speed=None, timestamp=unix_ms(3, 30, 17, 45, 12))]
    report([sqlite_fixture(PKG, f"data/data/{PKG}/app_geolocation/CachedGeoposition.db", SCHEMA, {"CachedPosition": rows})])


if __name__ == "__main__":
    main()
