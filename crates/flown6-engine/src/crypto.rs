//! Cryptographic artifacts (ADR 0040): encrypted containers, keys and messages.
//!
//! A reader that assigns a file to one of several formats by its content and returns one
//! [`Record`] per object found. Covered:
//!
//! - **AESCrypt** (`.aes`, magic `AES\x01`/`\x02`): version and the creating tool from the
//!   `CREATED_BY` extension (AES Crypt file format, publicly documented).
//! - **OpenPGP** (RFC 4880/9580), both ASCII armor (`-----BEGIN PGP …-----`) and binary:
//!   public and secret keys (one record per key/user ID with key ID, fingerprint,
//!   algorithm, curve, creation, expiry) and encrypted messages (one record per
//!   recipient key ID, or symmetric).
//! - **GnuPG keybox** (`pubring.kbx`): the embedded OpenPGP keyblock of each blob.
//! - **GnuPG private-keys-v1.d** (`*.key`, S-expression): keygrip (file name), protection and
//!   algorithm/curve, without decrypting the key material.
//! - **BitLocker recovery key** (`.TXT`): identifier and the 48-digit key.
//!
//! The reader decrypts nothing; it shows what is encrypted and with which key. Actual
//! decryption remains a matter of `--unlock` (volumes) or manual work.

use crate::bytes::hex;
use base64::Engine;
use sha1::{Digest, Sha1};

/// A cryptographic object from a file. Fields that do not apply stay `None`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Record {
    /// `aescrypt` | `openpgp_public_key` | `openpgp_secret_key` | `openpgp_message` |
    /// `gnupg_private_key` | `bitlocker_recovery_key`.
    pub format: &'static str,
    /// Creating tool (AESCrypt `CREATED_BY`) or protection scheme (GnuPG S2K).
    pub tool: Option<String>,
    pub version: Option<i64>,
    /// OpenPGP: 16 hex characters (long key ID), or for messages the recipient key ID.
    pub key_id: Option<String>,
    pub fingerprint: Option<String>,
    pub algorithm: Option<String>,
    pub user_id: Option<String>,
    pub email: Option<String>,
    /// Unix seconds (0 = unknown), kept in the record as a plain number (not FILETIME).
    pub created: Option<i64>,
    pub expires: Option<i64>,
    pub is_secret: Option<bool>,
    /// OpenPGP message: `public-key` or `symmetric`.
    pub encryption: Option<String>,
    /// GnuPG private key: keygrip (40 hex), if derivable from the file name.
    pub keygrip: Option<String>,
    pub protected: Option<bool>,
    /// BitLocker: GUID of the recovery key.
    pub identifier: Option<String>,
    /// BitLocker: the 48-digit key (eight groups of six digits).
    pub recovery_key: Option<String>,
    /// Short human-readable summary of the object.
    pub summary: Option<String>,
}

impl Record {
    fn new(format: &'static str) -> Self {
        Record {
            format,
            ..Default::default()
        }
    }
}

/// Detects the format and returns all records. `name` is the file name (for the `.key` keygrip and
/// extension hints), `data` the content.
pub fn parse(name: &str, data: &[u8]) -> Vec<Record> {
    if data.iter().all(|&b| b == 0) {
        return Vec::new();
    }
    if data.len() >= 5 && &data[0..3] == b"AES" && (data[3] == 1 || data[3] == 2) {
        return vec![aescrypt(data)];
    }
    if data.len() >= 12 && &data[8..12] == b"KBXf" {
        return keybox(data);
    }
    // GnuPG private key (S-expression, text file).
    if let Some(r) = gnupg_private_key(name, data) {
        return vec![r];
    }
    // BitLocker recovery key (text).
    if let Some(r) = bitlocker_recovery_key(data) {
        return vec![r];
    }
    // OpenPGP: ASCII armor (also several blocks per file, e.g. key + message) or binary.
    let armored = dearmor_all(data);
    if !armored.is_empty() {
        let mut out = Vec::new();
        for block in armored {
            out.extend(openpgp_packets(&block));
        }
        return out;
    }
    // Binary OpenPGP only under the usual extensions (text files must have armor) and
    // only with a plausible first packet – otherwise arbitrary 8-bit texts (e.g. CJK
    // encodings) would be taken for messages.
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if matches!(ext.as_str(), "gpg" | "pgp" | "sig" | "kbx") && looks_like_openpgp(data) {
        return openpgp_packets(data);
    }
    Vec::new()
}

// ---------- AESCrypt ----------

fn aescrypt(data: &[u8]) -> Record {
    let mut r = Record::new("aescrypt");
    r.version = Some(i64::from(data[3]));
    // Extensions from byte 5: 2-byte length (big endian), then `identifier\0value`.
    let mut p = 5usize;
    while p + 2 <= data.len() {
        let len = ((data[p] as usize) << 8) | data[p + 1] as usize;
        p += 2;
        if len == 0 || p + len > data.len() {
            break;
        }
        let ext = &data[p..p + len];
        p += len;
        if let Some(z) = ext.iter().position(|&b| b == 0) {
            let id = String::from_utf8_lossy(&ext[..z]);
            let val = String::from_utf8_lossy(&ext[z + 1..]);
            if id == "CREATED_BY" {
                r.tool = Some(val.trim_matches('\0').to_string());
            }
        }
    }
    r.summary = Some(match &r.tool {
        Some(t) => format!("AESCrypt v{}, created with {t}", data[3]),
        None => format!("AESCrypt v{}", data[3]),
    });
    r
}

// ---------- BitLocker recovery key ----------

fn bitlocker_recovery_key(data: &[u8]) -> Option<Record> {
    // As UTF-16 (Windows Notepad) or UTF-8.
    let text = decode_text(data);
    if !text.contains("BitLocker") {
        return None;
    }
    // Key: eight groups of six digits, separated by `-`.
    let key = text
        .lines()
        .map(str::trim)
        .find(|l| is_recovery_key(l))
        .map(str::to_string);
    // The wording depends on the system language („Wiederherstellungsschlüssel“, „clé de
    // récupération“ …): with a key line, „BitLocker“ suffices; without one, only the English text.
    if key.is_none() && !text.to_lowercase().contains("recovery key") {
        return None;
    }
    let mut r = Record::new("bitlocker_recovery_key");
    // Identifier: first GUID.
    if let Some(g) = find_guid(&text) {
        r.identifier = Some(g);
    }
    r.recovery_key = key;
    r.summary = Some(match (&r.identifier, &r.recovery_key) {
        (Some(id), Some(_)) => format!("BitLocker recovery key {id}"),
        _ => "BitLocker recovery key".into(),
    });
    Some(r)
}

fn is_recovery_key(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 8
        && groups
            .iter()
            .all(|g| g.len() == 6 && g.bytes().all(|b| b.is_ascii_digit()))
}

fn find_guid(text: &str) -> Option<String> {
    // 8-4-4-4-12 Hex.
    let bytes = text.as_bytes();
    let hex = |b: u8| b.is_ascii_hexdigit();
    let seg = [8usize, 4, 4, 4, 12];
    let mut i = 0;
    while i + 36 <= bytes.len() {
        let w = &bytes[i..i + 36];
        let mut ok = true;
        let mut p = 0;
        for (k, &s) in seg.iter().enumerate() {
            for _ in 0..s {
                if !hex(w[p]) {
                    ok = false;
                    break;
                }
                p += 1;
            }
            if !ok {
                break;
            }
            if k < 4 {
                if w[p] != b'-' {
                    ok = false;
                    break;
                }
                p += 1;
            }
        }
        if ok {
            return Some(String::from_utf8_lossy(w).to_string());
        }
        i += 1;
    }
    None
}

// ---------- GnuPG private key (S-Expression) ----------

fn gnupg_private_key(name: &str, data: &[u8]) -> Option<Record> {
    let text = decode_text(data);
    if !text.contains("private-key") {
        return None;
    }
    let mut r = Record::new("gnupg_private_key");
    r.is_secret = Some(true);
    r.protected = Some(text.contains("protected-private-key") || text.contains("protected"));
    // Keygrip: the file name without extension (40 hex characters).
    let base = name.rsplit('/').next().unwrap_or(name);
    let stem = base.strip_suffix(".key").unwrap_or(base);
    if stem.len() == 40 && stem.bytes().all(|b| b.is_ascii_hexdigit()) {
        r.keygrip = Some(stem.to_ascii_uppercase());
    }
    // Algorithm/curve.
    let mut algo = None;
    for (needle, label) in [
        ("Ed25519", "EdDSA (Ed25519)"),
        ("Curve25519", "ECDH (Curve25519)"),
        ("(ecc", "ECC"),
        ("(rsa", "RSA"),
        ("(dsa", "DSA"),
        ("(elg", "ElGamal"),
    ] {
        if text.contains(needle) {
            algo = Some(label.to_string());
            break;
        }
    }
    r.algorithm = algo;
    // Protection scheme (e.g. openpgp-s2k3-ocb-aes).
    if let Some(i) = text.find("protected ") {
        let rest = &text[i + 10..];
        let tok: String = rest
            .chars()
            .skip_while(|c| !c.is_ascii_alphanumeric())
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        if !tok.is_empty() {
            r.tool = Some(tok);
        }
    }
    r.summary = Some(match (&r.algorithm, r.protected) {
        (Some(a), Some(true)) => format!("GnuPG private key {a}, password-protected"),
        (Some(a), _) => format!("GnuPG private key {a}"),
        _ => "GnuPG private key".into(),
    });
    Some(r)
}

// ---------- OpenPGP ----------

/// Decode all ASCII armor blocks of a file (a file can contain a key and a message).
/// Empty list if no `-----BEGIN PGP …-----` block occurs.
fn dearmor_all(data: &[u8]) -> Vec<Vec<u8>> {
    let text = decode_text(data);
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while let Some(s) = rest.find("-----BEGIN PGP ") {
        let after = &rest[s..];
        let Some(end) = after.find("-----END PGP ") else {
            break;
        };
        if let Some(body) = dearmor_block(&after[..end]) {
            out.push(body);
        }
        // Move past the END of this block.
        rest = match after[end..].find('\n') {
            Some(nl) => &after[end + nl + 1..],
            None => break,
        };
    }
    out
}

/// Decode a single armor block (from `-----BEGIN` to before `-----END`) into binary packets.
fn dearmor_block(block: &str) -> Option<Vec<u8>> {
    let body_start = block.find('\n')? + 1;
    let body = &block[body_start..];
    // Lines up to the empty line are armor headers; then Base64 up to the checksum (`=…`).
    let mut b64 = String::new();
    let mut in_body = false;
    for line in body.lines() {
        let line = line.trim();
        if !in_body {
            if line.is_empty() {
                in_body = true;
            } else if !line.contains(':') {
                in_body = true;
                if !line.starts_with('=') {
                    b64.push_str(line);
                }
            }
            continue;
        }
        if line.starts_with('=') || line.is_empty() {
            continue; // CRC24 checksum or empty line.
        }
        b64.push_str(line);
    }
    base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .ok()
}

fn looks_like_openpgp(data: &[u8]) -> bool {
    // The first byte of an OpenPGP packet has bit 0x80 set; tags 1,2,5,6,13,14 are of interest.
    if data.is_empty() || data[0] & 0x80 == 0 {
        return false;
    }
    let tag = if data[0] & 0x40 != 0 {
        data[0] & 0x3f
    } else {
        (data[0] >> 2) & 0x0f
    };
    if !matches!(tag, 1 | 2 | 3 | 5 | 6 | 13 | 14) {
        return false;
    }
    // The first packet must lie entirely in the file and carry a valid version.
    let Some((_, body, _)) = read_packet(data, 0) else {
        return false;
    };
    match tag {
        1 => matches!(body.first(), Some(3 | 6)),
        2 => matches!(body.first(), Some(3..=6)),
        3 => {
            matches!(body.first(), Some(4..=6)) && body.get(1).is_some_and(|a| (1..=13).contains(a))
        }
        5 | 6 | 14 => matches!(body.first(), Some(3..=6)),
        _ => true,
    }
}

/// A key with its user IDs and the expiry from the self-signature.
struct KeyGroup {
    rec: Record,
    uids: Vec<String>,
    expiry_rel: Option<i64>,
}

/// Read OpenPGP packets per RFC 4880 and build key/message records. A key is only
/// emitted when the next key packet or the end of file arrives – so the user ID and
/// self-signature (with the expiry date) following it are available.
fn openpgp_packets(data: &[u8]) -> Vec<Record> {
    let mut out = Vec::new();
    let mut p = 0usize;
    let mut cur: Option<KeyGroup> = None;
    let flush = |g: Option<KeyGroup>, out: &mut Vec<Record>| {
        let Some(g) = g else { return };
        let expires = match (g.rec.created, g.expiry_rel) {
            (Some(c), Some(e)) if e > 0 => Some(c + e),
            _ => None,
        };
        if g.uids.is_empty() {
            let mut rec = g.rec;
            rec.expires = expires;
            rec.summary = Some(key_summary(&rec));
            out.push(rec);
        } else {
            for uid in g.uids {
                let mut rec = g.rec.clone();
                rec.expires = expires;
                rec.email = email_of(&uid);
                rec.user_id = Some(uid);
                rec.summary = Some(key_summary(&rec));
                out.push(rec);
            }
        }
    };
    while p < data.len() {
        let (tag, body, next) = match read_packet(data, p) {
            Some(v) => v,
            None => break,
        };
        p = next;
        match tag {
            6 | 14 | 5 | 7 => {
                flush(cur.take(), &mut out);
                let secret = matches!(tag, 5 | 7);
                if let Some(rec) = parse_pubkey(body, secret) {
                    cur = Some(KeyGroup {
                        rec,
                        uids: Vec::new(),
                        expiry_rel: None,
                    });
                }
            }
            13 => {
                if let Some(g) = cur.as_mut() {
                    g.uids.push(String::from_utf8_lossy(body).to_string());
                }
            }
            2 => {
                if let (Some(g), Some(e)) = (cur.as_mut(), sig_key_expiry(body)) {
                    g.expiry_rel.get_or_insert(e);
                }
            }
            1 => {
                // Public-Key Encrypted Session Key: recipient key ID.
                if body.len() >= 10 && body[0] == 3 {
                    let kid = hex(&body[1..9]).to_ascii_uppercase();
                    let mut rec = Record::new("openpgp_message");
                    rec.encryption = Some("public-key".into());
                    rec.key_id = Some(if kid == "0000000000000000" {
                        "(hidden)".into()
                    } else {
                        kid.clone()
                    });
                    rec.algorithm = Some(pk_algo_name(body[9]).to_string());
                    rec.summary = Some(format!(
                        "OpenPGP message to key ID {}",
                        rec.key_id.clone().unwrap_or_default()
                    ));
                    out.push(rec);
                }
            }
            3 => {
                // Symmetric-Key Encrypted Session Key.
                let mut rec = Record::new("openpgp_message");
                rec.encryption = Some("symmetric".into());
                rec.summary = Some("OpenPGP message, symmetrically encrypted".into());
                out.push(rec);
            }
            _ => {}
        }
    }
    flush(cur.take(), &mut out);
    out
}

/// Read one packet: `(tag, body, offset of the next packet)`. RFC 4880 lengths (old and new).
fn read_packet(data: &[u8], p: usize) -> Option<(u8, &[u8], usize)> {
    if p >= data.len() || data[p] & 0x80 == 0 {
        return None;
    }
    let ctb = data[p];
    let mut q = p + 1;
    if ctb & 0x40 != 0 {
        // New format.
        let tag = ctb & 0x3f;
        if q >= data.len() {
            return None;
        }
        let o = data[q];
        q += 1;
        let len = if o < 192 {
            o as usize
        } else if o < 224 {
            if q >= data.len() {
                return None;
            }
            let l = ((o as usize - 192) << 8) + data[q] as usize + 192;
            q += 1;
            l
        } else if o == 255 {
            if q + 4 > data.len() {
                return None;
            }
            let l = u32::from_be_bytes([data[q], data[q + 1], data[q + 2], data[q + 3]]) as usize;
            q += 4;
            l
        } else {
            // Partial length: not supported, discard the rest.
            return None;
        };
        let end = q.checked_add(len)?;
        if end > data.len() {
            return None;
        }
        Some((tag, &data[q..end], end))
    } else {
        // Old format.
        let tag = (ctb >> 2) & 0x0f;
        let lt = ctb & 0x03;
        let (len, adv) = match lt {
            0 => (data.get(q).copied()? as usize, 1),
            1 => {
                if q + 2 > data.len() {
                    return None;
                }
                (u16::from_be_bytes([data[q], data[q + 1]]) as usize, 2)
            }
            2 => {
                if q + 4 > data.len() {
                    return None;
                }
                (
                    u32::from_be_bytes([data[q], data[q + 1], data[q + 2], data[q + 3]]) as usize,
                    4,
                )
            }
            _ => return None, // indefinite length: not supported.
        };
        q += adv;
        let end = q.checked_add(len)?;
        if end > data.len() {
            return None;
        }
        Some((tag, &data[q..end], end))
    }
}

/// Public-key packet (version 4/5) → record with fingerprint, key ID, algorithm, curve, creation.
fn parse_pubkey(body: &[u8], secret: bool) -> Option<Record> {
    if body.is_empty() {
        return None;
    }
    let ver = body[0];
    if ver != 4 && ver != 5 {
        return None; // v3 (RSA, old) is rare; skipped here.
    }
    // v4: version(1) created(4) algo(1) …   v5: version(1) created(4) algo(1) len(4) …
    if body.len() < 6 {
        return None;
    }
    let created = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as i64;
    let algo = body[5];
    let mut rec = Record::new(if secret {
        "openpgp_secret_key"
    } else {
        "openpgp_public_key"
    });
    rec.created = Some(created);
    rec.is_secret = Some(secret);
    // Material offset: v5 has a 4-byte length field.
    let mat = if ver == 5 { 10 } else { 6 };
    let mut algo_name = pk_algo_name(algo).to_string();
    // ECC algorithms (18 ECDH, 19 ECDSA, 22 EdDSA, 25 X25519, 24 new Ed25519) carry an OID.
    if matches!(algo, 18 | 19 | 22) && body.len() > mat {
        let oid_len = body[mat] as usize;
        if body.len() >= mat + 1 + oid_len
            && let Some(curve) = curve_name(&body[mat + 1..mat + 1 + oid_len])
        {
            algo_name = format!("{algo_name} ({curve})");
        }
    }
    rec.algorithm = Some(algo_name);
    // Fingerprint v4 = SHA-1( 0x99 || len16 || public part ). A secret-key packet carries the
    // secret material behind the public part; it is not included
    // (otherwise fingerprint and key ID would not match the public key).
    // If the end of the public part cannot be determined, the fingerprint stays empty.
    let public = if secret {
        public_len(body, mat, algo).and_then(|n| body.get(..n))
    } else {
        Some(body)
    };
    if ver == 4
        && let Some(public) = public
        && let Ok(len) = u16::try_from(public.len())
    {
        let mut h = Sha1::new();
        h.update([0x99]);
        h.update(len.to_be_bytes());
        h.update(public);
        let fp = h.finalize();
        let fph = hex(&fp);
        rec.key_id = Some(fph[fph.len() - 16..].to_ascii_uppercase());
        rec.fingerprint = Some(fph.to_ascii_uppercase());
    }
    Some(rec)
}

/// Length of the public part of a key packet (header plus public material from `mat`)
/// per RFC 4880 §5.5.2 / RFC 6637 / RFC 9580; `None` for an unknown algorithm or a
/// truncated packet.
fn public_len(body: &[u8], mat: usize, algo: u8) -> Option<usize> {
    // MPI: 2 bytes bit count, then (bits + 7) / 8 bytes.
    let mpi = |p: usize| -> Option<usize> {
        let bits = usize::from(u16::from_be_bytes([*body.get(p)?, *body.get(p + 1)?]));
        let end = p + 2 + bits.div_ceil(8);
        (end <= body.len()).then_some(end)
    };
    let mpis = |mut p: usize, n: usize| -> Option<usize> {
        for _ in 0..n {
            p = mpi(p)?;
        }
        Some(p)
    };
    // Curve OID: 1 byte length, then the OID.
    let oid = |p: usize| -> Option<usize> { Some(p + 1 + usize::from(*body.get(p)?)) };
    let fixed = |n: usize| (mat + n <= body.len()).then_some(mat + n);
    match algo {
        1..=3 => mpis(mat, 2),
        16 => mpis(mat, 3),
        17 => mpis(mat, 4),
        19 | 22 => mpi(oid(mat)?),
        18 => {
            // ECDH: OID, point, KDF parameters (1 byte length + content).
            let p = mpi(oid(mat)?)?;
            let end = p + 1 + usize::from(*body.get(p)?);
            (end <= body.len()).then_some(end)
        }
        25 | 27 => fixed(32),
        26 => fixed(56),
        28 => fixed(57),
        _ => None,
    }
}

/// Key expiration subpacket (type 9) from a v4 signature packet; seconds relative to creation.
fn sig_key_expiry(body: &[u8]) -> Option<i64> {
    if body.first() != Some(&4) || body.len() < 6 {
        return None;
    }
    // version(1) type(1) pkalgo(1) hashalgo(1) hashed_count(2) hashed_subpackets…
    let hc = u16::from_be_bytes([body[4], body[5]]) as usize;
    let sub = body.get(6..6 + hc)?;
    let mut p = 0;
    while p < sub.len() {
        // Length: 1, 2 or 5 bytes (RFC 4880 §5.2.3.1).
        let (l, head) = match sub[p] {
            n @ 0..192 => (usize::from(n), 1),
            n @ 192..255 => (
                ((usize::from(n) - 192) << 8) + usize::from(*sub.get(p + 1)?) + 192,
                2,
            ),
            255 => {
                let b = sub.get(p + 1..p + 5)?;
                (u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize, 5)
            }
        };
        let sp = sub.get(p + head..(p + head).checked_add(l)?)?;
        if l == 0 {
            break;
        }
        p += head + l;
        // Bit 7 of the type: critical.
        if sp[0] & 0x7f == 9 && sp.len() >= 5 {
            return Some(u32::from_be_bytes([sp[1], sp[2], sp[3], sp[4]]) as i64);
        }
    }
    None
}

// ---------- GnuPG keybox ----------

fn keybox(data: &[u8]) -> Vec<Record> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 5 <= data.len() {
        let blob_len =
            u32::from_be_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]) as usize;
        let typ = data[p + 4];
        if blob_len < 5 || p + blob_len > data.len() {
            break;
        }
        let blob = &data[p..p + blob_len];
        p += blob_len;
        // Type 2 = OpenPGP blob. The keyblock lies in the blob as raw OpenPGP packets; we look for the
        // first public-key packet (CTB 0x98/0x99/0xC6) and read from there.
        if typ == 2
            && let Some(start) = find_pubkey_packet(blob)
        {
            let mut recs = openpgp_packets(&blob[start..]);
            out.append(&mut recs);
        }
    }
    out
}

/// Find the first public-key packet (tag 6) in a keybox blob.
fn find_pubkey_packet(blob: &[u8]) -> Option<usize> {
    // The keybox header is 20+ bytes; the keyblock starts at an OpenPGP CTB for tag 6.
    for i in 8..blob.len().saturating_sub(10) {
        let c = blob[i];
        let is_pk = (c == 0x98 || c == 0x99) // old format, tag 6
            || (c == 0xc6); // new format, tag 6
        if is_pk
            // Plausibility: tag 6 packet with version byte 4 in the body.
            && let Some((6, body, _)) = read_packet(blob, i)
            && body.first() == Some(&4)
        {
            return Some(i);
        }
    }
    None
}

// ---------- Helpers ----------

fn pk_algo_name(a: u8) -> &'static str {
    match a {
        1..=3 => "RSA",
        16 => "ElGamal",
        17 => "DSA",
        18 => "ECDH",
        19 => "ECDSA",
        22 => "EdDSA",
        25 => "X25519",
        26 => "X448",
        27 => "Ed25519",
        28 => "Ed448",
        _ => "unknown",
    }
}

fn curve_name(oid: &[u8]) -> Option<&'static str> {
    Some(match oid {
        [0x2b, 0x06, 0x01, 0x04, 0x01, 0xda, 0x47, 0x0f, 0x01] => "Ed25519",
        [0x2b, 0x06, 0x01, 0x04, 0x01, 0x97, 0x55, 0x01, 0x05, 0x01] => "Curve25519",
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07] => "NIST P-256",
        [0x2b, 0x81, 0x04, 0x00, 0x22] => "NIST P-384",
        [0x2b, 0x81, 0x04, 0x00, 0x23] => "NIST P-521",
        _ => return None,
    })
}

fn email_of(uid: &str) -> Option<String> {
    let a = uid.find('<')?;
    let b = uid[a..].find('>')? + a;
    Some(uid[a + 1..b].to_string())
}

fn key_summary(r: &Record) -> String {
    let kind = if r.is_secret == Some(true) {
        "secret key"
    } else {
        "public key"
    };
    let who = r.user_id.clone().unwrap_or_default();
    let algo = r.algorithm.clone().unwrap_or_default();
    format!("OpenPGP {kind} {who} [{algo}]")
}

/// Decode text from UTF-8 or UTF-16LE (with/without BOM); meant only for small files.
fn decode_text(data: &[u8]) -> String {
    let utf16 = |b: &[u8]| {
        let (pairs, _) = b.as_chunks::<2>();
        let u: Vec<u16> = pairs.iter().map(|c| u16::from_le_bytes(*c)).collect();
        String::from_utf16_lossy(&u)
    };
    if data.len() >= 2 && data[0] == 0xff && data[1] == 0xfe {
        return utf16(&data[2..]);
    }
    // Heuristic: many zero bytes → UTF-16LE without BOM.
    if data.len() >= 2 && data.iter().take(64).filter(|&&b| b == 0).count() > 8 {
        return utf16(data);
    }
    String::from_utf8_lossy(data).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expiration marked critical, behind a subpacket with a two-byte length.
    #[test]
    fn key_expiry_critical_and_after_long_subpackets() {
        let mut sub = vec![192, 8]; // 200 bytes
        sub.extend([20; 200]);
        sub.extend([5, 0x89, 0, 1, 0x51, 0x80]);
        let mut body = vec![4, 0x13, 1, 8];
        body.extend((sub.len() as u16).to_be_bytes());
        body.extend(&sub);
        assert_eq!(sig_key_expiry(&body), Some(86_400));
        // A length beyond the packet ends the search.
        let n = body.len();
        body[6] = 255;
        assert_eq!(sig_key_expiry(&body[..n]), None);
    }

    #[test]
    fn unknown_algorithm_is_english() {
        assert_eq!(pk_algo_name(27), "Ed25519");
        assert_eq!(pk_algo_name(99), "unknown");
    }

    #[test]
    fn aescrypt_header() {
        let mut d = vec![b'A', b'E', b'S', 2, 0];
        let ext = b"CREATED_BY\0aescrypt (Windows GUI) 3.10";
        d.push((ext.len() >> 8) as u8);
        d.push(ext.len() as u8);
        d.extend_from_slice(ext);
        d.extend_from_slice(&[0, 0]); // end of extensions.
        d.extend_from_slice(&[0u8; 32]);
        let r = parse("README.txt.aes", &d);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].format, "aescrypt");
        assert_eq!(r[0].version, Some(2));
        assert_eq!(r[0].tool.as_deref(), Some("aescrypt (Windows GUI) 3.10"));
    }

    #[test]
    fn bitlocker_key() {
        let t = "BitLocker Drive Encryption recovery key\n\nIdentifier:\n\t5E0C7A1D-0000-4000-8000-0000000000B1\n\nRecovery Key:\n\t000011-000022-000033-000044-000055-000066-000077-000088\n";
        let r = parse("key.TXT", t.as_bytes());
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].format, "bitlocker_recovery_key");
        assert_eq!(
            r[0].identifier.as_deref(),
            Some("5E0C7A1D-0000-4000-8000-0000000000B1")
        );
        assert_eq!(
            r[0].recovery_key.as_deref(),
            Some("000011-000022-000033-000044-000055-000066-000077-000088")
        );
    }

    /// File from a German-language Windows: without the English wording „recovery key“.
    #[test]
    fn bitlocker_key_in_german() {
        let t = "Wiederherstellungsschl\u{fc}ssel f\u{fc}r die BitLocker-Laufwerkverschl\u{fc}sselung\r\n\r\nBezeichner:\r\n\r\n\t5E0C7A1D-0000-4000-8000-0000000000B1\r\n\r\nWiederherstellungsschl\u{fc}ssel:\r\n\r\n\t000011-000022-000033-000044-000055-000066-000077-000088\r\n";
        // Windows stores the file as UTF-16LE with BOM.
        let mut d = vec![0xff, 0xfe];
        d.extend(t.encode_utf16().flat_map(u16::to_le_bytes));
        let r = parse(
            "BitLocker-Wiederherstellungsschl\u{fc}ssel 5E0C7A1D.TXT",
            &d,
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].format, "bitlocker_recovery_key");
        assert_eq!(
            r[0].recovery_key.as_deref(),
            Some("000011-000022-000033-000044-000055-000066-000077-000088")
        );
        assert_eq!(
            r[0].identifier.as_deref(),
            Some("5E0C7A1D-0000-4000-8000-0000000000B1")
        );
        // „BitLocker“ without a key line and without the English wording: no match.
        assert!(parse("BitLocker notes.txt", b"BitLocker ist aktiv.").is_empty());
    }

    /// The fingerprint of a secret key is that of its public part.
    #[test]
    fn secret_key_has_the_fingerprint_of_its_public_key() {
        // v4, RSA: n (16 bit), e (8 bit).
        let public = [
            4u8, 0x65, 0x00, 0x00, 0x00, 1, 0, 16, 0xC3, 0x51, 0, 8, 0x11,
        ];
        let mut secret = public.to_vec();
        secret.extend_from_slice(&[0, 0, 9, 0x01, 0x23, 0, 3, 5, 0, 0x99]); // secret material
        let packet = |ctb: u8, body: &[u8]| {
            let mut p = vec![ctb, body.len() as u8];
            p.extend_from_slice(body);
            p
        };
        let pk = parse("pub.gpg", &packet(0x98, &public));
        let sk = parse("sec.gpg", &packet(0x94, &secret));
        assert_eq!(pk[0].format, "openpgp_public_key");
        assert_eq!(sk[0].format, "openpgp_secret_key");
        assert!(pk[0].fingerprint.is_some());
        assert_eq!(pk[0].fingerprint, sk[0].fingerprint);
        assert_eq!(pk[0].key_id, sk[0].key_id);
        // Truncated public material: no (wrong) fingerprint.
        let cut = parse("cut.gpg", &packet(0x94, &public[..9]));
        assert_eq!(cut[0].fingerprint, None);
    }

    #[test]
    fn eight_bit_text_is_not_openpgp() {
        // CJK text (cp949) whose first byte looks like an SKESK packet.
        let mut t = vec![0x8C, 0x0D, 0xB0, 0xA1, 0xB0, 0xA2, 0xB0, 0xA3];
        t.extend_from_slice(&[0xB0; 40]);
        assert!(parse("cp949.txt", &t).is_empty());
        assert!(parse("cp949.gpg", &t).is_empty());
        // Valid SKESK (v4, AES-128 = 7, S2K iterated) in a .gpg file is detected.
        let skesk = [0x8C, 0x0D, 4, 7, 3, 2, 1, 2, 3, 4, 5, 6, 7, 8, 0x60];
        assert_eq!(
            parse("msg.gpg", &skesk)[0].encryption.as_deref(),
            Some("symmetric")
        );
    }

    #[test]
    fn short_inputs_do_not_panic() {
        // Short/random files (also 8–11 bytes, near the keybox magic check) must not
        // panic but simply return no records.
        for n in 0..40usize {
            let d: Vec<u8> = (0..n).map(|i| (i * 7 + 3) as u8).collect();
            let _ = parse("x.txt", &d);
        }
        assert!(parse("x.txt", b"KBXf1234").is_empty());
        assert!(parse("x.txt", &[0x98, 0x04, 0x04]).is_empty());
    }

    #[test]
    fn gnupg_secret() {
        let s = "Key: (protected-private-key (ecc (curve Ed25519)(flags eddsa)(q #40..#)\n (protected openpgp-s2k3-ocb-aes ((sha1 #..#";
        let r = parse("A1B2C3D4E5F60718293A4B5C6D7E8F9012345678.key", s.as_bytes());
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].format, "gnupg_private_key");
        assert_eq!(r[0].protected, Some(true));
        assert_eq!(r[0].algorithm.as_deref(), Some("EdDSA (Ed25519)"));
        assert_eq!(
            r[0].keygrip.as_deref(),
            Some("A1B2C3D4E5F60718293A4B5C6D7E8F9012345678")
        );
        assert_eq!(r[0].tool.as_deref(), Some("openpgp-s2k3-ocb-aes"));
    }
}
