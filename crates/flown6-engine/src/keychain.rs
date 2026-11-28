//! iOS keychain as a key source (e.g. for SQLCipher databases): a decrypted
//! keychain list as plist with one list per class (`genp`, `inet`, …), as it lies next to the
//! file system of a full extraction. It is looked for in the image (file
//! `*keychain.plist` in the root) or passed as `--keychain`.

use flown6_catalog::model::KeychainQuery;
use flown6_image::ImageSource;
use std::io::Read;

/// An entry of class `genp` (generic password).
#[derive(Debug, Clone)]
pub struct Item {
    pub service: String,
    pub account: String,
    pub access_group: String,
    pub data: Vec<u8>,
}

impl Item {
    pub fn generic(service: &str, account: &str, access_group: &str, data: Vec<u8>) -> Item {
        Item {
            service: service.into(),
            account: account.into(),
            access_group: access_group.into(),
            data,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Keychain {
    items: Vec<Item>,
}

/// Maximum size of a keychain file that is loaded.
const MAX_BYTES: u64 = 256 << 20;

impl Keychain {
    pub fn from_items(items: Vec<Item>) -> Keychain {
        Keychain { items }
    }

    /// Reads the `genp` entries from a plist. Values as `data` or text.
    pub fn parse(bytes: &[u8]) -> Option<Keychain> {
        let mut v = crate::extract::plist::read_value(bytes).ok()?;
        if let Some(flat) = crate::keychain_backup::decode(&v) {
            v = flat;
        }
        let list = v.as_dictionary()?.get("genp")?.as_array()?;
        let text = |d: &plist::Dictionary, k: &str| -> String {
            match d.get(k) {
                Some(plist::Value::Data(b)) => String::from_utf8_lossy(b)
                    .trim_end_matches('\0')
                    .to_string(),
                Some(plist::Value::String(s)) => s.clone(),
                _ => String::new(),
            }
        };
        let items = list
            .iter()
            .filter_map(|e| e.as_dictionary())
            .filter_map(|d| {
                let data = match d.get("v_Data") {
                    Some(plist::Value::Data(b)) => b.clone(),
                    Some(plist::Value::String(s)) => s.as_bytes().to_vec(),
                    _ => return None,
                };
                Some(Item {
                    service: text(d, "svce"),
                    account: text(d, "acct"),
                    access_group: text(d, "agrp"),
                    data,
                })
            })
            .collect();
        Some(Keychain { items })
    }

    /// Keychain files of the extraction (`*keychain.plist` in the root, or a dump the
    /// extraction tool put beside the file system, e.g. `extra/KeychainDump/
    /// backup_keychain_v2.plist`); the first readable one with entries wins.
    pub fn from_image(image: &dyn ImageSource) -> Option<Keychain> {
        image
            .entries()
            .iter()
            .filter(|e| e.size <= MAX_BYTES && is_keychain_file(&e.path))
            .find_map(|e| {
                let mut v = Vec::new();
                // The size from the file system can be wrong: never read more than the limit.
                image
                    .open(&e.path)
                    .ok()?
                    .take(MAX_BYTES)
                    .read_to_end(&mut v)
                    .ok()?;
                Keychain::parse(&v).filter(|k| !k.is_empty())
            })
    }

    /// From a file outside the image (`--keychain`).
    pub fn from_file(path: &std::path::Path) -> Option<Keychain> {
        let md = std::fs::metadata(path).ok()?;
        if md.len() > MAX_BYTES {
            return None;
        }
        Keychain::parse(&std::fs::read(path).ok()?)
    }

    /// Values of all entries the query matches (`*` as wildcard), in file order.
    pub fn find(&self, q: &KeychainQuery) -> Vec<Vec<u8>> {
        let ok = |pat: &Option<String>, v: &str| pat.as_deref().is_none_or(|p| wildcard(p, v));
        self.items
            .iter()
            .filter(|i| {
                ok(&q.account, &i.account)
                    && ok(&q.service, &i.service)
                    && ok(&q.access_group, &i.access_group)
            })
            .map(|i| i.data.clone())
            .collect()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Keychain file of the extraction: in the root, or one or two folders below a folder of the
/// extraction tool (`extra/…`, `_key_files/…`) – not app files deep in the file system.
fn is_keychain_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let named = name.ends_with("keychain.plist") || name.ends_with("keychain_v2.plist");
    let depth = path.matches('/').count();
    named
        && (depth == 0
            || (depth <= 2
                && (path.starts_with("extra/") || path.starts_with(crate::keyfiles::KEY_DIR))))
}

/// `*` = any number of characters, otherwise exact.
fn wildcard(pat: &str, s: &str) -> bool {
    let parts: Vec<&str> = pat.split('*').collect();
    if parts.len() == 1 {
        return pat == s;
    }
    let mut rest = s;
    for (i, p) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(p) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(p);
        } else if let Some(pos) = rest.find(p) {
            rest = &rest[pos + p.len()..];
        } else {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keychain_files_of_the_extraction() {
        assert!(is_keychain_file("iphone_keychain.plist"));
        assert!(is_keychain_file(
            "extra/KeychainDump/backup_keychain_v2.plist"
        ));
        assert!(is_keychain_file("_key_files/X_keychain.plist"));
        assert!(!is_keychain_file(
            "filesystem1/private/var/mobile/Library/keychain.plist"
        ));
        assert!(!is_keychain_file("extra/KeychainDump/other.plist"));
    }

    #[test]
    fn wildcards() {
        assert!(wildcard("*.org.example", "ABC.org.example"));
        assert!(wildcard("a*c*e", "abcde"));
        assert!(!wildcard("a*c*e", "abcdf"));
        assert!(wildcard("x", "x"));
        assert!(!wildcard("x", "xy"));
    }

    #[test]
    fn parses_and_finds() {
        let mut d = plist::Dictionary::new();
        let mut e = plist::Dictionary::new();
        e.insert("svce".into(), plist::Value::Data(b"Svc".to_vec()));
        e.insert("acct".into(), plist::Value::Data(b"Key".to_vec()));
        e.insert("agrp".into(), plist::Value::Data(b"T.org.example".to_vec()));
        e.insert("v_Data".into(), plist::Value::Data(vec![1, 2, 3]));
        d.insert(
            "genp".into(),
            plist::Value::Array(vec![plist::Value::Dictionary(e)]),
        );
        let mut b = Vec::new();
        plist::Value::Dictionary(d)
            .to_writer_binary(&mut b)
            .expect("plist");
        let k = Keychain::parse(&b).expect("parse");
        let q = |a: Option<&str>, g: Option<&str>| KeychainQuery {
            account: a.map(Into::into),
            service: None,
            access_group: g.map(Into::into),
        };
        assert_eq!(
            k.find(&q(Some("Key"), Some("*.org.example"))),
            vec![vec![1, 2, 3]]
        );
        assert!(k.find(&q(Some("Other"), None)).is_empty());
    }
}
