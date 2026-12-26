//! Which account identifiers denote the same account in the CASE export (ADR 0005, addendum
//! 2026-12-26).
//!
//! Only a phone number in international form and an e-mail address identify the same account
//! across apps, exhibits and devices. Every other identifier (user name, numeric ID, national
//! phone number, messenger address …) is only the same within the same app and exhibit: "4711" in
//! two apps are two accounts. The rules are deliberately narrow; a value that is not clearly a
//! phone number or an address keeps its text and its scope. The original value always stays
//! in `data` of the record.

use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// An identifier that is unique everywhere, in normal form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Global {
    /// `+` and digits.
    Phone(String),
    /// Domain in lower case; the local part as in the source (it may be case-sensitive).
    Email(String),
}

/// Address domains that messengers use for their own IDs; nothing can be sent to them by e-mail.
const MESSENGER_DOMAINS: [&str; 9] = [
    "s.whatsapp.net",
    "whatsapp.net",
    "c.us",
    "g.us",
    "lid",
    "broadcast",
    "newsletter",
    "chat.facebook.com",
    "thread.skype",
];

/// The value as phone number or e-mail address, `None` for every other identifier.
pub(super) fn global(value: &str) -> Option<Global> {
    // Direction marks (contact apps put them around numbers) are not part of the identifier.
    let v: String = value
        .chars()
        .filter(|c| !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let mut v = v.trim();
    // `Name <address>`; a list of several is not one identifier.
    if let Some(inner) = v.strip_suffix('>') {
        let (name, address) = inner.rsplit_once('<')?;
        let name = name.trim();
        let quoted = name.len() > 1
            && name
                .strip_prefix('"')
                .and_then(|n| n.strip_suffix('"'))
                .is_some_and(|n| !n.contains('"'));
        if !quoted && name.contains(['<', '>', '@', ',', ';', '"']) {
            return None;
        }
        v = address.trim();
    }
    for scheme in ["mailto:", "tel:"] {
        if let Some((_, rest)) = v
            .split_at_checked(scheme.len())
            .filter(|(s, _)| s.eq_ignore_ascii_case(scheme))
        {
            v = rest.trim();
        }
    }
    phone(v)
        .map(Global::Phone)
        .or_else(|| email(v).map(Global::Email))
}

/// Only with a leading `+`: "00" is a dialling prefix that depends on the country, and a national
/// number would need a guessed country. "+49 (0)170 …" is ambiguous and not taken either.
fn phone(v: &str) -> Option<String> {
    let rest = v.strip_prefix('+')?;
    if rest.contains("(0)") {
        return None;
    }
    let mut digits = String::with_capacity(16);
    for c in rest.chars() {
        match c {
            '0'..='9' => digits.push(c),
            ' ' | '\u{a0}' | '\u{202f}' | '-' | '.' | '/' | '(' | ')' => {}
            _ => return None,
        }
    }
    // E.164: at most 15 digits, no country code starts with 0.
    ((7..=15).contains(&digits.len()) && !digits.starts_with('0')).then(|| format!("+{digits}"))
}

fn email(v: &str) -> Option<String> {
    let (local, domain) = v.split_once('@')?;
    let domain = domain.to_lowercase();
    let local_ok = !local.is_empty()
        && !local
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "<>()[],;:\\\"/".contains(c));
    let domain_ok = domain.contains('.')
        && domain.split('.').all(|l| {
            !l.is_empty()
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
        && !MESSENGER_DOMAINS.contains(&domain.as_str());
    (local_ok && domain_ok).then(|| format!("{local}@{domain}"))
}

/// Several addresses in one text ("a@example.org, B <b@example.org>"): only split if every part
/// is a phone number or an e-mail address, otherwise the text stays one identifier.
pub(super) fn split_list(value: &str) -> Vec<String> {
    let parts: Vec<&str> = value
        .split([',', ';', '\n'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() > 1 && parts.iter().all(|p| global(p).is_some()) {
        parts.into_iter().map(str::to_string).collect()
    } else {
        vec![value.to_string()]
    }
}

/// App and exhibit in which an identifier that is not global is valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Scope {
    /// `<platform>/<package>` of the description.
    pub app: String,
    pub exhibit: Exhibit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Exhibit {
    /// What the IRI is derived from: the hash of the image if known, so that the same evidence
    /// gives the same IRIs exported alone and as part of a case.
    pub key: String,
    /// Name of the exhibit in the case; empty for a single case file.
    pub label: String,
}

/// The exhibits of a case file, found by the path of a source file.
pub(super) struct Exhibits {
    /// Path prefix → exhibit, and whether that source was itself merged from several images.
    sources: HashMap<String, (Exhibit, bool)>,
    single: Exhibit,
}

impl Exhibits {
    pub(super) fn new(meta: &BTreeMap<String, String>) -> Exhibits {
        let get = |k: &str| meta.get(k).map_or("", String::as_str);
        let mut sources = HashMap::new();
        if let Ok(Value::Array(list)) = serde_json::from_str::<Value>(get("sources")) {
            for s in &list {
                let text = |k: &str| s[k].as_str().unwrap_or("");
                let prefix = text("prefix");
                if prefix.is_empty() {
                    continue;
                }
                let merged = matches!(text("imageKind"), "merge" | "fall");
                sources.insert(
                    prefix.to_string(),
                    (
                        exhibit(prefix, text("imageHash"), text("createdAt")),
                        merged,
                    ),
                );
            }
        }
        Exhibits {
            sources,
            single: exhibit("", get("image_hash"), get("created_at")),
        }
    }

    /// The exhibit of a source file; `path` is `None` if the file is unknown.
    pub(super) fn of(&self, path: Option<&str>) -> Exhibit {
        if self.sources.is_empty() {
            return self.single.clone();
        }
        let mut parts = path.unwrap_or("").splitn(3, '/');
        let prefix = parts.next().unwrap_or("");
        match self.sources.get(prefix) {
            Some((e, false)) => e.clone(),
            // The images inside an already merged case file are only known by their path prefix.
            Some((e, true)) => {
                let inner = parts.next().unwrap_or("");
                Exhibit {
                    key: format!("{}\u{1f}{inner}", e.key),
                    label: format!("{}/{inner}", e.label),
                }
            }
            None => Exhibit {
                key: format!("path:{prefix}"),
                label: prefix.to_string(),
            },
        }
    }
}

fn exhibit(prefix: &str, image_hash: &str, created_at: &str) -> Exhibit {
    Exhibit {
        key: if image_hash.is_empty() {
            format!("case:{prefix}\u{1f}{created_at}")
        } else {
            format!("image:{image_hash}")
        },
        label: prefix.to_string(),
    }
}

/// `<platform>/<package>` from a description ID (`<platform>/<package>/<artifact>`).
pub(super) fn app_of(description_id: &str) -> String {
    description_id
        .rsplit_once('/')
        .map_or(description_id, |(app, _)| app)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_international_numbers_and_addresses_are_global() {
        let p = |s: &str| Some(Global::Phone(s.into()));
        let m = |s: &str| Some(Global::Email(s.into()));
        for (value, want) in [
            ("+999 5550 1234", p("+99955501234")),
            ("+999 (5550) 12-34", p("+99955501234")),
            ("\u{202a}+99955501234\u{202c}", p("+99955501234")),
            ("tel:+99955501234", p("+99955501234")),
            ("Anna <+99955501234>", p("+99955501234")),
            // National, dialling prefix, trunk zero, too short, too long, no country code.
            ("0555 1234567", None),
            ("0099955501234", None),
            ("99955501234", None),
            ("+999 (0)5550 1234", None),
            ("+12345", None),
            ("+1234567890123456", None),
            ("+0999555012", None),
            ("+99955501234 ext. 5", None),
            ("Anna@Example.ORG", m("Anna@example.org")),
            ("\"Berg, Anna\" <anna@example.org>", m("anna@example.org")),
            ("mailto:anna@example.org", m("anna@example.org")),
            ("99955501234@s.whatsapp.net", None),
            ("1234-5678@g.us", None),
            ("anna@localhost", None),
            ("anna b@example.org", None),
            ("a@example.org, b@example.org", None),
            ("a@b@example.org", None),
            ("anna, Bert <b@example.org>", None),
            ("\"A\" <a@example.org>, \"B\" <b@example.org>", None),
            ("@anna", None),
            ("anna", None),
            ("4711", None),
            ("ä€@", None),
            ("", None),
            ("<>", None),
        ] {
            assert_eq!(global(value), want, "{value}");
        }
    }

    #[test]
    fn lists_split_only_if_every_part_is_an_address() {
        assert_eq!(
            split_list("a@example.org; B <b@example.org>"),
            ["a@example.org", "B <b@example.org>"]
        );
        for whole in ["Berg, Anna", "a@example.org, anna", "anna", "a@example.org"] {
            assert_eq!(split_list(whole), [whole]);
        }
    }

    #[test]
    fn exhibits_by_path_prefix() {
        let meta = |list: &str| BTreeMap::from([("sources".to_string(), list.to_string())]);
        let e = Exhibits::new(&meta(
            r#"[{"prefix":"A1","imageHash":"aa"},{"prefix":"A2","createdAt":"x"},{"prefix":"M","imageKind":"merge"}]"#,
        ));
        assert_eq!(e.of(Some("A1/data/x.db")).key, "image:aa");
        assert_ne!(e.of(Some("A2/x")), e.of(Some("A1/x")));
        assert_ne!(e.of(Some("M/one/x")).key, e.of(Some("M/two/x")).key);
        assert_eq!(e.of(None), e.of(None));
        // The same image alone gives the same key as inside a case.
        let single = Exhibits::new(&BTreeMap::from([("image_hash".into(), "aa".into())]));
        assert_eq!(single.of(Some("data/x.db")).key, "image:aa");
    }
}
