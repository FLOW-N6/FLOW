//! datetime conversion: all formats from section 3 → nanoseconds since 1970 (UTC) and back.

use flown6_catalog::DatetimeFormat;

const NS: i128 = 1_000_000_000;
/// Seconds between 1970-01-01 and 2001-01-01 (Cocoa epoch).
pub const COCOA_OFFSET_S: i128 = 978_307_200;
/// Seconds between 1601-01-01 and 1970-01-01 (WebKit/FILETIME epoch).
pub const EPOCH_1601_OFFSET_S: i128 = 11_644_473_600;
/// Days between 1899-12-30 (OLE) and 1970-01-01.
pub const OLE_OFFSET_DAYS: f64 = 25_569.0;

/// Permitted range: year 1 to 9999.
const MIN_NS: i128 = -62_135_596_800 * NS;
const MAX_NS: i128 = 253_402_300_799 * NS + (NS - 1);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TimeError {
    #[error("value `{0}` is not a number")]
    NotNumeric(String),
    #[error("value `{0}` is not an ISO 8601 point in time")]
    BadIso(String),
    #[error("point in time outside year 1..9999")]
    OutOfRange,
    #[error("time zone value `{0}` is not an offset (expected +HH:MM, -HHMM, Z or seconds)")]
    BadZone(String),
}

/// A number for epoch formats: exact if integral, otherwise as f64.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Num {
    Int(i128),
    Float(f64),
}

impl Num {
    pub fn parse(s: &str) -> Option<Num> {
        let t = s.trim();
        if let Ok(i) = t.parse::<i128>() {
            return Some(Num::Int(i));
        }
        t.parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(Num::Float)
    }

    fn scaled(self, ns_per_unit: i128) -> Result<i128, TimeError> {
        match self {
            Num::Int(i) => i.checked_mul(ns_per_unit).ok_or(TimeError::OutOfRange),
            Num::Float(f) => {
                let v = (f * ns_per_unit as f64).round();
                if !v.is_finite() || v.abs() > 1e30 {
                    return Err(TimeError::OutOfRange);
                }
                Ok(v as i128)
            }
        }
    }
}

/// OLE date (days since 1899-12-30) → linear days since 1899-12-30. Before 1899-12-30 the OLE
/// date is not linear: the integer part counts days backwards, the fraction is still the time
/// of day (-1.25 = 1899-12-29 06:00 = linear -0.75).
pub fn ole_linear_days(f: f64) -> f64 {
    if f < 0.0 {
        f.trunc() + f.fract().abs()
    } else {
        f
    }
}

/// OLE date → seconds since 1970 (as float, unchecked range), with the pre-1899 rule of
/// [`ole_linear_days`].
pub fn ole_to_unix_s(days: f64) -> f64 {
    (ole_linear_days(days) - OLE_OFFSET_DAYS) * 86_400.0
}

/// Shifts by the epoch distance; an overflow is out of range.
fn shift(ns: i128, offset: i128) -> Result<i128, TimeError> {
    ns.checked_add(offset).ok_or(TimeError::OutOfRange)
}

/// Converts an epoch value to nanoseconds since 1970 (local time = UTC if no offset follows).
pub fn epoch_to_ns(format: DatetimeFormat, n: Num) -> Result<i128, TimeError> {
    let ns = match format {
        DatetimeFormat::UnixS => n.scaled(NS)?,
        DatetimeFormat::UnixMs => n.scaled(1_000_000)?,
        DatetimeFormat::UnixUs => n.scaled(1_000)?,
        DatetimeFormat::UnixNs => n.scaled(1)?,
        DatetimeFormat::AppleCocoaS => shift(n.scaled(NS)?, COCOA_OFFSET_S * NS)?,
        DatetimeFormat::AppleCocoaNs => shift(n.scaled(1)?, COCOA_OFFSET_S * NS)?,
        DatetimeFormat::WebkitUs => shift(n.scaled(1_000)?, -EPOCH_1601_OFFSET_S * NS)?,
        DatetimeFormat::Filetime => shift(n.scaled(100)?, -EPOCH_1601_OFFSET_S * NS)?,
        DatetimeFormat::OleDate => {
            let days = match n {
                Num::Int(i) => i as f64,
                Num::Float(f) => ole_linear_days(f),
            };
            Num::Float(days - OLE_OFFSET_DAYS).scaled(86_400 * NS)?
        }
        DatetimeFormat::Iso8601 | DatetimeFormat::Clf | DatetimeFormat::Pattern => {
            return Err(TimeError::BadIso(format!("{n:?}")));
        }
    };
    check_range(ns)
}

/// Inverse of [`epoch_to_ns`] (for round-trip tests and the synthesizer).
pub fn ns_to_epoch(format: DatetimeFormat, ns: i128) -> Num {
    match format {
        DatetimeFormat::UnixS => Num::Int(ns.div_euclid(NS)),
        DatetimeFormat::UnixMs => Num::Int(ns.div_euclid(1_000_000)),
        DatetimeFormat::UnixUs => Num::Int(ns.div_euclid(1_000)),
        DatetimeFormat::UnixNs => Num::Int(ns),
        DatetimeFormat::AppleCocoaS => {
            let rel = ns.saturating_sub(COCOA_OFFSET_S * NS);
            if rel % NS == 0 {
                Num::Int(rel / NS)
            } else {
                Num::Float(rel as f64 / NS as f64)
            }
        }
        DatetimeFormat::AppleCocoaNs => Num::Int(ns.saturating_sub(COCOA_OFFSET_S * NS)),
        DatetimeFormat::WebkitUs => Num::Int(
            ns.saturating_add(EPOCH_1601_OFFSET_S * NS)
                .div_euclid(1_000),
        ),
        DatetimeFormat::Filetime => {
            Num::Int(ns.saturating_add(EPOCH_1601_OFFSET_S * NS).div_euclid(100))
        }
        DatetimeFormat::OleDate => {
            let x = ns as f64 / (86_400.0 * NS as f64) + OLE_OFFSET_DAYS;
            let day = x.floor();
            // Inverse of the pre-1899 rule in `epoch_to_ns`: day counted backwards, time positive.
            Num::Float(if day < 0.0 { day - (x - day) } else { x })
        }
        DatetimeFormat::Iso8601 | DatetimeFormat::Clf | DatetimeFormat::Pattern => Num::Int(ns),
    }
}

pub(crate) fn check_range(ns: i128) -> Result<i128, TimeError> {
    if (MIN_NS..=MAX_NS).contains(&ns) {
        Ok(ns)
    } else {
        Err(TimeError::OutOfRange)
    }
}

/// Cocoa seconds (`f64`, since 2001) → nanoseconds since 1970, as plist data carries them.
/// `None` if the value is not finite or lies outside year 1..9999: such a
/// value is not a point in time (NaN would otherwise become 1970-01-01, huge values data garbage).
pub(crate) fn cocoa_date_ns(seconds: f64, round: bool) -> Option<i128> {
    let v = (seconds + COCOA_OFFSET_S as f64) * 1e9;
    if !v.is_finite() || v.abs() > 1e30 {
        return None;
    }
    let v = if round { v.round() } else { v };
    check_range(v as i128).ok()
}

/// Days since 1970-01-01 → (year, month, day). Algorithm after Howard Hinnant.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    // Absurd values (damaged timestamps) must not overflow.
    let z = z.clamp(i64::MIN / 2, i64::MAX / 2) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// (year, month, day) → days since 1970-01-01.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y.clamp(i64::MIN / 1024, i64::MAX / 1024);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Nanoseconds since 1970 → `2026-10-20T14:03:12.123Z` (fractions only as long as needed: 0/3/6/9 digits).
pub fn format_iso(ns: i128) -> String {
    let secs = ns.div_euclid(NS);
    let frac = ns.rem_euclid(NS);
    let days = i64::try_from(secs.div_euclid(86_400)).unwrap_or(if secs < 0 {
        i64::MIN
    } else {
        i64::MAX
    });
    let sod = secs.rem_euclid(86_400) as i64;
    let (y, m, d) = civil_from_days(days);
    let (hh, mm, ss) = (sod / 3600, (sod / 60) % 60, sod % 60);
    let fraction = if frac == 0 {
        String::new()
    } else if frac % 1_000_000 == 0 {
        format!(".{:03}", frac / 1_000_000)
    } else if frac % 1_000 == 0 {
        format!(".{:06}", frac / 1_000)
    } else {
        format!(".{frac:09}")
    };
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}{fraction}Z")
}

/// Rewrite the basic form without separators into the extended form: ISO 8601 basic
/// (`20251104T123456Z`, `20251104T123456.5+0100`) and ASN.1 GeneralizedTime
/// (`20251104123456.123456Z`, keychain and certificates). `None` if `t` does not look like that.
fn basic_to_extended(t: &str) -> Option<String> {
    let b = t.as_bytes();
    if b.len() < 14 || !b[..8].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let time = if b[8] == b'T' || b[8] == b't' { 9 } else { 8 };
    if b.len() < time + 6 || !b[time..time + 6].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let rest = &t[time + 6..];
    if !rest.is_empty() && !matches!(rest.as_bytes()[0], b'.' | b',' | b'Z' | b'z' | b'+' | b'-') {
        return None;
    }
    Some(format!(
        "{}-{}-{}T{}:{}:{}{}",
        &t[0..4],
        &t[4..6],
        &t[6..8],
        &t[time..time + 2],
        &t[time + 2..time + 4],
        &t[time + 4..time + 6],
        rest
    ))
}

/// Year and month (1–12) of a Unix point in time (seconds, UTC).
pub fn year_month(unix_s: i64) -> (i64, i64) {
    let (y, m, _) = civil_from_days(unix_s.div_euclid(86_400));
    (y, i64::from(m))
}

/// Common Log Format `dd/Mon/yyyy:HH:MM:SS ±hhmm` (Apache, Nginx); result like [`parse_iso`].
pub fn parse_clf(s: &str) -> Result<(i128, Option<i64>), TimeError> {
    let bad = || TimeError::BadIso(s.to_string());
    let t = s.trim().trim_start_matches('[').trim_end_matches(']');
    let (dt, zone) = t.split_once(' ').unwrap_or((t, ""));
    let mut p = dt.splitn(3, '/');
    let (day, mon, rest) = (
        p.next().ok_or_else(bad)?,
        p.next().ok_or_else(bad)?,
        p.next().ok_or_else(bad)?,
    );
    let (year, clock) = rest.split_once(':').ok_or_else(bad)?;
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let m = MONTHS
        .iter()
        .position(|x| x.eq_ignore_ascii_case(mon))
        .ok_or_else(bad)?
        + 1;
    let zone = zone.trim();
    let z =
        if zone.len() == 5 && zone.is_ascii() && (zone.starts_with('+') || zone.starts_with('-')) {
            format!("{}:{}", &zone[..3], &zone[3..])
        } else if zone.is_empty() {
            "Z".to_string()
        } else {
            return Err(bad());
        };
    parse_iso(&format!("{year}-{m:02}-{day:0>2}T{clock}{z}")).map_err(|_| bad())
}

/// Parses ISO 8601 (also with a space instead of `T`, without seconds, date only).
/// Returns (nanoseconds as if the values were UTC, offset in seconds if given).
pub fn parse_iso(s: &str) -> Result<(i128, Option<i64>), TimeError> {
    if let Some(ext) = basic_to_extended(s.trim()) {
        return parse_iso(&ext).map_err(|_| TimeError::BadIso(s.to_string()));
    }
    let bad = || TimeError::BadIso(s.to_string());
    let t = s.trim();
    let b = t.as_bytes();
    let num = |from: usize, len: usize| -> Result<i64, TimeError> {
        let part = t.get(from..from + len).ok_or_else(bad)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return Err(bad());
        }
        part.parse::<i64>().map_err(|_| bad())
    };
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return Err(bad());
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo as u32) as i64 {
        return Err(bad());
    }
    let mut i = 10;
    let (mut hh, mut mi, mut ss, mut frac_ns) = (0i64, 0i64, 0i64, 0i128);
    if i < b.len() && (b[i] == b'T' || b[i] == b't' || b[i] == b' ') {
        i += 1;
        hh = num(i, 2)?;
        if b.get(i + 2) != Some(&b':') {
            return Err(bad());
        }
        mi = num(i + 3, 2)?;
        i += 5;
        if b.get(i) == Some(&b':') {
            ss = num(i + 1, 2)?;
            i += 3;
            if matches!(b.get(i), Some(b'.') | Some(b',')) {
                let start = i + 1;
                let mut j = start;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                if j == start {
                    return Err(bad());
                }
                let digits = &t[start..j.min(start + 9)];
                let mut v: i128 = digits.parse().map_err(|_| bad())?;
                for _ in digits.len()..9 {
                    v *= 10;
                }
                frac_ns = v;
                i = j;
            }
        }
        if hh > 23 || mi > 59 || ss > 60 {
            return Err(bad());
        }
    }
    let rest = &t[i..];
    let offset = if rest.is_empty() {
        None
    } else {
        Some(parse_offset(rest).map_err(|_| bad())?)
    };
    let days = days_from_civil(y, mo as u32, d as u32);
    let ns = (i128::from(days) * 86_400 + i128::from(hh * 3600 + mi * 60 + ss)) * NS + frac_ns;
    Ok((check_range(ns)?, offset))
}

/// Days of month `m` (1–12) in year `y` (Gregorian leap years).
pub(crate) fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
    }
}

/// Parses an offset: `Z`, `UTC`, `+02:00`, `-0500`, `+02`.
pub fn parse_offset(s: &str) -> Result<i64, TimeError> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("z") || t.eq_ignore_ascii_case("utc") || t.eq_ignore_ascii_case("gmt")
    {
        return Ok(0);
    }
    let bad = || TimeError::BadZone(s.to_string());
    let (sign, rest) = match t.as_bytes().first() {
        Some(b'+') => (1, &t[1..]),
        Some(b'-') => (-1, &t[1..]),
        _ => return Err(bad()),
    };
    let digits: String = rest.chars().filter(|c| *c != ':').collect();
    if !digits.chars().all(|c| c.is_ascii_digit()) || !(digits.len() == 2 || digits.len() == 4) {
        return Err(bad());
    }
    let h: i64 = digits[..2].parse().map_err(|_| bad())?;
    let m: i64 = if digits.len() == 4 {
        digits[2..].parse().map_err(|_| bad())?
    } else {
        0
    };
    if h > 18 || m > 59 {
        return Err(bad());
    }
    Ok(sign * (h * 3600 + m * 60))
}

#[cfg(test)]
mod tests {
    use super::*;
    use DatetimeFormat as F;

    #[test]
    fn epoch_offsets_do_not_overflow() {
        // i128 at the edge: scaled(1) passes, only the epoch distance would overflow.
        for f in [F::AppleCocoaNs, F::AppleCocoaS] {
            assert_eq!(
                epoch_to_ns(f, Num::Int(i128::MAX)),
                Err(TimeError::OutOfRange)
            );
        }
        assert_eq!(
            epoch_to_ns(F::Filetime, Num::Int(i128::MIN / 100)),
            Err(TimeError::OutOfRange)
        );
        assert_eq!(
            epoch_to_ns(F::WebkitUs, Num::Int(i128::MIN / 1_000)),
            Err(TimeError::OutOfRange)
        );
    }

    const T: i128 = 1_792_504_992 * NS; // 2026-10-20T14:03:12Z

    #[test]
    fn iso_format_and_parse() {
        assert_eq!(format_iso(T), "2026-10-20T14:03:12Z");
        assert_eq!(format_iso(T + 123_000_000), "2026-10-20T14:03:12.123Z");
        assert_eq!(format_iso(T + 1), "2026-10-20T14:03:12.000000001Z");
        assert_eq!(format_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_iso(-NS), "1969-12-31T23:59:59Z");
        assert_eq!(parse_iso("2026-10-20T14:03:12Z"), Ok((T, Some(0))));
        assert_eq!(
            parse_iso("2026-10-20 16:03:12+02:00"),
            Ok((T + 7200 * NS, Some(7200)))
        );
        assert_eq!(
            parse_iso("2026-10-20T14:03:12.5"),
            Ok((T + 500_000_000, None))
        );
        assert_eq!(
            parse_iso("2026-10-20"),
            Ok((T - (14 * 3600 + 3 * 60 + 12) * NS, None))
        );
        assert!(parse_iso("2026-02-30T00:00:00Z").is_err());
        assert!(parse_iso("hello").is_err());
        assert!(parse_iso("2026-10-20T25:00").is_err());
        // Basic form and ASN.1 GeneralizedTime (keychain, certificates)
        assert_eq!(parse_iso("20261020T140312Z"), Ok((T, Some(0))));
        assert_eq!(
            parse_iso("20261020140312.123456Z"),
            Ok((T + 123_456_000, Some(0)))
        );
        assert_eq!(
            parse_iso("20261020T160312+0200"),
            Ok((T + 7200 * NS, Some(7200)))
        );
        assert!(parse_iso("20261320140312Z").is_err());
        assert!(parse_iso("20261020140312xyz").is_err());
        assert!(parse_iso("1792504992000").is_err());
    }

    #[test]
    fn round_trips_all_formats() {
        for f in F::ALL {
            if f == F::Clf {
                assert_eq!(
                    parse_clf("19/Oct/2026:08:04:55 +0200").map(|x| x.1),
                    Ok(Some(7200))
                );
                continue;
            }
            if f == F::Pattern {
                // Text with a pattern (ADR 0089): checked in flown6_catalog::pattern.
                let p = flown6_catalog::pattern::parse("%Y-%m-%dT%H:%M:%S%z", &format_iso(T))
                    .expect("pattern");
                assert_eq!(p.local_ns / 1_000_000_000, T / 1_000_000_000);
                continue;
            }
            if f == F::Iso8601 {
                let s = format_iso(T);
                assert_eq!(parse_iso(&s).map(|x| x.0), Ok(T));
                continue;
            }
            let n = ns_to_epoch(f, T);
            let back = epoch_to_ns(f, n).expect("convert");
            let tol = if f == F::OleDate { 1_000_000 } else { 0 };
            assert!((back - T).abs() <= tol, "{f:?}: {n:?} -> {back} != {T}");
        }
    }

    #[test]
    fn known_values() {
        assert_eq!(
            epoch_to_ns(F::AppleCocoaS, Num::Int(0)),
            Ok(COCOA_OFFSET_S * NS)
        );
        assert_eq!(
            format_iso(epoch_to_ns(F::WebkitUs, Num::Int(13_416_892_192_000_000)).expect("w")),
            "2026-03-02T02:29:52Z"
        );
        assert_eq!(
            format_iso(epoch_to_ns(F::Filetime, Num::Int(116_444_736_000_000_000)).expect("f")),
            "1970-01-01T00:00:00Z"
        );
        assert_eq!(
            format_iso(epoch_to_ns(F::OleDate, Num::Float(25_569.5)).expect("o")),
            "1970-01-01T12:00:00Z"
        );
        assert_eq!(
            epoch_to_ns(F::UnixS, Num::Int(i64::MAX as i128)),
            Err(TimeError::OutOfRange)
        );
    }

    #[test]
    fn ole_dates_before_1899_keep_the_time_of_day() {
        let iso = |f: f64| format_iso(epoch_to_ns(F::OleDate, Num::Float(f)).expect("ole"));
        assert_eq!(iso(-1.25), "1899-12-29T06:00:00Z");
        assert_eq!(iso(-1.0), "1899-12-29T00:00:00Z");
        assert_eq!(iso(0.75), "1899-12-30T18:00:00Z");
        assert_eq!(iso(45_000.5), "2023-03-15T12:00:00Z");
        let ns = epoch_to_ns(F::OleDate, Num::Float(-1.25)).expect("ole");
        assert_eq!(ns_to_epoch(F::OleDate, ns), Num::Float(-1.25));
    }

    #[test]
    fn cocoa_dates_must_be_times() {
        assert_eq!(cocoa_date_ns(0.0, true), Some(COCOA_OFFSET_S * NS));
        assert_eq!(
            cocoa_date_ns(0.5, false),
            Some(COCOA_OFFSET_S * NS + NS / 2)
        );
        for bad in [f64::NAN, f64::INFINITY, 1e300, -1e300, 1e12] {
            assert_eq!(cocoa_date_ns(bad, true), None, "{bad}");
        }
    }

    #[test]
    fn offsets() {
        assert_eq!(parse_offset("+02:00"), Ok(7200));
        assert_eq!(parse_offset("-0530"), Ok(-19800));
        assert_eq!(parse_offset("Z"), Ok(0));
        assert!(parse_offset("Europe/Zurich").is_err());
    }

    /// Damaged time values: non-ASCII in the zone, extreme values – no panic.
    #[test]
    fn absurd_inputs() {
        assert!(parse_clf("10/Feb/2015:12:01:23 +1\u{e9}1").is_err());
        assert!(parse_clf("10/Feb/2015:12:01:23 \u{e9}123").is_err());
        let _ = format_iso(i128::MAX);
        let _ = format_iso(i128::MIN);
        let _ = civil_from_days(i64::MAX);
        let _ = days_from_civil(i64::MIN, u32::MAX, u32::MAX);
        for f in DatetimeFormat::ALL {
            let _ = ns_to_epoch(f, i128::MAX);
            let _ = ns_to_epoch(f, i128::MIN);
        }
    }
}
