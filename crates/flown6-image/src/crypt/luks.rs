//! LUKS1 and LUKS2 (Linux dm-crypt): open a key slot with a password, key file or
//! known master key (PBKDF2 or Argon2i/Argon2id, anti-forensic splitter), verify the master
//! key via the digest and decrypt the payload sector by sector.
//!
//! Supports AES with `xts-plain64`, `xts-plain`, `cbc-essiv:sha256`, `cbc-plain64`, `cbc-plain`
//! and `ecb`; hashes sha1, sha256, sha512. Other ciphers (Serpent, Twofish, …) are detected
//! and reported.

use super::aes::{Aes, Xts, cbc_decrypt};
use super::{Credential, EncryptedVolume, b64_decode};
use crate::{BlockDevice, ImageError, Result};
use sha2::Digest;
use std::io;
use std::sync::Arc;
use zeroize::Zeroizing;

const MAX_KEY_MATERIAL: usize = 64 << 20;
/// Upper limit for key lengths from the LUKS2 metadata (AES needs at most 64 bytes; with an
/// integrity key cryptsetup allows up to 128). Protects against allocations with a size
/// taken from the image.
const MAX_KEY_LEN: u64 = 1024;
/// Argon2 memory in KiB: cryptsetup allows at most 4 GiB.
const MAX_ARGON2_MEMORY_KIB: u32 = 4 << 20;
/// Key derivation cost from the header is otherwise unbounded: a crafted header plus a supplied
/// password could keep a core busy for hours. Real headers stay far below these limits
/// (cryptsetup benchmarks for about 2 s: a few million PBKDF2 iterations, Argon2 a few passes
/// over at most 4 GiB).
const MAX_PBKDF2_ITER: u32 = 1_000_000_000;
/// Argon2 work as passes × memory in KiB (2^30 = 1 TiB of memory traffic, minutes at most).
const MAX_ARGON2_WORK_KIB: u64 = 1 << 30;

/// Number from the metadata as u32; values that are too large are not truncated but saturated
/// (and then trip the respective limits).
fn sat32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

use crate::bytes::{be16, be32, be64};
fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

pub(crate) fn detect(head: &[u8]) -> Option<u16> {
    if head.len() >= 8 && (head.starts_with(b"LUKS\xba\xbe") || head.starts_with(b"SKUL\xba\xbe")) {
        Some(be16(head, 6))
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hash {
    Sha1,
    Sha256,
    Sha512,
}

impl Hash {
    fn parse(s: &str) -> Result<Hash> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "sha1" => Hash::Sha1,
            "sha256" => Hash::Sha256,
            "sha512" => Hash::Sha512,
            o => return Err(ImageError::Unsupported(format!("LUKS hash {o}"))),
        })
    }

    fn len(self) -> usize {
        match self {
            Hash::Sha1 => 20,
            Hash::Sha256 => 32,
            Hash::Sha512 => 64,
        }
    }

    fn digest(self, parts: &[&[u8]]) -> Vec<u8> {
        fn run<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut d = D::new();
            for p in parts {
                d.update(p);
            }
            d.finalize().to_vec()
        }
        match self {
            Hash::Sha1 => run::<sha1::Sha1>(parts),
            Hash::Sha256 => run::<sha2::Sha256>(parts),
            Hash::Sha512 => run::<sha2::Sha512>(parts),
        }
    }

    fn pbkdf2(self, pw: &[u8], salt: &[u8], iter: u32, out: &mut [u8]) {
        match self {
            Hash::Sha1 => pbkdf2::pbkdf2_hmac::<sha1::Sha1>(pw, salt, iter, out),
            Hash::Sha256 => pbkdf2::pbkdf2_hmac::<sha2::Sha256>(pw, salt, iter, out),
            Hash::Sha512 => pbkdf2::pbkdf2_hmac::<sha2::Sha512>(pw, salt, iter, out),
        }
    }
}

/// Cipher with IV generation as in dm-crypt.
enum Cipher {
    Xts { x: Xts, iv: XtsIv },
    Cbc { c: Aes, iv: Iv },
    Ecb(Aes),
}

/// How the XTS tweak is formed from the sector number (dm-crypt IV generators).
#[derive(Clone, Copy)]
enum XtsIv {
    /// `plain64`: 64-bit little-endian sector number.
    Plain64,
    /// `plain`: sector number truncated to 32 bits.
    Plain32,
    /// `plain64be`: 64-bit big-endian sector number in the last 8 IV bytes.
    Plain64Be,
}

enum Iv {
    Plain,
    Plain64,
    Essiv(Aes),
}

impl Cipher {
    /// `spec` such as `aes-xts-plain64` (LUKS2), or name `aes` + mode `xts-plain64` (LUKS1).
    fn new(name: &str, mode: &str, key: &[u8]) -> Result<Cipher> {
        let unsupported = || ImageError::Unsupported(format!("LUKS cipher {name}-{mode}"));
        if !name.eq_ignore_ascii_case("aes") {
            return Err(unsupported());
        }
        let mode = mode.to_ascii_lowercase();
        let (m, iv) = mode.split_once('-').unwrap_or((mode.as_str(), ""));
        Ok(match (m, iv) {
            ("xts", "plain64" | "plain64be" | "plain") => Cipher::Xts {
                x: Xts::new(key).ok_or_else(unsupported)?,
                iv: match iv {
                    "plain" => XtsIv::Plain32,
                    "plain64be" => XtsIv::Plain64Be,
                    _ => XtsIv::Plain64,
                },
            },
            ("cbc", "plain") => Cipher::Cbc {
                c: Aes::new(key).ok_or_else(unsupported)?,
                iv: Iv::Plain,
            },
            ("cbc", "plain64") => Cipher::Cbc {
                c: Aes::new(key).ok_or_else(unsupported)?,
                iv: Iv::Plain64,
            },
            ("cbc", e) if e.starts_with("essiv:") => {
                let h = Hash::parse(&e[6..])?;
                Cipher::Cbc {
                    c: Aes::new(key).ok_or_else(unsupported)?,
                    iv: Iv::Essiv(Aes::new(&h.digest(&[key])).ok_or_else(unsupported)?),
                }
            }
            ("ecb", _) => Cipher::Ecb(Aes::new(key).ok_or_else(unsupported)?),
            _ => return Err(unsupported()),
        })
    }

    fn decrypt(&self, sector: u64, data: &mut [u8]) {
        match self {
            Cipher::Xts { x, iv } => {
                let unit = match iv {
                    XtsIv::Plain64 => u128::from(sector),
                    XtsIv::Plain32 => u128::from(sector & 0xffff_ffff),
                    // IV bytes 8..16 hold the big-endian sector; read as a little-endian u128.
                    XtsIv::Plain64Be => u128::from(sector.swap_bytes()) << 64,
                };
                x.decrypt(unit, data);
            }
            Cipher::Cbc { c, iv } => {
                let mut b = [0u8; 16];
                match iv {
                    Iv::Plain => b[..4].copy_from_slice(&(sector as u32).to_le_bytes()),
                    Iv::Plain64 => b[..8].copy_from_slice(&sector.to_le_bytes()),
                    Iv::Essiv(e) => {
                        b[..8].copy_from_slice(&sector.to_le_bytes());
                        e.enc(&mut b);
                    }
                }
                cbc_decrypt(c, b, data);
            }
            Cipher::Ecb(c) => {
                for chunk in data.as_chunks_mut::<16>().0 {
                    let mut b = [0u8; 16];
                    b.copy_from_slice(chunk);
                    c.dec(&mut b);
                    chunk.copy_from_slice(&b);
                }
            }
        }
    }
}

/// Anti-forensic merge: combine the stripes.
fn af_merge(material: &[u8], key_len: usize, stripes: usize, h: Hash) -> Zeroizing<Vec<u8>> {
    let mut d = Zeroizing::new(vec![0u8; key_len]);
    for i in 0..stripes {
        let s = &material[i * key_len..(i + 1) * key_len];
        for (a, b) in d.iter_mut().zip(s) {
            *a ^= b;
        }
        if i + 1 < stripes {
            d = Zeroizing::new(diffuse(&d, h));
        }
    }
    d
}

fn diffuse(d: &[u8], h: Hash) -> Vec<u8> {
    let hl = h.len();
    let mut out = Vec::with_capacity(d.len());
    for (j, block) in d.chunks(hl).enumerate() {
        let x = h.digest(&[&(j as u32).to_be_bytes(), block]);
        out.extend_from_slice(&x[..block.len()]);
    }
    out
}

/// A key slot, uniform for LUKS1 and LUKS2.
struct Slot {
    kdf: Kdf,
    /// Length of the master key.
    key_len: usize,
    stripes: usize,
    af_hash: Hash,
    area_offset: u64,
    area_cipher: (String, String),
    area_key_len: usize,
}

enum Kdf {
    Pbkdf2 {
        hash: Hash,
        iter: u32,
        salt: Vec<u8>,
    },
    Argon2 {
        id: bool,
        time: u32,
        memory: u32,
        lanes: u32,
        salt: Vec<u8>,
    },
}

impl Kdf {
    fn derive(&self, pw: &[u8], out: &mut [u8]) -> Result<()> {
        match self {
            Kdf::Pbkdf2 { hash, iter, salt } => {
                if *iter > MAX_PBKDF2_ITER {
                    return Err(ImageError::corrupt(
                        "luks",
                        format!("PBKDF2: {iter} iterations implausible"),
                    ));
                }
                hash.pbkdf2(pw, salt, *iter, out);
                Ok(())
            }
            Kdf::Argon2 {
                id,
                time,
                memory,
                lanes,
                salt,
            } => {
                if *memory > MAX_ARGON2_MEMORY_KIB {
                    return Err(ImageError::corrupt(
                        "luks2",
                        format!("Argon2: memory requirement {memory} KiB implausible"),
                    ));
                }
                if u64::from(*time) * u64::from(*memory) > MAX_ARGON2_WORK_KIB {
                    return Err(ImageError::corrupt(
                        "luks2",
                        format!("Argon2: {time} passes over {memory} KiB implausible"),
                    ));
                }
                let params = argon2::Params::new(*memory, *time, *lanes, Some(out.len()))
                    .map_err(|e| ImageError::corrupt("luks2", format!("Argon2: {e}")))?;
                let alg = if *id {
                    argon2::Algorithm::Argon2id
                } else {
                    argon2::Algorithm::Argon2i
                };
                argon2::Argon2::new(alg, argon2::Version::V0x13, params)
                    .hash_password_into(pw, salt, out)
                    .map_err(|e| ImageError::corrupt("luks2", format!("Argon2: {e}")))
            }
        }
    }
}

/// Verification of the master key.
struct MkDigest {
    hash: Hash,
    iter: u32,
    salt: Vec<u8>,
    digest: Vec<u8>,
}

impl MkDigest {
    fn check(&self, mk: &[u8]) -> bool {
        // An empty digest would confirm every key.
        // Longer than the output of the largest hash (SHA-512) is not a LUKS digest; PBKDF2
        // computes all rounds per hash block, a MiB-long "digest" from the LUKS2 metadata
        // would make the check practically never end.
        if self.digest.is_empty() || self.digest.len() > 64 || self.iter > MAX_PBKDF2_ITER {
            return false;
        }
        let mut out = vec![0u8; self.digest.len()];
        self.hash.pbkdf2(mk, &self.salt, self.iter, &mut out);
        out == self.digest
    }
}

pub(crate) struct Header {
    version: u16,
    uuid: String,
    cipher: (String, String),
    key_len: usize,
    slots: Vec<Slot>,
    digest: MkDigest,
    data_offset: u64,
    data_size: Option<u64>,
    sector_size: u64,
    iv_tweak: u64,
    /// Number of `crypt` data segments (LUKS2; more than one during a re-encryption).
    crypt_segments: usize,
}

impl Header {
    pub fn read(dev: &dyn BlockDevice) -> Result<Header> {
        let mut h = vec![0u8; 4096.min(dev.size() as usize)];
        dev.read_exact_at(0, &mut h)?;
        match detect(&h) {
            Some(1) if h.len() >= 592 => Header::v1(&h),
            // The binary LUKS2 header is 4096 bytes long; shorter devices have none.
            Some(2) if h.len() >= 4096 => Header::v2(dev, &h),
            Some(2) => Err(ImageError::corrupt("luks2", "header truncated")),
            Some(v) => Err(ImageError::Unsupported(format!("LUKS version {v}"))),
            None => Err(ImageError::corrupt("luks", "no LUKS signature")),
        }
    }

    fn v1(h: &[u8]) -> Result<Header> {
        let name = cstr(&h[8..40]);
        let mode = cstr(&h[40..72]);
        let hash = Hash::parse(&cstr(&h[72..104]))?;
        let key_len = be32(h, 108) as usize;
        if !(16..=64).contains(&key_len) {
            return Err(ImageError::corrupt("luks1", "key length"));
        }
        let mut slots = Vec::new();
        for i in 0..8 {
            let o = 208 + 48 * i;
            if be32(h, o) != 0x00AC_71F3 {
                continue;
            }
            slots.push(Slot {
                kdf: Kdf::Pbkdf2 {
                    hash,
                    iter: be32(h, o + 4),
                    salt: h[o + 8..o + 40].to_vec(),
                },
                key_len,
                stripes: be32(h, o + 44) as usize,
                af_hash: hash,
                area_offset: u64::from(be32(h, o + 40)) * 512,
                area_cipher: (name.clone(), mode.clone()),
                area_key_len: key_len,
            });
        }
        Ok(Header {
            version: 1,
            uuid: cstr(&h[168..208]),
            cipher: (name, mode),
            key_len,
            slots,
            digest: MkDigest {
                hash,
                iter: be32(h, 164),
                salt: h[132..164].to_vec(),
                digest: h[112..132].to_vec(),
            },
            data_offset: u64::from(be32(h, 104)) * 512,
            data_size: None,
            sector_size: 512,
            iv_tweak: 0,
            crypt_segments: 1,
        })
    }

    fn v2(dev: &dyn BlockDevice, h: &[u8]) -> Result<Header> {
        let bad = |m: &str| ImageError::corrupt("luks2", m.to_string());
        let hdr_size = be64(h, 8);
        if !(4096 * 4..=4 << 20).contains(&hdr_size) {
            return Err(bad("header size"));
        }
        let mut json = vec![0u8; (hdr_size - 4096) as usize];
        dev.read_exact_at(4096, &mut json)?;
        let end = json.iter().position(|c| *c == 0).unwrap_or(json.len());
        let j: serde_json::Value =
            serde_json::from_slice(&json[..end]).map_err(|e| bad(&format!("JSON: {e}")))?;
        let num = |v: &serde_json::Value| -> Option<u64> {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        };
        let b64 = |v: &serde_json::Value| v.as_str().and_then(b64_decode);
        // First data segment. More than one `crypt` segment means a re-encryption is in
        // progress (part of the data under the old, part under the new key/cipher); only the
        // first segment is decrypted – said in a warning.
        let crypt: Vec<&serde_json::Value> = j["segments"]
            .as_object()
            .map(|o| {
                let mut v: Vec<_> = o.iter().collect();
                v.sort_by_key(|(k, _)| k.parse::<u32>().unwrap_or(u32::MAX));
                v.into_iter()
                    .map(|(_, s)| s)
                    .filter(|s| s["type"] == "crypt")
                    .collect()
            })
            .unwrap_or_default();
        let crypt_segments = crypt.len();
        let seg = *crypt.first().ok_or_else(|| bad("no crypt segment"))?;
        let spec = seg["encryption"].as_str().unwrap_or("");
        let (name, mode) = spec.split_once('-').unwrap_or((spec, ""));
        let data_offset = num(&seg["offset"]).ok_or_else(|| bad("segment offset"))?;
        let data_size = if seg["size"] == "dynamic" {
            None
        } else {
            num(&seg["size"])
        };
        let sector_size = num(&seg["sector_size"]).unwrap_or(512);
        if !matches!(sector_size, 512 | 1024 | 2048 | 4096) {
            return Err(bad("sector size"));
        }
        let iv_tweak = num(&seg["iv_tweak"]).unwrap_or(0);
        let dg = j["digests"]
            .as_object()
            .and_then(|o| o.values().find(|d| d["type"] == "pbkdf2"))
            .ok_or_else(|| bad("no digest"))?;
        let digest = MkDigest {
            hash: Hash::parse(dg["hash"].as_str().unwrap_or(""))?,
            iter: sat32(num(&dg["iterations"]).unwrap_or(0)),
            salt: b64(&dg["salt"]).ok_or_else(|| bad("digest salt"))?,
            digest: b64(&dg["digest"]).ok_or_else(|| bad("digest"))?,
        };
        let mut slots = Vec::new();
        let mut key_len = 0;
        if let Some(ks) = j["keyslots"].as_object() {
            let mut v: Vec<_> = ks.iter().collect();
            v.sort_by_key(|(k, _)| k.parse::<u32>().unwrap_or(u32::MAX));
            for (_, s) in v {
                if s["type"] != "luks2" {
                    continue;
                }
                let kdf = &s["kdf"];
                let salt = b64(&kdf["salt"]).unwrap_or_default();
                let kdf = match kdf["type"].as_str() {
                    Some("pbkdf2") => Kdf::Pbkdf2 {
                        hash: Hash::parse(kdf["hash"].as_str().unwrap_or(""))?,
                        iter: sat32(num(&kdf["iterations"]).unwrap_or(0)),
                        salt,
                    },
                    Some(t @ ("argon2i" | "argon2id")) => Kdf::Argon2 {
                        id: t == "argon2id",
                        time: sat32(num(&kdf["time"]).unwrap_or(1)),
                        memory: sat32(num(&kdf["memory"]).unwrap_or(1024)),
                        lanes: sat32(num(&kdf["cpus"]).unwrap_or(1)),
                        salt,
                    },
                    _ => continue,
                };
                let area = &s["area"];
                let aspec = area["encryption"].as_str().unwrap_or("");
                let (an, am) = aspec.split_once('-').unwrap_or((aspec, ""));
                let kl = num(&s["key_size"]).unwrap_or(0);
                let akl = num(&area["key_size"]).unwrap_or(kl);
                if kl > MAX_KEY_LEN || akl > MAX_KEY_LEN {
                    return Err(bad("key length"));
                }
                let (kl, akl) = (kl as usize, akl as usize);
                key_len = key_len.max(kl);
                slots.push(Slot {
                    kdf,
                    key_len: kl,
                    stripes: usize::try_from(num(&s["af"]["stripes"]).unwrap_or(4000))
                        .unwrap_or(usize::MAX),
                    af_hash: Hash::parse(s["af"]["hash"].as_str().unwrap_or("sha256"))?,
                    area_offset: num(&area["offset"]).unwrap_or(0),
                    area_cipher: (an.to_string(), am.to_string()),
                    area_key_len: akl,
                });
            }
        }
        Ok(Header {
            version: 2,
            uuid: cstr(&h[168..208]),
            cipher: (name.to_string(), mode.to_string()),
            key_len,
            slots,
            digest,
            data_offset,
            data_size,
            sector_size,
            iv_tweak,
            crypt_segments,
        })
    }

    /// Warning for a LUKS2 volume with more than one `crypt` segment (re-encryption in progress).
    fn segment_warning(&self) -> Option<String> {
        (self.crypt_segments > 1).then(|| {
            format!(
                "LUKS2 with {} crypt segments (re-encryption in progress or interrupted): only the \
                 first segment is decrypted – data in the other segments reads wrong",
                self.crypt_segments
            )
        })
    }

    pub fn describe(&self, v: &mut EncryptedVolume) {
        v.warning = self.segment_warning();
        v.cipher = Some(format!(
            "{}-{} ({} bit)",
            self.cipher.0,
            self.cipher.1,
            self.key_len * 8
                / if self.cipher.1.starts_with("xts") {
                    2
                } else {
                    1
                }
        ));
        v.id = (!self.uuid.is_empty()).then(|| self.uuid.clone());
        v.protectors = vec![if self.version == 1 {
            format!("password ({} key slots)", self.slots.len())
        } else {
            format!(
                "password ({} key slots, {})",
                self.slots.len(),
                match self.slots.first().map(|s| &s.kdf) {
                    Some(Kdf::Argon2 { id: true, .. }) => "Argon2id",
                    Some(Kdf::Argon2 { .. }) => "Argon2i",
                    _ => "PBKDF2",
                }
            )
        }];
    }

    /// Master key of slot `s` (wiped on drop), like the derived slot key and the key material.
    fn try_slot(
        &self,
        dev: &dyn BlockDevice,
        s: &Slot,
        pw: &[u8],
    ) -> Result<Option<Zeroizing<Vec<u8>>>> {
        if s.key_len == 0 || s.stripes == 0 || s.area_key_len == 0 {
            return Ok(None);
        }
        let len = s
            .key_len
            .checked_mul(s.stripes)
            .filter(|l| *l <= MAX_KEY_MATERIAL)
            .ok_or_else(|| ImageError::corrupt("luks", "key material too large"))?;
        let mut pk = Zeroizing::new(vec![0u8; s.area_key_len]);
        s.kdf.derive(pw, &mut pk)?;
        let padded = len.div_ceil(512) * 512;
        let mut m = Zeroizing::new(vec![0u8; padded]);
        dev.read_exact_at(s.area_offset, &mut m)?;
        let c = Cipher::new(&s.area_cipher.0, &s.area_cipher.1, &pk)?;
        for (i, sector) in m.as_chunks_mut::<512>().0.iter_mut().enumerate() {
            c.decrypt(i as u64, sector);
        }
        let mk = af_merge(&m[..len], s.key_len, s.stripes, s.af_hash);
        Ok(self.digest.check(&mk).then_some(mk))
    }

    fn device(&self, dev: &Arc<dyn BlockDevice>, mk: &[u8]) -> Result<Arc<dyn BlockDevice>> {
        let cipher = Cipher::new(&self.cipher.0, &self.cipher.1, mk)?;
        let avail = dev.size().saturating_sub(self.data_offset);
        let size = self.data_size.unwrap_or(avail).min(avail);
        Ok(Arc::new(LuksDevice {
            inner: dev.clone(),
            cipher,
            offset: self.data_offset,
            size: size / self.sector_size * self.sector_size,
            ss: self.sector_size,
            iv_tweak: self.iv_tweak,
            // dm-crypt counts the IV in 512-byte units, even for larger sectors
            // (cryptsetup does not set `iv_large_sectors` for LUKS2).
            iv_unit: 512,
        }))
    }
}

struct LuksDevice {
    inner: Arc<dyn BlockDevice>,
    cipher: Cipher,
    offset: u64,
    size: u64,
    ss: u64,
    iv_tweak: u64,
    iv_unit: u64,
}

impl BlockDevice for LuksDevice {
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
        // Sector-aligned reads (the usual case) are decrypted in place, others via a copy.
        let aligned = first == offset && end - first == want as u64;
        let mut tmp = Vec::new();
        let work: &mut [u8] = if aligned {
            &mut buf[..want]
        } else {
            tmp.resize((end - first) as usize, 0);
            &mut tmp
        };
        self.inner.read_exact_at(self.offset + first, work)?;
        let per = ss / self.iv_unit;
        for (i, sector) in work.chunks_exact_mut(ss as usize).enumerate() {
            let s = first / ss + i as u64;
            // dm-crypt computes the IV modulo 2^64; `iv_tweak` comes from the metadata.
            self.cipher
                .decrypt((s * per).wrapping_add(self.iv_tweak), sector);
        }
        if !aligned {
            let from = (offset - first) as usize;
            buf[..want].copy_from_slice(&tmp[from..from + want]);
        }
        Ok(want)
    }
}

pub(crate) fn open(
    dev: Arc<dyn BlockDevice>,
    creds: &[&Credential],
    what: &str,
) -> Result<(Arc<dyn BlockDevice>, &'static str)> {
    let h = Header::read(dev.as_ref())?;
    // Check the cipher early so that unsupported schemes are reported clearly.
    Cipher::new(&h.cipher.0, &h.cipher.1, &vec![0u8; h.key_len.max(32)])
        .or_else(|_| Cipher::new(&h.cipher.0, &h.cipher.1, &vec![0u8; h.key_len]))?;
    let mut slot_err: Option<ImageError> = None;
    for c in creds {
        match c {
            Credential::VolumeKey(k) => {
                if h.digest.check(k) {
                    return Ok((h.device(&dev, k)?, "volume-key"));
                }
            }
            Credential::Password(p) => {
                for s in &h.slots {
                    // An unreadable key slot does not prevent trying the others.
                    match h.try_slot(dev.as_ref(), s, p.as_bytes()) {
                        Ok(Some(mk)) => return Ok((h.device(&dev, &mk)?, "password")),
                        Ok(None) => {}
                        Err(e) => {
                            slot_err.get_or_insert(e);
                        }
                    }
                }
            }
            Credential::KeyFile(b) => {
                for s in &h.slots {
                    match h.try_slot(dev.as_ref(), s, b) {
                        Ok(Some(mk)) => return Ok((h.device(&dev, &mk)?, "keyfile")),
                        Ok(None) => {}
                        Err(e) => {
                            slot_err.get_or_insert(e);
                        }
                    }
                }
            }
            Credential::Recovery(_) => {}
        }
    }
    // No slot matches; if one was unreadable, that is the more meaningful reason.
    if let Some(e) = slot_err {
        return Err(e);
    }
    let name = if h.version == 1 { "LUKS1" } else { "LUKS2" };
    Err(if creds.is_empty() {
        ImageError::Encrypted(format!("{name} in {what}{}", crate::UNLOCK_HINT))
    } else {
        ImageError::KeyRejected(format!("{name} in {what}"))
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    #[test]
    fn af_roundtrip_shape() {
        // With one stripe, merge is the identity.
        let m: Vec<u8> = (0..32u8).collect();
        assert_eq!(*af_merge(&m, 32, 1, Hash::Sha256), m);
    }

    #[test]
    fn essiv_and_plain_ivs_differ() {
        let key = [3u8; 32];
        let a = Cipher::new("aes", "cbc-essiv:sha256", &key).unwrap();
        let b = Cipher::new("aes", "cbc-plain64", &key).unwrap();
        let mut x = vec![0u8; 512];
        let mut y = vec![0u8; 512];
        a.decrypt(5, &mut x);
        b.decrypt(5, &mut y);
        assert_ne!(x, y);
        assert!(Cipher::new("serpent", "xts-plain64", &[0u8; 64]).is_err());
    }

    /// `plain64be` puts the big-endian sector number into IV bytes 8..16 (dm-crypt).
    #[test]
    fn xts_plain64be_iv_layout() {
        let key = [7u8; 64];
        let be = Cipher::new("aes", "xts-plain64be", &key).unwrap();
        let x = Xts::new(&key).unwrap();
        let mut iv = [0u8; 16];
        iv[8..].copy_from_slice(&0x0102u64.to_be_bytes());
        let mut want = vec![9u8; 512];
        x.decrypt(u128::from_le_bytes(iv), &mut want);
        let mut got = vec![9u8; 512];
        be.decrypt(0x0102, &mut got);
        assert_eq!(got, want);
        let mut le = vec![9u8; 512];
        Cipher::new("aes", "xts-plain64", &key)
            .unwrap()
            .decrypt(0x0102, &mut le);
        assert_ne!(got, le);
    }

    fn b64(data: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = c.iter().fold(0u32, |a, b| (a << 8) | u32::from(*b)) << (8 * (3 - c.len()));
            for i in 0..=c.len() {
                out.push(A[(n >> (18 - 6 * i)) as usize & 63] as char);
            }
        }
        out
    }

    /// Small LUKS2 device (only header and JSON, 64 KiB) with master key `mk`. `patch` replaces
    /// text spots in the JSON to falsify metadata.
    fn luks2(mk: &[u8], patch: &[(&str, &str)]) -> MemDevice {
        let salt = [5u8; 32];
        let mut d = [0u8; 32];
        Hash::Sha256.pbkdf2(mk, &salt, 10, &mut d);
        let mut json = format!(
            r#"{{"keyslots":{{"0":{{"type":"luks2","key_size":64,
"af":{{"type":"luks1","stripes":4,"hash":"sha256"}},
"area":{{"type":"raw","offset":"16384","size":"16384","encryption":"aes-xts-plain64","key_size":"64"}},
"kdf":{{{PBKDF2},"salt":"{salt}"}}}}}},
"segments":{{"0":{{"type":"crypt","offset":"32768","size":"dynamic","iv_tweak":"0",
"encryption":"aes-xts-plain64","sector_size":512}}}},
"digests":{{"0":{{"type":"pbkdf2","hash":"sha256","iterations":10,"salt":"{salt}",
"digest":"{digest}"}}}}}}"#,
            salt = b64(&salt),
            digest = b64(&d),
        );
        for (from, to) in patch {
            assert!(json.contains(from), "{from}");
            json = json.replace(from, to);
        }
        let mut img = vec![0u8; 65536];
        img[..8].copy_from_slice(b"LUKS\xba\xbe\x00\x02");
        img[8..16].copy_from_slice(&16384u64.to_be_bytes());
        img[4096..4096 + json.len()].copy_from_slice(json.as_bytes());
        MemDevice(img)
    }

    const PBKDF2: &str = r#""type":"pbkdf2","hash":"sha256","iterations":10"#;
    const MK: [u8; 64] = [9u8; 64];

    fn open_with(dev: MemDevice, c: &Credential) -> Result<Arc<dyn BlockDevice>> {
        open(Arc::new(dev), &[c], "x").map(|(d, _)| d)
    }

    /// Re-encryption in progress (two `crypt` segments): a warning, the first segment is used.
    #[test]
    fn luks2_two_crypt_segments_warn() {
        let one = Header::read(&luks2(&MK, &[])).unwrap();
        let mut v = EncryptedVolume::default();
        one.describe(&mut v);
        assert_eq!(v.warning, None);
        let two = luks2(
            &MK,
            &[(
                r#""sector_size":512}}"#,
                r#""sector_size":512},"1":{"type":"crypt","offset":"49152","size":"dynamic",
"iv_tweak":"32","encryption":"aes-xts-plain64","sector_size":512}}"#,
            )],
        );
        let h = Header::read(&two).unwrap();
        assert_eq!(h.data_offset, 32768);
        h.describe(&mut v);
        assert!(
            v.warning
                .as_deref()
                .is_some_and(|w| w.contains("2 crypt segments")),
            "{v:?}"
        );
    }

    #[test]
    fn luks2_synthetic_volume_key() {
        let key = Credential::VolumeKey(MK.to_vec());
        let d = open_with(luks2(&MK, &[]), &key).unwrap();
        assert_eq!(d.size(), 32768);
        let wrong = Credential::VolumeKey(vec![8u8; 64]);
        assert!(matches!(
            open_with(luks2(&MK, &[]), &wrong),
            Err(ImageError::KeyRejected(_))
        ));
        // Password against empty key material: rejected, no panic.
        let pw = Credential::Password("x".into());
        assert!(matches!(
            open_with(luks2(&MK, &[]), &pw),
            Err(ImageError::KeyRejected(_))
        ));
    }

    /// Device too short with a LUKS2 signature: formerly a panic when reading the header size.
    #[test]
    fn short_luks2_header_is_error() {
        for n in [8usize, 12, 100, 300, 4095] {
            let mut b = vec![0u8; n];
            b[..8].copy_from_slice(b"LUKS\xba\xbe\x00\x02");
            assert!(Header::read(&MemDevice(b)).is_err(), "{n}");
        }
    }

    /// Sizes from the JSON: formerly `vec![0u8; key_size]` (panic "capacity overflow" even without
    /// a key) or overflow in `key_len * stripes` with a panic in the anti-forensic merge.
    #[test]
    fn luks2_hostile_sizes_are_errors() {
        let pw = Credential::Password("x".into());
        for patch in [
            [(r#""key_size":64"#, r#""key_size":9223372036854775808"#)],
            [(r#""key_size":64"#, r#""key_size":4294967296"#)],
            [(r#""key_size":"64""#, r#""key_size":"1099511627776""#)],
        ] {
            let dev = luks2(&MK, &patch);
            assert!(Header::read(&dev).is_err(), "{patch:?}");
            assert!(open(Arc::new(dev), &[], "x").is_err(), "{patch:?}");
        }
        for stripes in ["1152921504606846976", "18446744073709551615"] {
            let patch = [(r#""stripes":4"#, format!(r#""stripes":{stripes}"#))];
            let patch = [(patch[0].0, patch[0].1.as_str())];
            assert!(matches!(
                open_with(luks2(&MK, &patch), &pw),
                Err(ImageError::Corrupt { .. })
            ));
        }
        // Implausible key derivation cost: error instead of hours of CPU time.
        let argon = r#""type":"argon2id","time":4294967295,"memory":1024,"cpus":1"#;
        assert!(matches!(
            open_with(luks2(&MK, &[(PBKDF2, argon)]), &pw),
            Err(ImageError::Corrupt { .. })
        ));
        let pbkdf = r#""type":"pbkdf2","hash":"sha256","iterations":4000000000"#;
        assert!(matches!(
            open_with(luks2(&MK, &[(PBKDF2, pbkdf)]), &pw),
            Err(ImageError::Corrupt { .. })
        ));
        // Argon2 with 4 TiB memory: error instead of allocation. The second value would get
        // through truncated (instead of saturated) as 1024 KiB.
        for memory in ["4294967295", "4294968320"] {
            let argon = format!(r#""type":"argon2id","time":1,"memory":{memory},"cpus":1"#);
            assert!(matches!(
                open_with(luks2(&MK, &[(PBKDF2, &argon)]), &pw),
                Err(ImageError::Corrupt { .. })
            ));
        }
    }

    /// An empty digest confirmed every key.
    #[test]
    fn empty_digest_accepts_no_key() {
        let dev = luks2(&MK, &[]);
        let h = Header::read(&dev).unwrap();
        let digest = format!(r#""digest":"{}""#, b64(&h.digest.digest));
        let dev = luks2(&MK, &[(&digest, r#""digest":"""#)]);
        let key = Credential::VolumeKey(vec![1u8; 64]);
        assert!(matches!(
            open_with(dev, &key),
            Err(ImageError::KeyRejected(_))
        ));
    }

    /// `iv_tweak` near `u64::MAX`: the IV wraps around as in dm-crypt instead of overflowing.
    #[test]
    fn iv_tweak_wraps() {
        let key = Credential::VolumeKey(MK.to_vec());
        let patch = [(r#""iv_tweak":"0""#, r#""iv_tweak":"18446744073709551615""#)];
        let d = open_with(luks2(&MK, &patch), &key).unwrap();
        let mut got = vec![0u8; 1024];
        d.read_exact_at(0, &mut got).unwrap();
        // Sector 1 has IV 0 (2^64 − 1 + 1); the ciphertext consists of zeros.
        let mut want = vec![0u8; 512];
        Xts::new(&MK).unwrap().decrypt(0, &mut want);
        assert_eq!(got[512..], want[..]);
    }
}
