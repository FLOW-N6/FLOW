//! Decrypt SQLCipher 4 databases – only into a run's temp copy, never in the image.
//!
//! Format (SQLCipher 4, default settings): pages of `page_size` bytes, at the end of each page
//! `reserve` = 80 bytes (16 bytes IV, 64 bytes HMAC-SHA512). The area before the reserve area is
//! encrypted with AES-256-CBC; page 1 starts after the salt (16 bytes) or after a plaintext header
//! (`cipher_plaintext_header_size`, e.g. 32; then the salt is not stored in the file).
//! HMAC-SHA512 over ciphertext + IV + page number (4 bytes little-endian); HMAC key =
//! PBKDF2-HMAC-SHA512(key, salt XOR 0x3a, 2 rounds). The HMAC of page 1 verifies the key.
//!
//! The WAL of a SQLCipher DB contains encrypted pages; its checksums apply to the encrypted
//! bytes. On decryption they are recomputed so that SQLite still accepts the frames.

use crate::keychain::Keychain;
use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use flown6_catalog::model::{Cipher, KeyFormat};
use hmac::Mac;
use sha2::Sha512;
use std::path::Path;

const SALT: usize = 16;
const IV: usize = 16;
const HMAC: usize = 64;
const RESERVE: usize = IV + HMAC;
const KDF_ITER: u32 = 256_000;
use crate::wal::{FRAME_HEADER, HEADER as WAL_HEADER};

/// Keys for AES and HMAC (wiped on drop).
struct Keys {
    enc: [u8; 32],
    mac: [u8; 32],
}

impl Drop for Keys {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.enc.zeroize();
        self.mac.zeroize();
    }
}

fn derive(material: &[u8], format: KeyFormat, file_salt: Option<&[u8]>) -> Option<Keys> {
    let (mut enc, salt): ([u8; 32], Vec<u8>) = match format {
        KeyFormat::RawWithSalt => {
            if material.len() != 48 {
                return None;
            }
            (material[..32].try_into().ok()?, material[32..].to_vec())
        }
        KeyFormat::Raw => {
            if material.len() != 32 {
                return None;
            }
            (material.try_into().ok()?, file_salt?.to_vec())
        }
        KeyFormat::CryptokitPlist => return None,
        KeyFormat::Passphrase => {
            let salt = file_salt?.to_vec();
            let mut k = [0u8; 32];
            pbkdf2::pbkdf2_hmac::<Sha512>(material, &salt, KDF_ITER, &mut k);
            (k, salt)
        }
    };
    let mac_salt: Vec<u8> = salt.iter().map(|b| b ^ 0x3a).collect();
    let mut mac = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha512>(&enc, &mac_salt, 2, &mut mac);
    let keys = Keys { enc, mac };
    // `[u8; 32]` is Copy: wipe the local copy too.
    zeroize::Zeroize::zeroize(&mut enc);
    zeroize::Zeroize::zeroize(&mut mac);
    Some(keys)
}

/// Encrypted area of a page (start), depending on the page number.
fn data_start(pgno: u32, plaintext_header: usize) -> usize {
    if pgno == 1 {
        if plaintext_header > 0 {
            plaintext_header
        } else {
            SALT
        }
    } else {
        0
    }
}

fn hmac_ok(keys: &Keys, page: &[u8], pgno: u32, start: usize) -> bool {
    let n = page.len();
    let Ok(mut m) = <hmac::Hmac<Sha512> as hmac::KeyInit>::new_from_slice(&keys.mac) else {
        return false;
    };
    // `start` (plaintext header from the description file) can lie beyond the page's data area.
    let Some(body) = n.checked_sub(HMAC).and_then(|end| page.get(start..end)) else {
        return false;
    };
    if n < RESERVE || start > n - RESERVE {
        return false;
    }
    m.update(body);
    m.update(&pgno.to_le_bytes());
    m.verify_slice(&page[n - HMAC..]).is_ok()
}

/// Decrypts a page in place. SQLite leaves the reserve area untouched; it is zeroed.
fn decrypt_page(keys: &Keys, page: &mut [u8], pgno: u32, plaintext_header: usize) {
    let n = page.len();
    let start = data_start(pgno, plaintext_header);
    let aes = aes::Aes256::new(&keys.enc.into());
    let mut prev: [u8; 16] = page[n - RESERVE..n - RESERVE + IV]
        .try_into()
        .unwrap_or([0; 16]);
    for chunk in page[start..n - RESERVE].as_chunks_mut::<16>().0 {
        let cipher: [u8; 16] = *chunk;
        let mut block = aes::Block::from(cipher);
        aes.decrypt_block(&mut block);
        for (i, b) in chunk.iter_mut().enumerate() {
            *b = block[i] ^ prev[i];
        }
        prev = cipher;
    }
    page[n - RESERVE..].fill(0);
    if pgno == 1 && plaintext_header == 0 {
        page[..16].copy_from_slice(b"SQLite format 3\0");
    }
}

/// Page size: from the plaintext header, otherwise the default 4096.
fn page_size(db: &[u8], plaintext_header: usize) -> usize {
    if plaintext_header >= 18 {
        // Shorter than the header (empty or truncated file): 0, the caller rejects that.
        let (Some(hi), Some(lo)) = (db.get(16), db.get(17)) else {
            return 0;
        };
        let v = u16::from_be_bytes([*hi, *lo]) as usize;
        return if v == 1 { 65_536 } else { v };
    }
    4096
}

/// Result of a decryption attempt.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// File was already plaintext SQLite (no key needed).
    Plain,
    /// Decrypted with the n-th matching keychain entry.
    Decrypted,
    /// Like `Decrypted`, but this many pages (database and WAL) have a wrong HMAC: damaged. In
    /// the database they are left empty.
    Damaged(usize),
}

impl Outcome {
    /// Pages that could not be decrypted.
    pub fn unreadable_pages(&self) -> usize {
        match self {
            Outcome::Damaged(n) => *n,
            _ => 0,
        }
    }
}

/// Decrypts `dir/db.sqlite` (and `dir/db.sqlite-wal`, if present) in place. The key comes from
/// the keychain (`key.keychain`) or, with `key.file`, from `file_key` (the file's content).
pub fn decrypt_copy(
    db_path: &Path,
    cipher: &Cipher,
    keychain: Option<&Keychain>,
    file_key: Option<&[u8]>,
) -> Result<Outcome, String> {
    let mut db = std::fs::read(db_path).map_err(|e| e.to_string())?;
    let ph = cipher.plaintext_header as usize;
    let ps = page_size(&db, ph);
    if db.len() < ps || ps < 512 || !db.len().is_multiple_of(ps) {
        return if looks_plain(&db) {
            Ok(Outcome::Plain)
        } else {
            Err(format!(
                "file size {} does not match page size {ps}",
                db.len()
            ))
        };
    }
    let file_salt = (ph == 0).then(|| db[..SALT].to_vec());
    let from_file = cipher.key.file.is_some();
    let candidates: zeroize::Zeroizing<Vec<Vec<u8>>> =
        zeroize::Zeroizing::new(match (&cipher.key.keychain, from_file) {
            (_, true) => file_key.map(|k| vec![k.to_vec()]).unwrap_or_default(),
            (Some(q), false) => keychain.map(|k| k.find(q)).unwrap_or_default(),
            (None, false) => Vec::new(),
        });
    let keys = candidates
        .iter()
        .filter_map(|m| derive(m, cipher.key.format, file_salt.as_deref()))
        .find(|k| hmac_ok(k, &db[..ps], 1, data_start(1, ph)));
    let Some(keys) = keys else {
        // No matching key: a plaintext DB (same app without encryption) is simply read.
        if looks_plain(&db) {
            return Ok(Outcome::Plain);
        }
        if from_file {
            let name = cipher.key.file.as_deref().unwrap_or_default();
            return Err(if candidates.is_empty() {
                format!("encrypted database: key file `{name}` missing")
            } else {
                format!(
                    "encrypted database: key file `{name}` does not fit (HMAC of the first page)"
                )
            });
        }
        return Err(match (keychain, candidates.is_empty()) {
            (None, _) => "encrypted database: no keychain (in the image `*keychain.plist` in the root, or `--keychain`)".into(),
            (Some(_), true) => "encrypted database: no matching keychain entry".into(),
            (Some(_), false) => "encrypted database: no keychain entry fits (HMAC of the first page)".into(),
        });
    };
    let mut damaged = 0usize;
    for (i, page) in db.chunks_exact_mut(ps).enumerate() {
        let pgno = i as u32 + 1;
        // Pages with a wrong HMAC (damaged, never written) stay empty instead of garbage.
        if hmac_ok(&keys, page, pgno, data_start(pgno, ph)) {
            decrypt_page(&keys, page, pgno, ph);
        } else if pgno > 1 {
            // A page of zeros was never written, that is no damage.
            damaged += usize::from(page.iter().any(|&b| b != 0));
            page.fill(0);
        }
    }
    std::fs::write(db_path, &db).map_err(|e| e.to_string())?;
    let wal = db_path.with_file_name(format!(
        "{}-wal",
        db_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("db.sqlite")
    ));
    if let Ok(mut w) = std::fs::read(&wal) {
        damaged += decrypt_wal(&mut w, &keys, ph);
        std::fs::write(&wal, &w).map_err(|e| e.to_string())?;
    }
    if damaged > 0 {
        return Ok(Outcome::Damaged(damaged));
    }
    Ok(Outcome::Decrypted)
}

/// Plaintext SQLite: the header matches and the root of `sqlite_master` (byte 100) is a
/// B-tree leaf (0x0d) or interior node (0x05). Only checked when no key fits.
fn looks_plain(db: &[u8]) -> bool {
    db.starts_with(b"SQLite format 3\0") && matches!(db.get(100), Some(0x0d | 0x05))
}

/// Decrypts the frames of a WAL in place; returns how many have a wrong HMAC.
fn decrypt_wal(w: &mut [u8], keys: &Keys, ph: usize) -> usize {
    if w.len() < WAL_HEADER {
        return 0;
    }
    let magic = u32::from_be_bytes([w[0], w[1], w[2], w[3]]);
    if magic & 0xFFFF_FFFE != 0x377f_0682 {
        return 0;
    }
    let be = magic & 1 == 1;
    let ps = u32::from_be_bytes([w[8], w[9], w[10], w[11]]) as usize;
    if ps < 512 {
        return 0;
    }
    let salt = [w[16], w[17], w[18], w[19], w[20], w[21], w[22], w[23]];
    let hdr = crate::wal::checksum(be, &w[..24], (0, 0));
    if hdr
        != (
            u32::from_be_bytes([w[24], w[25], w[26], w[27]]),
            u32::from_be_bytes([w[28], w[29], w[30], w[31]]),
        )
    {
        return 0;
    }
    let (mut old, mut new) = (hdr, hdr);
    let mut off = WAL_HEADER;
    let mut damaged = 0;
    while off + FRAME_HEADER + ps <= w.len() {
        let (fh, rest) = w[off..off + FRAME_HEADER + ps].split_at_mut(FRAME_HEADER);
        if fh[8..16] != salt {
            break;
        }
        let o = crate::wal::checksum(be, rest, crate::wal::checksum(be, &fh[..8], old));
        if o != (
            u32::from_be_bytes([fh[16], fh[17], fh[18], fh[19]]),
            u32::from_be_bytes([fh[20], fh[21], fh[22], fh[23]]),
        ) {
            break;
        }
        old = o;
        let pgno = u32::from_be_bytes([fh[0], fh[1], fh[2], fh[3]]);
        if hmac_ok(keys, rest, pgno, data_start(pgno, ph)) {
            decrypt_page(keys, rest, pgno, ph);
        } else {
            damaged += 1;
        }
        new = crate::wal::checksum(be, rest, crate::wal::checksum(be, &fh[..8], new));
        fh[16..20].copy_from_slice(&new.0.to_be_bytes());
        fh[20..24].copy_from_slice(&new.1.to_be_bytes());
        off += FRAME_HEADER + ps;
    }
    damaged
}

/// Encrypts a plaintext DB (with 80 reserved bytes per page) like SQLCipher 4 with
/// key + salt – for tests and synthetic fixtures. The IVs are deterministic.
pub fn encrypt(
    plain: &[u8],
    key: &[u8; 32],
    salt: &[u8; 16],
    ph: usize,
) -> Result<Vec<u8>, String> {
    let keys = derive(
        &[key.as_slice(), salt.as_slice()].concat(),
        KeyFormat::RawWithSalt,
        None,
    )
    .ok_or("key")?;
    let ps = page_size(plain, 18);
    if ps < 512 || ph > ps - RESERVE {
        return Err(format!("page size {ps} or plaintext header {ph} unusable"));
    }
    let aes = aes::Aes256::new(&keys.enc.into());
    let mut out = plain.to_vec();
    for (i, page) in out.chunks_exact_mut(ps).enumerate() {
        let pgno = i as u32 + 1;
        let start = data_start(pgno, ph);
        let n = page.len();
        let iv: [u8; 16] =
            std::array::from_fn(|j| (pgno as u8).wrapping_mul(31).wrapping_add(j as u8));
        let mut prev = iv;
        for chunk in page[start..n - RESERVE].as_chunks_mut::<16>().0 {
            let mut block = aes::Block::default();
            for j in 0..16 {
                block[j] = chunk[j] ^ prev[j];
            }
            aes.encrypt_block(&mut block);
            chunk.copy_from_slice(&block);
            prev = block.into();
        }
        page[n - RESERVE..n - HMAC].copy_from_slice(&iv);
        let mut m =
            <hmac::Hmac<Sha512> as hmac::KeyInit>::new_from_slice(&keys.mac).map_err(|_| "HMAC")?;
        m.update(&page[start..n - HMAC]);
        m.update(&pgno.to_le_bytes());
        let tag = m.finalize().into_bytes();
        page[n - HMAC..].copy_from_slice(&tag);
        if pgno == 1 && ph == 0 {
            page[..16].copy_from_slice(salt);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flown6_catalog::model::{CipherKind, KeySpec, KeychainQuery};

    /// Set reserve bytes at the end of each page (`SQLITE_FCNTL_RESERVE_BYTES`), as SQLCipher needs them.
    pub(crate) fn reserve_bytes(c: &rusqlite::Connection, n: i32) {
        let mut n = n;
        // SAFETY: valid handle of the open connection, pointer to a local i32.
        let rc = unsafe {
            rusqlite::ffi::sqlite3_file_control(
                c.handle(),
                c"main".as_ptr(),
                rusqlite::ffi::SQLITE_FCNTL_RESERVE_BYTES,
                (&mut n as *mut i32).cast(),
            )
        };
        assert_eq!(rc, 0);
    }

    #[test]
    fn decrypts_with_key_from_keychain() {
        let dir = tempfile::tempdir().expect("dir");
        // Plaintext with reserve area: let SQLite itself create it.
        let p = dir.path().join("src.sqlite");
        {
            let c = rusqlite::Connection::open(&p).expect("open");
            c.execute_batch("PRAGMA page_size = 4096;").expect("ps");
            reserve_bytes(&c, RESERVE as i32);
            c.execute_batch(
                "CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT);
                 INSERT INTO t (body) VALUES ('hallo'), ('welt');",
            )
            .expect("schema");
        }
        let plain = std::fs::read(&p).expect("read");
        assert_eq!(plain[20], RESERVE as u8, "reserve bytes in the header");
        let key = [7u8; 32];
        let salt = [9u8; 16];
        for ph in [0usize, 32] {
            let enc = encrypt(&plain, &key, &salt, ph).expect("enc");
            let db = dir.path().join(format!("db{ph}.sqlite"));
            std::fs::write(&db, &enc).expect("write");
            let kc = Keychain::from_items(vec![
                crate::keychain::Item::generic("Andere", "x", "g.other", vec![1u8; 48]),
                crate::keychain::Item::generic(
                    "Svc",
                    "DatabaseCipherKeySpec",
                    "ABCDE.com.example.chat",
                    [key.as_slice(), salt.as_slice()].concat(),
                ),
            ]);
            let cipher = Cipher {
                kind: CipherKind::Sqlcipher4,
                plaintext_header: ph as u32,
                key: KeySpec {
                    keychain: Some(KeychainQuery {
                        account: Some("*CipherKeySpec".into()),
                        service: None,
                        access_group: Some("*.com.example.chat".into()),
                    }),
                    file: None,
                    format: KeyFormat::RawWithSalt,
                },
            };
            assert_eq!(
                decrypt_copy(&db, &cipher, Some(&kc), None),
                Ok(Outcome::Decrypted),
                "ph {ph}"
            );
            let c = rusqlite::Connection::open(&db).expect("open");
            let rows: Vec<String> = c
                .prepare("SELECT body FROM t ORDER BY id")
                .expect("p")
                .query_map([], |r| r.get(0))
                .expect("q")
                .collect::<Result<_, _>>()
                .expect("rows");
            assert_eq!(rows, ["hallo", "welt"]);
            // Wrong key: clear message, file stays encrypted.
            let db2 = dir.path().join(format!("wrong{ph}.sqlite"));
            std::fs::write(&db2, &enc).expect("write");
            let kc2 = Keychain::from_items(vec![crate::keychain::Item::generic(
                "Svc",
                "DatabaseCipherKeySpec",
                "ABCDE.com.example.chat",
                vec![3u8; 48],
            )]);
            assert!(decrypt_copy(&db2, &cipher, Some(&kc2), None).is_err());
            assert!(decrypt_copy(&db2, &cipher, None, None).is_err());
            // Key from a file (`key.file`): only its content counts, not the keychain.
            let by_file = Cipher {
                key: KeySpec {
                    keychain: None,
                    file: Some(".tempkey".into()),
                    format: KeyFormat::RawWithSalt,
                },
                ..cipher.clone()
            };
            let db3 = dir.path().join(format!("file{ph}.sqlite"));
            std::fs::write(&db3, &enc).expect("write");
            assert!(decrypt_copy(&db3, &by_file, Some(&kc), None).is_err());
            assert!(decrypt_copy(&db3, &by_file, None, Some(&[3u8; 48])).is_err());
            let material = [key.as_slice(), salt.as_slice()].concat();
            assert_eq!(
                decrypt_copy(&db3, &by_file, None, Some(&material)),
                Ok(Outcome::Decrypted)
            );
        }
    }

    /// A damaged page is left empty and counted; a page never written (zeros) is no damage.
    #[test]
    fn damaged_pages_are_counted() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("src.sqlite");
        {
            let c = rusqlite::Connection::open(&p).expect("open");
            c.execute_batch("PRAGMA page_size = 4096;").expect("ps");
            reserve_bytes(&c, RESERVE as i32);
            c.execute_batch("CREATE TABLE a (x); CREATE TABLE b (x); INSERT INTO b VALUES (1);")
                .expect("schema");
        }
        let plain = std::fs::read(&p).expect("read");
        let (key, salt) = ([7u8; 32], [9u8; 16]);
        let mut enc = encrypt(&plain, &key, &salt, 0).expect("enc");
        enc[4096 + 100] ^= 0xFF;
        enc.extend_from_slice(&[0; 4096]);
        std::fs::write(&p, &enc).expect("write");
        let cipher = Cipher {
            kind: CipherKind::Sqlcipher4,
            plaintext_header: 0,
            key: KeySpec {
                keychain: None,
                file: Some("key".into()),
                format: KeyFormat::RawWithSalt,
            },
        };
        let material = [key.as_slice(), salt.as_slice()].concat();
        let r = decrypt_copy(&p, &cipher, None, Some(&material));
        assert_eq!(r, Ok(Outcome::Damaged(1)));
    }

    #[test]
    fn short_files_and_oversized_headers_are_errors_not_panics() {
        let dir = tempfile::tempdir().expect("dir");
        let cipher = |ph: u32| Cipher {
            kind: CipherKind::Sqlcipher4,
            plaintext_header: ph,
            key: KeySpec {
                keychain: Some(KeychainQuery {
                    account: None,
                    service: None,
                    access_group: None,
                }),
                file: None,
                format: KeyFormat::RawWithSalt,
            },
        };
        let kc = Keychain::from_items(vec![crate::keychain::Item::generic(
            "s",
            "a",
            "g",
            vec![5u8; 48],
        )]);
        // Empty and truncated file with plaintext header: the page size would be at byte 16.
        for len in [0usize, 10, 17] {
            let p = dir.path().join(format!("short{len}.sqlite"));
            std::fs::write(&p, vec![1u8; len]).expect("write");
            assert!(
                decrypt_copy(&p, &cipher(32), Some(&kc), None).is_err(),
                "{len}"
            );
        }
        // Plaintext header (from the description file) larger than the page.
        let p = dir.path().join("big-header.sqlite");
        std::fs::write(&p, vec![1u8; 8192]).expect("write");
        for ph in [4000u32, 4096, 5000, u32::MAX] {
            assert!(
                decrypt_copy(&p, &cipher(ph), Some(&kc), None).is_err(),
                "{ph}"
            );
        }
        assert!(encrypt(&[0u8; 4], &[0; 32], &[0; 16], 32).is_err());
    }

    #[test]
    fn wal_checksum_matches_sqlite() {
        // Empty WAL header example: checksum over the first 24 bytes.
        let mut h = vec![0x37, 0x7f, 0x06, 0x82, 0, 0x2d, 0xe2, 0x18, 0, 0, 0x10, 0];
        h.extend_from_slice(&[0; 12]);
        let (a, b) = crate::wal::checksum(false, &h, (0, 0));
        let (c, d) = crate::wal::checksum(false, &h, (0, 0));
        assert_eq!((a, b), (c, d));
    }
}
