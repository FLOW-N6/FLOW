//! Keychain dump with encrypted entries (database version 8 and later, as some extraction
//! tools write it next to a full file system extraction, e.g. `extra/KeychainDump/
//! backup_keychain_v2.plist`): a plist with `keychainEntries` (one dictionary per row:
//! `table`, `rowID`, `classKeyIdx`, `data`, `metadata`) and
//! `classKeyIdxToUnwrappedMetadataClassKey` (the unwrapped metadata class keys).
//!
//! Each part is an `_SFAuthenticatedCiphertext` (NSKeyedArchiver: initialization vector,
//! ciphertext, authentication code), AES-256-GCM with a 32-byte nonce and no additional data:
//! - `data`: key `unwrappedKey` → DER set with `v_Data` (the secret) and `TamperCheck`.
//! - `metadata`: `wrappedKey` opened with the metadata class key of `classKeyIdx` gives the
//!   metadata key, which opens `ciphertext` → DER set with the attributes (`svce`, `acct`,
//!   `agrp`, `cdat`, …).
//!
//! [`decode`] turns such a dump into the flat form of a decrypted keychain list (`genp`,
//! `inet`, `cert`, `keys` with one dictionary per entry, values as text in `data`, `rowid`,
//! `clas`), so the keychain descriptions and [`crate::keychain::Keychain`] read both forms
//! alike. Entries that cannot be opened are skipped (tag check fails → never wrong values).

use aes_gcm::aead::consts::U32;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::aes::Aes256;
use plist::{Dictionary, Value};

type Gcm32 = aes_gcm::AesGcm<Aes256, U32>;

/// Largest DER nesting/length accepted (attributes are a flat set of pairs).
const MAX_ITEMS: usize = 4096;

/// Is this plist an encrypted keychain dump?
pub fn is_backup(v: &Value) -> bool {
    v.as_dictionary().is_some_and(|d| {
        d.get("keychainEntries")
            .is_some_and(|e| e.as_array().is_some())
            && d.contains_key("classKeyIdxToUnwrappedMetadataClassKey")
    })
}

/// Entries of a dump that did not open.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Skipped {
    /// Missing in the list.
    pub entries: usize,
    /// In the list, but without the secret.
    pub secrets: usize,
}

/// Flat keychain list from an encrypted dump; `None` if `v` is not one.
pub fn decode(v: &Value) -> Option<Value> {
    decode_counted(v).map(|(flat, _)| flat)
}

/// Like [`decode`], with the number of entries that did not open.
pub fn decode_counted(v: &Value) -> Option<(Value, Skipped)> {
    if !is_backup(v) {
        return None;
    }
    let d = v.as_dictionary()?;
    let entries = d.get("keychainEntries")?.as_array()?;
    let class_keys = d
        .get("classKeyIdxToUnwrappedMetadataClassKey")?
        .as_dictionary()?;
    let mut tables: Dictionary = Dictionary::new();
    for t in ["genp", "inet", "cert", "keys"] {
        tables.insert(t.into(), Value::Array(Vec::new()));
    }
    let mut skipped = Skipped::default();
    for e in entries.iter().filter_map(Value::as_dictionary) {
        let Some(table) = e.get("table").and_then(Value::as_string) else {
            continue;
        };
        let Some(item) = decode_entry(e, class_keys) else {
            skipped.entries += 1;
            continue;
        };
        skipped.secrets += usize::from(e.contains_key("data") && !item.contains_key("v_Data"));
        if let Some(Value::Array(list)) = tables.get_mut(table) {
            list.push(Value::Dictionary(item));
        } else {
            tables.insert(table.into(), Value::Array(vec![Value::Dictionary(item)]));
        }
    }
    Some((Value::Dictionary(tables), skipped))
}

fn int_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Integer(i) => i.as_signed(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn decode_entry(e: &Dictionary, class_keys: &Dictionary) -> Option<Dictionary> {
    let class = int_of(e.get("classKeyIdx"));
    let mut out = Dictionary::new();
    // Metadata: class key → metadata key → attributes.
    let meta = e.get("metadata")?.as_dictionary()?;
    let class_key = class_keys
        .get(&class?.to_string())
        .and_then(Value::as_data)?;
    let meta_key = open(class_key, meta.get("wrappedKey")?.as_data()?)?;
    let attrs = open(&meta_key, meta.get("ciphertext")?.as_data()?)?;
    for (k, v) in der_pairs(&attrs)? {
        out.insert(k, Value::Data(v));
    }
    // Secret: its own unwrapped key.
    if let Some(data) = e.get("data").and_then(Value::as_dictionary)
        && let (Some(key), Some(ct)) = (
            data.get("unwrappedKey").and_then(Value::as_data),
            data.get("ciphertext").and_then(Value::as_data),
        )
        && let Some(plain) = open(key, ct)
        && let Some(pairs) = der_pairs(&plain)
    {
        for (k, v) in pairs {
            if k == "v_Data" {
                out.insert(k, Value::Data(v));
            }
        }
    }
    out.remove("TamperCheck");
    if let Some(r) = int_of(e.get("rowID")) {
        out.insert("rowid".into(), Value::Integer(r.into()));
    }
    if let Some(c) = class {
        out.insert("clas".into(), Value::Integer(c.into()));
    }
    Some(out)
}

/// Opens an `_SFAuthenticatedCiphertext` archive with `key` (tag verified).
fn open(key: &[u8], archive: &[u8]) -> Option<Vec<u8>> {
    let (iv, ct, tag) = sf_parts(archive)?;
    if iv.len() != 32 || tag.len() != 16 {
        return None;
    }
    let c = Gcm32::new_from_slice(key).ok()?;
    let mut payload = ct;
    payload.extend_from_slice(&tag);
    let n = aes_gcm::Nonce::<U32>::try_from(iv.as_slice()).ok()?;
    c.decrypt(&n, payload.as_slice()).ok()
}

/// Initialization vector, ciphertext and authentication code from the NSKeyedArchiver form.
fn sf_parts(archive: &[u8]) -> Option<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    let v = crate::extract::plist::read_value(archive).ok()?;
    let d = v.as_dictionary()?;
    let objects = d.get("$objects")?.as_array()?;
    let uid = |v: &Value| match v {
        Value::Uid(u) => usize::try_from(u.get()).ok(),
        _ => None,
    };
    let root = d.get("$top")?.as_dictionary()?.get("root").and_then(uid)?;
    let root = objects.get(root)?.as_dictionary()?;
    let field = |k: &str| -> Option<Vec<u8>> {
        let i = root.get(k).and_then(uid)?;
        objects.get(i)?.as_data().map(<[u8]>::to_vec)
    };
    Some((
        field("SFInitializationVector")?,
        field("SFCiphertext")?,
        field("SFAuthenticationCode")?,
    ))
}

/// One DER element: (tag, content, rest).
fn der(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = b.split_first()?;
    let (&l0, rest) = rest.split_first()?;
    let (len, rest) = if l0 & 0x80 == 0 {
        (l0 as usize, rest)
    } else {
        let n = (l0 & 0x7f) as usize;
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n].iter().fold(0usize, |a, &x| (a << 8) | x as usize);
        (len, &rest[n..])
    };
    if rest.len() < len {
        return None;
    }
    Some((tag, &rest[..len], &rest[len..]))
}

/// DER `SET OF SEQUENCE { UTF8String name, value }` → (name, value as text bytes). Integers
/// become decimal text, strings and times stay text, everything else keeps its raw bytes –
/// as in the flat keychain list.
fn der_pairs(b: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let (tag, mut body, _) = der(b)?;
    if tag != 0x31 {
        return None;
    }
    let mut out = Vec::new();
    while !body.is_empty() && out.len() < MAX_ITEMS {
        let (t, seq, rest) = der(body)?;
        body = rest;
        if t != 0x30 {
            continue;
        }
        let Some((0x0c, name, after)) = der(seq) else {
            continue;
        };
        let Some((vt, val, _)) = der(after) else {
            continue;
        };
        let name = String::from_utf8_lossy(name).into_owned();
        let value = match vt {
            0x02 => integer_text(val).into_bytes(),
            0x01 => (if val.first().copied().unwrap_or(0) != 0 {
                "1"
            } else {
                "0"
            })
            .as_bytes()
            .to_vec(),
            _ => val.to_vec(),
        };
        out.push((name, value));
    }
    Some(out)
}

/// Two's-complement big-endian integer as decimal text (longer than 16 bytes: hex).
fn integer_text(b: &[u8]) -> String {
    if b.is_empty() {
        return "0".into();
    }
    if b.len() > 16 {
        return crate::bytes::hex(b);
    }
    let neg = b[0] & 0x80 != 0;
    let mut v: i128 = if neg { -1 } else { 0 };
    for &x in b {
        v = (v << 8) | x as i128;
    }
    v.to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut v = vec![tag];
        if content.len() < 0x80 {
            v.push(content.len() as u8);
        } else {
            v.push(0x82);
            v.extend_from_slice(&(content.len() as u16).to_be_bytes());
        }
        v.extend_from_slice(content);
        v
    }

    fn pair(name: &str, tag: u8, val: &[u8]) -> Vec<u8> {
        let mut seq = der_tlv(0x0c, name.as_bytes());
        seq.extend(der_tlv(tag, val));
        der_tlv(0x30, &seq)
    }

    fn set(pairs: &[Vec<u8>]) -> Vec<u8> {
        der_tlv(0x31, &pairs.concat())
    }

    /// `_SFAuthenticatedCiphertext` archive of `plain` under `key`.
    fn seal(key: &[u8; 32], iv: [u8; 32], plain: &[u8]) -> Vec<u8> {
        let c = Gcm32::new_from_slice(key).unwrap();
        let n = aes_gcm::Nonce::<U32>::try_from(&iv[..]).unwrap();
        let mut ct = c.encrypt(&n, plain).unwrap();
        let tag = ct.split_off(ct.len() - 16);
        let mut root = Dictionary::new();
        root.insert("SFCiphertext".into(), Value::Uid(plist::Uid::new(2)));
        root.insert(
            "SFAuthenticationCode".into(),
            Value::Uid(plist::Uid::new(3)),
        );
        root.insert(
            "SFInitializationVector".into(),
            Value::Uid(plist::Uid::new(4)),
        );
        let objects = vec![
            Value::String("$null".into()),
            Value::Dictionary(root),
            Value::Data(ct),
            Value::Data(tag),
            Value::Data(iv.to_vec()),
        ];
        let mut top = Dictionary::new();
        top.insert("root".into(), Value::Uid(plist::Uid::new(1)));
        let mut d = Dictionary::new();
        d.insert("$archiver".into(), Value::String("NSKeyedArchiver".into()));
        d.insert("$top".into(), Value::Dictionary(top));
        d.insert("$objects".into(), Value::Array(objects));
        let mut out = Vec::new();
        Value::Dictionary(d).to_writer_binary(&mut out).unwrap();
        out
    }

    fn dump(class_key: [u8; 32], tamper: bool) -> Value {
        let meta_key = [7u8; 32];
        let item_key = [9u8; 32];
        let attrs = set(&[
            pair("svce", 0x0c, b"com.example.service"),
            pair("acct", 0x0c, b"user"),
            pair("cdat", 0x18, b"20260101120000.000000Z"),
            pair("sync", 0x02, &[0]),
            pair("bsiz", 0x02, &[0x01, 0x00]),
            pair("TamperCheck", 0x0c, b"X"),
        ]);
        let secret = set(&[
            pair("v_Data", 0x04, b"s3cret"),
            pair("TamperCheck", 0x0c, b"X"),
        ]);
        let mut wrapped = seal(&class_key, [1; 32], &meta_key);
        if tamper {
            let n = wrapped.len() - 40;
            wrapped[n] ^= 1;
        }
        let mut meta = Dictionary::new();
        meta.insert("wrappedKey".into(), Value::Data(wrapped));
        meta.insert(
            "ciphertext".into(),
            Value::Data(seal(&meta_key, [2; 32], &attrs)),
        );
        let mut data = Dictionary::new();
        data.insert("unwrappedKey".into(), Value::Data(item_key.to_vec()));
        data.insert(
            "ciphertext".into(),
            Value::Data(seal(&item_key, [3; 32], &secret)),
        );
        let mut e = Dictionary::new();
        e.insert("table".into(), Value::String("genp".into()));
        e.insert("rowID".into(), Value::Integer(5.into()));
        e.insert("classKeyIdx".into(), Value::Integer(7.into()));
        e.insert("metadata".into(), Value::Dictionary(meta));
        e.insert("data".into(), Value::Dictionary(data));
        let mut ck = Dictionary::new();
        ck.insert("7".into(), Value::Data([5u8; 32].to_vec()));
        let mut d = Dictionary::new();
        d.insert(
            "keychainEntries".into(),
            Value::Array(vec![Value::Dictionary(e)]),
        );
        d.insert(
            "classKeyIdxToUnwrappedMetadataClassKey".into(),
            Value::Dictionary(ck),
        );
        Value::Dictionary(d)
    }

    #[test]
    fn decodes_entries_into_flat_form() {
        let flat = decode(&dump([5u8; 32], false)).unwrap();
        let genp = flat.as_dictionary().unwrap()["genp"].as_array().unwrap();
        assert_eq!(genp.len(), 1);
        let e = genp[0].as_dictionary().unwrap();
        assert_eq!(e["svce"].as_data().unwrap(), b"com.example.service");
        assert_eq!(e["acct"].as_data().unwrap(), b"user");
        assert_eq!(e["cdat"].as_data().unwrap(), b"20260101120000.000000Z");
        assert_eq!(e["sync"].as_data().unwrap(), b"0");
        assert_eq!(e["bsiz"].as_data().unwrap(), b"256");
        assert_eq!(e["v_Data"].as_data().unwrap(), b"s3cret");
        assert_eq!(e["rowid"].as_signed_integer(), Some(5));
        assert_eq!(e["clas"].as_signed_integer(), Some(7));
        assert!(!e.contains_key("TamperCheck"));
    }

    #[test]
    fn wrong_key_or_tampered_entry_is_skipped() {
        let (_, skipped) = decode_counted(&dump([6u8; 32], false)).unwrap();
        assert_eq!(skipped.entries, 1);
        let (_, skipped) = decode_counted(&dump([5u8; 32], false)).unwrap();
        assert_eq!(skipped, Skipped::default());
        let flat = decode(&dump([6u8; 32], false)).unwrap();
        assert!(
            flat.as_dictionary().unwrap()["genp"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let flat = decode(&dump([5u8; 32], true)).unwrap();
        assert!(
            flat.as_dictionary().unwrap()["genp"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn other_plists_are_left_alone() {
        assert!(decode(&Value::Dictionary(Dictionary::new())).is_none());
    }

    #[test]
    fn integers_as_text() {
        assert_eq!(integer_text(&[0x00]), "0");
        assert_eq!(integer_text(&[0x01, 0xbb]), "443");
        assert_eq!(integer_text(&[0xff]), "-1");
    }
}
