//! Time conversion without external dependency (UTC). The frontend display picks the zone itself;
//! server, CSV and reports write UTC so nothing depends on the machine's zone.

/// Days since 1970-01-01 for a calendar date (proleptic Gregorian calendar).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `2026-10-20T14:03:12.123Z` – exactly the format in which the case file stores datetime values
/// (and which `Date.prototype.toISOString` returns in the browser).
pub fn iso_from_ms(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(86_400_000));
    let rem = ms.rem_euclid(86_400_000);
    let secs = rem / 1000;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60,
        rem % 1000
    )
}

/// Local wall-clock time without a zone, stored as if UTC (ADR 0088): like [`iso_from_ms`] without
/// the `Z`, which would claim an instant nobody knows.
pub fn wall_from_ms(ms: i64) -> String {
    let mut s = iso_from_ms(ms);
    s.pop();
    s
}

/// Display as in the viewer: `17.06.2026 16:00:21 UTC`.
pub fn format_utc(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(86_400_000));
    let secs = ms.rem_euclid(86_400_000) / 1000;
    format!(
        "{d:02}.{m:02}.{y} {:02}:{:02}:{:02} UTC",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        assert_eq!(civil_from_days(days_from_civil(2026, 6, 17)), (2026, 6, 17));
        assert_eq!(iso_from_ms(1_781_704_821_123), "2026-06-17T14:00:21.123Z");
        assert_eq!(format_utc(1_767_225_600_000), "01.01.2026 00:00:00 UTC");
        assert_eq!(iso_from_ms(-1), "1969-12-31T23:59:59.999Z");
        assert_eq!(wall_from_ms(1_781_704_821_123), "2026-06-17T14:00:21.123");
    }
}
