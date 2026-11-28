//! PII gate (section 6): a heuristic that checks fixtures, ground truth, findings and
//! level-1 verification packages for traces of real data.
//!
//! Only test values are allowed: e-mail domains per RFC 2606/6761 (`example.org`, `.test`, …),
//! phone numbers with the test prefix `+999`, coordinates in the test rectangle and names that are
//! not on the blocklist. Everything else triggers, with its location.

/// Test rectangle for coordinates: latitude 0..1, longitude 0..1 (open sea off "Null Island").
pub const TEST_RECT: (f64, f64, f64, f64) = (0.0, 1.0, 0.0, 1.0);

/// Test prefix for synthetic phone numbers (country code 999 is not assigned).
pub const TEST_PHONE_PREFIX: &str = "+999";

const ALLOWED_EMAIL_SUFFIXES: &[&str] = &[
    ".example",
    ".test",
    ".invalid",
    ".localhost",
    "example.org",
    "example.com",
    "example.net",
];

const NAMES: &str = include_str!("../../../catalog/schema/pii-names.txt");

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PiiHit {
    pub kind: &'static str,
    pub value: String,
    pub location: String,
}

/// Is the coordinate in the test rectangle?
pub fn in_test_rect(lat: f64, lon: f64) -> bool {
    let (la0, la1, lo0, lo1) = TEST_RECT;
    (la0..=la1).contains(&lat) && (lo0..=lo1).contains(&lon)
}

/// Does a (lat, lon) pair reveal a real location? Integer pairs in degrees are sentinels
/// (`0,0`, `-1,-1`, `-180,-180`), not locations. Values outside the degree range are read as
/// E6/E7 fixed point (Google Maps among others) and then checked.
pub fn coordinate_leaks(lat: f64, lon: f64) -> bool {
    if !lat.is_finite() || !lon.is_finite() {
        return false;
    }
    let valid = |la: f64, lo: f64| (-90.0..=90.0).contains(&la) && (-180.0..=180.0).contains(&lo);
    if valid(lat, lon) {
        if lat.fract() == 0.0 && lon.fract() == 0.0 {
            return false;
        }
        return !in_test_rect(lat, lon);
    }
    // Sentinels like -180/-180 or 1000/1000 are not fixed point; real E6 values are large.
    if lat.abs() <= 1000.0 && lon.abs() <= 1000.0 {
        return false;
    }
    for scale in [1e6, 1e7] {
        let (la, lo) = (lat / scale, lon / scale);
        if valid(la, lo) && (la != 0.0 || lo != 0.0) {
            return !in_test_rect(la, lo);
        }
    }
    false
}

fn blocklist() -> &'static std::collections::HashSet<&'static str> {
    use std::sync::OnceLock;
    static B: OnceLock<std::collections::HashSet<&'static str>> = OnceLock::new();
    B.get_or_init(|| {
        NAMES
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect()
    })
}

/// Scans a text for e-mail addresses, E.164 numbers, coordinate pairs and names.
pub fn scan_text(text: &str, location: &str) -> Vec<PiiHit> {
    let mut hits = Vec::new();
    scan_emails(text, location, &mut hits);
    scan_phones(text, location, &mut hits);
    scan_coordinate_pairs(text, location, &mut hits);
    scan_names(text, location, &mut hits);
    hits
}

/// Scans bytes of a binary file: runs of printable characters (ASCII/UTF-8) of length 4 or more.
pub fn scan_bytes(data: &[u8], location: &str) -> Vec<PiiHit> {
    let text = String::from_utf8_lossy(data);
    let mut hits = Vec::new();
    for run in text.split(|c: char| c.is_control() && c != '\n' && c != '\t' || c == '\u{FFFD}') {
        if run.chars().count() >= 4 {
            hits.extend(scan_text(run, location));
        }
    }
    hits
}

fn is_email_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "._%+-".contains(c)
}

fn scan_emails(text: &str, location: &str, hits: &mut Vec<PiiHit>) {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (pos, &(_, c)) in chars.iter().enumerate() {
        if c != '@' {
            continue;
        }
        let mut s = pos;
        while s > 0 && is_email_char(chars[s - 1].1) {
            s -= 1;
        }
        let mut e = pos + 1;
        while e < chars.len()
            && (chars[e].1.is_ascii_alphanumeric() || chars[e].1 == '.' || chars[e].1 == '-')
        {
            e += 1;
        }
        if s == pos || e == pos + 1 {
            continue;
        }
        let local: String = chars[s..pos].iter().map(|x| x.1).collect();
        let domain: String = chars[pos + 1..e].iter().map(|x| x.1).collect();
        let domain = domain.trim_end_matches('.').to_ascii_lowercase();
        if local.is_empty() || !domain.contains('.') {
            continue;
        }
        let tld = domain.rsplit('.').next().unwrap_or("");
        if tld.len() < 2 || !tld.chars().all(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        // Only the domain itself or a subdomain of it: `notexample.org` is real.
        if ALLOWED_EMAIL_SUFFIXES.iter().any(|a| {
            let a = a.trim_start_matches('.');
            domain == a
                || domain
                    .strip_suffix(a)
                    .is_some_and(|rest| rest.ends_with('.'))
        }) {
            continue;
        }
        hits.push(PiiHit {
            kind: "email",
            value: format!("{local}@{domain}"),
            location: location.to_string(),
        });
    }
}

fn scan_phones(text: &str, location: &str, hits: &mut Vec<PiiHit>) {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'+' && (i == 0 || !b[i - 1].is_ascii_alphanumeric()) {
            let mut j = i + 1;
            let mut digits = String::new();
            while j < b.len()
                && (b[j].is_ascii_digit()
                    || b[j] == b' '
                    || b[j] == b'-'
                    || b[j] == b'('
                    || b[j] == b')')
            {
                if b[j].is_ascii_digit() {
                    digits.push(b[j] as char);
                }
                if digits.len() > 15 {
                    break;
                }
                j += 1;
            }
            if (8..=15).contains(&digits.len())
                && !digits.starts_with('0')
                && !format!("+{digits}").starts_with(TEST_PHONE_PREFIX)
            {
                hits.push(PiiHit {
                    kind: "phone",
                    value: format!("+{digits}"),
                    location: location.to_string(),
                });
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
}

/// Decimal numbers with at least four decimal places, read in pairs (lat, lon).
fn scan_coordinate_pairs(text: &str, location: &str, hits: &mut Vec<PiiHit>) {
    let nums = decimal_numbers(text);
    for w in nums.windows(2) {
        let ((a, _, a_end), (b, b_start, _)) = (w[0], w[1]);
        // Only adjacent numbers (separated by comma/space/colon, max. 3 characters).
        if b_start.saturating_sub(a_end) > 3 {
            continue;
        }
        if (-90.0..=90.0).contains(&a) && (-180.0..=180.0).contains(&b) && coordinate_leaks(a, b) {
            hits.push(PiiHit {
                kind: "gps",
                value: format!("{a}, {b}"),
                location: location.to_string(),
            });
        }
    }
}

/// (value, start, end) of all decimal numbers with at most three integer and at least four decimal digits.
fn decimal_numbers(text: &str) -> Vec<(f64, usize, usize)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let mut j = i;
        if b[j] == b'-' {
            j += 1;
        }
        let int_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let boundary = start == 0 || !b[start - 1].is_ascii_alphanumeric() && b[start - 1] != b'.';
        if j > int_start && j < b.len() && b[j] == b'.' && boundary {
            let frac_start = j + 1;
            let mut k = frac_start;
            while k < b.len() && b[k].is_ascii_digit() {
                k += 1;
            }
            if k - frac_start >= 4
                && j - int_start <= 3
                && let Ok(v) = text[start..k].parse::<f64>()
            {
                out.push((v, start, k));
            }
            i = k.max(i + 1);
        } else {
            i = j.max(i + 1);
        }
    }
    out
}

fn scan_names(text: &str, location: &str, hits: &mut Vec<PiiHit>) {
    let names = blocklist();
    for word in text.split(|c: char| !c.is_alphabetic()) {
        if word.len() >= 3
            && word.chars().next().is_some_and(char::is_uppercase)
            && names.contains(word)
        {
            hits.push(PiiHit {
                kind: "name",
                value: word.to_string(),
                location: location.to_string(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails() {
        assert!(scan_text("contact user1@example.org", "x").is_empty());
        assert!(scan_text("a@b.test", "x").is_empty());
        let h = scan_text("mail hans.meier@mailbox.zz now", "x");
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].kind, "email");
        // A real domain that merely ends in a test domain is not a test domain.
        for real in [
            "hans@notexample.org",
            "eva@myexample.com",
            "x@fooexample.net",
        ] {
            assert_eq!(scan_text(real, "x").len(), 1, "{real}");
        }
        assert!(scan_text("a@mail.example.org b@x.example c@sub.host.test", "x").is_empty());
    }

    #[test]
    fn phones() {
        assert!(scan_text("+999 1234 5678", "x").is_empty());
        assert_eq!(scan_text("call +41 79 123 45 67", "x")[0].kind, "phone");
    }

    #[test]
    fn coordinates() {
        assert!(scan_text("0.5000, 0.25000", "x").is_empty());
        assert_eq!(scan_text("47.3769, 8.5417", "x")[0].kind, "gps");
        assert!(scan_text("version 47.3769 and later 2026 8.5417", "x").is_empty());
    }

    #[test]
    fn coordinate_heuristics() {
        assert!(!coordinate_leaks(-1.0, -1.0));
        assert!(!coordinate_leaks(-180.0, -180.0));
        assert!(!coordinate_leaks(1000.0, 1000.0));
        assert!(
            !coordinate_leaks(512_345.0, 623_456.0),
            "E6 in the test rectangle"
        );
        assert!(coordinate_leaks(47_376_900.0, 8_541_700.0), "E6 Zurich");
        assert!(coordinate_leaks(473_769_000.0, 85_417_000.0), "E7 Zurich");
        assert!(coordinate_leaks(47.3769, 8.5417));
        assert!(!coordinate_leaks(0.25, 0.75));
    }

    #[test]
    fn names() {
        assert!(scan_text("Quorvin Zeltrax", "x").is_empty());
        assert_eq!(scan_text("hallo Michael", "x")[0].kind, "name");
    }
}
