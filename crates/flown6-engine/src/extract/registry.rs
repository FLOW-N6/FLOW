//! registry extractor (ADR 0039): keys or values of a registry hive ([`crate::registry`]),
//! selected via `source.key` – a glob over the key path with `/` as separator (like
//! `path_glob`, case-insensitive), e.g. `Microsoft/Windows/CurrentVersion/{Run,RunOnce}`.
//! `CurrentControlSet` stands for the ControlSet from `Select\Current`.
//!
//! `source.rows: values` (default): one row per value with `key` (path with `\`), `key_name`,
//! `parent` (name of the parent key), `last_written` (FILETIME of the key), `name`
//! (value name, default value `(default)`), `type` (`REG_SZ` …), `data` (text, number, list or bytes),
//! for binary values up to 4 KiB `data_u32[i]`/`data_u64[i]` (number at byte offset 4·i, little
//! endian), up to 64 KiB `pidl_path`, `utf16z`, `pidl_after_text` (shell item list/text, see
//! [`binary_helpers`]); in keys with `MRUListEx`/`MRUList` per value `mru_rank` (0 = most recent).
//! `source.rows: keys`: one row per key with `key`, `key_name`, `parent`,
//! `last_written`, `class`, `values.<name>` and `value_names`; for a SAM account
//! (`SAM\Domains\Account\Users\<RID>` with values `F` and `V`) additionally `sam.*`: `username`,
//! `full_name`, `comment` (from `V`), `last_login`, `password_last_set`, `account_expires`,
//! `last_failed_login` (FILETIME), `rid`, `flags`, `failed_count`, `logon_count` (from `F`),
//! `microsoft_account` (from `InternetUserName`, UTF-16).
//!
//! If the hive was not written cleanly (sequence numbers differ), the
//! transaction logs next to it (`<hive>.LOG1`, `.LOG2`) are replayed ([`crate::registry::recover`]).
//!
//! `source_ref`: `<key>` or `<key>:<value>`.

use super::shared::Parsed;
use super::{Emit, ExtractCtx, ExtractError, Extractor, Row, read_all};
use crate::registry::{Damage, Hive, RegData, RegKey, RegValue, type_name};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_catalog::glob::Glob;
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use std::sync::{Arc, OnceLock};

pub struct RegistryExtractor;

/// Largest hive (and transaction log) that is read: hives are loaded whole, so the in-memory
/// limit of [`read_all`] applies (a larger value here only produced a misleading limit in errors).
const MAX_HIVE: u64 = super::MAX_IN_MEMORY;
const MAX_HELPER: usize = 4096;
const MAX_PIDL: usize = 64 << 10;

fn data(v: &RegValue) -> Value {
    match &v.data {
        RegData::Text(t) => Value::Text(t.clone()),
        RegData::Multi(m) => Value::List(m.iter().cloned().map(Value::Text).collect()),
        RegData::Int(i) => Value::Int(*i),
        RegData::Bytes(b) => Value::Bytes(b.clone()),
    }
}

fn words(b: &[u8], w: usize) -> Value {
    let n = if b.len() >= w {
        (b.len() - w) / 4 + 1
    } else {
        0
    };
    Value::List(
        (0..n)
            .map(|i| {
                let s = &b[4 * i..4 * i + w];
                Value::Int(if w == 4 {
                    i64::from(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
                } else {
                    i64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
                })
            })
            .collect(),
    )
}

fn le(b: &[u8], off: usize, n: usize) -> Option<i64> {
    let s = b.get(off..off + n)?;
    let mut a = [0u8; 8];
    a[..n].copy_from_slice(s);
    Some(i64::from_le_bytes(a))
}

/// SAM account from the values `F` (fixed structure) and `V` (table of offset/length from 0x0C, data
/// from 0xCC, UTF-16LE). Format according to the public description of the SAM hive (incl. libyal).
fn sam_account(k: &RegKey) -> Option<Value> {
    if !k
        .path
        .to_lowercase()
        .contains("sam\\domains\\account\\users\\")
        || k.name.len() != 8
        || !k.name.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let raw = |n: &str| {
        k.values
            .iter()
            .find(|v| v.name.eq_ignore_ascii_case(n))
            .map(|v| v.raw.as_slice())
    };
    let mut m = IndexMap::new();
    if let Some(v) = raw("V") {
        for (name, at) in [("username", 0x0C), ("full_name", 0x18), ("comment", 0x24)] {
            let off = le(v, at, 4).unwrap_or(0) as usize + 0xCC;
            let len = le(v, at + 4, 4).unwrap_or(0) as usize;
            let t = v
                .get(off..off.saturating_add(len))
                .filter(|_| len > 0 && len.is_multiple_of(2))
                .map(crate::bytes::utf16le);
            m.insert(name.to_string(), t.map_or(Value::Null, Value::Text));
        }
    }
    if let Some(f) = raw("F").filter(|f| f.len() >= 0x44) {
        for (name, at, n) in [
            ("last_login", 0x08, 8),
            ("password_last_set", 0x18, 8),
            ("account_expires", 0x20, 8),
            ("last_failed_login", 0x28, 8),
            ("rid", 0x30, 4),
            ("flags", 0x38, 2),
            ("failed_count", 0x40, 2),
            ("logon_count", 0x42, 2),
        ] {
            // 0x7FFF… = "never" (e.g. account does not expire).
            let v = le(f, at, n).filter(|&x| x != i64::MAX);
            m.insert(name.to_string(), v.map_or(Value::Null, Value::Int));
        }
    }
    // Linked Microsoft account (Windows 8+): REG_BINARY with UTF-16LE text.
    if let Some(b) = raw("InternetUserName").filter(|b| b.len() >= 2) {
        m.insert(
            "microsoft_account".to_string(),
            Value::Text(crate::bytes::utf16le_z(b)),
        );
    }
    (!m.is_empty()).then_some(Value::Map(m))
}

/// Rank per value name from `MRUListEx` (u32 list, 0xFFFFFFFF = end) or `MRUList` (letters):
/// 0 = most recently used.
fn mru_ranks(k: &RegKey) -> std::collections::HashMap<String, i64> {
    let mut out = std::collections::HashMap::new();
    for v in &k.values {
        if v.name.eq_ignore_ascii_case("MRUListEx") {
            for (r, c) in v.raw.as_chunks::<4>().0.iter().enumerate() {
                let n = u32::from_le_bytes(*c);
                if n == u32::MAX {
                    break;
                }
                out.insert(n.to_string(), r as i64);
            }
        } else if v.name.eq_ignore_ascii_case("MRUList")
            && let RegData::Text(t) = &v.data
        {
            for (r, c) in t.chars().enumerate() {
                out.insert(c.to_lowercase().to_string(), r as i64);
            }
        }
    }
    out
}

/// Helpers for binary values: `utf16z` (leading null-terminated UTF-16LE text, e.g. program name in
/// `LastVisitedPidlMRU`), `pidl_path` (path if the value is a shell item list) and
/// `pidl_after_text` (shell item list after the text).
fn binary_helpers(b: &[u8], m: &mut IndexMap<String, Value>) {
    if let Some(p) = crate::shellbags::pidl_path(b) {
        m.insert("pidl_path".to_string(), Value::Text(p));
    }
    let end = b.as_chunks::<2>().0.iter().position(|c| *c == [0, 0]);
    if let Some(end) = end.filter(|&e| e > 0) {
        let t = crate::bytes::utf16le(&b[..2 * end]);
        if !t.chars().any(|c| c.is_control() || c == '\u{FFFD}') {
            if let Some(p) = crate::shellbags::pidl_path(&b[2 * end + 2..]) {
                m.insert("pidl_after_text".to_string(), Value::Text(p));
            }
            m.insert("utf16z".to_string(), Value::Text(t));
        }
    }
}

fn key_fields(k: &RegKey, m: &mut IndexMap<String, Value>) {
    m.insert("key".to_string(), Value::Text(k.path.clone()));
    m.insert("key_name".to_string(), Value::Text(k.name.clone()));
    let parent = k.path.rsplit('\\').nth(1).unwrap_or("").to_string();
    m.insert("parent".to_string(), Value::Text(parent));
    m.insert(
        "last_written".to_string(),
        Value::Int(k.last_written as i64),
    );
}

fn value_name(v: &RegValue) -> String {
    if v.name.is_empty() {
        "(default)".to_string()
    } else {
        v.name.clone()
    }
}

/// Reads `<hive>.LOG1`/`.LOG2` from the image (case-insensitive) and replays them.
pub(crate) fn with_logs(primary: &[u8], ctx: &ExtractCtx<'_>) -> Option<Vec<u8>> {
    use std::io::Read;
    let path = &ctx.entry.path;
    let mut logs = Vec::new();
    // Search only the hive's directory (the entries are sorted), not all entries of the
    // image with a lower-case copy each – that ran per description and hive.
    let dir = path.rfind('/').map_or("", |i| &path[..=i]);
    for ext in ["LOG1", "LOG2"] {
        let want = format!("{path}.{ext}").to_lowercase();
        let Some(e) = super::entries_under(ctx.image, dir)
            .find(|e| !e.path[dir.len()..].contains('/') && e.path.to_lowercase() == want)
        else {
            continue;
        };
        if e.size > MAX_HIVE {
            continue;
        }
        let mut v = Vec::new();
        // The size from the file system can be wrong: never read more than the limit.
        if let Ok(r) = ctx.image.open(&e.path)
            && r.take(MAX_HIVE).read_to_end(&mut v).is_ok()
        {
            logs.push(v);
        }
    }
    let refs: Vec<&[u8]> = logs.iter().map(Vec::as_slice).collect();
    let rec = crate::registry::recover_checked(primary, &refs);
    // A sequence gap stops the replay: the hive is read in the state before it, and the run
    // report says so (`run.json` › notes of the file).
    if rec.result.is_none() && rec.warnings.is_empty() {
        ctx.report.borrow_mut().note(format!(
            "{path}: hive not written cleanly and no usable transaction log (.LOG1, .LOG2); its last changes may be missing"
        ));
    }
    for w in rec.warnings {
        ctx.report.borrow_mut().note(format!("{path}: {w}"));
    }
    rec.result.map(|(r, _)| r)
}

/// A hive as read, for all descriptions of the same file (registry, shimcache, shellbags):
/// it is read, checked for zeros and – if not written cleanly – replayed with the transaction logs
/// next to it (`.LOG1`, `.LOG2`) once per file ([`super::shared`]).
pub(crate) enum LoadedHive {
    /// Empty (e.g. deleted file without content) or only zeros (content no longer there).
    Empty,
    NotRegf,
    Hive {
        /// The hive as it is read (with replayed logs, if there were any).
        bytes: Vec<u8>,
        control_set: OnceLock<Option<u32>>,
    },
}

impl LoadedHive {
    /// The hive; `None`: nothing to read. `kind` appears in the error if it is not a hive.
    pub(crate) fn hive(&self, kind: &'static str) -> Result<Option<Hive<'_>>, ExtractError> {
        match self {
            LoadedHive::Empty => Ok(None),
            LoadedHive::NotRegf => Err(ExtractError::format(kind, "not a regf hive")),
            LoadedHive::Hive { bytes, .. } => Hive::open(bytes)
                .map(Some)
                .ok_or_else(|| ExtractError::format(kind, "not a regf hive")),
        }
    }

    /// Like [`Hive::current_control_set`], determined once per file.
    fn current_control_set(&self) -> Option<u32> {
        match self {
            LoadedHive::Hive { bytes, control_set } => {
                *control_set.get_or_init(|| Hive::open(bytes)?.current_control_set())
            }
            _ => None,
        }
    }
}

/// Reads the job's hive, shared with the other jobs of the same file. `kind` appears
/// in read errors (which are not shared: every job reports its own).
pub(crate) fn load(
    file: &mut dyn ReadSeek,
    ctx: &ExtractCtx<'_>,
    kind: &'static str,
) -> Result<Arc<LoadedHive>, ExtractError> {
    let read = |file: &mut dyn ReadSeek| -> Result<LoadedHive, ExtractError> {
        let bytes = read_all(file, kind, ctx.entry.size)?;
        if bytes.iter().all(|&b| b == 0) {
            return Ok(LoadedHive::Empty);
        }
        let Some(first) = Hive::open(&bytes) else {
            return Ok(LoadedHive::NotRegf);
        };
        // Hive not written cleanly: replay the transaction logs next to it.
        let recovered = if first.dirty {
            with_logs(&bytes, ctx).filter(|r| Hive::open(r).is_some())
        } else {
            None
        };
        Ok(LoadedHive::Hive {
            bytes: recovered.unwrap_or(bytes),
            control_set: OnceLock::new(),
        })
    };
    if let Some(cache) = ctx.shared
        && let Some(hive) = cache.get(&ctx.entry.path, "", |room| {
            let hive = read(file)?;
            let size = match &hive {
                LoadedHive::Hive { bytes, .. } => bytes.len() as u64,
                _ => 0,
            };
            // No room: the hive serves only this job; the others read for themselves.
            Ok::<_, ExtractError>(if room.grow(size) {
                Parsed::Share(hive)
            } else {
                Parsed::DeclineWith(hive)
            })
        })?
    {
        return Ok(hive);
    }
    Ok(Arc::new(read(file)?))
}

/// Notes what a walk through the hive could not read.
pub(crate) fn note_damage(ctx: &ExtractCtx<'_>, d: Damage) {
    if d != Damage::default() {
        ctx.report.borrow_mut().note(format!(
            "registry: {} key(s) and {} value(s) not readable (hive damaged), they are missing",
            d.keys, d.values
        ));
    }
}

/// Expand `{a,b}` groups (not nested), also across `/`; at most 256.
fn expand(p: &str) -> Vec<String> {
    let Some(open) = p.find('{') else {
        return vec![p.to_string()];
    };
    let Some(close) = p[open..].find('}').map(|i| open + i) else {
        return vec![p.to_string()];
    };
    let mut out = Vec::new();
    for rest in expand(&p[close + 1..]) {
        for alt in p[open + 1..close].split(',') {
            if out.len() < 256 {
                out.push(format!("{}{alt}{rest}", &p[..open]).replace("//", "/"));
            }
        }
    }
    out
}

/// Key path for the glob: `/` as separator, lower case, `/` in names replaced.
fn glob_path(path: &str) -> String {
    path.split('\\')
        .map(|s| s.replace('/', "\u{2215}"))
        .collect::<Vec<_>>()
        .join("/")
        .to_lowercase()
}

impl Extractor for RegistryExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        if ctx.entry.size > MAX_HIVE {
            return Err(ExtractError::TooLarge {
                kind: "registry",
                size: ctx.entry.size,
                limit: MAX_HIVE,
            });
        }
        let pattern = spec
            .key
            .as_deref()
            .ok_or_else(|| ExtractError::format("registry", "source.key missing"))?;
        let per_key = match spec.rows.as_deref() {
            None | Some("values") => false,
            Some("keys") => true,
            Some(o) => return Err(ExtractError::format("registry", format!("rows: {o}"))),
        };
        let loaded = load(file, ctx, "registry")?;
        let Some(hive) = loaded.hive("registry")? else {
            return Ok(());
        };
        let mut pat = pattern.to_lowercase();
        if pat.contains("currentcontrolset") {
            let n = loaded.current_control_set().unwrap_or(1);
            pat = pat.replace("currentcontrolset", &format!("controlset{n:03}"));
        }
        // `{…}` may also contain `/` here (`{,Wow6432Node/}Microsoft/…`): expand it ourselves.
        let globs = expand(&pat)
            .into_iter()
            .map(|p| Glob::new(p.trim_matches('/')))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| ExtractError::format("registry", e.to_string()))?;
        let mut result = Ok(());
        let mut i = 0usize;
        // After an error while passing rows on, no further key is read.
        let failed = std::cell::Cell::new(false);
        // Read values only for the keys that the pattern matches.
        let mut want = |path: &str| {
            let gp = glob_path(path);
            !failed.get() && globs.iter().any(|g| g.matches_exact(&gp))
        };
        let damage = hive.walk_where(&mut want, &mut |k| {
            if result.is_err() {
                failed.set(true);
                return;
            }
            if per_key {
                let mut m = IndexMap::new();
                key_fields(k, &mut m);
                m.insert(
                    "class".to_string(),
                    k.class_name.clone().map_or(Value::Null, Value::Text),
                );
                let vals: IndexMap<String, Value> =
                    k.values.iter().map(|v| (value_name(v), data(v))).collect();
                m.insert(
                    "value_names".to_string(),
                    Value::List(vals.keys().cloned().map(Value::Text).collect()),
                );
                m.insert("values".to_string(), Value::Map(vals));
                if let Some(sam) = sam_account(k) {
                    m.insert("sam".to_string(), sam);
                }
                result = emit(Row {
                    source_ref: k.path.clone(),
                    node: Value::Map(m),
                    key: None,
                    index: Some(i),
                });
                i += 1;
                return;
            }
            let rank = mru_ranks(k);
            for v in &k.values {
                let mut m = IndexMap::new();
                key_fields(k, &mut m);
                let name = value_name(v);
                m.insert("name".to_string(), Value::Text(name.clone()));
                m.insert("type".to_string(), Value::Text(type_name(v.ty).to_string()));
                m.insert("data".to_string(), data(v));
                if matches!(v.data, RegData::Bytes(_)) {
                    if v.raw.len() <= MAX_HELPER {
                        m.insert("data_u32".to_string(), words(&v.raw, 4));
                        m.insert("data_u64".to_string(), words(&v.raw, 8));
                    }
                    // Shell item lists with property stores grow to several KiB.
                    if v.raw.len() <= MAX_PIDL {
                        binary_helpers(&v.raw, &mut m);
                    }
                }
                if let Some(r) = rank.get(&name.to_lowercase()) {
                    m.insert("mru_rank".to_string(), Value::Int(*r));
                }
                if result.is_ok() {
                    result = emit(Row {
                        source_ref: format!("{}:{name}", k.path),
                        node: Value::Map(m),
                        key: None,
                        index: Some(i),
                    });
                }
                i += 1;
            }
        });
        note_damage(ctx, damage);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        let b: Vec<u8> = (0u8..16).collect();
        let Value::List(l) = words(&b, 8) else {
            panic!()
        };
        assert_eq!(l.len(), 3);
        assert_eq!(
            l[1],
            Value::Int(i64::from_le_bytes([4, 5, 6, 7, 8, 9, 10, 11]))
        );
        assert_eq!(glob_path("Software\\A/B\\C"), "software/a\u{2215}b/c");
        assert_eq!(
            expand("{,Software/}Microsoft/{Run,RunOnce}"),
            vec![
                "Microsoft/Run",
                "Software/Microsoft/Run",
                "Microsoft/RunOnce",
                "Software/Microsoft/RunOnce"
            ]
        );
    }
}
