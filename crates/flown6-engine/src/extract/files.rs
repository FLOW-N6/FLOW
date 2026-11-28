//! `source.files`: read files referenced by a row as a bytes column – e.g. attachments
//! that an app stores next to its database. With `decrypt` they are decrypted (in memory
//! only; the image stays untouched). Additionally `<name>_status` is created: `ok`, `missing`
//! (file not in the image), `too_large`, `no_key`, `decrypt_failed` (wrong checksum) or null
//! if the row has no path.
//!
//! Path resolution: absolute (`/…`) from the image root; otherwise relative to the directory of the
//! source file and, if not present there, to every directory above it (app containers: the
//! database lies deeper than the attachment folder); finally relative to the image root.

use super::{ExtractCtx, Row};
use crate::value::{Value, lookup};
use aes::cipher::{BlockCipherDecrypt, KeyInit};
use flown6_catalog::model::{FileDecrypt, FileRead};
use hmac::Mac;
use indexmap::IndexMap;
use sha2::Sha256;
use std::io::Read;

/// Largest file that is read into a row.
pub const MAX_FILE: u64 = 256 * 1024 * 1024;

pub fn apply(files: &IndexMap<String, FileRead>, row: &mut Row, ctx: &ExtractCtx<'_>) {
    if files.is_empty() {
        return;
    }
    for (name, fr) in files {
        let get = |col: &str| lookup(&row.node, row.key.as_deref(), row.index, col);
        let path = match get(&fr.path) {
            Some(Value::Text(p)) if !p.trim().is_empty() => Some(p),
            _ => None,
        };
        let (content, status) = match path {
            None => (Value::Null, Value::Null),
            Some(p) => {
                let key = fr.key.as_deref().and_then(get);
                let size = fr.size.as_deref().and_then(get);
                match read(ctx, &p, fr, key, size) {
                    Ok(b) => (Value::Bytes(b), Value::Text("ok".into())),
                    Err(s) => (Value::Null, Value::Text(s.into())),
                }
            }
        };
        if let Value::Map(m) = &mut row.node {
            m.insert(name.clone(), content);
            m.insert(format!("{name}_status"), status);
        }
    }
}

fn resolve(ctx: &ExtractCtx<'_>, rel: &str) -> Option<String> {
    let rel = rel.replace('\\', "/");
    if let Some(abs) = rel.strip_prefix('/') {
        return ctx.image.entry(abs).map(|e| e.path.clone());
    }
    let mut dir = ctx.entry.path.rsplit_once('/').map(|(d, _)| d);
    while let Some(d) = dir {
        let cand = format!("{d}/{rel}");
        if let Some(e) = ctx.image.entry(&cand) {
            return Some(e.path.clone());
        }
        dir = d.rsplit_once('/').map(|(p, _)| p);
    }
    ctx.image.entry(&rel).map(|e| e.path.clone())
}

fn read(
    ctx: &ExtractCtx<'_>,
    rel: &str,
    fr: &FileRead,
    key: Option<Value>,
    size: Option<Value>,
) -> Result<Vec<u8>, &'static str> {
    let path = resolve(ctx, rel).ok_or("missing")?;
    let len = ctx.image.entry(&path).map_or(0, |e| e.size);
    if len > MAX_FILE {
        return Err("too_large");
    }
    let mut data = Vec::with_capacity(len as usize);
    ctx.image
        .open(&path)
        .map_err(|_| "missing")?
        .take(MAX_FILE)
        .read_to_end(&mut data)
        .map_err(|_| "missing")?;
    if let Some(how) = fr.decrypt {
        let Some(Value::Bytes(k)) = key else {
            return Err("no_key");
        };
        data = match how {
            FileDecrypt::SignalAttachment => {
                signal_attachment(&data, &k).ok_or("decrypt_failed")?
            }
        };
    }
    if let Some(Value::Int(n)) = size
        && n >= 0
        && (n as usize) < data.len()
    {
        data.truncate(n as usize);
    }
    Ok(data)
}

/// Signal attachment: IV ‖ AES-256-CBC (PKCS#7) ‖ HMAC-SHA256 over IV and ciphertext.
pub fn signal_attachment(data: &[u8], key: &[u8]) -> Option<Vec<u8>> {
    if key.len() != 64 || data.len() < 16 + 16 + 32 || !(data.len() - 48).is_multiple_of(16) {
        return None;
    }
    let (body, mac) = data.split_at(data.len() - 32);
    let mut m = <hmac::Hmac<Sha256> as hmac::KeyInit>::new_from_slice(&key[32..]).ok()?;
    m.update(body);
    m.verify_slice(mac).ok()?;
    let aes = aes::Aes256::new_from_slice(&key[..32]).ok()?;
    let (iv, ct) = body.split_at(16);
    let mut prev: [u8; 16] = iv.try_into().ok()?;
    let mut out = Vec::with_capacity(ct.len());
    for chunk in ct.as_chunks::<16>().0 {
        let mut block = aes::Block::from(*chunk);
        aes.decrypt_block(&mut block);
        out.extend(block.iter().zip(prev).map(|(b, p)| b ^ p));
        prev = *chunk;
    }
    let pad = usize::from(*out.last()?);
    if (1..=16).contains(&pad)
        && out[out.len() - pad..]
            .iter()
            .all(|b| usize::from(*b) == pad)
    {
        out.truncate(out.len() - pad);
    }
    Some(out)
}

/// Counterpart for fixtures and tests.
pub fn signal_attachment_encrypt(plain: &[u8], key: &[u8; 64], iv: &[u8; 16]) -> Vec<u8> {
    use aes::cipher::BlockCipherEncrypt;
    let aes = aes::Aes256::new_from_slice(&key[..32]).expect("32 bytes");
    let pad = 16 - plain.len() % 16;
    let mut p = plain.to_vec();
    p.extend(std::iter::repeat_n(pad as u8, pad));
    let mut out = iv.to_vec();
    let mut prev = *iv;
    for chunk in p.as_chunks::<16>().0 {
        let x: [u8; 16] = std::array::from_fn(|i| chunk[i] ^ prev[i]);
        let mut block = aes::Block::from(x);
        aes.encrypt_block(&mut block);
        prev = block.into();
        out.extend_from_slice(&prev);
    }
    let mut m = <hmac::Hmac<Sha256> as hmac::KeyInit>::new_from_slice(&key[32..]).expect("key");
    m.update(&out);
    out.extend_from_slice(&m.finalize().into_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_roundtrip() {
        let key: [u8; 64] = std::array::from_fn(|i| i as u8);
        let plain = b"print('hallo')\n".repeat(5);
        let enc = signal_attachment_encrypt(&plain, &key, &[9u8; 16]);
        assert_eq!(signal_attachment(&enc, &key).as_deref(), Some(&plain[..]));
        let mut bad = enc.clone();
        bad[20] ^= 1;
        assert_eq!(signal_attachment(&bad, &key), None);
        assert_eq!(signal_attachment(&enc, &[0u8; 64]), None);
    }
}
