//! Time patterns (`format: pattern`, ADR 0089): text dates in any layout, as company exports and
//! tables write them – `19.10.2026 08:00`, `10/19/2026 8:00 PM`, `2026-10-19T08:00:00+02:00`.
//!
//! Directives: `%Y` year (4 digits), `%y` year (2 digits, 2000–2099), `%m` month, `%d` day,
//! `%H` hour (0–23), `%I` hour (1–12, with `%p`), `%M` minute, `%S` second, `%f` fraction of a
//! second (1–9 digits), `%p` AM/PM (also `a.m.`), `%b` month name (English or German, short or
//! long), `%z` offset (`Z`, `+02:00`, `+0200`), `%%` a percent sign. Numbers may have fewer
//! digits than usual (`8:5` for `08:05`). A space in the pattern matches any amount of
//! whitespace; everything else must match literally. Missing parts: date 1970-01-01, time 00:00.

/// A parsed point in time: nanoseconds since 1970 as written (local) and, with `%z`, the offset
/// in seconds east of UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parsed {
    pub local_ns: i128,
    pub offset_s: Option<i64>,
}

const DIRECTIVES: &str = "YymdHIMSfpbz%";

/// Checks a pattern: only known directives, at least one of them.
pub fn check(pattern: &str) -> Result<(), String> {
    let mut chars = pattern.chars();
    let mut any = false;
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some(d) if DIRECTIVES.contains(d) => any |= d != '%',
                Some(d) => return Err(format!("unknown directive %{d}")),
                None => return Err("pattern ends with %".into()),
            }
        }
    }
    if any {
        Ok(())
    } else {
        Err("pattern without a directive (%Y, %d …)".into())
    }
}

const MONTHS: [&[&str]; 12] = [
    &["january", "januar", "jan", "jän", "jänner"],
    &["february", "februar", "feb"],
    &["march", "märz", "mar", "mär", "mrz"],
    &["april", "apr"],
    &["may", "mai"],
    &["june", "juni", "jun"],
    &["july", "juli", "jul"],
    &["august", "aug"],
    &["september", "sept", "sep"],
    &["october", "oktober", "oct", "okt"],
    &["november", "nov"],
    &["december", "dezember", "dec", "dez"],
];

/// Days since 1970-01-01 of a calendar date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// Parses `text` with `pattern`.
pub fn parse(pattern: &str, text: &str) -> Result<Parsed, String> {
    let t: Vec<char> = text.trim().chars().collect();
    let mut i = 0usize;
    let (mut y, mut mo, mut d) = (1970i64, 1u32, 1u32);
    let (mut h, mut mi, mut s, mut ns) = (0u32, 0u32, 0u32, 0u32);
    let mut pm: Option<bool> = None;
    let mut offset = None;
    let num = |i: &mut usize, max: usize| -> Result<u32, String> {
        let start = *i;
        while *i < t.len() && *i - start < max && t[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i == start {
            return Err(format!("number expected at position {}", start + 1));
        }
        t[start..*i]
            .iter()
            .collect::<String>()
            .parse()
            .map_err(|_| "number too large".to_string())
    };
    let mut p = pattern.chars().peekable();
    while let Some(c) = p.next() {
        if c == '%' {
            match p.next() {
                Some('Y') => {
                    let neg = t.get(i) == Some(&'-');
                    if neg {
                        i += 1;
                    }
                    let v = i64::from(num(&mut i, 4)?);
                    y = if neg { -v } else { v };
                }
                Some('y') => y = 2000 + i64::from(num(&mut i, 2)?),
                Some('m') => mo = num(&mut i, 2)?,
                Some('d') => d = num(&mut i, 2)?,
                Some('H') | Some('I') => h = num(&mut i, 2)?,
                Some('M') => mi = num(&mut i, 2)?,
                Some('S') => s = num(&mut i, 2)?,
                Some('f') => {
                    let start = i;
                    let v = num(&mut i, 9)?;
                    let digits = (i - start) as u32;
                    ns = v * 10u32.pow(9 - digits);
                }
                Some('p') => {
                    let rest: String = t[i..].iter().take(4).collect::<String>().to_lowercase();
                    let (is_pm, len) = if rest.starts_with("p.m.") {
                        (true, 4)
                    } else if rest.starts_with("a.m.") {
                        (false, 4)
                    } else if rest.starts_with("pm") {
                        (true, 2)
                    } else if rest.starts_with("am") {
                        (false, 2)
                    } else {
                        return Err(format!("AM/PM expected at position {}", i + 1));
                    };
                    pm = Some(is_pm);
                    i += len;
                }
                Some('b') => {
                    let rest: String = t[i..].iter().collect::<String>().to_lowercase();
                    let mut best: Option<(u32, usize)> = None;
                    for (n, names) in MONTHS.iter().enumerate() {
                        for name in *names {
                            if rest.starts_with(name)
                                && best.is_none_or(|(_, l)| name.chars().count() > l)
                            {
                                best = Some((n as u32 + 1, name.chars().count()));
                            }
                        }
                    }
                    let (m, len) =
                        best.ok_or_else(|| format!("month name expected at position {}", i + 1))?;
                    mo = m;
                    i += len;
                    if t.get(i) == Some(&'.') && !p.peek().is_some_and(|c| *c == '.') {
                        i += 1;
                    }
                }
                Some('z') => {
                    if t.get(i).is_some_and(|c| *c == 'Z' || *c == 'z') {
                        offset = Some(0);
                        i += 1;
                    } else {
                        let sign = match t.get(i) {
                            Some('+') => 1,
                            Some('-') => -1,
                            _ => return Err(format!("offset expected at position {}", i + 1)),
                        };
                        i += 1;
                        let oh = num(&mut i, 2)?;
                        if t.get(i) == Some(&':') {
                            i += 1;
                        }
                        let om = if t.get(i).is_some_and(char::is_ascii_digit) {
                            num(&mut i, 2)?
                        } else {
                            0
                        };
                        offset = Some(sign * (i64::from(oh) * 3600 + i64::from(om) * 60));
                    }
                }
                Some('%') => {
                    if t.get(i) != Some(&'%') {
                        return Err(format!("% expected at position {}", i + 1));
                    }
                    i += 1;
                }
                other => return Err(format!("unknown directive %{}", other.unwrap_or(' '))),
            }
        } else if c.is_whitespace() {
            while i < t.len() && t[i].is_whitespace() {
                i += 1;
            }
        } else {
            match t.get(i) {
                Some(x) if x.to_lowercase().eq(c.to_lowercase()) => i += 1,
                Some(x) => {
                    return Err(format!("`{c}` expected at position {}, found `{x}`", i + 1));
                }
                None => return Err(format!("text ends, `{c}` expected")),
            }
        }
    }
    if i < t.len() {
        return Err(format!(
            "text left over after the pattern: `{}`",
            t[i..].iter().collect::<String>()
        ));
    }
    if let Some(is_pm) = pm {
        if !(1..=12).contains(&h) {
            return Err(format!("hour {h} with AM/PM"));
        }
        h = match (is_pm, h) {
            (false, 12) => 0,
            (true, 12) => 12,
            (true, x) => x + 12,
            (false, x) => x,
        };
    }
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) {
        return Err(format!("no such date {y:04}-{mo:02}-{d:02}"));
    }
    if h > 23 || mi > 59 || s > 60 {
        return Err(format!("no such time {h:02}:{mi:02}:{s:02}"));
    }
    let secs = days_from_civil(y, mo, d) * 86_400
        + i64::from(h) * 3600
        + i64::from(mi) * 60
        + i64::from(s);
    Ok(Parsed {
        local_ns: i128::from(secs) * 1_000_000_000 + i128::from(ns),
        offset_s: offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(p: &str, t: &str) -> i64 {
        let r = parse(p, t).unwrap_or_else(|e| panic!("{p} / {t}: {e}"));
        (r.local_ns / 1_000_000_000) as i64 - r.offset_s.unwrap_or(0)
    }

    #[test]
    fn layouts() {
        // 2026-10-19T08:00:00Z = 1792396800
        assert_eq!(secs("%d.%m.%Y %H:%M", "19.10.2026 08:00"), 1_792_396_800);
        assert_eq!(secs("%d.%m.%Y %H:%M", "19.10.2026 8:00"), 1_792_396_800);
        assert_eq!(
            secs("%m/%d/%Y %I:%M %p", "10/19/2026 8:00 AM"),
            1_792_396_800
        );
        assert_eq!(
            secs("%m/%d/%y %I:%M %p", "10/19/26 12:00 a.m."),
            1_792_368_000
        );
        assert_eq!(
            secs("%Y-%m-%dT%H:%M:%S%z", "2026-10-19T10:00:00+02:00"),
            1_792_396_800
        );
        assert_eq!(
            secs("%Y-%m-%dT%H:%M:%S%z", "2026-10-19T08:00:00Z"),
            1_792_396_800
        );
        assert_eq!(
            secs("%d. %b %Y, %H:%M", "19. Oktober 2026, 08:00"),
            1_792_396_800
        );
        assert_eq!(secs("%d %b %Y %H:%M", "19 Okt. 2026 08:00"), 1_792_396_800);
        assert_eq!(secs("%d.%m.%Y", "19.10.2026"), 1_792_368_000);
        let p = parse("%H:%M:%S.%f", "00:00:01.5").expect("frac");
        assert_eq!(p.local_ns, 1_500_000_000);
    }

    #[test]
    fn errors() {
        assert!(parse("%d.%m.%Y", "31.02.2026").is_err());
        assert!(parse("%d.%m.%Y", "19.10.2026 x").is_err());
        assert!(parse("%d.%m.%Y", "19-10-2026").is_err());
        assert!(check("%d.%q").is_err());
        assert!(check("plain").is_err());
        assert!(check("%d.%m.%Y").is_ok());
    }

    #[test]
    fn civil() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
    }
}
