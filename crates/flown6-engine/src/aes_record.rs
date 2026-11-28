//! Encrypted Apple records (`cipher.kind: aes_gcm_record`): the file is a plist list
//! `[nonce, tag, ciphertext]`, AES-256-GCM with a 16-byte nonce (GHASH-derived counter), without
//! additional data. The key (32 bytes raw) is in the keychain. This is how `searchpartyd`
//! ("Find My") stores its records; the plaintext is a plist.

use crate::keychain::Keychain;
use aes_gcm::aead::consts::U16;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::aes::Aes256;
use flown6_catalog::Cipher;

type Gcm16 = aes_gcm::AesGcm<Aes256, U16>;

/// Nonce, tag and ciphertext from the outer plist.
type Parts = (Vec<u8>, Vec<u8>, Vec<u8>);

fn parts(data: &[u8]) -> Result<Parts, String> {
    let v = crate::extract::plist::read_value(data)?;
    let plist::Value::Array(a) = v else {
        return Err("not a plist list [nonce, tag, ciphertext]".into());
    };
    let data = |i: usize| match a.get(i) {
        Some(plist::Value::Data(d)) => Ok(d.clone()),
        _ => Err(format!("element {i} is not data")),
    };
    if a.len() != 3 {
        return Err(format!("{} statt 3 Elemente", a.len()));
    }
    Ok((data(0)?, data(1)?, data(2)?))
}

fn open(key: &[u8], nonce: &[u8], tag: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
    if nonce.len() != 16 || tag.len() != 16 {
        return None;
    }
    let c = Gcm16::new_from_slice(key).ok()?;
    let mut payload = ct.to_vec();
    payload.extend_from_slice(tag);
    let n = aes_gcm::Nonce::<U16>::try_from(nonce).ok()?;
    c.decrypt(&n, payload.as_slice()).ok()
}

/// Decrypts a record with the first matching keychain entry (tag verified).
pub fn decrypt(
    data: &[u8],
    cipher: &Cipher,
    keychain: Option<&Keychain>,
) -> Result<Vec<u8>, String> {
    let (nonce, tag, ct) = parts(data)?;
    let Some(kc) = keychain else {
        return Err("encrypted record: no keychain (in the image `*keychain.plist` in the root, or `--keychain`)".into());
    };
    let cands = cipher
        .key
        .keychain
        .as_ref()
        .map(|q| kc.find(q))
        .unwrap_or_default();
    if cands.is_empty() {
        return Err("encrypted record: no matching keychain entry".into());
    }
    cands
        .iter()
        .find_map(|k| open(k, &nonce, &tag, &ct))
        .ok_or_else(|| "encrypted record: no keychain entry fits (GCM tag)".into())
}

/// 32-byte key from a keychain value: raw, or a CryptoKit key plist (`symmetricKey.key.data`).
fn cryptokit_key(v: &[u8]) -> Option<[u8; 32]> {
    if let Ok(k) = <[u8; 32]>::try_from(v) {
        return Some(k);
    }
    let p = crate::extract::plist::read_value(v).ok()?;
    let data = p
        .as_dictionary()?
        .get("symmetricKey")?
        .as_dictionary()?
        .get("key")?
        .as_dictionary()?
        .get("data")?
        .as_data()?;
    <[u8; 32]>::try_from(data).ok()
}

/// `chachapoly_record`: `Ok(None)` if `data` is not such a container (read as it is),
/// otherwise the plaintext (tag verified with one of the matching keychain entries).
pub fn chachapoly_decrypt(
    data: &[u8],
    cipher: &Cipher,
    keychain: Option<&Keychain>,
) -> Result<Option<Vec<u8>>, String> {
    use chacha20poly1305::aead::Aead as _;
    use chacha20poly1305::{ChaCha20Poly1305, KeyInit as _, Nonce};
    if !data.starts_with(b"bplist") {
        return Ok(None);
    }
    let Ok(v) = crate::extract::plist::read_value(data) else {
        return Ok(None);
    };
    let Some(enc) = v
        .as_dictionary()
        .and_then(|d| d.get("encryptedData"))
        .and_then(plist::Value::as_data)
    else {
        return Ok(None);
    };
    if enc.len() < 12 + 16 {
        return Err("encrypted record: too short".into());
    }
    let Some(kc) = keychain else {
        return Err("encrypted record: no keychain (in the image or `--keychain`)".into());
    };
    let cands = cipher
        .key
        .keychain
        .as_ref()
        .map(|q| kc.find(q))
        .unwrap_or_default();
    if cands.is_empty() {
        return Err("encrypted record: no matching keychain entry".into());
    }
    let nonce = Nonce::try_from(&enc[..12]).map_err(|_| "encrypted record: nonce".to_string())?;
    cands
        .iter()
        .filter_map(|k| cryptokit_key(k))
        .find_map(|k| {
            ChaCha20Poly1305::new_from_slice(&k)
                .ok()?
                .decrypt(&nonce, &enc[12..])
                .ok()
        })
        .map(Some)
        .ok_or_else(|| "encrypted record: no keychain entry fits (Poly1305 tag)".into())
}

/// Encrypts a `chachapoly_record` (for fixtures and tests): the outer plist (binary).
pub fn chachapoly_encrypt(plain: &[u8], key: &[u8; 32], nonce: &[u8; 12]) -> Vec<u8> {
    use chacha20poly1305::aead::Aead as _;
    use chacha20poly1305::{ChaCha20Poly1305, KeyInit as _, Nonce};
    let Ok(c) = ChaCha20Poly1305::new_from_slice(key) else {
        return Vec::new();
    };
    let Ok(n) = Nonce::try_from(&nonce[..]) else {
        return Vec::new();
    };
    let Ok(ct) = c.encrypt(&n, plain) else {
        return Vec::new();
    };
    let mut enc = nonce.to_vec();
    enc.extend(ct);
    let mut d = plist::Dictionary::new();
    d.insert("signature".into(), plist::Value::Data(vec![0; 64]));
    d.insert("encryptedData".into(), plist::Value::Data(enc));
    let mut buf = Vec::new();
    let _ = plist::Value::Dictionary(d).to_writer_binary(&mut buf);
    buf
}

/// Encrypts (for fixtures and tests): returns the outer plist (binary).
pub fn encrypt(plain: &[u8], key: &[u8; 32], nonce: &[u8; 16]) -> Vec<u8> {
    let Ok(c) = Gcm16::new_from_slice(key) else {
        return Vec::new();
    };
    let Ok(n) = aes_gcm::Nonce::<U16>::try_from(&nonce[..]) else {
        return Vec::new();
    };
    let Ok(mut out) = c.encrypt(&n, plain) else {
        return Vec::new();
    };
    let tag = out.split_off(out.len() - 16);
    let v = plist::Value::Array(vec![
        plist::Value::Data(nonce.to_vec()),
        plist::Value::Data(tag),
        plist::Value::Data(out),
    ]);
    let mut buf = Vec::new();
    let _ = v.to_writer_binary(&mut buf);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keychain::Item;

    #[test]
    fn chachapoly_roundtrip_plain_passthrough_and_wrong_key() {
        let cipher: Cipher = serde_yaml::from_str(
            "kind: chachapoly_record\nkey: { keychain: { service: FMIPDataManager }, format: cryptokit_plist }",
        )
        .expect("cipher");
        let key = [5u8; 32];
        let mut kp = Vec::new();
        let mut inner = plist::Dictionary::new();
        inner.insert("data".into(), plist::Value::Data(key.to_vec()));
        let mut sym = plist::Dictionary::new();
        sym.insert("key".into(), plist::Value::Dictionary(inner));
        let mut top = plist::Dictionary::new();
        top.insert("symmetricKey".into(), plist::Value::Dictionary(sym));
        plist::Value::Dictionary(top)
            .to_writer_binary(&mut kp)
            .expect("plist");
        let kc = Keychain::from_items(vec![Item::generic(
            "FMIPDataManager",
            "FMIPDataManagerKey",
            "g",
            kp,
        )]);
        let rec = chachapoly_encrypt(b"[1,2]", &key, &[3u8; 12]);
        assert_eq!(
            chachapoly_decrypt(&rec, &cipher, Some(&kc))
                .expect("dec")
                .as_deref(),
            Some(&b"[1,2]"[..])
        );
        assert_eq!(
            chachapoly_decrypt(b"[1,2]", &cipher, Some(&kc)).expect("plain"),
            None
        );
        let other = Keychain::from_items(vec![Item::generic(
            "FMIPDataManager",
            "x",
            "g",
            vec![1u8; 32],
        )]);
        assert!(chachapoly_decrypt(&rec, &cipher, Some(&other)).is_err());
    }

    #[test]
    fn roundtrip_and_wrong_key() {
        let mut inner = Vec::new();
        plist::Value::Dictionary(plist::Dictionary::from_iter([(
            "name".to_string(),
            plist::Value::String("Schlüssel".into()),
        )]))
        .to_writer_binary(&mut inner)
        .expect("plist");
        let key = [7u8; 32];
        let rec = encrypt(&inner, &key, &[1u8; 16]);
        let cipher: Cipher = serde_yaml::from_str(
            "kind: aes_gcm_record\nkey: { keychain: { service: BeaconStore }, format: raw }",
        )
        .expect("cipher");
        let kc = Keychain::from_items(vec![
            Item::generic("BeaconStore", "x", "g", vec![9u8; 32]),
            Item::generic("BeaconStore", "BeaconStoreKey", "g", key.to_vec()),
        ]);
        assert_eq!(decrypt(&rec, &cipher, Some(&kc)).expect("dec"), inner);
        let bad = Keychain::from_items(vec![Item::generic("BeaconStore", "x", "g", vec![9u8; 32])]);
        assert!(decrypt(&rec, &cipher, Some(&bad)).is_err());
        assert!(decrypt(&rec, &cipher, None).is_err());
    }
}
