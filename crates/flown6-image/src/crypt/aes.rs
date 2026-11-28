//! AES building blocks for storage encryption: block cipher (128/192/256), CBC, XTS and
//! CCM decryption. All for reading only; encryption exists only for tests.

use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};

pub(crate) enum Aes {
    A128(Box<aes::Aes128>),
    A192(Box<aes::Aes192>),
    A256(Box<aes::Aes256>),
}

impl Aes {
    pub fn new(key: &[u8]) -> Option<Aes> {
        Some(match key.len() {
            16 => Aes::A128(Box::new(aes::Aes128::new_from_slice(key).ok()?)),
            24 => Aes::A192(Box::new(aes::Aes192::new_from_slice(key).ok()?)),
            32 => Aes::A256(Box::new(aes::Aes256::new_from_slice(key).ok()?)),
            _ => return None,
        })
    }

    pub fn enc(&self, b: &mut [u8; 16]) {
        let mut blk = aes::Block::from(*b);
        match self {
            Aes::A128(c) => c.encrypt_block(&mut blk),
            Aes::A192(c) => c.encrypt_block(&mut blk),
            Aes::A256(c) => c.encrypt_block(&mut blk),
        }
        b.copy_from_slice(&blk);
    }

    /// Decrypts many blocks at once; the cipher backends pipeline several blocks in parallel
    /// (AES-NI/VAES/ARMv8), which is several times faster than one block at a time.
    pub fn dec_blocks(&self, blocks: &mut [aes::Block]) {
        match self {
            Aes::A128(c) => c.decrypt_blocks(blocks),
            Aes::A192(c) => c.decrypt_blocks(blocks),
            Aes::A256(c) => c.decrypt_blocks(blocks),
        }
    }

    pub fn dec(&self, b: &mut [u8; 16]) {
        let mut blk = aes::Block::from(*b);
        match self {
            Aes::A128(c) => c.decrypt_block(&mut blk),
            Aes::A192(c) => c.decrypt_block(&mut blk),
            Aes::A256(c) => c.decrypt_block(&mut blk),
        }
        b.copy_from_slice(&blk);
    }
}

#[cfg(test)]
fn block(data: &[u8]) -> [u8; 16] {
    let mut b = [0u8; 16];
    b.copy_from_slice(&data[..16]);
    b
}

#[cfg(test)]
fn xor(a: &mut [u8; 16], b: &[u8; 16]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= y;
    }
}

/// Blocks decrypted per batch: one 512-byte sector, small enough for the stack and large enough
/// for the cipher backends to pipeline.
const BATCH: usize = 32;

/// CBC decryption in place (length a multiple of 16; a trailing partial block stays as is).
pub(crate) fn cbc_decrypt(c: &Aes, iv: [u8; 16], data: &mut [u8]) {
    let mut prev = u128::from_ne_bytes(iv);
    let mut ct = [0u128; BATCH];
    for chunk in aes::Block::slice_as_chunks_mut(data).0.chunks_mut(BATCH) {
        // Keep the ciphertext: each plaintext block is XORed with the previous ciphertext block.
        for (k, b) in ct.iter_mut().zip(chunk.iter()) {
            *k = u128::from_ne_bytes(b.0);
        }
        c.dec_blocks(chunk);
        for (i, b) in chunk.iter_mut().enumerate() {
            let p = u128::from_ne_bytes(b.0) ^ prev;
            b.0 = p.to_ne_bytes();
            prev = ct[i];
        }
    }
}

#[cfg(test)]
pub(crate) fn cbc_encrypt(c: &Aes, iv: [u8; 16], data: &mut [u8]) {
    let mut prev = iv;
    for chunk in data.as_chunks_mut::<16>().0 {
        let mut b = block(chunk);
        xor(&mut b, &prev);
        c.enc(&mut b);
        chunk.copy_from_slice(&b);
        prev = b;
    }
}

/// Multiplication by α in GF(2^128) (XTS, little-endian).
#[cfg(test)]
fn mul_alpha(t: &mut [u8; 16]) {
    let carry = t[15] >> 7;
    for i in (1..16).rev() {
        t[i] = (t[i] << 1) | (t[i - 1] >> 7);
    }
    t[0] <<= 1;
    if carry != 0 {
        t[0] ^= 0x87;
    }
}

/// XTS with two keys; `tweak` is the data unit (usually the sector number).
pub(crate) struct Xts {
    data: Aes,
    tweak: Aes,
}

impl Xts {
    /// `key` is the concatenation of both keys (32 or 64 bytes).
    pub fn new(key: &[u8]) -> Option<Xts> {
        if !key.len().is_multiple_of(2) {
            return None;
        }
        let (a, b) = key.split_at(key.len() / 2);
        Some(Xts {
            data: Aes::new(a)?,
            tweak: Aes::new(b)?,
        })
    }

    fn start(&self, unit: u128) -> [u8; 16] {
        let mut t = unit.to_le_bytes();
        self.tweak.enc(&mut t);
        t
    }

    /// Decrypts one data unit in place (length a multiple of 16; a trailing partial block —
    /// ciphertext stealing — is not supported and stays as is). The blocks are decrypted in
    /// batches so that the cipher backend can pipeline them.
    pub fn decrypt(&self, unit: u128, data: &mut [u8]) {
        // The tweak as a little-endian 128-bit number: multiplication by α is a shift left
        // with the reduction polynomial folded back into the low byte.
        let mut t = u128::from_le_bytes(self.start(unit));
        let mut tweaks = [0u128; BATCH];
        for chunk in aes::Block::slice_as_chunks_mut(data).0.chunks_mut(BATCH) {
            for (tw, b) in tweaks.iter_mut().zip(chunk.iter_mut()) {
                *tw = t;
                b.0 = (u128::from_le_bytes(b.0) ^ t).to_le_bytes();
                t = (t << 1) ^ if t >> 127 != 0 { 0x87 } else { 0 };
            }
            self.data.dec_blocks(chunk);
            for (tw, b) in tweaks.iter().zip(chunk.iter_mut()) {
                b.0 = (u128::from_le_bytes(b.0) ^ tw).to_le_bytes();
            }
        }
    }

    #[cfg(test)]
    pub fn encrypt(&self, unit: u128, data: &mut [u8]) {
        let mut t = self.start(unit);
        for chunk in data.as_chunks_mut::<16>().0 {
            let mut b = block(chunk);
            xor(&mut b, &t);
            self.data.enc(&mut b);
            xor(&mut b, &t);
            chunk.copy_from_slice(&b);
            mul_alpha(&mut t);
        }
    }
}

/// AES-CCM with 12-byte nonce and 16-byte tag (BitLocker). `data` is the tag followed by the
/// ciphertext. Returns the plaintext only if the tag matches.
pub(crate) fn ccm_decrypt(key: &[u8], nonce: &[u8; 12], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 16 || data.len() - 16 >= 1 << 24 {
        return None;
    }
    let c = Aes::new(key)?;
    let (tag, ct) = data.split_at(16);
    let ctr = |i: u32| {
        let mut a = [0u8; 16];
        a[0] = 2; // L - 1 for a 3-byte counter
        a[1..13].copy_from_slice(nonce);
        a[13..16].copy_from_slice(&i.to_be_bytes()[1..]);
        c.enc(&mut a);
        a
    };
    let mut pt = ct.to_vec();
    for (i, chunk) in pt.chunks_mut(16).enumerate() {
        let k = ctr(i as u32 + 1);
        for (x, y) in chunk.iter_mut().zip(k) {
            *x ^= y;
        }
    }
    // CBC-MAC over B0 and the plaintext.
    let mut x = [0u8; 16];
    x[0] = 0x3A; // M' = (16-2)/2 = 7, L' = 2
    x[1..13].copy_from_slice(nonce);
    x[13..16].copy_from_slice(&(pt.len() as u32).to_be_bytes()[1..]);
    c.enc(&mut x);
    for chunk in pt.chunks(16) {
        for (a, b) in x.iter_mut().zip(chunk) {
            *a ^= b;
        }
        c.enc(&mut x);
    }
    let s0 = ctr(0);
    let ok = x
        .iter()
        .zip(s0)
        .map(|(a, b)| a ^ b)
        .zip(tag)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    (ok == 0).then_some(pt)
}

#[cfg(test)]
pub(crate) fn ccm_encrypt(key: &[u8], nonce: &[u8; 12], pt: &[u8]) -> Vec<u8> {
    let c = Aes::new(key).expect("key");
    let ctr = |i: u32| {
        let mut a = [0u8; 16];
        a[0] = 2;
        a[1..13].copy_from_slice(nonce);
        a[13..16].copy_from_slice(&i.to_be_bytes()[1..]);
        c.enc(&mut a);
        a
    };
    let mut x = [0u8; 16];
    x[0] = 0x3A;
    x[1..13].copy_from_slice(nonce);
    x[13..16].copy_from_slice(&(pt.len() as u32).to_be_bytes()[1..]);
    c.enc(&mut x);
    for chunk in pt.chunks(16) {
        for (a, b) in x.iter_mut().zip(chunk) {
            *a ^= b;
        }
        c.enc(&mut x);
    }
    let s0 = ctr(0);
    let mut out: Vec<u8> = x.iter().zip(s0).map(|(a, b)| a ^ b).collect();
    let mut ct = pt.to_vec();
    for (i, chunk) in ct.chunks_mut(16).enumerate() {
        let k = ctr(i as u32 + 1);
        for (x, y) in chunk.iter_mut().zip(k) {
            *x ^= y;
        }
    }
    out.extend(ct);
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        crate::crypt::hex_decode(s).unwrap()
    }

    #[test]
    fn xts_ieee1619_vector_2() {
        // IEEE P1619 vector 2: key 11…/22…, data unit 0x3333333333, plaintext 44…
        let key = [vec![0x11u8; 16], vec![0x22u8; 16]].concat();
        let x = Xts::new(&key).unwrap();
        let mut d = vec![0x44u8; 32];
        x.encrypt(0x3333333333, &mut d);
        assert_eq!(
            d,
            hex("c454185e6a16936e39334038acef838bfb186fff7480adc4289382ecd6d394f0")
        );
        x.decrypt(0x3333333333, &mut d);
        assert_eq!(d, vec![0x44u8; 32]);
    }

    #[test]
    fn ccm_rfc3610_shape_roundtrip() {
        let key = [7u8; 32];
        let nonce = [9u8; 12];
        let pt: Vec<u8> = (0..44u8).collect();
        let enc = ccm_encrypt(&key, &nonce, &pt);
        assert_eq!(ccm_decrypt(&key, &nonce, &enc).unwrap(), pt);
        let mut bad = enc.clone();
        bad[20] ^= 1;
        assert!(ccm_decrypt(&key, &nonce, &bad).is_none());
    }

    #[test]
    fn ccm_matches_openssl() {
        // Generated with Python `cryptography` (OpenSSL): AESCCM(key=00..1f, tag 16), nonce 00..0b,
        // plaintext 00..2b; the output there is ciphertext||tag, here tag||ciphertext.
        let key: Vec<u8> = (0..32u8).collect();
        let nonce: [u8; 12] = core::array::from_fn(|i| i as u8);
        let pt: Vec<u8> = (0..44u8).collect();
        let enc = ccm_encrypt(&key, &nonce, &pt);
        assert_eq!(crate::crypt::hex(&enc), OPENSSL_CCM);
    }

    /// Reference: block-at-a-time XTS/CBC as in the textbook definition.
    fn xts_ref(x: &Xts, unit: u128, data: &mut [u8]) {
        let mut t = x.start(unit);
        for chunk in data.as_chunks_mut::<16>().0 {
            let mut b = block(chunk);
            xor(&mut b, &t);
            x.data.dec(&mut b);
            xor(&mut b, &t);
            chunk.copy_from_slice(&b);
            mul_alpha(&mut t);
        }
    }

    fn cbc_ref(c: &Aes, iv: [u8; 16], data: &mut [u8]) {
        let mut prev = iv;
        for chunk in data.as_chunks_mut::<16>().0 {
            let ct = block(chunk);
            let mut b = ct;
            c.dec(&mut b);
            xor(&mut b, &prev);
            chunk.copy_from_slice(&b);
            prev = ct;
        }
    }

    #[test]
    fn batched_decrypt_matches_reference() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut rnd = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect()
        };
        for klen in [16usize, 24, 32] {
            let key = rnd(klen * 2);
            let x = Xts::new(&key).unwrap();
            let c = Aes::new(&key[..klen]).unwrap();
            let iv: [u8; 16] = rnd(16).try_into().unwrap();
            for len in [16usize, 32, 496, 512, 528, 4096, 4104] {
                let data = rnd(len);
                for unit in [0u128, 1, 0x3333333333, u128::from(u64::MAX), u128::MAX] {
                    let (mut a, mut b) = (data.clone(), data.clone());
                    x.decrypt(unit, &mut a);
                    xts_ref(&x, unit, &mut b);
                    assert_eq!(a, b, "xts klen {klen} len {len} unit {unit}");
                }
                let (mut a, mut b) = (data.clone(), data.clone());
                cbc_decrypt(&c, iv, &mut a);
                cbc_ref(&c, iv, &mut b);
                assert_eq!(a, b, "cbc klen {klen} len {len}");
            }
        }
    }

    const OPENSSL_CCM: &str = "f263234c194809f3eb97f4310115895f8ad4ba153a2acf90a4c0bb28013d524b2d6504662d604eae7dbc994e89053c6ce5ede85796fde7a3cba9213d";
}
