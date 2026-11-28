//! Jami conversation repositories (`source.kind: git`, `layout: jami`): columns that make the
//! commits readable as messages. The commit itself only names the sending device (author e-mail
//! = device id) and, if the sender has set one, a display name; who that is, whether the message
//! was sent from this device and what the conversation is called stands in the account files
//! next to the repository:
//!
//! ```text
//! <app>/files/<account>/config.yml                       username (account id), displayName
//! <app>/files/<account>/conversations/<conv>/.git        the repository
//! <app>/files/<account>/conversations/<conv>/devices/<device>.crt     device certificate
//! <app>/files/<account>/conversations/<conv>/{members,admins}/<account id>.crt
//! <app>/files/<account>/certificates/<device>            device certificate (same content)
//! <app>/files/<account>/profiles/<base64(account id)>.vcf            profile of a contact
//! <app>/files/<account>/conversation_data/<conv>/<commit>_<tid>.<ext>  transferred file
//! <app>/files/conversation_data/<account>/<conv>/<displayName>         … as the Android app keeps it
//! <app>/cache/namecache/<name server>                    registered user names (msgpack)
//! ```
//!
//! A device certificate is issued by the account: the `UID` of its issuer is the account id
//! (40 hex digits), which maps a device to its owner.
//!
//! Columns: `jami_account_uri` (account of this device), `jami_author_uri`, `jami_author`
//! (display name, else registered user name, else account id), `jami_direction`
//! (`Outgoing`/`Incoming`, NULL if either account is unknown), `jami_conversation` (the other
//! members and the first 8 digits of the conversation id), `jami_text` (the body; for
//! everything that is not plain text a bracketed note such as `[file] name`), `jami_file`
//! (path of the transferred file in the image, NULL if it is not there).

use super::git::Commit;
use super::{ExtractCtx, entries_under};
use crate::value::Value;
use base64::Engine;
use indexmap::IndexMap;
use std::collections::{BTreeSet, HashMap};
use std::io::Read;

/// DER of the attribute type `UID` (0.9.2342.19200300.100.1.1).
const OID_UID: [u8; 12] = [
    0x06, 0x0a, 0x09, 0x92, 0x26, 0x89, 0x93, 0xf2, 0x2c, 0x64, 0x01, 0x01,
];
/// Longest quoted excerpt of a message another one refers to.
const EXCERPT: usize = 60;

#[derive(Default)]
pub(crate) struct Swarm {
    account_uri: Option<String>,
    /// Device id → account id.
    device_account: HashMap<String, String>,
    /// Account id → name to show.
    names: HashMap<String, String>,
    title: String,
    /// Commit → what a reference to it quotes.
    excerpts: HashMap<String, String>,
    account_dir: String,
    app_dir: String,
    conversation: String,
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Account id from the issuer of the first certificate of a PEM file.
pub(crate) fn issuer_uid(pem: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(pem);
    let body = text.split_once("-----BEGIN CERTIFICATE-----")?.1;
    let body = body.split_once("-----END CERTIFICATE-----")?.0;
    let b64: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    // The issuer precedes the subject, so the first UID is the issuer's.
    let at = der.windows(OID_UID.len()).position(|w| w == OID_UID)? + OID_UID.len();
    let len = *der.get(at + 1)? as usize;
    if len >= 0x80 {
        return None;
    }
    let uid = std::str::from_utf8(der.get(at + 2..at + 2 + len)?).ok()?;
    is_hex(uid, 40).then(|| uid.to_ascii_lowercase())
}

/// `FN` of a vCard.
pub(crate) fn vcard_name(vcf: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(vcf);
    text.lines().find_map(|l| {
        let l = l.trim();
        let rest = l.strip_prefix("FN").filter(|r| r.starts_with([':', ';']))?;
        let v = rest.split_once(':')?.1.trim();
        (!v.is_empty()).then(|| v.to_string())
    })
}

/// Registered user name of an account in a name cache: msgpack map `account id → [name, id]`.
pub(crate) fn cached_name(cache: &[u8], uri: &str) -> Option<String> {
    let key = uri.as_bytes();
    let mut from = 0;
    while let Some(i) = cache.get(from..)?.windows(key.len()).position(|w| w == key) {
        let p = from + i + key.len();
        from = p;
        if cache.get(p) != Some(&0x92) {
            continue; // the id as a value, not as the key
        }
        let (len, start) = match *cache.get(p + 1)? {
            b @ 0xa0..=0xbf => ((b & 0x1f) as usize, p + 2),
            0xd9 => (*cache.get(p + 2)? as usize, p + 3),
            _ => continue,
        };
        if let Some(Ok(name)) = cache.get(start..start + len).map(std::str::from_utf8)
            && !name.is_empty()
            && name != uri
        {
            return Some(name.to_string());
        }
    }
    None
}

/// `key: value` of the top level of a YAML file (the account settings are flat).
fn yaml_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        let v = v.trim().trim_matches(['"', '\'']);
        (k == key && !v.is_empty()).then(|| v.to_string())
    })
}

fn excerpt(s: &str) -> String {
    let s = s.trim();
    match s.char_indices().nth(EXCERPT) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

impl Swarm {
    /// Reads the account files around the repository at `repo_path`. Whatever is missing only
    /// leaves the columns that need it empty.
    pub(crate) fn load(ctx: &ExtractCtx<'_>, repo_path: &str, commits: &[Commit]) -> Swarm {
        let parent = super::leveldb::parent_dir;
        let conversation = repo_path
            .rsplit('/')
            .next()
            .unwrap_or(repo_path)
            .to_string();
        let account_dir = parent(parent(repo_path)).to_string();
        let app_dir = parent(parent(&account_dir)).to_string();
        let read = |path: &str, limit: u64| -> Option<Vec<u8>> {
            let mut r = ctx.image.open(path).ok()?;
            let mut v = Vec::new();
            (&mut r).take(limit).read_to_end(&mut v).ok()?;
            Some(v)
        };
        let mut s = Swarm {
            account_dir,
            app_dir,
            conversation,
            ..Default::default()
        };
        let config = read(&format!("{}/config.yml", s.account_dir), 1 << 20)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        s.account_uri = ["username", "Account.username"]
            .iter()
            .find_map(|k| yaml_value(&config, k))
            .map(|u| {
                u.trim_start_matches("ring:")
                    .trim_start_matches("jami:")
                    .to_ascii_lowercase()
            })
            .filter(|u| is_hex(u, 40));
        // Devices that wrote commits → their accounts.
        let devices: BTreeSet<&str> = commits
            .iter()
            .filter_map(|c| c.author.as_ref())
            .map(|a| a.email.as_str())
            .filter(|d| is_hex(d, 64))
            .collect();
        for d in devices {
            let uid = [
                format!("{repo_path}/devices/{d}.crt"),
                format!("{}/certificates/{d}", s.account_dir),
            ]
            .iter()
            .find_map(|p| read(p, 1 << 20).as_deref().and_then(issuer_uid));
            if let Some(uid) = uid {
                s.device_account.insert(d.to_string(), uid);
            }
        }
        // Members: accounts with a certificate in the repository's work tree, and the authors.
        let mut members: BTreeSet<String> = s.device_account.values().cloned().collect();
        for dir in ["members", "admins"] {
            let prefix = format!("{repo_path}/{dir}/");
            for e in entries_under(ctx.image, &prefix) {
                if let Some(uri) = e.path[prefix.len()..].strip_suffix(".crt")
                    && is_hex(uri, 40)
                {
                    members.insert(uri.to_ascii_lowercase());
                }
            }
        }
        for c in commits {
            if let Ok(serde_json::Value::Object(o)) = serde_json::from_str(&c.message) {
                for k in ["uri", "invited"] {
                    if let Some(u) = o.get(k).and_then(|v| v.as_str())
                        && is_hex(u, 40)
                    {
                        members.insert(u.to_ascii_lowercase());
                    }
                }
            }
        }
        // Names, the weakest source first: registered user name, stored profile, own settings,
        // the display name a sender put into the commits (the newest wins).
        let cache_prefix = format!("{}/cache/namecache/", s.app_dir);
        let caches: Vec<Vec<u8>> = entries_under(ctx.image, &cache_prefix)
            .filter_map(|e| read(&e.path, 16 << 20))
            .collect();
        for uri in &members {
            if let Some(n) = caches.iter().find_map(|c| cached_name(c, uri)) {
                s.names.insert(uri.clone(), n);
            }
            let b64 = base64::engine::general_purpose::STANDARD.encode(uri);
            let vcf = format!("{}/profiles/{b64}.vcf", s.account_dir);
            if let Some(n) = read(&vcf, 64 << 10).as_deref().and_then(vcard_name) {
                s.names.insert(uri.clone(), n);
            }
        }
        if let Some(own) = &s.account_uri
            && let Some(n) = ["displayName", "Account.displayName"]
                .iter()
                .find_map(|k| yaml_value(&config, k))
        {
            s.names.insert(own.clone(), n);
        }
        for c in commits {
            if let Some(a) = &c.author
                && !a.name.is_empty()
                && a.name != a.email
                && let Some(uri) = s.device_account.get(&a.email)
            {
                s.names.insert(uri.clone(), a.name.clone());
            }
        }
        let others: Vec<String> = members
            .iter()
            .filter(|m| Some(*m) != s.account_uri.as_ref())
            .map(|m| s.label(m))
            .collect();
        let short = s.conversation.get(..8).unwrap_or(&s.conversation);
        s.title = if others.is_empty() {
            s.conversation.clone()
        } else {
            format!("{} [{short}]", others.join(", "))
        };
        for c in commits {
            if let Ok(serde_json::Value::Object(o)) = serde_json::from_str(&c.message) {
                let quote = ["body", "displayName"]
                    .iter()
                    .find_map(|k| o.get(*k).and_then(|v| v.as_str()))
                    .filter(|t| !t.trim().is_empty());
                if let Some(q) = quote {
                    s.excerpts.insert(c.sha.clone(), excerpt(q));
                }
            }
        }
        s
    }

    fn label(&self, uri: &str) -> String {
        self.names
            .get(uri)
            .cloned()
            .unwrap_or_else(|| uri.to_string())
    }

    /// What a reference to another commit shows: its text in quotes, else its short id.
    fn quoted(&self, sha: &str) -> String {
        match self.excerpts.get(sha) {
            Some(e) => format!("\"{e}\""),
            None => sha.get(..8).unwrap_or(sha).to_string(),
        }
    }

    fn text(&self, o: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
        let get = |k: &str| o.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
        let body = get("body").unwrap_or_default();
        Some(match get("type")? {
            "text/plain" => {
                if let Some(t) = get("react-to") {
                    format!("[reaction to {}] {body}", self.quoted(t))
                } else if let Some(t) = get("edit") {
                    format!("[edit of {}] {body}", self.quoted(t))
                } else if let Some(t) = get("reply-to") {
                    format!("[reply to {}] {body}", self.quoted(t))
                } else {
                    body.to_string()
                }
            }
            "application/data-transfer+json" => {
                format!("[file] {}", get("displayName").unwrap_or("?"))
            }
            "member" => format!(
                "[member {}] {}",
                get("action").unwrap_or("?"),
                get("uri").map_or_else(|| "?".to_string(), |u| self.label(&u.to_ascii_lowercase()))
            ),
            "initial" => "[conversation created]".to_string(),
            "application/call-history+json" => match get("duration") {
                Some(ms) => format!("[call] {ms} ms"),
                None => "[call]".to_string(),
            },
            other => format!("[{other}]"),
        })
    }

    /// Path of the transferred file in the image: where the daemon keeps it, else the Android
    /// app's copy under its display name – that one only with the announced size, because two
    /// transfers may carry the same name.
    fn file(
        &self,
        ctx: &ExtractCtx<'_>,
        sha: &str,
        o: &serde_json::Map<String, serde_json::Value>,
    ) -> Option<String> {
        let get = |k: &str| o.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
        let name = get("displayName")?;
        let size = o.get("totalSize").and_then(|v| match v {
            serde_json::Value::String(s) => s.parse::<u64>().ok(),
            v => v.as_u64(),
        });
        let exists = |p: &str, sized: bool| {
            entries_under(ctx.image, p)
                .next()
                .is_some_and(|e| e.path == p && (!sized || Some(e.size) == size))
        };
        if let Some(tid) = get("tid") {
            let ext = name
                .rsplit_once('.')
                .map_or(String::new(), |(_, e)| format!(".{e}"));
            for file in [format!("{sha}_{tid}{ext}"), format!("{sha}_{tid}")] {
                let p = format!(
                    "{}/conversation_data/{}/{file}",
                    self.account_dir, self.conversation
                );
                if exists(&p, false) {
                    return Some(p);
                }
            }
        }
        let account = self.account_dir.rsplit('/').next().unwrap_or_default();
        let p = format!(
            "{}/conversation_data/{account}/{}/{name}",
            super::leveldb::parent_dir(&self.account_dir),
            self.conversation
        );
        exists(&p, true).then_some(p)
    }

    pub(crate) fn columns(
        &self,
        ctx: &ExtractCtx<'_>,
        c: &Commit,
        m: &mut IndexMap<String, Value>,
    ) {
        let text = |v: Option<String>| v.map_or(Value::Null, Value::Text);
        let author_uri = c
            .author
            .as_ref()
            .and_then(|a| self.device_account.get(&a.email))
            .cloned();
        let author = author_uri.as_deref().map(|u| self.label(u)).or_else(|| {
            c.author
                .as_ref()
                .map(|a| a.name.clone())
                .filter(|n| !n.is_empty())
        });
        let direction = match (&author_uri, &self.account_uri) {
            (Some(a), Some(own)) => {
                Some(if a == own { "Outgoing" } else { "Incoming" }.to_string())
            }
            _ => None,
        };
        let json = match serde_json::from_str(&c.message) {
            Ok(serde_json::Value::Object(o)) => Some(o),
            _ => None,
        };
        m.insert("jami_account_uri".into(), text(self.account_uri.clone()));
        m.insert("jami_author_uri".into(), text(author_uri));
        m.insert("jami_author".into(), text(author));
        m.insert("jami_direction".into(), text(direction));
        m.insert("jami_conversation".into(), Value::Text(self.title.clone()));
        m.insert(
            "jami_text".into(),
            text(json.as_ref().and_then(|o| self.text(o))),
        );
        m.insert(
            "jami_file".into(),
            text(json.as_ref().and_then(|o| self.file(ctx, &c.sha, o))),
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn name_from_the_cache() {
        let uri = "c3d5e7f9a1b2c4d6e8f0a2b4c6d8e0f1a3b5c7d9";
        let mut c = vec![0x81, 0xd9, 40];
        c.extend_from_slice(uri.as_bytes());
        c.extend_from_slice(&[0x92, 0xa5]);
        c.extend_from_slice(b"quill");
        c.extend_from_slice(&[0xd9, 40]);
        c.extend_from_slice(uri.as_bytes());
        assert_eq!(cached_name(&c, uri).as_deref(), Some("quill"));
        assert_eq!(cached_name(&c, &uri.replace('9', "a")), None);
        assert_eq!(cached_name(&c[..47], uri), None);
    }

    #[test]
    fn vcard_and_yaml() {
        assert_eq!(
            vcard_name(b"BEGIN:VCARD\r\nFN:Quilla M\r\nPHOTO:x\r\n").as_deref(),
            Some("Quilla M")
        );
        assert_eq!(
            vcard_name(b"BEGIN:VCARD\nFN;CHARSET=UTF-8:Borvin\n").as_deref(),
            Some("Borvin")
        );
        assert_eq!(vcard_name(b"BEGIN:VCARD\nFNORD:x\n"), None);
        let y =
            "alias: Jami account\nusername: abc\ndisplayName: \"Quilla\"\nAccount.deviceName: x\n";
        assert_eq!(yaml_value(y, "username").as_deref(), Some("abc"));
        assert_eq!(yaml_value(y, "displayName").as_deref(), Some("Quilla"));
        assert_eq!(yaml_value(y, "deviceName"), None);
    }

    #[test]
    fn issuer_of_a_certificate() {
        // Not a full certificate: only what is read – issuer UID before subject UID.
        let mut der = vec![0x30, 0x40];
        for uid in [
            "b7e3a91c52d4f0e6a8c1d3e5f7092b4c6d8e0f12",
            "785f3f8cd5de696ad4d20855666489917c3ce1d5",
        ] {
            der.extend_from_slice(&OID_UID);
            der.extend_from_slice(&[0x0c, 40]);
            der.extend_from_slice(uid.as_bytes());
        }
        let pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            base64::engine::general_purpose::STANDARD.encode(&der)
        );
        assert_eq!(
            issuer_uid(pem.as_bytes()).as_deref(),
            Some("b7e3a91c52d4f0e6a8c1d3e5f7092b4c6d8e0f12")
        );
        assert_eq!(issuer_uid(b"no certificate"), None);
    }

    #[test]
    fn excerpt_is_cut_at_a_character() {
        assert_eq!(excerpt(" hi "), "hi");
        let long = "ä".repeat(EXCERPT + 5);
        assert_eq!(excerpt(&long).chars().count(), EXCERPT + 1);
    }
}
