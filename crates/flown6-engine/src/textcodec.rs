//! Text decoding steps `url` and `html`.

/// Resolve percent-encoding; `+` becomes a space (form encoding, as in search URLs).
/// Invalid sequences are kept as-is; the result is UTF-8 (invalid bytes → U+FFFD).
pub fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Resolve HTML entities: the five XML entities, `&nbsp;` and numeric ones (`&#228;`, `&#xE4;`).
pub fn html_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        // Only search the next few bytes: many `&` without `;` would otherwise be quadratic.
        let end = rest.as_bytes().iter().take(11).position(|&c| c == b';');
        let decoded = end.and_then(|e| {
            let name = &rest[1..e];
            let c = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
                _ => None,
            };
            c.map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_and_html() {
        assert_eq!(
            url_decode("Bahnhofstrasse+1%2C+Z%C3%BCrich"),
            "Bahnhofstrasse 1, Zürich"
        );
        assert_eq!(url_decode("100%"), "100%");
        assert_eq!(url_decode("a%2"), "a%2");
        assert_eq!(url_decode("%2B"), "+");
        assert_eq!(
            html_unescape("a?x=1&amp;y=2 &lt;b&gt; &#228;&#xE4; & frei"),
            "a?x=1&y=2 <b> ää & frei"
        );
    }

    /// Many `&` without `;` (damaged text): linear, not quadratic.
    #[test]
    fn many_ampersands_are_linear() {
        let s = "&".repeat(2_000_000);
        let t = std::time::Instant::now();
        assert_eq!(html_unescape(&s).len(), s.len());
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(
            html_unescape("&#xFFFFFFFFFF;&#99999999999;%"),
            "&#xFFFFFFFFFF;&#99999999999;%"
        );
        assert_eq!(url_decode("%%%ZZ%"), "%%%ZZ%");
    }
}
