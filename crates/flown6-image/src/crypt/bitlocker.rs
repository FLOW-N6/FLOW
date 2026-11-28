//! BitLocker (Windows 7 and newer, also BitLocker To Go): read FVE metadata, decrypt the volume
//! master key (VMK) with a password, recovery key, startup key (`.BEK`) or clear key
//! (suspended protection), with it the full volume encryption key (FVEK) and from that
//! the sectors (AES-CBC with and without Elephant diffuser, AES-XTS).
//!
//! Layout after the public format description of libbde. Vista volumes (metadata
//! version 1) are detected but not decrypted.

use super::aes::{Aes, Xts, cbc_decrypt, ccm_decrypt};
use super::{Credential, EncryptedVolume};
use crate::container::util::{le16, le32, le64};
use crate::{BlockDevice, ImageError, Result};
use sha2::{Digest, Sha256};
use std::io;
use std::sync::Arc;
use zeroize::Zeroizing;

/// Identifier of BitLocker volumes (Windows 7+) in the boot sector.
const BDE_GUID: [u8; 16] = [
    0x3b, 0xd6, 0x67, 0x49, 0x29, 0x2e, 0xd8, 0x4a, 0x83, 0x99, 0xf6, 0xa3, 0x39, 0xe3, 0xd0, 0x01,
];
/// Size of an FVE metadata area; in the decrypted volume it reads as zeros.
const META_REGION: u64 = 64 * 1024;

pub(crate) fn detect(head: &[u8]) -> bool {
    head.get(3..11) == Some(b"-FVE-FS-")
        || (head.get(3..11) == Some(b"MSWIN4.1") && head.get(424..440) == Some(&BDE_GUID))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Method {
    CbcDiffuser128,
    CbcDiffuser256,
    Cbc128,
    Cbc256,
    Xts128,
    Xts256,
}

impl Method {
    fn from(v: u16) -> Option<Method> {
        Some(match v {
            0x8000 => Method::CbcDiffuser128,
            0x8001 => Method::CbcDiffuser256,
            0x8002 => Method::Cbc128,
            0x8003 => Method::Cbc256,
            0x8004 => Method::Xts128,
            0x8005 => Method::Xts256,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Method::CbcDiffuser128 => "AES-128-CBC with diffuser",
            Method::CbcDiffuser256 => "AES-256-CBC with diffuser",
            Method::Cbc128 => "AES-128-CBC",
            Method::Cbc256 => "AES-256-CBC",
            Method::Xts128 => "XTS-AES-128",
            Method::Xts256 => "XTS-AES-256",
        }
    }
}

/// An entry of the FVE metadata (header without size).
#[derive(Clone)]
struct Entry {
    etype: u16,
    vtype: u16,
    data: Vec<u8>,
}

fn entries(mut d: &[u8]) -> Vec<Entry> {
    let mut out = Vec::new();
    while d.len() >= 8 {
        let size = le16(d, 0).unwrap_or(0) as usize;
        if size < 8 || size > d.len() {
            break;
        }
        out.push(Entry {
            etype: le16(d, 2).unwrap_or(0),
            vtype: le16(d, 4).unwrap_or(0),
            data: d[8..size].to_vec(),
        });
        d = &d[size..];
    }
    out
}

struct Vmk {
    guid: [u8; 16],
    protection: u16,
    nested: Vec<Entry>,
}

pub(crate) struct Meta {
    method: Method,
    method_raw: u16,
    volume_guid: [u8; 16],
    sector_size: u64,
    meta_offsets: Vec<u64>,
    header_offset: u64,
    header_size: u64,
    encrypted_size: u64,
    vmks: Vec<Vmk>,
    fvek: Option<Entry>,
}

fn read(dev: &dyn BlockDevice, off: u64, len: usize) -> Result<Vec<u8>> {
    let mut v = vec![0u8; len];
    dev.read_exact_at(off, &mut v)?;
    Ok(v)
}

fn guid_text(g: &[u8; 16]) -> String {
    crate::partition::guid_string(g).unwrap_or_default()
}

pub(crate) fn protection_name(p: u16) -> &'static str {
    match p {
        0x0000 => "clear-key",
        0x0100 => "tpm",
        0x0200 => "startup-key",
        0x0500 => "tpm-pin",
        0x0800 => "recovery",
        0x2000 => "password",
        _ => "other",
    }
}

impl Meta {
    pub fn read(dev: &dyn BlockDevice) -> Result<Meta> {
        let vh = read(dev, 0, 512)?;
        let (offsets_at, vista) = if vh.get(3..11) == Some(b"MSWIN4.1") {
            (440usize, false)
        } else if vh.get(160..176) == Some(&BDE_GUID) {
            (176, false)
        } else {
            (0, true)
        };
        if vista {
            return Err(ImageError::Unsupported(
                "BitLocker from Windows Vista (metadata version 1) is not decrypted".into(),
            ));
        }
        let sector_size = u64::from(le16(&vh, 11).unwrap_or(512)).clamp(512, 4096);
        let offs: Vec<u64> = (0..3)
            .filter_map(|i| le64(&vh, offsets_at + 8 * i))
            .collect();
        let mut last_err = None;
        for &o in &offs {
            match Meta::read_block(dev, o, &offs, sector_size) {
                Ok(m) => return Ok(m),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| ImageError::corrupt("bitlocker", "no FVE metadata found")))
    }

    fn read_block(dev: &dyn BlockDevice, off: u64, offs: &[u64], ss: u64) -> Result<Meta> {
        let b = read(dev, off, 64 + 48)?;
        if !b.starts_with(b"-FVE-FS-") {
            return Err(ImageError::corrupt(
                "bitlocker",
                "metadata block without signature",
            ));
        }
        if le16(&b, 10) != Some(2) {
            return Err(ImageError::Unsupported(format!(
                "BitLocker metadata version {}",
                le16(&b, 10).unwrap_or(0)
            )));
        }
        let encrypted_size = le64(&b, 16).unwrap_or(0);
        let header_sectors = u64::from(le32(&b, 28).unwrap_or(0));
        let header_offset = le64(&b, 56).unwrap_or(0);
        let m = &b[64..];
        let size = le32(m, 0).unwrap_or(0) as usize;
        if !(48..=1 << 20).contains(&size) {
            return Err(ImageError::corrupt(
                "bitlocker",
                "metadata size implausible",
            ));
        }
        let raw = read(dev, off + 64, size)?;
        let mut volume_guid = [0u8; 16];
        volume_guid.copy_from_slice(&raw[16..32]);
        let method_raw = le16(&raw, 36).unwrap_or(0);
        let method = Method::from(method_raw).ok_or_else(|| {
            ImageError::Unsupported(format!("BitLocker encryption method 0x{method_raw:04x}"))
        })?;
        let mut vmks = Vec::new();
        let mut fvek = None;
        for e in entries(&raw[48..]) {
            match (e.etype, e.vtype) {
                (2, 8) if e.data.len() >= 28 => {
                    let mut guid = [0u8; 16];
                    guid.copy_from_slice(&e.data[..16]);
                    vmks.push(Vmk {
                        guid,
                        protection: le16(&e.data, 26).unwrap_or(0xffff),
                        nested: entries(&e.data[28..]),
                    });
                }
                (3, 5) => fvek = Some(e),
                _ => {}
            }
        }
        Ok(Meta {
            method,
            method_raw,
            volume_guid,
            sector_size: ss,
            meta_offsets: offs.to_vec(),
            header_offset,
            header_size: header_sectors * ss,
            encrypted_size,
            vmks,
            fvek,
        })
    }

    pub fn describe(&self, v: &mut EncryptedVolume) {
        v.cipher = Some(self.method.name().into());
        v.id = Some(guid_text(&self.volume_guid));
        let mut p: Vec<String> = self
            .vmks
            .iter()
            .map(|k| protection_name(k.protection).to_string())
            .collect();
        p.dedup();
        v.protectors = p;
    }

    /// Suspended protection: VMK with a clear key.
    fn clear_vmk(&self) -> Option<Zeroizing<Vec<u8>>> {
        for k in self.vmks.iter().filter(|k| k.protection == 0) {
            let key = k.nested.iter().find(|e| e.vtype == 1)?;
            let enc = k.nested.iter().find(|e| e.vtype == 5)?;
            if let Some(v) = decrypt_key(key.data.get(4..)?, &enc.data) {
                return Some(v);
            }
        }
        None
    }

    /// VMK with a password or recovery key (stretched with the protector's salt).
    fn stretched_vmk(&self, protection: u16, hash: &[u8; 32]) -> Option<Zeroizing<Vec<u8>>> {
        for k in self.vmks.iter().filter(|k| k.protection == protection) {
            let Some(salt) = k
                .nested
                .iter()
                .find(|e| e.vtype == 3)
                .and_then(|e| e.data.get(4..20))
            else {
                continue;
            };
            let key = stretch(hash, salt);
            for enc in k.nested.iter().filter(|e| e.vtype == 5) {
                if let Some(v) = decrypt_key(&key[..], &enc.data) {
                    return Some(v);
                }
            }
        }
        None
    }

    fn startup_vmk(&self, bek: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        // .BEK: metadata header (48 bytes), then entries; the external key (value type 9)
        // contains GUID, time and a key entry.
        let size = (le32(bek, 0)? as usize).min(bek.len());
        for e in entries(bek.get(48..size)?) {
            if e.vtype != 9 || e.data.len() < 24 {
                continue;
            }
            let guid = &e.data[..16];
            let Some(key) = entries(&e.data[24..])
                .into_iter()
                .find(|n| n.vtype == 1)
                .and_then(|n| n.data.get(4..).map(|k| Zeroizing::new(k.to_vec())))
            else {
                continue;
            };
            for k in &self.vmks {
                if k.protection != 0x0200 && k.guid[..] != *guid {
                    continue;
                }
                for enc in k.nested.iter().filter(|e| e.vtype == 5) {
                    if let Some(v) = decrypt_key(&key, &enc.data) {
                        return Some(v);
                    }
                }
            }
        }
        None
    }

    fn fvek(&self, vmk: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        decrypt_key(vmk, &self.fvek.as_ref()?.data)
    }
}

/// Decrypts an AES-CCM-protected key (value type 5) and returns the key bytes
/// from the contained key entry (size, kind, value type 1, version, method, key).
/// Plaintext and result are wiped when dropped.
fn decrypt_key(key: &[u8], enc: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let key = key.get(..32)?;
    let nonce: [u8; 12] = enc.get(..12)?.try_into().ok()?;
    let pt = Zeroizing::new(ccm_decrypt(key, &nonce, enc.get(12..)?)?);
    let size = le16(&pt, 0)? as usize;
    if le16(&pt, 4)? != 1 || size < 12 || size > pt.len() {
        return None;
    }
    Some(Zeroizing::new(pt[12..size].to_vec()))
}

/// Key stretching: 2^20 rounds of SHA-256 over (last hash, initial hash, salt, counter).
fn stretch(hash: &[u8; 32], salt: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut buf = Zeroizing::new([0u8; 88]);
    buf[32..64].copy_from_slice(hash);
    buf[64..80].copy_from_slice(&salt[..16]);
    for i in 0..0x10_0000u64 {
        buf[80..88].copy_from_slice(&i.to_le_bytes());
        let h = Sha256::digest(&buf[..]);
        buf[..32].copy_from_slice(&h);
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&buf[..32]);
    out
}

fn password_hash(pw: &str) -> Zeroizing<[u8; 32]> {
    let utf16: Zeroizing<Vec<u8>> =
        Zeroizing::new(pw.encode_utf16().flat_map(u16::to_le_bytes).collect());
    Zeroizing::new(Sha256::digest(Sha256::digest(&*utf16)).into())
}

/// 48 digits in eight groups; each group is divisible by 11 and yields 16 bits.
pub(crate) fn recovery_hash(key: &str) -> Option<[u8; 32]> {
    let digits: String = key.chars().filter(char::is_ascii_digit).collect();
    if digits.len() != 48
        || key
            .chars()
            .any(|c| !(c.is_ascii_digit() || "- ".contains(c)))
    {
        return None;
    }
    let mut raw = [0u8; 16];
    for i in 0..8 {
        let n: u32 = digits[i * 6..i * 6 + 6].parse().ok()?;
        if !n.is_multiple_of(11) || n / 11 > 0xffff {
            return None;
        }
        raw[i * 2..i * 2 + 2].copy_from_slice(&((n / 11) as u16).to_le_bytes());
    }
    Some(Sha256::digest(raw).into())
}

enum Cipher {
    Cbc(Aes),
    CbcDiffuser { data: Aes, tweak: Aes },
    Xts(Xts),
}

impl Cipher {
    fn new(m: Method, k: &[u8]) -> Option<Cipher> {
        Some(match m {
            Method::Cbc128 => Cipher::Cbc(Aes::new(k.get(..16)?)?),
            Method::Cbc256 => Cipher::Cbc(Aes::new(k.get(..32)?)?),
            Method::CbcDiffuser128 => Cipher::CbcDiffuser {
                data: Aes::new(k.get(..16)?)?,
                tweak: Aes::new(k.get(32..48)?)?,
            },
            Method::CbcDiffuser256 => Cipher::CbcDiffuser {
                data: Aes::new(k.get(..32)?)?,
                tweak: Aes::new(k.get(32..64)?)?,
            },
            Method::Xts128 => Cipher::Xts(Xts::new(k.get(..32)?)?),
            Method::Xts256 => Cipher::Xts(Xts::new(k.get(..64)?)?),
        })
    }

    fn decrypt(&self, offset: u64, ss: u64, data: &mut [u8]) {
        let mut ob = [0u8; 16];
        ob[..8].copy_from_slice(&offset.to_le_bytes());
        match self {
            Cipher::Cbc(c) => {
                let mut iv = ob;
                c.enc(&mut iv);
                cbc_decrypt(c, iv, data);
            }
            Cipher::CbcDiffuser { data: c, tweak } => {
                let mut iv = ob;
                c.enc(&mut iv);
                cbc_decrypt(c, iv, data);
                diffuser_b_decrypt(data);
                diffuser_a_decrypt(data);
                let mut k1 = ob;
                tweak.enc(&mut k1);
                let mut k2 = ob;
                k2[15] = 0x80;
                tweak.enc(&mut k2);
                let sk: Vec<u8> = k1.iter().chain(k2.iter()).copied().collect();
                for (i, b) in data.iter_mut().enumerate() {
                    *b ^= sk[i % 32];
                }
            }
            Cipher::Xts(x) => x.decrypt(u128::from(offset / ss), data),
        }
    }
}

fn words(d: &[u8]) -> Vec<u32> {
    d.as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn put_words(d: &mut [u8], w: &[u32]) {
    for (c, v) in d.as_chunks_mut::<4>().0.iter_mut().zip(w) {
        c.copy_from_slice(&v.to_le_bytes());
    }
}

const RA: [u32; 4] = [9, 0, 13, 0];
const RB: [u32; 4] = [0, 10, 0, 25];

fn diffuser_a_decrypt(d: &mut [u8]) {
    let mut w = words(d);
    let n = w.len();
    for _ in 0..5 {
        for i in 0..n {
            w[i] =
                w[i].wrapping_add(w[(i + n - 2) % n] ^ w[(i + n - 5) % n].rotate_left(RA[i % 4]));
        }
    }
    put_words(d, &w);
}

fn diffuser_b_decrypt(d: &mut [u8]) {
    let mut w = words(d);
    let n = w.len();
    for _ in 0..3 {
        for i in 0..n {
            w[i] = w[i].wrapping_add(w[(i + 2) % n] ^ w[(i + 5) % n].rotate_left(RB[i % 4]));
        }
    }
    put_words(d, &w);
}

#[cfg(test)]
fn diffuser_a_encrypt(d: &mut [u8]) {
    let mut w = words(d);
    let n = w.len();
    for _ in 0..5 {
        for i in (0..n).rev() {
            w[i] =
                w[i].wrapping_sub(w[(i + n - 2) % n] ^ w[(i + n - 5) % n].rotate_left(RA[i % 4]));
        }
    }
    put_words(d, &w);
}

#[cfg(test)]
fn diffuser_b_encrypt(d: &mut [u8]) {
    let mut w = words(d);
    let n = w.len();
    for _ in 0..3 {
        for i in (0..n).rev() {
            w[i] = w[i].wrapping_sub(w[(i + 2) % n] ^ w[(i + 5) % n].rotate_left(RB[i % 4]));
        }
    }
    put_words(d, &w);
}

/// The decrypted volume.
pub(crate) struct BitLockerDevice {
    inner: Arc<dyn BlockDevice>,
    cipher: Cipher,
    ss: u64,
    size: u64,
    header_offset: u64,
    header_size: u64,
    encrypted_size: u64,
    /// Ranges that appear as zeros in the decrypted volume (metadata, relocated header).
    hidden: Vec<(u64, u64)>,
}

impl BitLockerDevice {
    /// Sector with special handling (hidden or relocated).
    fn special(&self, off: u64) -> bool {
        off < self.header_size || self.is_hidden(off)
    }

    /// Offsets come from the metadata: a range near `u64::MAX` must not overflow.
    fn is_hidden(&self, off: u64) -> bool {
        self.hidden
            .iter()
            .any(|(s, l)| off >= *s && off < s.saturating_add(*l))
    }

    fn read_sector(&self, sector_off: u64, out: &mut [u8]) -> io::Result<()> {
        if self.is_hidden(sector_off) {
            out.fill(0);
            return Ok(());
        }
        // The first sectors are relocated (original boot sector, encrypted at its
        // new location).
        let phys = if sector_off < self.header_size {
            self.header_offset.checked_add(sector_off).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "BitLocker: offset of the relocated header overflows",
                )
            })?
        } else {
            sector_off
        };
        self.inner.read_exact_at(phys, out)?;
        if self.encrypted_size == 0 || phys < self.encrypted_size {
            self.cipher.decrypt(phys, self.ss, out);
        }
        Ok(())
    }
}

impl BlockDevice for BitLockerDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let want = buf.len().min((self.size - offset) as usize);
        let ss = self.ss;
        let first = offset / ss * ss;
        let end = (offset + want as u64).div_ceil(ss) * ss;
        let end = end.min(self.size.div_ceil(ss) * ss);
        // Sector-aligned reads (the usual case) are decrypted in place, others via a copy.
        let aligned = first == offset && end - first == want as u64;
        let mut tmp_buf = Vec::new();
        let tmp: &mut [u8] = if aligned {
            &mut buf[..want]
        } else {
            tmp_buf.resize((end - first) as usize, 0);
            &mut tmp_buf
        };
        let mut pos = first;
        while pos < end {
            let i = (pos - first) as usize;
            if self.special(pos) {
                self.read_sector(pos, &mut tmp[i..i + ss as usize])?;
                pos += ss;
                continue;
            }
            // Read contiguous ordinary sectors in one go, then decrypt them one by one.
            let mut run_end = pos + ss;
            while run_end < end && !self.special(run_end) {
                run_end += ss;
            }
            let j = (run_end - first) as usize;
            self.inner.read_exact_at(pos, &mut tmp[i..j])?;
            for (k, sector) in tmp[i..j].chunks_exact_mut(ss as usize).enumerate() {
                let off = pos + k as u64 * ss;
                if self.encrypted_size == 0 || off < self.encrypted_size {
                    self.cipher.decrypt(off, ss, sector);
                }
            }
            pos = run_end;
        }
        if !aligned {
            let from = (offset - first) as usize;
            buf[..want].copy_from_slice(&tmp_buf[from..from + want]);
        }
        Ok(want)
    }
}

/// Opens the decrypted volume. Without a matching key `Err(Encrypted)` or
/// `Err(KeyRejected)`.
pub(crate) fn open(
    dev: Arc<dyn BlockDevice>,
    creds: &[&Credential],
    what: &str,
) -> Result<(Arc<dyn BlockDevice>, &'static str)> {
    let meta = Meta::read(dev.as_ref())?;
    let mut found: Option<(Zeroizing<Vec<u8>>, &'static str)> =
        meta.clear_vmk().map(|v| (v, "clear-key"));
    if found.is_none() {
        for c in creds {
            let r = match c {
                Credential::Password(p) => meta.stretched_vmk(0x2000, &password_hash(p)),
                Credential::Recovery(r) => {
                    recovery_hash(r).and_then(|h| meta.stretched_vmk(0x0800, &Zeroizing::new(h)))
                }
                Credential::KeyFile(b) => meta.startup_vmk(b),
                Credential::VolumeKey(k) => {
                    // FVEK directly (e.g. from a memory dump): verify it with the header.
                    if let Some(d) = device(&dev, &meta, k)
                        && plausible_boot(d.as_ref())
                    {
                        return Ok((d, "volume-key"));
                    }
                    None
                }
            };
            if let Some(v) = r {
                found = Some((v, c.kind()));
                break;
            }
        }
    }
    let Some((vmk, kind)) = found else {
        return Err(if creds.is_empty() {
            ImageError::Encrypted(format!("BitLocker in {what}{}", crate::UNLOCK_HINT))
        } else {
            ImageError::KeyRejected(format!("BitLocker in {what}"))
        });
    };
    let fvek = meta
        .fvek(&vmk)
        .ok_or_else(|| ImageError::corrupt("bitlocker", "FVEK not decryptable"))?;
    let d = device(&dev, &meta, &fvek)
        .ok_or_else(|| ImageError::corrupt("bitlocker", "FVEK does not match the method"))?;
    Ok((d, kind))
}

fn device(dev: &Arc<dyn BlockDevice>, meta: &Meta, key: &[u8]) -> Option<Arc<dyn BlockDevice>> {
    let cipher = Cipher::new(meta.method, key)?;
    let mut hidden: Vec<(u64, u64)> = meta
        .meta_offsets
        .iter()
        .map(|o| (*o, META_REGION))
        .collect();
    if meta.header_size > 0 {
        hidden.push((meta.header_offset, meta.header_size));
    }
    let _ = meta.method_raw;
    Some(Arc::new(BitLockerDevice {
        inner: dev.clone(),
        cipher,
        ss: meta.sector_size,
        // Only whole sectors can be decrypted; a partial last sector would fail every read
        // that touches it.
        size: dev.size() / meta.sector_size * meta.sector_size,
        header_offset: meta.header_offset,
        header_size: meta.header_size,
        encrypted_size: meta.encrypted_size,
        hidden,
    }))
}

fn plausible_boot(d: &dyn BlockDevice) -> bool {
    let mut b = [0u8; 512];
    d.read_exact_at(0, &mut b).is_ok() && b[510] == 0x55 && b[511] == 0xAA
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use crate::MemDevice;
    use crate::crypt::aes::{cbc_encrypt, ccm_encrypt};

    #[test]
    fn recovery_key_parsing() {
        let k = "000011-000022-000033-000044-000055-000066-000077-000088";
        assert!(recovery_hash(k).is_some());
        assert!(recovery_hash("000012-000022-000033-000044-000055-000066-000077-000088").is_none());
        assert!(recovery_hash("000011-000022").is_none());
    }

    #[test]
    fn diffuser_roundtrip() {
        let orig: Vec<u8> = (0..512u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut d = orig.clone();
        diffuser_a_encrypt(&mut d);
        diffuser_b_encrypt(&mut d);
        assert_ne!(d, orig);
        diffuser_b_decrypt(&mut d);
        diffuser_a_decrypt(&mut d);
        assert_eq!(d, orig);
    }

    fn entry(etype: u16, vtype: u16, data: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(((data.len() + 8) as u16).to_le_bytes());
        v.extend(etype.to_le_bytes());
        v.extend(vtype.to_le_bytes());
        v.extend(1u16.to_le_bytes());
        v.extend(data);
        v
    }

    fn ccm_entry(key: &[u8], nonce_ctr: u32, payload_key: &[u8], method: u16) -> Vec<u8> {
        let mut pt = Vec::new();
        pt.extend(((payload_key.len() + 12) as u16).to_le_bytes());
        pt.extend(0u16.to_le_bytes());
        pt.extend(1u16.to_le_bytes());
        pt.extend(1u16.to_le_bytes());
        pt.extend(u32::from(method).to_le_bytes());
        pt.extend(payload_key);
        let mut nonce = [0u8; 12];
        nonce[8..].copy_from_slice(&nonce_ctr.to_le_bytes());
        let mut data = nonce.to_vec();
        data.extend(ccm_encrypt(&key[..32], &nonce, &pt));
        entry(0, 5, &data)
    }

    /// Builds a small BitLocker volume (Windows 7 layout, AES-128-CBC or XTS) from `plain`
    /// with password and recovery protectors. Only for tests – checks the layout, not Windows itself;
    /// against real storage media the reader was checked with a BitLocker To Go stick.
    pub(crate) fn build(plain: &[u8], password: &str, recovery: &str, method: u16) -> Vec<u8> {
        let ss = 512u64;
        let size = plain.len() as u64;
        let meta_offs = [size / 4, size / 2, size * 3 / 4].map(|o| o / 65536 * 65536);
        let header_off = meta_offs[0] + META_REGION;
        let header_sectors = 16u64;
        let fvek: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(13)).collect();
        let vmk: Vec<u8> = (0..32u8).map(|i| i ^ 0x5a).collect();
        let salt_pw = [1u8; 16];
        let salt_rk = [2u8; 16];
        let mut vmks = Vec::new();
        for (prot, hash, salt) in [
            (0x2000u16, password_hash(password), salt_pw),
            (
                0x0800,
                Zeroizing::new(recovery_hash(recovery).unwrap()),
                salt_rk,
            ),
        ] {
            let k = stretch(&hash, &salt);
            let mut d = vec![0u8; 28];
            d[0] = prot as u8;
            d[26..28].copy_from_slice(&prot.to_le_bytes());
            let mut st = 0x1000u32.to_le_bytes().to_vec();
            st.extend(salt);
            d.extend(entry(0, 3, &st));
            d.extend(ccm_entry(&k[..], 1, &vmk, 0x2000));
            vmks.extend(entry(2, 8, &d));
        }
        let mut body = vmks;
        let klen = match method {
            0x8004 => 32,
            _ => 16,
        };
        let mut fe = ccm_entry(&vmk, 2, &fvek[..klen], method);
        fe[2..4].copy_from_slice(&3u16.to_le_bytes()); // entry type FVEK
        body.extend(fe);
        let mut mh = vec![0u8; 48];
        mh[0..4].copy_from_slice(&((48 + body.len()) as u32).to_le_bytes());
        mh[4..8].copy_from_slice(&1u32.to_le_bytes());
        mh[8..12].copy_from_slice(&48u32.to_le_bytes());
        mh[16..32].copy_from_slice(&[0xab; 16]);
        mh[36..38].copy_from_slice(&method.to_le_bytes());
        mh.extend(body);
        let mut bh = vec![0u8; 64];
        bh[..8].copy_from_slice(b"-FVE-FS-");
        bh[10..12].copy_from_slice(&2u16.to_le_bytes());
        bh[16..24].copy_from_slice(&size.to_le_bytes());
        bh[28..32].copy_from_slice(&(header_sectors as u32).to_le_bytes());
        for (i, o) in meta_offs.iter().enumerate() {
            bh[32 + 8 * i..40 + 8 * i].copy_from_slice(&o.to_le_bytes());
        }
        bh[56..64].copy_from_slice(&header_off.to_le_bytes());
        let block = [bh, mh].concat();
        let cipher = Cipher::new(Method::from(method).unwrap(), &fvek).unwrap();
        let mut out = vec![0u8; size as usize];
        let enc = |off: u64, data: &mut [u8]| match &cipher {
            Cipher::Cbc(c) => {
                let mut iv = [0u8; 16];
                iv[..8].copy_from_slice(&off.to_le_bytes());
                c.enc(&mut iv);
                cbc_encrypt(c, iv, data);
            }
            Cipher::Xts(x) => x.encrypt(u128::from(off / ss), data),
            Cipher::CbcDiffuser { .. } => unreachable!(),
        };
        for s in (0..size).step_by(ss as usize) {
            if s >= header_off && s < header_off + header_sectors * ss {
                continue; // place of the relocated header
            }
            let mut d = plain[s as usize..(s + ss) as usize].to_vec();
            // The first sectors go to the relocated place, encrypted with their new offset.
            let phys = if s < header_sectors * ss {
                header_off + s
            } else {
                s
            };
            enc(phys, &mut d);
            out[phys as usize..(phys + ss) as usize].copy_from_slice(&d);
        }
        for o in meta_offs {
            out[o as usize..o as usize + block.len()].copy_from_slice(&block);
        }
        // Boot sector: signature, identifier, offsets of the metadata.
        out[..512].fill(0);
        out[0..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
        out[3..11].copy_from_slice(b"-FVE-FS-");
        out[11..13].copy_from_slice(&512u16.to_le_bytes());
        out[160..176].copy_from_slice(&BDE_GUID);
        for (i, o) in meta_offs.iter().enumerate() {
            out[176 + 8 * i..184 + 8 * i].copy_from_slice(&o.to_le_bytes());
        }
        out[510] = 0x55;
        out[511] = 0xAA;
        out
    }

    fn plain() -> Vec<u8> {
        let mut p: Vec<u8> = (0..1u32 << 20).map(|i| (i % 251) as u8).collect();
        p[3..11].copy_from_slice(b"TESTFS  ");
        p[510] = 0x55;
        p[511] = 0xAA;
        p
    }

    fn check(method: u16) {
        let p = plain();
        let rk = "111111-222222-333333-444444-555555-666666-000011-000022";
        let img = build(&p, "geheim", rk, method);
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        assert!(matches!(
            open(dev.clone(), &[], "x"),
            Err(ImageError::Encrypted(_))
        ));
        let wrong = Credential::Password("falsch".into());
        assert!(matches!(
            open(dev.clone(), &[&wrong], "x"),
            Err(ImageError::KeyRejected(_))
        ));
        for c in [
            Credential::Password("geheim".into()),
            Credential::Recovery(rk.into()),
        ] {
            let (d, kind) = open(dev.clone(), &[&c], "x").unwrap();
            assert_eq!(kind, c.kind());
            let mut got = vec![0u8; p.len()];
            d.read_exact_at(0, &mut got).unwrap();
            let meta = Meta::read(dev.as_ref()).unwrap();
            for (i, (a, b)) in got.iter().zip(&p).enumerate() {
                let o = i as u64;
                let hidden = meta
                    .meta_offsets
                    .iter()
                    .any(|m| o >= *m && o < m + META_REGION)
                    || (o >= meta.header_offset && o < meta.header_offset + meta.header_size);
                if hidden {
                    assert_eq!(*a, 0, "hidden at {o}");
                } else {
                    assert_eq!(a, b, "Byte {o}");
                }
            }
            // Odd read across sector boundaries.
            let mut part = vec![0u8; 1000];
            d.read_exact_at(8000 + 7, &mut part).unwrap();
            assert_eq!(part, p[8007..9007]);
        }
    }

    /// Falsified offsets in the metadata (near `u64::MAX`): errors or zeros, no panic.
    #[test]
    fn hostile_offsets_do_not_overflow() {
        let p = plain();
        let rk = "111111-222222-333333-444444-555555-666666-000011-000022";
        let mut img = build(&p, "geheim", rk, 0x8002);
        // Second metadata offset in the boot sector and header offset in the first metadata block.
        img[184..192].copy_from_slice(&(u64::MAX - 10).to_le_bytes());
        let first = le64(&img, 176).unwrap() as usize;
        img[first + 56..first + 64].copy_from_slice(&(u64::MAX - 600).to_le_bytes());
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        let c = Credential::Password("geheim".into());
        let (d, _) = open(dev, &[&c], "x").unwrap();
        let mut buf = vec![0u8; 4096];
        // Relocated header lies outside: read error instead of overflow.
        assert!(d.read_exact_at(0, &mut buf).is_err());
        assert!(d.read_exact_at(1024, &mut buf[..512]).is_err());
        // Ordinary sectors stay readable.
        d.read_exact_at(16 * 512, &mut buf).unwrap();
        assert_eq!(buf, p[16 * 512..16 * 512 + 4096]);
    }

    /// Damaged boot sector and metadata blocks (fixed seed): parsing never panics; every
    /// 40th variant is also opened with the password and read completely.
    #[test]
    fn damaged_metadata_never_panics() {
        let p = plain();
        let rk = "111111-222222-333333-444444-555555-666666-000011-000022";
        let orig = build(&p, "geheim", rk, 0x8004);
        let first = le64(&orig, 176).unwrap() as usize;
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let c = Credential::Password("geheim".into());
        for i in 0..400 {
            let mut img = orig.clone();
            for _ in 0..1 + next() % 6 {
                // Boot sector or the first metadata block (header, entries).
                let at = if next() % 4 == 0 {
                    (next() % 512) as usize
                } else {
                    first + (next() % 2048) as usize
                };
                img[at] = next() as u8;
            }
            let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
            if let Ok(m) = Meta::read(dev.as_ref()) {
                m.describe(&mut EncryptedVolume::default());
            }
            if i % 40 == 0
                && let Ok((d, _)) = open(dev, &[&c], "x")
            {
                let mut buf = vec![0u8; 64 << 10];
                let mut off = 0;
                while off < d.size() {
                    let _ = d.read_at(off, &mut buf);
                    off += buf.len() as u64;
                }
            }
        }
    }

    /// A device whose size is not a multiple of the sector size: the decrypted volume ends
    /// at the last whole sector and reads up to its end succeed.
    #[test]
    fn partial_last_sector_is_cut() {
        let p = plain();
        let rk = "111111-222222-333333-444444-555555-666666-000011-000022";
        let mut img = build(&p, "geheim", rk, 0x8004);
        img.extend_from_slice(&[0xAB; 100]);
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        let c = Credential::Password("geheim".into());
        let (d, _) = open(dev, &[&c], "x").unwrap();
        assert_eq!(d.size(), p.len() as u64);
        let mut buf = vec![0u8; 4096];
        d.read_exact_at(d.size() - 4096, &mut buf).unwrap();
        assert_eq!(buf, p[p.len() - 4096..]);
    }

    #[test]
    fn synthetic_cbc() {
        check(0x8002);
    }

    #[test]
    fn synthetic_xts() {
        check(0x8004);
    }
}
