//! Detect storage encryption and decrypt with a known key (ADR 0023).
//!
//! Detected: BitLocker (incl. To Go), LUKS1/LUKS2 and Apple CoreStorage (FileVault before
//! APFS); encrypted APFS volumes are reported by the APFS layer. Decrypted: BitLocker
//! (password, recovery key, startup key `.BEK`, FVEK, suspended protection automatically) and
//! LUKS1/LUKS2 (password, key file, master key). Decryption happens while reading; no
//! decrypted copy is created on disk.
//!
//! Keys are never stored. For output (logs, reports, status files) there is
//! [`mask`], which replaces the value of a key argument with `***`.

pub(crate) mod aes;
pub(crate) mod bitlocker;
pub(crate) mod luks;

use crate::partition::{self, Partition};
use crate::{BlockDevice, ImageError, Result, SliceDevice};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io;
use std::sync::Arc;

/// A known secret for unlocking.
#[derive(Clone)]
pub enum Credential {
    Password(String),
    /// BitLocker recovery key (48 digits).
    Recovery(String),
    /// Content of a key file: BitLocker startup key (`.BEK`) or LUKS keyfile.
    KeyFile(Vec<u8>),
    /// Volume key directly: BitLocker FVEK or LUKS master key (e.g. from a RAM dump).
    VolumeKey(Vec<u8>),
}

impl Credential {
    pub fn kind(&self) -> &'static str {
        match self {
            Credential::Password(_) => "password",
            Credential::Recovery(_) => "recovery",
            Credential::KeyFile(_) => "keyfile",
            Credential::VolumeKey(_) => "volume-key",
        }
    }
}

/// Secrets are wiped from memory when the credential is dropped (every clone wipes its own copy).
impl Drop for Credential {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        match self {
            Credential::Password(s) | Credential::Recovery(s) => s.zeroize(),
            Credential::KeyFile(b) | Credential::VolumeKey(b) => b.zeroize(),
        }
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:***", self.kind())
    }
}

/// A key argument, optionally for a specific volume (`p2`, `whole` or the volume ID).
#[derive(Clone, Debug)]
pub struct Key {
    pub target: Option<String>,
    pub cred: Credential,
}

impl Key {
    /// Parses an argument like `password:secret`, `p2=recovery:123456-…`, `bek:/path/X.BEK`,
    /// `keyfile:/path`, `key:<hex>`. Files are read immediately.
    pub fn parse(spec: &str) -> std::result::Result<Key, String> {
        let (target, rest) = match spec.split_once('=') {
            Some((t, r)) if !t.contains(':') && !t.is_empty() => (Some(t.trim().to_string()), r),
            _ => (None, spec),
        };
        let (kind, value) = rest.split_once(':').ok_or_else(|| {
            "Specify the key as KIND:VALUE, e.g. password:…, recovery:…, bek:FILE, keyfile:FILE, key:HEX".to_string()
        })?;
        let file = |p: &str| std::fs::read(p).map_err(|e| format!("Key file {p}: {e}"));
        let cred = match kind.trim().to_ascii_lowercase().as_str() {
            "password" | "passwort" | "pw" => Credential::Password(value.to_string()),
            "recovery" | "recovery-key" | "wiederherstellung" => {
                if bitlocker::recovery_hash(value).is_none() {
                    return Err(
                        "Recovery key: 48 digits in eight groups (each divisible by 11)".into(),
                    );
                }
                Credential::Recovery(value.trim().to_string())
            }
            "bek" | "startup-key" | "keyfile" | "schluesseldatei" => {
                Credential::KeyFile(file(value)?)
            }
            "key" | "fvek" | "master-key" | "volume-key" => Credential::VolumeKey(
                hex_decode(value.trim()).ok_or("Specify the key as a hex string")?,
            ),
            // The argument itself does not appear in the message: if the kind is missing, part
            // of the key stands before the first colon (`--unlock Secret:word`).
            _ => {
                return Err(
                    "unknown kind of key; allowed are password, recovery, bek, keyfile, key".into(),
                );
            }
        };
        Ok(Key { target, cred })
    }
}

/// Display name of a protector or key kind (`password` → `Password`, …).
pub fn kind_label(kind: &str) -> String {
    let (head, rest) = kind.split_once(' ').unwrap_or((kind, ""));
    let l = match head {
        "password" => "Password",
        "recovery" => "Recovery key",
        "keyfile" => "Key file",
        "startup-key" => "Startup key (.BEK)",
        "volume-key" => "Volume key",
        "clear-key" => "suspended protection (no key)",
        "tpm" => "TPM",
        "tpm-pin" => "TPM + PIN",
        o => o,
    };
    if rest.is_empty() {
        l.to_string()
    } else {
        format!("{l} {rest}")
    }
}

/// All spellings of the key kind that [`Key::parse`] accepts.
const KINDS: [&str; 14] = [
    "password",
    "passwort",
    "pw",
    "recovery",
    "recovery-key",
    "wiederherstellung",
    "bek",
    "startup-key",
    "keyfile",
    "schluesseldatei",
    "key",
    "fvek",
    "master-key",
    "volume-key",
];

/// Replaces the value of a key argument for output: `p2=password:***`.
pub fn mask(spec: &str) -> String {
    match spec.split_once(':') {
        // Only a known kind (with or without target) is not a secret; otherwise part of the key
        // may already stand before the colon.
        Some((head, _)) if is_kind(head.rsplit('=').next().unwrap_or(head)) => {
            format!("{head}:***")
        }
        _ => "***".into(),
    }
}

fn is_kind(kind: &str) -> bool {
    KINDS.contains(&kind.trim().to_ascii_lowercase().as_str())
}

/// All key arguments of a run.
#[derive(Clone, Debug, Default)]
pub struct Keys(pub Vec<Key>);

impl Keys {
    pub fn parse_all<S: AsRef<str>>(specs: &[S]) -> std::result::Result<Keys, String> {
        specs
            .iter()
            .map(|s| Key::parse(s.as_ref()))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map(Keys)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Arguments for a volume: all without target and all with a matching target.
    fn for_volume(&self, location: &str, id: Option<&str>) -> Vec<&Credential> {
        self.0
            .iter()
            .filter(|k| match &k.target {
                None => true,
                Some(t) => {
                    t.eq_ignore_ascii_case(location)
                        || id.is_some_and(|i| t.eq_ignore_ascii_case(i))
                }
            })
            .map(|k| &k.cred)
            .collect()
    }
}

/// A detected encrypted volume.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct EncryptedVolume {
    /// `bitlocker`, `luks1`, `luks2`, `corestorage`.
    pub scheme: String,
    /// Display name, e.g. `BitLocker`.
    pub name: String,
    /// `p1`, `p2`, … or `whole` (without partition table).
    pub location: String,
    /// For humans: `Partition 1` or `whole device`.
    pub label: String,
    pub start: u64,
    pub len: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cipher: Option<String>,
    /// Present protector kinds: `password`, `recovery`, `startup-key`, `tpm`, `tpm-pin`, `clear-key`.
    pub protectors: Vec<String>,
    /// BitLocker volume GUID or LUKS UUID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Can FLOW decrypt this scheme?
    pub supported: bool,
    pub unlocked: bool,
    /// What it was unlocked with (`password`, `recovery`, `keyfile`, `volume-key`, `clear-key`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlocked_with: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Caveat about the decryption, e.g. a LUKS2 re-encryption in progress (only the first data
    /// segment is decrypted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scheme {
    BitLocker,
    Luks1,
    Luks2,
    CoreStorage,
}

impl Scheme {
    pub fn id(self) -> &'static str {
        match self {
            Scheme::BitLocker => "bitlocker",
            Scheme::Luks1 => "luks1",
            Scheme::Luks2 => "luks2",
            Scheme::CoreStorage => "corestorage",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Scheme::BitLocker => "BitLocker",
            Scheme::Luks1 => "LUKS1",
            Scheme::Luks2 => "LUKS2",
            Scheme::CoreStorage => "Apple CoreStorage (FileVault)",
        }
    }
    pub fn supported(self) -> bool {
        self != Scheme::CoreStorage
    }
}

/// Detects an encrypted volume at the start of `dev` (signatures).
pub fn detect(dev: &dyn BlockDevice) -> Option<Scheme> {
    let n = dev.size().min(1024) as usize;
    let mut head = vec![0u8; n];
    dev.read_exact_at(0, &mut head).ok()?;
    if bitlocker::detect(&head) {
        return Some(Scheme::BitLocker);
    }
    match luks::detect(&head) {
        Some(2) => return Some(Scheme::Luks2),
        Some(_) => return Some(Scheme::Luks1),
        None => {}
    }
    if head.get(88..90) == Some(b"CS") && crate::container::util::le16(&head, 0x10) == Some(1) {
        return Some(Scheme::CoreStorage);
    }
    None
}

/// Like [`detect`], additionally by partition type.
fn detect_partition(dev: &dyn BlockDevice, p: &Partition) -> Option<Scheme> {
    detect(dev).or(match p.type_guid.as_deref() {
        Some(partition::GUID_CORESTORAGE) => Some(Scheme::CoreStorage),
        _ => None,
    })
}

fn describe(dev: &dyn BlockDevice, scheme: Scheme, v: &mut EncryptedVolume) {
    match scheme {
        Scheme::BitLocker => match bitlocker::Meta::read(dev) {
            Ok(m) => m.describe(v),
            Err(e) => v.error = Some(e.to_string()),
        },
        Scheme::Luks1 | Scheme::Luks2 => match luks::Header::read(dev) {
            Ok(h) => h.describe(v),
            Err(e) => v.error = Some(e.to_string()),
        },
        Scheme::CoreStorage => {
            v.error = Some(
                "CoreStorage (FileVault before APFS) is not decrypted; use a decrypted image"
                    .into(),
            );
        }
    }
}

/// Unlocks a volume with the matching arguments from `keys`. Returns the decrypted device
/// or the reason (`Encrypted`: no key given, `KeyRejected`: none matches).
pub fn unlock(
    dev: Arc<dyn BlockDevice>,
    scheme: Scheme,
    keys: &Keys,
    v: &mut EncryptedVolume,
) -> Result<Arc<dyn BlockDevice>> {
    let creds = keys.for_volume(&v.location, v.id.as_deref());
    let r = match scheme {
        Scheme::BitLocker => bitlocker::open(dev, &creds, &v.label),
        Scheme::Luks1 | Scheme::Luks2 => luks::open(dev, &creds, &v.label),
        Scheme::CoreStorage => Err(ImageError::Encrypted(format!(
            "Apple CoreStorage (FileVault) in {}; use a decrypted image",
            v.label
        ))),
    };
    match r {
        Ok((d, kind)) => {
            v.unlocked = true;
            v.unlocked_with = Some(kind.into());
            v.error = None;
            Ok(d)
        }
        Err(e) => {
            v.error = Some(e.to_string());
            Err(e)
        }
    }
}

fn volume(
    scheme: Scheme,
    location: String,
    label: String,
    start: u64,
    len: u64,
) -> EncryptedVolume {
    EncryptedVolume {
        scheme: scheme.id().into(),
        name: scheme.name().into(),
        location,
        label,
        start,
        len,
        supported: scheme.supported(),
        ..EncryptedVolume::default()
    }
}

/// Result of [`scan`] per encrypted volume: description and – if unlocked – the
/// decrypted device.
pub struct Found {
    pub volume: EncryptedVolume,
    pub device: Option<Arc<dyn BlockDevice>>,
}

/// Searches encrypted volumes (whole device or per partition) and unlocks them with
/// `keys` where possible. Errors while unlocking are in `volume.error`.
pub fn scan(dev: &Arc<dyn BlockDevice>, keys: &Keys) -> Result<Vec<Found>> {
    let mut out = Vec::new();
    let mut probe = |d: Arc<dyn BlockDevice>, scheme: Scheme, mut v: EncryptedVolume| {
        describe(d.as_ref(), scheme, &mut v);
        let device = if v.supported {
            unlock(d, scheme, keys, &mut v).ok()
        } else {
            None
        };
        out.push(Found { volume: v, device });
    };
    if let Some(s) = detect(dev.as_ref()) {
        probe(
            dev.clone(),
            s,
            volume(s, "whole".into(), "whole device".into(), 0, dev.size()),
        );
        return Ok(out);
    }
    if let Some((_, parts)) = partition::read_table(dev.as_ref())? {
        for p in parts {
            let slice: Arc<dyn BlockDevice> =
                Arc::new(SliceDevice::new(dev.clone(), p.start, p.len));
            if let Some(s) = detect_partition(slice.as_ref(), &p) {
                probe(
                    slice,
                    s,
                    volume(
                        s,
                        format!("p{}", p.index),
                        format!("Partition {}", p.index),
                        p.start,
                        p.len,
                    ),
                );
            }
        }
    }
    Ok(out)
}

/// Encrypted volumes of an image (file or folder) with unlock status; images without a
/// block stream (folders, archives, backups) have none.
pub fn scan_image(path: &std::path::Path, keys: &Keys) -> Result<Vec<EncryptedVolume>> {
    match crate::open_container(path)? {
        crate::Container::Block { device, .. } => {
            Ok(scan(&device, keys)?.into_iter().map(|f| f.volume).collect())
        }
        crate::Container::Files(_) => Ok(Vec::new()),
    }
}

/// Checks a volume before the file system: if it is encrypted, it is unlocked with `keys`.
/// `Ok((device, Some(description)))` for unlocked, `Ok((dev, None))` for unencrypted
/// volumes. LVM, MD-RAID and LDM are assembled afterwards by [`crate::volmgr`] (ADR 0026).
/// Location (`location`, e.g. `whole`, `p2`, `p2/vg0-root`), description (`label`) and start offset
/// on the image also for nested volumes (ADR 0026).
pub(crate) fn prepare_at(
    dev: Arc<dyn BlockDevice>,
    p: Option<&Partition>,
    location: String,
    label: String,
    start: u64,
    keys: &Keys,
    found: &mut Vec<EncryptedVolume>,
) -> Result<Arc<dyn BlockDevice>> {
    let scheme = match p {
        Some(p) => detect_partition(dev.as_ref(), p),
        None => detect(dev.as_ref()),
    };
    let Some(scheme) = scheme else {
        partition::check_volume(dev.as_ref(), &label)?;
        return Ok(dev);
    };
    let mut v = volume(scheme, location, label, start, dev.size());
    describe(dev.as_ref(), scheme, &mut v);
    let r = unlock(dev, scheme, keys, &mut v);
    found.push(v);
    r
}

/// Whole device with decrypted volumes in their place (same partition table,
/// same size). For the "decrypted image" in the imager. Volumes not unlocked stay
/// encrypted; if a LUKS volume is smaller than its partition, zeros follow.
pub struct DecryptedDisk {
    base: Arc<dyn BlockDevice>,
    /// (start, length of the partition, decrypted device)
    parts: Vec<(u64, u64, Arc<dyn BlockDevice>)>,
}

impl DecryptedDisk {
    pub fn new(base: Arc<dyn BlockDevice>, found: &[Found]) -> DecryptedDisk {
        let mut parts: Vec<_> = found
            .iter()
            .filter_map(|f| f.device.clone().map(|d| (f.volume.start, f.volume.len, d)))
            .collect();
        parts.sort_by_key(|p| p.0);
        DecryptedDisk { base, parts }
    }

    /// Number of decrypted volumes.
    pub fn unlocked(&self) -> usize {
        self.parts.len()
    }
}

impl BlockDevice for DecryptedDisk {
    fn size(&self) -> u64 {
        self.base.size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let size = self.base.size();
        if offset >= size || buf.is_empty() {
            return Ok(0);
        }
        let want = buf.len().min((size - offset) as usize);
        let buf = &mut buf[..want];
        // Range inside a decrypted volume?
        for (start, len, dev) in &self.parts {
            let end = start.saturating_add(*len);
            if offset >= *start && offset < end {
                let n = want.min((end - offset) as usize);
                let rel = offset - start;
                let dsize = dev.size();
                let have = if rel < dsize {
                    (n as u64).min(dsize - rel) as usize
                } else {
                    0
                };
                if have > 0 {
                    dev.read_exact_at(rel, &mut buf[..have])?;
                }
                buf[have..n].fill(0);
                return Ok(n);
            }
            if offset < *start {
                // Read from the base only up to the start of the next volume.
                let n = want.min((start - offset) as usize);
                return self.base.read_at(offset, &mut buf[..n]);
            }
        }
        self.base.read_at(offset, buf)
    }
}

pub(crate) fn hex_decode(s: &str) -> Option<Vec<u8>> {
    // Digit by digit instead of via `&str` slices: non-ASCII characters must not lead to a panic at
    // a char boundary, and `from_str_radix` would let a sign (`+f`) through.
    let digits: Vec<u8> = s
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != ':')
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    if !digits.len().is_multiple_of(2) || digits.is_empty() {
        return None;
    }
    Some(
        digits
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| (p[0] << 4) | p[1])
            .collect(),
    )
}

#[cfg(test)]
pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Base64 (standard alphabet, with or without `=`), for LUKS2 JSON.
pub(crate) fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    #[test]
    fn unknown_kind_is_never_echoed() {
        // Kind forgotten, the password contains a colon: none of it may appear.
        let err = Key::parse("Geheim:wort").unwrap_err();
        assert!(!err.contains("Geheim") && !err.contains("wort"), "{err}");
        assert_eq!(mask("Geheim:wort"), "***");
        assert_eq!(mask("p2=Geheim:wort"), "***");
        assert_eq!(mask("password:geheim"), "password:***");
        assert_eq!(mask("p2=Recovery:123456"), "p2=Recovery:***");
        assert_eq!(mask("ohne-doppelpunkt"), "***");
        // Every accepted spelling also counts as a kind when masking.
        for kind in KINDS {
            let known =
                !matches!(Key::parse(&format!("{kind}:00")), Err(e) if e.starts_with("unknown"));
            assert!(known, "{kind}");
        }
    }

    #[test]
    fn parse_and_mask() {
        let k = Key::parse("p2=password:a:b=c").unwrap();
        assert_eq!(k.target.as_deref(), Some("p2"));
        assert!(matches!(&k.cred, Credential::Password(p) if p == "a:b=c"));
        let k = Key::parse("password:x=y").unwrap();
        assert!(k.target.is_none());
        assert!(matches!(&k.cred, Credential::Password(p) if p == "x=y"));
        assert!(Key::parse("recovery:123").is_err());
        assert!(matches!(
            &Key::parse("key:00ff10").unwrap().cred,
            Credential::VolumeKey(v) if *v == vec![0, 255, 16]
        ));
        assert_eq!(mask("p2=password:geheim"), "p2=password:***");
        assert_eq!(
            format!("{:?}", k_dbg()),
            "Key { target: None, cred: password:*** }"
        );
    }

    fn k_dbg() -> Key {
        Key::parse("password:geheim").unwrap()
    }

    #[test]
    fn hex_decode_rejects_non_hex() {
        assert_eq!(hex_decode("00 ff-1A:b2").unwrap(), [0x00, 0xff, 0x1a, 0xb2]);
        // Formerly: panic at the char boundary (`aäb`), or `+f` accepted as 0x0f.
        for bad in ["aäb", "ää", "+f", "0", "", "zz"] {
            assert_eq!(hex_decode(bad), None, "{bad:?}");
        }
        assert!(Key::parse("key:aäb").is_err());
    }

    #[test]
    fn base64() {
        assert_eq!(b64_decode("aGFsbG8=").unwrap(), b"hallo");
        assert_eq!(b64_decode("aGFsbG8").unwrap(), b"hallo");
    }

    #[test]
    fn decrypted_disk_overlays_partition() {
        // MBR with a BitLocker partition at sector 2048.
        let plain = {
            let mut p: Vec<u8> = (0..1u32 << 20).map(|i| (i % 253) as u8).collect();
            p[3..11].copy_from_slice(b"TESTFS  ");
            p[510] = 0x55;
            p[511] = 0xAA;
            p
        };
        let rk = "111111-222222-333333-444444-555555-666666-000011-000022";
        let vol = bitlocker::tests::build(&plain, "pw", rk, 0x8004);
        let start = 2048 * 512;
        let mut disk = vec![0u8; start + vol.len()];
        disk[446 + 4] = 0x07;
        disk[446 + 8..446 + 12].copy_from_slice(&2048u32.to_le_bytes());
        disk[446 + 12..446 + 16].copy_from_slice(&((vol.len() / 512) as u32).to_le_bytes());
        disk[510] = 0x55;
        disk[511] = 0xAA;
        disk[start..].copy_from_slice(&vol);
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(disk.clone()));
        let none = scan(&dev, &Keys::default()).unwrap();
        assert_eq!(none.len(), 1);
        assert_eq!(none[0].volume.location, "p1");
        assert!(!none[0].volume.unlocked);
        assert!(none[0].volume.protectors.contains(&"password".to_string()));
        let keys = Keys::parse_all(&["p1=password:pw"]).unwrap();
        let found = scan(&dev, &keys).unwrap();
        assert!(found[0].volume.unlocked);
        let view = DecryptedDisk::new(dev.clone(), &found);
        let mut all = vec![0u8; disk.len()];
        view.read_exact_at(0, &mut all).unwrap();
        assert_eq!(all[..start], disk[..start]);
        assert_eq!(&all[start + 3..start + 11], b"TESTFS  ");
        assert_eq!(
            all[start + 100_000..start + 100_100],
            plain[100_000..100_100]
        );
        // Wrong target: no key for p1.
        let keys = Keys::parse_all(&["p2=password:pw"]).unwrap();
        assert!(!scan(&dev, &keys).unwrap()[0].volume.unlocked);
    }
}
