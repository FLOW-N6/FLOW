//! Archives as [`ImageSource`]: tar, tar.gz/tgz and zip (e.g. full file system dumps).
//!
//! * tar: entries are indexed once (offset and length of the data in the file);
//!   reading is done directly from the archive file.
//! * tar.gz: decompressed once into an anonymous temp file, then like tar.
//! * zip: stored entries are read directly from the file, compressed ones (Deflate, LZMA) are
//!   unpacked into memory (up to 64 MiB) or into a temp file when opened. Other methods
//!   (Deflate64, bzip2, Zstandard, …) are listed with a warning and cannot be opened. If the
//!   central directory is damaged or missing, the entries are recovered from their local
//!   headers ([`super::zipscan`]).
//!
//! Paths are normalised with [`crate::normalize_path`] (a leading `/` is dropped and counted).
//! Entries whose name climbs out of the archive (`..`), symbolic links whose target is absolute
//! or climbs out of the archive and hard links whose target is not in the archive are kept under
//! [`crate::UNSAFE_DIR`] (`[unsafe]/…`, see [`crate::unsafe_path`]) with a counted note; a link
//! there holds its target as content (ADR 0065 addendum 2026-11-27). Other symbolic links,
//! directories and devices are left out, as for file systems. `image_hash` is the SHA-256 of
//! the archive file.

use crate::container::util::{FileRange, SharedBytes, hash_files, pread};
use crate::fs::util::{Run, RunReader};
use crate::{Entry, ImageError, ImageSource, ReadSeek, Result, normalize_path, unsafe_path};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Where the (uncompressed) archive data comes from.
pub(crate) enum Backing {
    Path(PathBuf),
    /// Anonymous temp file (removed by the system when closed).
    Temp(File),
}

impl Backing {
    pub(crate) fn file(&self) -> io::Result<File> {
        match self {
            Backing::Path(p) => File::open(p),
            Backing::Temp(f) => f.try_clone(),
        }
    }
}

/// Decompresses a gzip or zlib stream completely into an anonymous temp file. Only used for the
/// exhibit itself (top-level `.gz`/`.tar.gz`, ADB backup): its size does not count against the
/// run's temp budget, but the temp folder's free-space reserve applies (a decompression bomb
/// stops there instead of filling the disk, [`flown6_guard::temp`]).
///
/// A truncated or damaged stream (interrupted copy) keeps what was unpacked up to that point,
/// with a note as the second value (ADR 0065); an error only if nothing could be unpacked.
pub(crate) fn decompress_to_temp(mut r: impl Read) -> Result<(File, Option<String>)> {
    let lease = flown6_guard::temp::container_lease();
    let mut tmp = tempfile::tempfile()?;
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    let mut note = None;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if done == 0 => return Err(ImageError::corrupt("gzip/zlib", e.to_string())),
            Err(e) => {
                note = Some(format!(
                    "compressed data truncated or damaged ({e}): only the first {done} bytes unpacked, the rest is missing"
                ));
                break;
            }
        };
        lease.take(n as u64).map_err(io::Error::from)?;
        tmp.write_all(&buf[..n])?;
        done += n as u64;
    }
    tmp.flush()?;
    tmp.seek(SeekFrom::Start(0))?;
    Ok((tmp, note))
}

/// State name (ADR 0026/0064) of the `n`-th copy (1 = first in the container) of a path that
/// occurs more than once in an archive: `[deleted]/copy-<n>/<path>`.
pub(crate) fn copy_state(n: usize) -> String {
    format!("copy-{n}")
}

/// Keeps every copy of a path that occurs more than once in a container (tar appended to,
/// zip/AFF4-L/AD1 with duplicate names, iTunes backup paths that map to the same device path).
///
/// `pairs` is in container order. The effective copy keeps the path (the last one if
/// `last_wins`, as when unpacking a tar or zip; otherwise the first); every other copy is moved to
/// `[deleted]/copy-<n>/<path>` with state `copy-<n>` (`n` = occurrence in the container, 1 =
/// first), so the viewer and the imager stack them as versions of the path (ADR 0064). Afterwards
/// `pairs` is sorted by path and free of duplicates. Returns a note for the run report.
pub(crate) fn keep_duplicates<T>(
    pairs: &mut Vec<(Entry, T)>,
    what: &str,
    last_wins: bool,
) -> Option<String> {
    // Stable: equal paths keep their container order.
    pairs.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    let mut moved = 0usize;
    let mut first: Option<String> = None;
    let mut i = 0;
    while i < pairs.len() {
        let mut j = i + 1;
        while j < pairs.len() && pairs[j].0.path == pairs[i].0.path {
            j += 1;
        }
        if j - i > 1 {
            let keep = if last_wins { j - 1 } else { i };
            first.get_or_insert_with(|| pairs[i].0.path.clone());
            for (n, k) in (i..j).enumerate() {
                if k == keep {
                    continue;
                }
                let state = copy_state(n + 1);
                let e = &mut pairs[k].0;
                e.path = crate::deleted_path(&state, &e.path);
                e.deleted = Some(state);
                moved += 1;
            }
        }
        i = j;
    }
    if moved == 0 {
        return None;
    }
    pairs.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    // A renamed copy could meet a path that already existed under `[deleted]/copy-<n>/`
    // (only in a crafted container): the first one stays, so lookups stay unambiguous.
    let before = pairs.len();
    pairs.dedup_by(|a, b| a.0.path == b.0.path);
    let lost = before - pairs.len();
    let kept = if last_wins {
        "the last one"
    } else {
        "the first one"
    };
    let mut note = format!(
        "{what}: {moved} further cop{} of paths that occur more than once kept under \
         [deleted]/copy-<n>/ ({kept} stays at the path, shown as versions); first: {}",
        if moved == 1 { "y" } else { "ies" },
        first.unwrap_or_default()
    );
    if lost > 0 {
        note.push_str(&format!("; {lost} not listed (path collision)"));
    }
    Some(note)
}

/// Hash list in a zip container of FLOW's logical acquisition; its column `deleted` names the
/// state of the files that lie under FLOW's `[deleted]/<state>/`.
const FLOW_LIST: &str = "$FLOW/files.csv";
/// Largest hash list that is read for that.
const MAX_FLOW_LIST: u64 = 1 << 30;

/// Tells real files and folders called `[deleted]` in a zip from FLOW's own `[deleted]/<state>/`
/// ([`crate::versions::real_path`]). Only a container of FLOW has the latter, and its hash list
/// (read with `read`) says for which files; in every other archive the name is a real one.
///
/// The list also says which files are alternate data streams (set here) and names the empty folders
/// (returned; those the archive really holds, `has`).
fn read_flow_list(
    pairs: &mut [(Entry, usize)],
    read: impl FnOnce(usize) -> Option<Vec<u8>>,
    has: impl Fn(&str) -> bool,
) -> Vec<Entry> {
    let mut folders = Vec::new();
    let list = pairs
        .iter()
        .find(|(e, _)| e.path == FLOW_LIST)
        .map(|(_, i)| *i)
        .and_then(read);
    // path → (state, stored under an escaped name)
    let mut known: HashMap<String, (String, bool)> = HashMap::new();
    let mut streams: HashMap<String, String> = HashMap::new();
    if let Some(csv) = &list {
        let mut rows = csv_rows(csv);
        let head = rows.next().unwrap_or_default();
        let col = |n: &str| head.iter().position(|h| h == n);
        let (Some(path), Some(deleted)) = (col("path"), col("deleted")) else {
            return folders; // Not FLOW's list: change nothing on a guess.
        };
        let escaped = col("escaped_from_hex");
        let (stream, modified) = (col("stream"), col("modified_utc"));
        for r in rows {
            let get = |i: usize| r.get(i).cloned().unwrap_or_default();
            if stream.is_some() && get(path).ends_with('/') {
                if has(&get(path)) {
                    let mut e = Entry::new(get(path).trim_end_matches('/'), 0);
                    e.mtime = modified.and_then(|i| super::aff4::xsd_datetime(&get(i)));
                    folders.push(e);
                }
                continue;
            }
            if let Some(name) = stream.map(get).filter(|n| !n.is_empty()) {
                streams.insert(get(path), name);
            }
            if get(path).contains(crate::DELETED_DIR) {
                let esc = escaped.is_some_and(|i| !get(i).is_empty());
                known.insert(get(path), (get(deleted), esc));
            }
        }
    }
    for (e, _) in pairs {
        if let Some(name) = streams.remove(&e.path)
            && e.path.ends_with(&format!(":{name}"))
        {
            e.stream = Some(name);
        }
        if !e.path.contains(crate::DELETED_DIR) {
            continue;
        }
        let (state, esc) = known
            .get(&e.path)
            .map_or((None, false), |(s, x)| (Some(s.as_str()), *x));
        if let Some(p) = stored_real_path(&e.path, state.filter(|s| !s.is_empty()), esc) {
            e.path = p;
        }
    }
    crate::finalize_entries(folders)
}

/// Note for [`ImageSource::warnings`] about empty folders in a logical container.
pub(crate) fn empty_folders_note(folders: &[Entry], what: &str) -> Option<String> {
    let first = folders.first()?;
    Some(format!(
        "{what}: {} empty folder(s) in the container; a case lists only files; first: {}",
        folders.len(),
        first.path
    ))
}

/// [`crate::versions::real_path`] for a path from a container of FLOW: `escaped` says that the
/// container stores the file under another name than the source. From 2026-12-26 on such a path
/// has its real names already written unambiguously; earlier ones still have a bare `[deleted]`.
pub(crate) fn stored_real_path(path: &str, state: Option<&str>, escaped: bool) -> Option<String> {
    let new = crate::versions::real_path(path, state)?;
    let bare = |p: &str| p.split('/').filter(|s| *s == crate::DELETED_DIR).count();
    (!escaped || bare(&new) < bare(path)).then_some(new)
}

/// Rows of a CSV text (comma, `"` quoting, line breaks inside quotes).
fn csv_rows(data: &[u8]) -> impl Iterator<Item = Vec<String>> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        if i >= data.len() {
            return None;
        }
        let (mut row, mut cur, mut quoted) = (Vec::new(), Vec::new(), false);
        while i < data.len() {
            let c = data[i];
            i += 1;
            match c {
                b'"' if quoted && data.get(i) == Some(&b'"') => {
                    cur.push(b'"');
                    i += 1;
                }
                b'"' => quoted = !quoted,
                b',' if !quoted => row.push(std::mem::take(&mut cur)),
                b'\r' if !quoted => {}
                b'\n' if !quoted => break,
                c => cur.push(c),
            }
        }
        row.push(cur);
        Some(
            row.into_iter()
                .map(|f| String::from_utf8_lossy(&f).into_owned())
                .collect(),
        )
    })
}

/// Does the archive entry name contain a `..` segment (it would climb out of the folder the
/// archive is unpacked into)?
pub(crate) fn climbs(name: &str) -> bool {
    name.split(['/', '\\']).any(|s| s == "..")
}

/// Is a name absolute (`/x`, `\x`, `C:/x`)? Its leading separator is dropped by
/// [`normalize_path`], so the entry still lies inside the archive.
fn is_absolute(name: &str) -> bool {
    name.starts_with(['/', '\\']) || name.as_bytes().get(1) == Some(&b':')
}

/// Does the target of a symbolic link at `link` (normalised path) point outside the archive:
/// absolute, empty, or climbing above the archive root from the link's folder?
pub(crate) fn link_target_escapes(link: &str, target: &str) -> bool {
    if target.is_empty() || is_absolute(target) {
        return true;
    }
    // Depth of the folder the link lies in.
    let mut depth = link.split('/').count() as i64 - 1;
    for seg in target.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            _ => depth += 1,
        }
    }
    false
}

/// Entries of an archive kept under `[unsafe]/` (and entries with absolute names), counted for
/// one note in the run report (ADR 0065 addendum 2026-11-27).
#[derive(Default, Debug)]
pub(crate) struct UnsafeEntries {
    /// Names with a `..` segment.
    pub climbing: usize,
    /// Symbolic links whose target leaves the archive.
    pub symlinks: usize,
    /// Hard links whose target is not in the archive.
    pub hardlinks: usize,
    /// Names with a leading `/` (kept at their path without it).
    pub absolute: usize,
    /// First entry under `[unsafe]/` (raw name and, for links, target).
    pub first: Option<String>,
}

impl UnsafeEntries {
    pub(crate) fn kept(&mut self, raw: &str, target: Option<&str>) {
        self.first.get_or_insert_with(|| match target {
            Some(t) => format!("{raw:?} -> {t:?}"),
            None => format!("{raw:?}"),
        });
    }

    /// Note for the run report; `None` if nothing to report.
    pub(crate) fn note(&self, what: &str) -> Option<String> {
        let plural =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let mut parts = Vec::new();
        if self.climbing > 0 {
            parts.push(plural(
                self.climbing,
                "name climbing out of the archive (..)",
                "names climbing out of the archive (..)",
            ));
        }
        if self.symlinks > 0 {
            parts.push(plural(
                self.symlinks,
                "symbolic link with a target outside the archive",
                "symbolic links with a target outside the archive",
            ));
        }
        if self.hardlinks > 0 {
            parts.push(plural(
                self.hardlinks,
                "hard link to a target not in the archive",
                "hard links to a target not in the archive",
            ));
        }
        let total = self.climbing + self.symlinks + self.hardlinks;
        let mut note = String::new();
        if total > 0 {
            note = format!(
                "{what}: {} kept under {}/ ({}; links hold their target as content); first: {}",
                plural(total, "unsafe entry", "unsafe entries"),
                crate::UNSAFE_DIR,
                parts.join(", "),
                self.first.as_deref().unwrap_or("?")
            );
        }
        if self.absolute > 0 {
            if note.is_empty() {
                note = format!("{what}: ");
            } else {
                note.push_str("; ");
            }
            note.push_str(&format!(
                "{} (leading / dropped, kept at the path inside the archive)",
                plural(
                    self.absolute,
                    "entry with an absolute name",
                    "entries with an absolute name"
                )
            ));
        }
        (!note.is_empty()).then_some(note)
    }
}

/// `off` of a tar location whose content is held in [`TarIndex::inline`] (links under
/// `[unsafe]/`); `len` is then the key there.
const INLINE: u64 = u64::MAX;
/// As offset in [`TarIndex::locs`]: file with holes, the length is the key in
/// [`TarIndex::sparse`].
const SPARSE: u64 = u64::MAX - 1;
/// Limit for the data ranges of a sparse file.
const MAX_SPARSE_RANGES: usize = 1 << 20;

/// File with holes from a tar (PAX formats 0.0, 0.1 and 1.0 of GNU tar): the archive only holds
/// the data ranges one after another.
#[derive(Clone)]
pub(crate) struct SparseFile {
    /// Position of the data in the archive.
    runs: Vec<Run>,
    size: u64,
}

/// `GNU.sparse.*` records of a PAX header.
#[derive(Default)]
struct PaxSparse {
    present: bool,
    name: Option<String>,
    size: Option<u64>,
    /// Format 1.0: the map is in front of the data.
    in_data: bool,
    /// Data ranges (offset, length) of the formats 0.0 and 0.1.
    map: Vec<u64>,
    bad: bool,
}

impl PaxSparse {
    fn record(&mut self, key: &str, value: &[u8]) {
        let Some(key) = key.strip_prefix("GNU.sparse.") else {
            return;
        };
        self.present = true;
        let text = String::from_utf8_lossy(value);
        let num = || text.trim().parse::<u64>().ok();
        match key {
            "name" => self.name = Some(text.into_owned()),
            "realsize" | "size" => self.size = num(),
            "major" => self.in_data = num() == Some(1),
            "offset" | "numbytes" if self.map.len() < MAX_SPARSE_RANGES * 2 => match num() {
                Some(v) => self.map.push(v),
                None => self.bad = true,
            },
            "map" => match text.split(',').map(|v| v.trim().parse().ok()).collect() {
                Some(v) => self.map = v,
                None => self.bad = true,
            },
            _ => {}
        }
    }

    /// Layout of the file whose archive data lies at `off..off + len`. `None` if the map is
    /// damaged or does not fit the data.
    fn layout(&self, file: &File, mut off: u64, len: u64) -> Option<SparseFile> {
        let size = self.size?;
        let end = off.checked_add(len)?;
        let mut map = self.map.clone();
        if self.in_data {
            // Decimal numbers, one per line: count, then offset and length of each range;
            // padded to a full block.
            let mut r = io::BufReader::new(FileRange::new(file.try_clone().ok()?, off, len));
            let mut used = 0u64;
            let mut next = || -> Option<u64> {
                let mut line = Vec::new();
                let n = io::BufRead::read_until(&mut (&mut r).take(32), b'\n', &mut line).ok()?;
                used += n as u64;
                std::str::from_utf8(line.strip_suffix(b"\n")?)
                    .ok()?
                    .parse()
                    .ok()
            };
            let count = usize::try_from(next()?).ok()?;
            if count > MAX_SPARSE_RANGES {
                return None;
            }
            map = (0..count * 2).map(|_| next()).collect::<Option<_>>()?;
            off = off.checked_add(used.div_ceil(512) * 512)?;
        }
        if self.bad || !map.len().is_multiple_of(2) {
            return None;
        }
        let mut runs = Vec::new();
        let mut pos = 0u64;
        for r in map.as_chunks::<2>().0 {
            let [at, n] = *r;
            let stop = at.checked_add(n)?;
            if at < pos || stop > size {
                return None;
            }
            if n > 0 {
                runs.push(Run {
                    logical: at,
                    len: n,
                    phys: Some(off),
                });
            }
            off = off.checked_add(n)?;
            pos = stop;
        }
        (off <= end).then_some(SparseFile { runs, size })
    }
}

/// Checks whether a block looks like a tar header (ustar magic or valid checksum).
pub fn looks_like_tar(head: &[u8]) -> bool {
    head.len() >= 512 && (&head[257..262] == b"ustar" || header_checksum_ok(head))
}

/// Result of tar indexing: entries and (offset, length) of the data, in parallel.
pub(crate) struct TarIndex {
    pub entries: Vec<Entry>,
    pub locs: Vec<(u64, u64)>,
    /// Skipped GNU sparse entries (image paths, sorted); they are not supported.
    pub sparse_skipped: Vec<String>,
    /// Damage to the archive (broken headers, truncated data), ADR 0065.
    pub damaged: Vec<String>,
    /// Further notes on the archive (e.g. a backup inside it is not readable).
    pub notes: Vec<String>,
    /// Content of links kept under `[unsafe]/` (their target), by the key in `locs`
    /// (`(INLINE, key)`).
    pub inline: HashMap<u64, Vec<u8>>,
    /// Files with holes, by the key in `locs` (`(SPARSE, key)`).
    pub sparse: HashMap<u64, SparseFile>,
}

impl TarIndex {
    /// Notes for [`ImageSource::warnings`].
    pub(crate) fn warnings(&self) -> Vec<String> {
        let mut out: Vec<String> = self.notes.clone();
        if !self.damaged.is_empty() {
            out.push(format!(
                "tar damaged: {} place(s), readable entries taken over",
                self.damaged.len()
            ));
            out.extend(self.damaged.iter().take(20).map(|d| format!("tar: {d}")));
        }
        if self.sparse_skipped.is_empty() {
            return out;
        }
        const SHOW: usize = 5;
        let mut list = self.sparse_skipped[..self.sparse_skipped.len().min(SHOW)].join(", ");
        if self.sparse_skipped.len() > SHOW {
            list.push_str(", …");
        }
        out.push(format!(
            "{} GNU sparse entr{} skipped in tar (not supported): {list}",
            self.sparse_skipped.len(),
            if self.sparse_skipped.len() == 1 {
                "y"
            } else {
                "ies"
            }
        ));
        out
    }
}

fn pax_time(v: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(v).ok()?;
    let whole = s.split('.').next()?;
    whole.parse().ok()
}

/// Checksum of a tar header matches (the checksum field counts as spaces) and a name is present.
/// Also the strict test for resynchronisation after damage.
fn header_checksum_ok(h: &[u8]) -> bool {
    if h.len() < 512 || h[0] == 0 {
        return false;
    }
    let field = String::from_utf8_lossy(&h[148..156]);
    let Ok(stored) = u32::from_str_radix(field.trim_matches(|c: char| c == '\0' || c == ' '), 8)
    else {
        return false;
    };
    let sum: u32 = h[..512]
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                32
            } else {
                u32::from(*b)
            }
        })
        .sum();
    sum == stored
}

/// Next valid header from `from` (aligned to 512), at most up to `end`.
fn next_header(file: &File, from: u64, end: u64) -> Option<u64> {
    let mut pos = from.div_ceil(512) * 512;
    let mut buf = vec![0u8; 1 << 20];
    while pos.saturating_add(512) <= end {
        let want = usize::try_from((end - pos).min(buf.len() as u64)).unwrap_or(512);
        let got = match pread(file, pos, &mut buf[..want]) {
            Ok(0) | Err(_) => return None,
            Ok(g) => g,
        };
        let mut i = 0;
        while i + 512 <= got {
            if header_checksum_ok(&buf[i..i + 512]) {
                return Some(pos + i as u64);
            }
            i += 512;
        }
        pos += (got as u64 / 512).max(1) * 512;
    }
    None
}

/// Indexes a tar archive. `map` maps the normalised archive path to the
/// image path (None = leave out the entry).
///
/// Damaged archives (ADR 0065): a broken header only costs its own entry – reading then
/// resumes at the next block with a valid checksum. An end marker in the middle of the
/// archive (zeroed area) does not stop reading, and data beyond the end of the archive
/// (truncated) is taken up to the end. Everything is listed in the notes.
pub(crate) fn index_tar(
    file: File,
    format: &'static str,
    map: &dyn Fn(&str) -> Option<String>,
) -> Result<TarIndex> {
    let file_len = file.metadata()?.len();
    let mut pairs: Vec<(Entry, (u64, u64))> = Vec::new();
    let mut by_archive_path: HashMap<String, (u64, u64)> = HashMap::new();
    let mut sparse_skipped = Vec::new();
    let mut damaged: Vec<String> = Vec::new();
    let mut inline: HashMap<u64, Vec<u8>> = HashMap::new();
    let mut sparse: HashMap<u64, SparseFile> = HashMap::new();
    let mut unsafes = UnsafeEntries::default();
    let mut base = 0u64;
    let mut n = 0usize;
    loop {
        // Positions of the tar library are relative to the start of this section. Read through
        // the read-ahead buffer of `FileRange`: the library reads every header with its own
        // 512-byte read and seeks over the data; unbuffered that is a round trip per entry
        // (slow on network, USB and WSL drives).
        let mut ar = tar::Archive::new(FileRange::new(
            file.try_clone()?,
            base,
            file_len.saturating_sub(base),
        ));
        let entries = match ar.entries_with_seek() {
            Ok(e) => e,
            Err(e) if base == 0 => return Err(ImageError::corrupt(format, e.to_string())),
            Err(e) => {
                damaged.push(format!("from offset {base}: {e}"));
                break;
            }
        };
        // Start of the next header after the last entry read.
        let mut last_end = base;
        let mut broken = false;
        // The tar library miscalculates on broken headers (panic in debug builds): a panic
        // counts as a broken header, after which reading resumes.
        let walked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for item in entries {
                let this = n;
                n += 1;
                let mut item = match item {
                    Ok(i) => i,
                    Err(e) => {
                        damaged.push(format!("entry {this} at offset {last_end}: {e}"));
                        broken = true;
                        break;
                    }
                };
                let mut raw_path = String::from_utf8_lossy(&item.path_bytes()).into_owned();
                // Files with holes in the PAX formats: an ordinary entry whose data is condensed
                // and whose name may be a substitute (`GNUSparseFile.<n>/…`).
                let mut holes = PaxSparse::default();
                if let Ok(Some(pax)) = item.pax_extensions() {
                    for x in pax.flatten() {
                        if let Ok(k) = x.key() {
                            holes.record(k, x.value_bytes());
                        }
                    }
                }
                if let Some(n) = holes.name.take() {
                    raw_path = n;
                }
                let et = item.header().entry_type();
                let mut size = item.size();
                let off = base.saturating_add(item.raw_file_position());
                last_end = off.saturating_add(size.div_ceil(512).saturating_mul(512));
                if et.is_dir() {
                    continue;
                }
                // A name with `..` is kept under `[unsafe]/` (ADR 0065 addendum 2026-11-27).
                let climbing = climbs(&raw_path);
                let norm = match normalize_path(&raw_path) {
                    Some(n) => n,
                    None if climbing => unsafe_path(&raw_path),
                    None => continue, // `/`, `./`
                };
                let link_target = item
                    .link_name_bytes()
                    .map(|t| String::from_utf8_lossy(&t).into_owned());
                // Key of an entry for hard links pointing to it.
                let key_of = |name: &str| {
                    normalize_path(name).or_else(|| climbs(name).then(|| unsafe_path(name)))
                };
                let mut unsafe_kind: Option<&str> = climbing.then_some("climbing");
                let loc = if et.is_file() || et == tar::EntryType::Continuous {
                    if off.checked_add(size).is_none_or(|end| end > file_len) {
                        let have = file_len.saturating_sub(off);
                        damaged.push(format!(
                        "data of {raw_path:?} extends beyond the end of the archive: {have} of {size} bytes present"
                    ));
                        size = have;
                    }
                    if holes.present {
                        let Some(s) = holes.layout(&file, off, size) else {
                            if let Some(mapped) = map(&norm) {
                                sparse_skipped.push(mapped);
                            }
                            continue;
                        };
                        sparse.insert(this as u64, s);
                        (SPARSE, this as u64)
                    } else {
                        (off, size)
                    }
                } else if et.is_hard_link() {
                    let target = link_target.clone().unwrap_or_default();
                    match key_of(&target).and_then(|k| by_archive_path.get(&k)) {
                        Some(l) => *l,
                        None => {
                            // Target outside or unknown: the link itself is the evidence.
                            unsafe_kind = Some("hardlink");
                            inline.insert(this as u64, target.into_bytes());
                            (INLINE, this as u64)
                        }
                    }
                } else if et.is_symlink() {
                    let target = link_target.clone().unwrap_or_default();
                    if !climbing && !link_target_escapes(&norm, &target) {
                        continue; // stays inside the archive: left out, as for file systems
                    }
                    unsafe_kind = Some("symlink");
                    inline.insert(this as u64, target.into_bytes());
                    (INLINE, this as u64)
                } else {
                    // GNU sparse is not supported: report it instead of silently leaving it out.
                    if et.is_gnu_sparse()
                        && let Some(mapped) = map(&norm)
                    {
                        sparse_skipped.push(mapped);
                    }
                    continue; // devices, FIFOs, GNU sparse
                };
                let is_unsafe = unsafe_kind.is_some();
                match unsafe_kind {
                    Some("climbing") => unsafes.climbing += 1,
                    Some("symlink") => unsafes.symlinks += 1,
                    Some(_) => unsafes.hardlinks += 1,
                    None if is_absolute(&raw_path) => unsafes.absolute += 1,
                    None => {}
                }
                if is_unsafe {
                    let target = (et.is_symlink() || et.is_hard_link())
                        .then_some(link_target.as_deref().unwrap_or(""));
                    unsafes.kept(&raw_path, target);
                }
                let len = if loc.0 == INLINE {
                    inline.get(&loc.1).map_or(0, |v| v.len() as u64)
                } else if loc.0 == SPARSE {
                    sparse.get(&loc.1).map_or(0, |s| s.size)
                } else {
                    loc.1
                };
                let mut e = Entry::new(String::new(), len);
                e.mtime = item
                    .header()
                    .mtime()
                    .ok()
                    .and_then(|t| i64::try_from(t).ok());
                if let Ok(Some(pax)) = item.pax_extensions() {
                    for x in pax.flatten() {
                        match x.key() {
                            Ok("mtime") => e.mtime = pax_time(x.value_bytes()).or(e.mtime),
                            Ok("atime") => e.atime = pax_time(x.value_bytes()),
                            Ok("ctime") => e.ctime = pax_time(x.value_bytes()),
                            Ok("LIBARCHIVE.creationtime") => e.btime = pax_time(x.value_bytes()),
                            _ => {}
                        }
                    }
                }
                e.inode = Some(this.to_string());
                if loc.0 != INLINE {
                    by_archive_path.insert(norm.clone(), loc);
                }
                let mapped = if is_unsafe {
                    // Never through `map`: the path must stay under `[unsafe]/`.
                    unsafe_path(&raw_path)
                } else {
                    let Some(m) = map(&norm) else { continue };
                    m
                };
                // A folder in the archive called `[deleted]` is a real one.
                e.path = crate::versions::real_path(&mapped, None).unwrap_or(mapped);
                pairs.push((e, loc));
            }
        }));
        if walked.is_err() {
            damaged.push(format!(
                "entry {n} at offset {last_end}: tar header not readable"
            ));
            broken = true;
        }
        // Continue at the next valid header: after a broken header, or after an
        // end marker followed by more entries (zeroed area).
        let from = if broken {
            last_end.saturating_add(512)
        } else {
            last_end.saturating_add(1024)
        };
        if from >= file_len {
            break;
        }
        match next_header(&file, from, file_len) {
            Some(next) if next > base => {
                if !broken {
                    damaged.push(format!(
                        "end marker in the middle of the archive (offset {last_end}); further entries from offset {next}"
                    ));
                }
                base = next;
            }
            _ => break,
        }
    }
    if pairs.is_empty() && !damaged.is_empty() {
        return Err(ImageError::corrupt(
            format,
            damaged.first().cloned().unwrap_or_default(),
        ));
    }
    // Sort; with duplicates the last entry is effective (as when unpacking), earlier ones are
    // kept as versions.
    let mut notes = Vec::new();
    if let Some(w) = unsafes.note(format) {
        notes.push(w);
    }
    if let Some(w) = keep_duplicates(&mut pairs, "tar", true) {
        notes.push(w);
    }
    let (entries, locs) = pairs.into_iter().unzip();
    sparse_skipped.sort();
    sparse_skipped.dedup();
    Ok(TarIndex {
        entries,
        locs,
        sparse_skipped,
        damaged,
        notes,
        inline,
        sparse,
    })
}

/// tar or tar.gz as an image.
pub struct TarSource {
    kind: &'static str,
    backing: Backing,
    index: TarIndex,
    hash_path: PathBuf,
}

impl TarSource {
    /// Additional note for [`ImageSource::warnings`].
    pub fn push_warning(&mut self, w: String) {
        self.index.notes.push(w);
    }
}

impl ZipSource {
    /// Additional note for [`ImageSource::warnings`].
    pub fn push_warning(&mut self, w: String) {
        self.warnings.push(w);
    }
}

/// A tar that is an unpacked adb backup (`apps/<pkg>/db/…`, `shared/0/…`, no `data/`):
/// tools often store the `.ab` already unpacked. Then the same path mapping as for `.ab` applies
/// (`crate::container::adb::map_path`), so that the descriptions see the usual device paths.
fn looks_like_adb_backup(entries: &[Entry]) -> bool {
    let mut apps = 0usize;
    for e in entries {
        if e.path.starts_with("data/") {
            return false;
        }
        let mut it = e.path.split('/');
        if it.next() == Some("apps")
            && it.next().is_some()
            && matches!(
                it.next(),
                Some("db" | "sp" | "f" | "r" | "c" | "nb" | "ef" | "_manifest")
            )
        {
            apps += 1;
        }
    }
    apps > 0
}

fn index_tar_auto(file: File, kind: &'static str) -> Result<TarIndex> {
    let index = index_tar(file.try_clone()?, kind, &|p| Some(p.to_string()))?;
    if looks_like_adb_backup(&index.entries) {
        let mut f = file;
        f.seek(io::SeekFrom::Start(0))?;
        return index_tar(f, kind, &crate::container::adb::map_path);
    }
    Ok(index)
}

impl TarSource {
    pub fn open(path: &Path) -> Result<TarSource> {
        let index = index_tar_auto(File::open(path)?, "tar")?;
        Ok(TarSource {
            kind: "tar",
            backing: Backing::Path(path.to_path_buf()),
            index,
            hash_path: path.to_path_buf(),
        })
    }

    /// Already decompressed tar from a temp file (for tar.gz).
    pub fn from_temp(tmp: File, kind: &'static str, hash_path: &Path) -> Result<TarSource> {
        let index = index_tar_auto(tmp.try_clone()?, kind)?;
        Ok(TarSource {
            kind,
            backing: Backing::Temp(tmp),
            index,
            hash_path: hash_path.to_path_buf(),
        })
    }

    pub fn open_gz(path: &Path) -> Result<TarSource> {
        let (tmp, note) = decompress_to_temp(flate2::read::MultiGzDecoder::new(
            io::BufReader::new(File::open(path)?),
        ))?;
        let mut tar = TarSource::from_temp(tmp, "tar.gz", path)?;
        if let Some(n) = note {
            tar.push_warning(n);
        }
        Ok(tar)
    }
}

impl ImageSource for TarSource {
    fn kind(&self) -> String {
        self.kind.to_string()
    }
    fn warnings(&self) -> Vec<String> {
        self.index.warnings()
    }
    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        open_tar_entry(&self.backing, &self.index, path)
    }
    fn image_hash(&self) -> Result<String> {
        hash_files(std::slice::from_ref(&self.hash_path))
    }
}

pub(crate) fn open_tar_entry(
    backing: &Backing,
    index: &TarIndex,
    path: &str,
) -> Result<Box<dyn ReadSeek + 'static>> {
    let i = index
        .entries
        .binary_search_by(|x| x.path.as_str().cmp(path))
        .map_err(|_| ImageError::NoSuchFile(path.to_string()))?;
    let (off, len) = index.locs[i];
    if off == INLINE {
        let data = index.inline.get(&len).cloned().unwrap_or_default();
        return Ok(Box::new(Cursor::new(data)));
    }
    if off == SPARSE {
        let s = index
            .sparse
            .get(&len)
            .ok_or_else(|| ImageError::NoSuchFile(path.to_string()))?;
        let dev = Arc::new(crate::container::raw::HandleDevice::new(backing.file()?)?);
        return Ok(Box::new(RunReader::new(dev, s.runs.clone(), s.size)));
    }
    Ok(Box::new(FileRange::new(backing.file()?, off, len)))
}

/// zip archive as an image. The archive itself can lie uncompressed inside another file
/// (`base`/`len`), e.g. as the inner zip of an extraction (see [`open_zip`]).
pub struct ZipSource {
    kind: String,
    /// For `image_hash`: the file as given by the user.
    hash_path: PathBuf,
    /// Data of the archive (original or anonymous temp file), read with `pread`.
    data: File,
    base: u64,
    len: u64,
    /// The zip library's view (central directory); `None` if it is damaged or missing and the
    /// entries were recovered from local headers (`scanned`).
    /// Only its parsed directory is used (`by_index_data`, no lock): the data of an entry is
    /// read positionally from `data`.
    archive: Option<zip::ZipArchive<FileRange>>,
    /// Entries recovered from local headers, indexed like the zip library's entries.
    scanned: Vec<std::result::Result<ZipMember, Unreadable>>,
    entries: Vec<Entry>,
    /// Empty folders of a container of FLOW ([`ImageSource::empty_folders`]).
    folders: Vec<Entry>,
    /// Parallel to `entries`: index in the zip (or in `scanned`).
    indices: Vec<usize>,
    /// Inner archive of an extraction: paths from `inner`, the rest from this one.
    inner: Option<Box<ZipSource>>,
    /// Parallel to `entries`: entry comes from `inner`.
    from_inner: Vec<bool>,
    warnings: Vec<String>,
    /// Recently unpacked compressed entries (see [`Unpacked`]).
    unpacked: Unpacked,
}

const MEM_LIMIT: u64 = 64 << 20;

/// Recently unpacked compressed entries, so that opening the same entry again (hashing, then
/// parsing; an image inside the archive that is read in pieces, ADR 0038) does not unpack
/// it again. In memory up to [`UNPACKED_MEM`] bytes in total, plus the temp files of the
/// last [`UNPACKED_TEMP`] large entries.
#[derive(Default)]
struct Unpacked {
    state: Mutex<UnpackedState>,
    /// Entries being unpacked right now, so that parallel opens of the same entry (the
    /// read-ahead threads of a large file, [`crate::prefetch`]) wait for one unpacking
    /// instead of each unpacking it (possibly gigabytes into its own temp file) again.
    loading: Mutex<HashMap<u64, Arc<Mutex<()>>>>,
}

#[derive(Default)]
struct UnpackedState {
    /// Keys, oldest first.
    order: std::collections::VecDeque<u64>,
    /// Lookup by key (with tens of thousands of small entries cached, a scan of the list per
    /// open under the lock was the bottleneck).
    slots: HashMap<u64, Spool>,
    /// Bytes of the `Spool::Mem` slots.
    mem: usize,
    /// Number of `Spool::Temp` slots.
    temps: usize,
}

#[derive(Clone)]
enum Spool {
    Mem(Arc<Vec<u8>>),
    /// Temp file, its size and its share of the temp budget (given back with the last clone).
    Temp(
        Arc<File>,
        u64,
        #[allow(dead_code)] // only held: dropping it gives the bytes back
        Arc<flown6_guard::temp::Lease>,
    ),
}

const UNPACKED_MEM: usize = 64 << 20;
const UNPACKED_TEMP: usize = 2;

impl Unpacked {
    fn get(&self, key: u64) -> Option<Spool> {
        self.state.lock().ok()?.slots.get(&key).cloned()
    }

    /// The cached entry `key`, or `load` it (only once at a time per key) and cache it.
    fn get_or_load(&self, key: u64, load: impl FnOnce() -> Result<Spool>) -> Result<Spool> {
        if let Some(s) = self.get(key) {
            return Ok(s);
        }
        let gate = match self.loading.lock() {
            Ok(mut l) => l.entry(key).or_default().clone(),
            Err(_) => return load(),
        };
        let out = {
            let _busy = gate.lock().unwrap_or_else(|p| p.into_inner());
            match self.get(key) {
                Some(s) => Ok(s),
                None => load().inspect(|s| self.put(key, s.clone())),
            }
        };
        if let Ok(mut l) = self.loading.lock() {
            // The last one done with the gate removes it (under the map lock nobody can take
            // a new reference meanwhile).
            drop(gate);
            if l.get(&key).is_some_and(|g| Arc::strong_count(g) == 1) {
                l.remove(&key);
            }
        }
        out
    }

    fn put(&self, key: u64, spool: Spool) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        if st.slots.contains_key(&key) {
            return;
        }
        match &spool {
            Spool::Mem(v) => st.mem += v.len(),
            Spool::Temp(..) => st.temps += 1,
        }
        st.slots.insert(key, spool);
        st.order.push_back(key);
        // Evict the oldest entries beyond the budgets.
        while st.mem > UNPACKED_MEM || st.temps > UNPACKED_TEMP {
            let over_temp = st.temps > UNPACKED_TEMP;
            let st = &mut *st;
            let Some(i) = st.order.iter().position(|k| match st.slots.get(k) {
                Some(Spool::Temp(..)) => over_temp,
                Some(Spool::Mem(_)) => !over_temp,
                None => false,
            }) else {
                break;
            };
            let Some(k) = st.order.remove(i) else { break };
            match st.slots.remove(&k) {
                Some(Spool::Mem(v)) => st.mem -= v.len(),
                Some(Spool::Temp(..)) => st.temps -= 1,
                None => {}
            }
        }
    }

    fn reader(spool: Spool) -> Result<Box<dyn ReadSeek + 'static>> {
        Ok(match spool {
            Spool::Mem(v) => Box::new(Cursor::new(SharedBytes(v))),
            Spool::Temp(f, size, _) => Box::new(FileRange::new(f.try_clone()?, 0, size)),
        })
    }
}

/// Modification time in UTC from the extra fields of an entry in the central directory: the
/// extended timestamp (0x5455) or the NTFS extra field (0x000a), see
/// [`super::zipscan::extra_utc_mtime`]. `None` if neither is there.
fn central_mtime(cd: &mut FileRange, at: u64) -> Option<i64> {
    let mut head = [0u8; 46];
    cd.seek(SeekFrom::Start(at)).ok()?;
    cd.read_exact(&mut head).ok()?;
    if head[..4] != *b"PK\x01\x02" {
        return None;
    }
    let name_len = u16::from_le_bytes([head[28], head[29]]) as i64;
    let extra_len = u16::from_le_bytes([head[30], head[31]]) as usize;
    if extra_len == 0 {
        return None;
    }
    cd.seek(SeekFrom::Current(name_len)).ok()?;
    let mut extra = vec![0u8; extra_len];
    cd.read_exact(&mut extra).ok()?;
    super::zipscan::extra_utc_mtime(&extra)
}

/// Opens a zip archive. If it contains an inner zip that makes up most of it (typical for
/// extractions: `…_files_full.zip` next to the keychain and hash list), the image yields the files
/// of the inner archive and, next to them, the remaining entries of the outer one.
pub fn open_zip(path: &Path) -> Result<ZipSource> {
    let outer = ZipSource::open_at(File::open(path)?, 0, None, path, "zip")?;
    let Some((pos, inner_path)) = outer.nested_candidate() else {
        return Ok(outer);
    };
    let idx = outer.indices[pos];
    let inner = match outer.member(idx) {
        Err(ImageError::Encrypted(_)) => None,
        Err(e) => Some(Err(e)),
        Ok(m) if m.method == ZipMethod::Stored => Some(ZipSource::open_at(
            outer.data.try_clone()?,
            outer.base + m.start,
            Some(m.size),
            path,
            "zip+zip",
        )),
        // A damaged inner archive does not make the outer one unreadable (note below).
        Ok(m) => Some(
            unpack_member(&outer.data, outer.base, outer.len, &m, true).and_then(|spool| {
                let tmp = match spool {
                    Spool::Temp(f, _, _) => f.try_clone()?,
                    Spool::Mem(_) => {
                        return Err(ImageError::corrupt("zip", "inner archive not spooled"));
                    }
                };
                ZipSource::open_at(tmp, 0, None, path, "zip+zip")
            }),
        ),
    };
    match inner {
        Some(Ok(inner)) => Ok(outer.with_inner(pos, inner)),
        Some(Err(e)) => {
            let mut outer = outer;
            outer
                .warnings
                .push(format!("inner zip {inner_path} not readable: {e}"));
            Ok(outer)
        }
        None => Ok(outer),
    }
}

/// Number of entries the central directory claims (end of central directory record, Zip64 if
/// needed); `None` if it cannot be read.
fn central_entry_count(data: &File, base: u64, len: u64) -> Option<u64> {
    let tail_len = len.min(65_535 + 22);
    let mut tail = vec![0u8; usize::try_from(tail_len).ok()?];
    let start = len - tail_len;
    if pread(data, base + start, &mut tail).ok()? < tail.len() {
        return None;
    }
    let at = tail.windows(4).rposition(|w| w == b"PK\x05\x06")?;
    let eocd = tail.get(at..at + 22)?;
    let n = u16::from_le_bytes([eocd[10], eocd[11]]);
    if n != 0xFFFF {
        return Some(u64::from(n));
    }
    // Zip64: the locator in front of the record points to the Zip64 end record.
    let loc = tail.get(at.checked_sub(20)?..at)?;
    if loc[..4] != *b"PK\x06\x07" {
        return None;
    }
    let off = u64::from_le_bytes(loc[8..16].try_into().ok()?);
    let mut rec = [0u8; 40];
    if off.checked_add(40)? > len || pread(data, base + off, &mut rec).ok()? < 40 {
        return None;
    }
    (rec[..4] == *b"PK\x06\x06")
        .then(|| u64::from_le_bytes(rec[32..40].try_into().unwrap_or([0; 8])))
}

/// Entries in the central directory if there are more than the 16-bit count of the end record can
/// hold and there is no Zip64 record (written like this by macOS among others: the count is
/// stored modulo 65,536). `None`: the count is right, or the directory cannot be read.
fn central_overflow(data: &File, base: u64, len: u64) -> Option<u64> {
    const RECORD: u64 = 46;
    let tail_len = len.min(65_535 + 22);
    let mut tail = vec![0u8; usize::try_from(tail_len).ok()?];
    let start = len - tail_len;
    if pread(data, base + start, &mut tail).ok()? < tail.len() {
        return None;
    }
    let at = tail.windows(4).rposition(|w| w == b"PK\x05\x06")?;
    let eocd = tail.get(at..at + 22)?;
    if at >= 20 && tail[at - 20..at - 16] == *b"PK\x06\x07" {
        return None;
    }
    let stated = u64::from(u16::from_le_bytes([eocd[10], eocd[11]]));
    let size = u64::from(u32::from_le_bytes(eocd[12..16].try_into().ok()?));
    // Too small for 65,536 entries more than stated (the usual case): nothing to count.
    if size < (stated + 65_536) * (RECORD + 1) {
        return None;
    }
    let end = start + at as u64;
    let from = end.checked_sub(size)?;
    let mut r = io::BufReader::with_capacity(
        1 << 20,
        FileRange::new(data.try_clone().ok()?, base + from, size),
    );
    let mut h = [0u8; RECORD as usize];
    let mut n = 0u64;
    while r.read_exact(&mut h).is_ok() && h[..4] == *b"PK\x01\x02" {
        n += 1;
        let var: i64 = [28, 30, 32]
            .iter()
            .map(|&o| i64::from(u16::from_le_bytes([h[o], h[o + 1]])))
            .sum();
        r.seek_relative(var).ok()?;
    }
    (n > stated).then_some(n)
}

impl ZipSource {
    /// Like [`open_zip`], but without an inner archive.
    pub fn open(path: &Path) -> Result<ZipSource> {
        ZipSource::open_at(File::open(path)?, 0, None, path, "zip")
    }

    fn open_at(
        data: File,
        base: u64,
        len: Option<u64>,
        hash_path: &Path,
        kind: &str,
    ) -> Result<ZipSource> {
        let len = match len {
            Some(l) => l,
            None => data.metadata()?.len(),
        };
        let mut warnings = Vec::new();
        let mut pairs: Vec<(Entry, usize)> = Vec::new();
        let mut encrypted = 0usize;
        let mut unsupported = Unsupported::default();
        let mut unsafes = UnsafeEntries::default();
        // The zip library keeps one entry per name: if the central directory lists more entries
        // than it does, names occur more than once – read the local file headers instead, so that
        // every copy is kept (ADR 0064 addendum).
        let central = zip::ZipArchive::new(FileRange::new(data.try_clone()?, base, len))
            .map_err(|e| e.to_string())
            .and_then(|ar| match central_overflow(&data, base, len) {
                Some(n) if n > ar.len() as u64 => Err(format!(
                    "it holds {n} entries, but states {} (more than 65,535 without Zip64)",
                    n % 65_536
                )),
                _ => Ok(ar),
            })
            .and_then(|ar| match central_entry_count(&data, base, len) {
                Some(n) if n > ar.len() as u64 => Err(format!(
                    "the central directory lists {n} entries under {} distinct names; reading the \
                     local file headers to keep every copy",
                    ar.len()
                )),
                _ => Ok(ar),
            });
        let (archive, scanned) = match central {
            Ok(ar) => {
                ZipSource::list_central(
                    &ar,
                    &data,
                    base,
                    len,
                    &mut pairs,
                    &mut unsupported,
                    &mut encrypted,
                    &mut unsafes,
                )?;
                (Some(ar), Vec::new())
            }
            Err(err) => {
                // Damaged or missing central directory: recover from the local headers.
                let found = super::zipscan::scan(&data, base, len, &mut warnings);
                if found.is_empty() {
                    return Err(ImageError::corrupt("zip", err));
                }
                warnings.insert(
                    0,
                    format!(
                        "zip: central directory damaged or missing, or not used ({err}) – {} entries recovered \
                         from local file headers",
                        found.len()
                    ),
                );
                let mut scanned = Vec::with_capacity(found.len());
                for (i, f) in found.into_iter().enumerate() {
                    match &f.member {
                        Err(Unreadable::Encrypted(_)) => encrypted += 1,
                        Err(Unreadable::Method(m)) => unsupported.note(m),
                        Ok(_) => {}
                    }
                    scanned.push(f.member);
                    let norm = match normalize_path(&f.name) {
                        Some(n) => {
                            if is_absolute(&f.name) {
                                unsafes.absolute += 1;
                            }
                            n
                        }
                        // Local headers carry no file type: only names with `..` are
                        // recognised as unsafe here.
                        None if climbs(&f.name) => {
                            unsafes.climbing += 1;
                            unsafes.kept(&f.name, None);
                            unsafe_path(&f.name)
                        }
                        None => continue,
                    };
                    let mut e = Entry::new(norm, f.size);
                    e.mtime = f.mtime;
                    if f.mtime_local {
                        // Only the MS-DOS field: local time of the writer, zone unknown.
                        e.local_times |= crate::LOCAL_MTIME;
                    }
                    e.inode = Some(i.to_string());
                    pairs.push((e, i));
                }
                (None, scanned)
            }
        };
        unsupported.finish(&mut warnings);
        if let Some(w) = unsafes.note("zip") {
            warnings.push(w);
        }
        if encrypted > 0 && encrypted == pairs.len() {
            return Err(ImageError::Encrypted(format!(
                "encrypted zip archive {}",
                hash_path.display()
            )));
        }
        let has = |p: &str| {
            archive
                .as_ref()
                .is_some_and(|a| a.index_for_name(p).is_some())
        };
        let read = |i: usize| {
            let member = match &archive {
                Some(ar) => zip_member(ar, &data, base, i).ok()?,
                None => scanned.get(i)?.as_ref().ok()?.clone(),
            };
            if member.size > MAX_FLOW_LIST {
                return None;
            }
            let mut out = Vec::new();
            Unpacked::reader(unpack_member(&data, base, len, &member, false).ok()?)
                .ok()?
                .read_to_end(&mut out)
                .ok()?;
            Some(out)
        };
        let folders = read_flow_list(&mut pairs, read, has);
        warnings.extend(empty_folders_note(&folders, "zip"));
        // With duplicate names the last one is effective (as when unpacking); the others are kept.
        if let Some(w) = keep_duplicates(&mut pairs, "zip", true) {
            warnings.push(w);
        }
        let (entries, indices): (Vec<Entry>, Vec<usize>) = pairs.into_iter().unzip();
        Ok(ZipSource {
            kind: kind.to_string(),
            hash_path: hash_path.to_path_buf(),
            data,
            base,
            len,
            archive,
            scanned,
            from_inner: vec![false; entries.len()],
            entries,
            folders,
            indices,
            inner: None,
            warnings,
            unpacked: Unpacked::default(),
        })
    }

    /// Lists the entries of the central directory into `pairs`.
    #[allow(clippy::too_many_arguments)]
    fn list_central(
        ar: &zip::ZipArchive<FileRange>,
        data: &File,
        base: u64,
        len: u64,
        pairs: &mut Vec<(Entry, usize)>,
        unsupported: &mut Unsupported,
        encrypted: &mut usize,
        unsafes: &mut UnsafeEntries,
    ) -> Result<()> {
        // Only read the central directory: `by_index_raw` also reads the local header
        // of every entry, scattered over the whole archive (with 200 000 entries on a
        // USB or network drive, minutes). `central_mtime` reads the extended timestamp from the
        // directory entry, just like the zip library (only the modification time is stored there).
        let mut cd = FileRange::new(data.try_clone()?, base, len);
        for i in 0..ar.len() {
            let f = ar
                .by_index_data(i)
                .map_err(|e| ImageError::corrupt("zip", format!("entry {i}: {e}")))?;
            if f.is_dir() {
                continue;
            }
            let Ok(name) = f.name() else { continue };
            // Names with `..` and symbolic links leaving the archive are kept under
            // `[unsafe]/` (ADR 0065 addendum 2026-11-27); a zip link holds its target as data.
            let climbing = climbs(&name);
            let Some(norm) = normalize_path(&name).or_else(|| climbing.then(|| unsafe_path(&name)))
            else {
                continue;
            };
            let norm = if f.is_symlink() {
                let target = zip_link_target(ar, data, base, len, i);
                if !climbing
                    && target
                        .as_deref()
                        .is_some_and(|t| !link_target_escapes(&norm, t))
                {
                    continue; // stays inside the archive: left out, as for file systems
                }
                unsafes.symlinks += 1;
                unsafes.kept(&name, Some(target.as_deref().unwrap_or("?")));
                unsafe_path(&name)
            } else if climbing {
                unsafes.climbing += 1;
                unsafes.kept(&name, None);
                norm
            } else {
                if is_absolute(&name) {
                    unsafes.absolute += 1;
                }
                norm
            };
            if f.encrypted() {
                *encrypted += 1;
            } else if let Err(m) = zip_method(method_code(f.compression()), &name) {
                unsupported.note(&m);
            }
            let mut e = Entry::new(norm, f.size());
            {
                use zip::read::HasZipMetadata;
                let meta = f.get_metadata();
                if meta.central_header_start > 0 || i == 0 {
                    e.mtime = central_mtime(&mut cd, meta.central_header_start);
                }
            }
            if e.mtime.is_none()
                && let Some(dt) = f.last_modified()
            {
                let days = crate::fs::util::days_from_civil(
                    dt.year() as i64,
                    dt.month() as i64,
                    dt.day() as i64,
                );
                e.mtime = Some(
                    days * 86_400
                        + dt.hour() as i64 * 3600
                        + dt.minute() as i64 * 60
                        + dt.second() as i64,
                );
                // MS-DOS date/time: local time of the writer without zone (ADR 0088).
                e.local_times |= crate::LOCAL_MTIME;
            }
            e.inode = Some(i.to_string());
            pairs.push((e, i));
        }
        Ok(())
    }

    /// Position (in `entries`) of an inner zip that makes up at least 90 % of the data.
    fn nested_candidate(&self) -> Option<(usize, String)> {
        let total: u64 = self.entries.iter().map(|e| e.size).sum();
        let (pos, e) = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.path.to_ascii_lowercase().ends_with(".zip"))
            .max_by_key(|(_, e)| e.size)?;
        if total == 0 || (e.size as f64) < 0.9 * total as f64 {
            return None;
        }
        // Only read the start (streamed): `open_own` would fully unpack a compressed inner archive
        // for this – and `open_zip` would then do it a second time.
        let mut head = [0u8; 4];
        let m = self.member(self.indices[pos]).ok()?;
        let range = FileRange::new(self.data.try_clone().ok()?, self.base + m.start, m.csize);
        match m.method {
            ZipMethod::Stored => {
                let mut r = range;
                r.read_exact(&mut head).ok()?;
            }
            ZipMethod::Deflate => {
                flate2::read::DeflateDecoder::new(range)
                    .read_exact(&mut head)
                    .ok()?;
            }
            ZipMethod::Lzma => return None,
        }
        (head == *b"PK\x03\x04" || head == *b"PK\x05\x06").then(|| (pos, e.path.clone()))
    }

    /// Replaces entry `pos` (the inner zip) with its content.
    fn with_inner(mut self, pos: usize, inner: ZipSource) -> ZipSource {
        self.entries.remove(pos);
        self.indices.remove(pos);
        let mut merged: Vec<(Entry, usize, bool)> = self
            .entries
            .drain(..)
            .zip(self.indices.drain(..))
            .map(|(e, i)| (e, i, false))
            .chain(
                inner
                    .entries
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(k, e)| (e, k, true)),
            )
            .collect();
        // With equal paths the inner archive wins (the file system of the device).
        merged.sort_by(|a, b| a.0.path.cmp(&b.0.path).then(b.2.cmp(&a.2)));
        merged.dedup_by(|a, b| a.0.path == b.0.path);
        self.from_inner.clear();
        for (e, i, from_inner) in merged {
            self.entries.push(e);
            self.indices.push(i);
            self.from_inner.push(from_inner);
        }
        self.kind = inner.kind.clone();
        self.warnings.extend(inner.warnings.iter().cloned());
        self.inner = Some(Box::new(inner));
        self
    }

    /// Location of entry `idx` (index in the zip library or in `scanned`).
    fn member(&self, idx: usize) -> Result<ZipMember> {
        let Some(ar) = &self.archive else {
            return match self.scanned.get(idx) {
                Some(Ok(m)) => Ok(m.clone()),
                Some(Err(u)) => Err(u.error()),
                None => Err(ImageError::corrupt("zip", format!("no entry {idx}"))),
            };
        };
        zip_member(ar, &self.data, self.base, idx)
    }

    fn open_own(&self, pos: usize) -> Result<Box<dyn ReadSeek + 'static>> {
        // Under the lock only determine the location of the entry; reading and unpacking happen
        // without it (positional), so that parallel readers do not block each other while unpacking.
        let member = self.member(self.indices[pos])?;
        if member.method == ZipMethod::Stored {
            return open_zip_member(&self.data, self.base, self.len, &member);
        }
        let spool = self.unpacked.get_or_load(member.start, || {
            unpack_member(&self.data, self.base, self.len, &member, false)
        })?;
        Unpacked::reader(spool)
    }
}

impl ImageSource for ZipSource {
    fn kind(&self) -> String {
        self.kind.clone()
    }
    fn warnings(&self) -> Vec<String> {
        self.warnings.clone()
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn empty_folders(&self) -> &[Entry] {
        &self.folders
    }
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let i = self
            .entries
            .binary_search_by(|x| x.path.as_str().cmp(path))
            .map_err(|_| ImageError::NoSuchFile(path.to_string()))?;
        if self.from_inner[i]
            && let Some(inner) = &self.inner
        {
            return inner.open_own(self.indices[i]);
        }
        self.open_own(i)
    }
    fn image_hash(&self) -> Result<String> {
        hash_files(std::slice::from_ref(&self.hash_path))
    }
}

/// Compression methods that can be unpacked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ZipMethod {
    Stored,
    Deflate,
    /// LZMA (method 14): 4-byte header (version, properties length), properties, stream.
    Lzma,
}

/// Why an entry cannot be read.
#[derive(Clone, Debug)]
pub(crate) enum Unreadable {
    /// Encrypted (name of the entry).
    Encrypted(String),
    /// Compression method not supported (message).
    Method(String),
}

impl Unreadable {
    fn error(&self) -> ImageError {
        match self {
            Unreadable::Encrypted(n) => ImageError::Encrypted(format!("encrypted zip entry {n}")),
            Unreadable::Method(m) => ImageError::Unsupported(m.clone()),
        }
    }
}

/// Method number of the zip library's value (the library itself matches the deprecated variant
/// the same way; its constants cannot cover all unknown numbers).
#[allow(deprecated)]
fn method_code(m: zip::CompressionMethod) -> u16 {
    match m {
        zip::CompressionMethod::Stored => 0,
        zip::CompressionMethod::Deflated => 8,
        zip::CompressionMethod::Unsupported(n) => n,
        _ => u16::MAX,
    }
}

/// Supported method for code `code`, otherwise the message for entry `name`.
pub(crate) fn zip_method(code: u16, name: &str) -> std::result::Result<ZipMethod, String> {
    let label = match code {
        0 => return Ok(ZipMethod::Stored),
        8 => return Ok(ZipMethod::Deflate),
        14 => return Ok(ZipMethod::Lzma),
        1 => "Shrink",
        2..=5 => "Reduce",
        6 | 10 => "Implode",
        9 => "Deflate64",
        12 => "bzip2",
        18 => "IBM TERSE",
        19 => "IBM LZ77",
        20 | 93 => "Zstandard",
        94 => "MP3",
        95 => "XZ",
        96 => "JPEG",
        97 => "WavPack",
        98 => "PPMd",
        99 => "AES",
        _ => "unknown",
    };
    Err(format!(
        "zip compression method {label} ({code}) not supported: {name}"
    ))
}

/// Entries with an unsupported method: the first few by name, then only a count.
#[derive(Default)]
struct Unsupported {
    notes: Vec<String>,
    more: usize,
}

impl Unsupported {
    const LISTED: usize = 20;

    fn note(&mut self, msg: &str) {
        if self.notes.len() < Self::LISTED {
            self.notes.push(msg.to_string());
        } else {
            self.more += 1;
        }
    }

    fn finish(self, warnings: &mut Vec<String>) {
        warnings.extend(self.notes);
        if self.more > 0 {
            warnings.push(format!(
                "zip: {} further entries with an unsupported compression method",
                self.more
            ));
        }
    }
}

/// Target of a zip symbolic link (the entry's data), if it is small and readable.
fn zip_link_target(
    ar: &zip::ZipArchive<FileRange>,
    data: &File,
    base: u64,
    len: u64,
    idx: usize,
) -> Option<String> {
    let m = zip_member(ar, data, base, idx).ok()?;
    if m.size > 4096 {
        return None;
    }
    match unpack_member(data, base, len, &m, false).ok()? {
        Spool::Mem(v) => Some(String::from_utf8_lossy(&v).into_owned()),
        Spool::Temp(..) => None,
    }
}

/// Location and key data of a zip entry (central directory and local header).
#[derive(Clone, Debug)]
pub(crate) struct ZipMember {
    /// Data start relative to the start of the archive.
    pub(crate) start: u64,
    pub(crate) csize: u64,
    pub(crate) size: u64,
    pub(crate) crc: u32,
    pub(crate) method: ZipMethod,
}

/// Determines the location of entry `idx` from the parsed central directory, without a lock
/// and without the archive's reader: the local header (only needed for the length of its
/// name and extra field) is read with one small positional read from `data` (archive at
/// `base`) and the result is remembered in the directory entry. Previously every first open
/// went through the zip library's shared reader under a mutex, and that reader's 256 KiB
/// read-ahead read 256 KiB for each 30-byte local header (with 300 000 entries: ~75 GB of
/// reads, serialised over all worker threads).
pub(crate) fn zip_member<R: Read + Seek>(
    ar: &zip::ZipArchive<R>,
    data: &File,
    base: u64,
    idx: usize,
) -> Result<ZipMember> {
    use zip::read::HasZipMetadata;
    let f = ar
        .by_index_data(idx)
        .map_err(|e| ImageError::corrupt("zip", e.to_string()))?;
    if f.encrypted() {
        let name = f.name().map(|n| n.into_owned()).unwrap_or_default();
        return Err(Unreadable::Encrypted(name).error());
    }
    let code = method_code(f.compression());
    // The name is only needed for the message.
    let method = zip_method(code, "")
        .or_else(|_| zip_method(code, &f.name().unwrap_or_default()))
        .map_err(ImageError::Unsupported)?;
    let meta = f.get_metadata();
    let start = match meta.data_start.get() {
        Some(s) => *s,
        None => {
            let s = local_data_start(data, base, meta.header_start)?;
            // A concurrent caller computes the same value; the first one stays.
            let _ = meta.data_start.set(s);
            s
        }
    };
    Ok(ZipMember {
        start,
        csize: f.compressed_size(),
        size: f.size(),
        crc: f.crc32(),
        method,
    })
}

/// Start of the data of the entry whose local header lies at `header` (relative to the archive
/// at `base` in `data`): header (30 bytes) + name + extra field, as in the zip library.
pub(crate) fn local_data_start<R: super::util::PosRead + ?Sized>(
    data: &R,
    base: u64,
    header: u64,
) -> Result<u64> {
    let mut h = [0u8; 30];
    let at = base
        .checked_add(header)
        .ok_or_else(|| ImageError::corrupt("zip", "local header offset overflows"))?;
    super::util::pread_exact(data, at, &mut h)
        .map_err(|e| ImageError::corrupt("zip", format!("local header: {e}")))?;
    if h[..4] != *b"PK\x03\x04" {
        return Err(ImageError::corrupt("zip", "invalid local file header"));
    }
    let var = u64::from(u16::from_le_bytes([h[26], h[27]]))
        + u64::from(u16::from_le_bytes([h[28], h[29]]));
    header
        .checked_add(30 + var)
        .ok_or_else(|| ImageError::corrupt("zip", "local header end overflows"))
}

/// Opens a zip entry as `Read + Seek` without the archive object (and its lock): the
/// archive lies in `data` from `base` (length `len`) and is read positionally. At most the
/// size given in the directory is unpacked (an entry that unpacks larger
/// is an error and fills neither memory nor disk); length and CRC-32 are checked.
pub(crate) fn open_zip_member(
    data: &File,
    base: u64,
    len: u64,
    m: &ZipMember,
) -> Result<Box<dyn ReadSeek + 'static>> {
    let stored = m.method == ZipMethod::Stored;
    let on_disk = if stored { m.size } else { m.csize };
    if m.start.checked_add(on_disk).is_none_or(|e| e > len) {
        return Err(ImageError::corrupt(
            "zip",
            "entry extends beyond the end of the archive",
        ));
    }
    if stored {
        let range = FileRange::new(data.try_clone()?, base + m.start, m.size);
        // Writers that do not know the checksum leave the field empty.
        if m.crc == 0 {
            return Ok(Box::new(range));
        }
        return Ok(Box::new(Checked {
            inner: range,
            pos: 0,
            hashed: 0,
            crc: crc32fast::Hasher::new(),
            want: m.crc,
            size: m.size,
            at: base + m.start,
        }));
    }
    Unpacked::reader(unpack_member(data, base, len, m, false)?)
}

/// Unpacks a compressed zip entry: into memory up to [`MEM_LIMIT`] (unless `to_temp`),
/// otherwise into an anonymous temp file. Reads the compressed data in large blocks directly
/// from the archive (through the zip crate these would be 32 KiB reads, on network and WSL drives
/// many times slower). At most one byte more than the stated size is unpacked (an entry that
/// unpacks larger fills neither memory nor disk); length and CRC-32 are checked. A temp file takes
/// the stated size from the run's temp budget first ([`flown6_guard::temp`]); `to_temp` (the inner
/// archive of the exhibit itself) only from the free-space reserve.
fn unpack_member(data: &File, base: u64, len: u64, m: &ZipMember, to_temp: bool) -> Result<Spool> {
    if m.start.checked_add(m.csize).is_none_or(|e| e > len) {
        return Err(ImageError::corrupt(
            "zip",
            "entry extends beyond the end of the archive",
        ));
    }
    let range = FileRange::new(data.try_clone()?, base + m.start, m.csize);
    // Buffer no larger than the compressed data: most entries are small, and an 8 MiB buffer
    // per entry is an 8 MiB allocation (mmap/munmap and page faults) per open.
    let cap = usize::try_from(m.csize.clamp(4096, 8 << 20)).unwrap_or(8 << 20);
    let input = io::BufReader::with_capacity(cap, range);
    let (written, crc, spool) = if to_temp || m.size > MEM_LIMIT {
        let lease = if to_temp {
            flown6_guard::temp::container_lease()
        } else {
            flown6_guard::temp::lease()
        };
        lease
            .take(m.size.saturating_add(1))
            .map_err(io::Error::from)?;
        let mut sink = Sink::new(io::BufWriter::with_capacity(1 << 20, tempfile::tempfile()?));
        decode(m, input, &mut sink)?;
        let Sink(w, n, hasher) = sink;
        let crc = hasher.finalize();
        let mut tmp = w.into_inner().map_err(|e| e.into_error())?;
        tmp.seek(SeekFrom::Start(0))?;
        (n, crc, Spool::Temp(Arc::new(tmp), m.size, Arc::new(lease)))
    } else {
        let mut sink = Sink::new(Vec::with_capacity(m.size as usize));
        decode(m, input, &mut sink)?;
        let Sink(v, n, hasher) = sink;
        (n, hasher.finalize(), Spool::Mem(Arc::new(v)))
    };
    if written != m.size {
        return Err(ImageError::corrupt(
            "zip",
            format!("entry unpacks to {written} instead of {} bytes", m.size),
        ));
    }
    if crc != m.crc {
        return Err(ImageError::corrupt(
            "zip",
            "CRC-32 of the entry does not match",
        ));
    }
    Ok(spool)
}

/// Decodes entry `m` from `input` into `out`: at most `size + 1` bytes.
fn decode(m: &ZipMember, mut input: impl io::BufRead, out: &mut impl Write) -> Result<()> {
    let corrupt = |e: String| ImageError::corrupt("zip", e);
    match m.method {
        ZipMethod::Stored => {
            io::copy(&mut input.take(m.size.saturating_add(1)), out)
                .map_err(|e| corrupt(e.to_string()))?;
        }
        ZipMethod::Deflate => {
            io::copy(
                &mut flate2::bufread::DeflateDecoder::new(input).take(m.size.saturating_add(1)),
                out,
            )
            .map_err(|e| corrupt(e.to_string()))?;
        }
        ZipMethod::Lzma => {
            // Version (2 bytes), length of the properties (2 bytes, 5), then LZMA properties and
            // the stream without a size field: the size comes from the directory.
            let mut head = [0u8; 4];
            input
                .read_exact(&mut head)
                .map_err(|e| corrupt(format!("LZMA header: {e}")))?;
            if u16::from_le_bytes([head[2], head[3]]) != 5 {
                return Err(corrupt("LZMA properties length is not 5".into()));
            }
            let opts = lzma_rs::decompress::Options {
                unpacked_size: lzma_rs::decompress::UnpackedSize::UseProvided(Some(m.size)),
                // The dictionary buffer never needs to be larger than the output.
                memlimit: Some(
                    usize::try_from(m.size)
                        .unwrap_or(usize::MAX)
                        .saturating_add(4096),
                ),
                allow_incomplete: false,
            };
            lzma_rs::lzma_decompress_with_options(&mut input, out, &opts)
                .map_err(|e| corrupt(format!("LZMA: {e:?}")))?;
        }
    }
    Ok(())
}

/// Stored zip entry: read once from start to end, its CRC-32 is compared. The content is returned
/// as stored either way; a mismatch is reported as damage of the file ([`crate::damage`]).
struct Checked {
    inner: FileRange,
    pos: u64,
    /// So many bytes from the start are in `crc`.
    hashed: u64,
    crc: crc32fast::Hasher,
    want: u32,
    size: u64,
    /// Position of the data in the archive file.
    at: u64,
}

impl Read for Checked {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if self.pos == 0 {
            self.crc.reset();
            self.hashed = 0;
        }
        if n > 0 && self.pos == self.hashed {
            self.crc.update(&buf[..n]);
            self.hashed += n as u64;
            if self.hashed == self.size && self.crc.clone().finalize() != self.want {
                crate::damage::report(
                    &Arc::from("zip"),
                    crate::damage::DamageKind::Checksum,
                    self.at,
                    self.size,
                );
            }
        }
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Checked {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = self.inner.seek(pos)?;
        Ok(self.pos)
    }
}

/// Writer that counts the bytes and computes the CRC-32 along the way.
struct Sink<W>(W, u64, crc32fast::Hasher);

impl<W: Write> Sink<W> {
    fn new(w: W) -> Sink<W> {
        Sink(w, 0, crc32fast::Hasher::new())
    }
}

impl<W: Write> Write for Sink<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1 += n as u64;
        self.2.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn adb_layout_detection() {
        let mk = |p: &str| Entry {
            path: p.into(),
            ..Entry::default()
        };
        assert!(looks_like_adb_backup(&[
            mk("apps/a.b/db/x.db"),
            mk("shared/0/DCIM/1.jpg")
        ]));
        assert!(!looks_like_adb_backup(&[
            mk("apps/a.b/db/x.db"),
            mk("data/data/a.b/x")
        ]));
        assert!(!looks_like_adb_backup(&[
            mk("apps/readme.txt"),
            mk("home/x")
        ]));
    }

    use super::*;
    use crate::fs::util::days_from_civil;

    #[test]
    fn civil() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(2026, 10, 28), 20_754);
    }

    /// ADR 0065: broken header, zeroed area (end marker) and truncated end
    /// only cost the affected entries.
    #[test]
    fn damaged_tar_keeps_the_rest() {
        let dir = tempfile::tempdir().expect("tmp");
        let build = || {
            let mut b = tar::Builder::new(Vec::new());
            for i in 0..10 {
                let data = vec![b'a' + i as u8; 3000];
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                b.append_data(&mut h, format!("d/f{i}.txt"), data.as_slice())
                    .expect("append");
            }
            b.into_inner().expect("tar")
        };
        let good = build();
        // Every entry: 512 header + 3072 data.
        let stride = 512 + 3072;
        let cases: Vec<(&str, Vec<u8>, usize)> = vec![
            (
                "Header 3 kaputt",
                {
                    let mut t = good.clone();
                    t[3 * stride + 10] ^= 0xFF;
                    t
                },
                9,
            ),
            (
                "Header 4 genullt",
                {
                    let mut t = good.clone();
                    t[4 * stride..4 * stride + 512].fill(0);
                    t[4 * stride + 512..5 * stride].fill(0);
                    t
                },
                9,
            ),
            ("truncated", good[..7 * stride + 512 + 1000].to_vec(), 8),
        ];
        for (name, t, want) in cases {
            let p = dir.path().join("x.tar");
            std::fs::write(&p, &t).expect("w");
            let idx = index_tar(File::open(&p).expect("o"), "tar", &|p| Some(p.to_string()))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(idx.entries.len(), want, "{name}: {:?}", idx.damaged);
            assert!(!idx.warnings().is_empty(), "{name}: no note");
        }
        // Random bit flips: never a panic, never an endless loop.
        let mut x = 0x9E3779B97F4A7C15u64;
        for round in 0..200 {
            let mut t = good.clone();
            for _ in 0..(1 + round % 20) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let i = (x % t.len() as u64) as usize;
                t[i] ^= 1 << (x % 8);
            }
            let p = dir.path().join("r.tar");
            std::fs::write(&p, &t).expect("w");
            let _ = index_tar(File::open(&p).expect("o"), "tar", &|p| Some(p.to_string()));
        }
    }

    #[test]
    fn tar_header_detection() {
        let mut h = vec![0u8; 512];
        assert!(!looks_like_tar(&h));
        h[257..262].copy_from_slice(b"ustar");
        assert!(looks_like_tar(&h));
    }

    #[test]
    fn gnu_sparse_reported() {
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("t.tar");
        {
            let mut b = tar::Builder::new(File::create(&path).expect("ok"));
            let mut h = tar::Header::new_gnu();
            h.set_size(3);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            b.append_data(&mut h, "a.txt", &b"abc"[..]).expect("ok");
            let mut h = tar::Header::new_gnu();
            h.set_size(0);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::GNUSparse);
            h.as_gnu_mut().expect("ok").set_real_size(0);
            b.append_data(&mut h, "s.bin", &b""[..]).expect("ok");
            b.finish().expect("ok");
        }
        let src = TarSource::open(&path).expect("ok");
        assert_eq!(src.entries().len(), 1);
        let w = src.warnings();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(
            w[0].contains("s.bin") && w[0].starts_with("1 GNU sparse"),
            "{w:?}"
        );
    }
    /// A path that occurs three times in a tar (file appended again): the last copy is effective
    /// and stays at the path, the earlier ones are kept as versions under `[deleted]/copy-<n>/`.
    #[test]
    fn tar_duplicate_paths_kept() {
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("d.tar");
        {
            let mut b = tar::Builder::new(File::create(&path).expect("ok"));
            for data in [&b"old"[..], &b"middle"[..], &b"newer"[..]] {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_entry_type(tar::EntryType::Regular);
                b.append_data(&mut h, "a.txt", data).expect("ok");
            }
            b.finish().expect("ok");
        }
        let src = TarSource::open(&path).expect("ok");
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            ["[deleted]/copy-1/a.txt", "[deleted]/copy-2/a.txt", "a.txt"]
        );
        let read = |p: &str| {
            let mut v = Vec::new();
            src.open(p)
                .expect("open")
                .read_to_end(&mut v)
                .expect("read");
            v
        };
        assert_eq!(read("a.txt"), b"newer");
        assert_eq!(read("[deleted]/copy-1/a.txt"), b"old");
        assert_eq!(read("[deleted]/copy-2/a.txt"), b"middle");
        assert_eq!(src.entries()[0].deleted.as_deref(), Some("copy-1"));
        assert_eq!(
            crate::versions::locate(&src.entries()[1]).0,
            crate::versions::StateKind::Earlier
        );
        let w = src.warnings();
        assert!(
            w.iter()
                .any(|x| x.contains("2 further copies") && x.contains("a.txt")),
            "{w:?}"
        );
    }

    #[test]
    fn link_targets_leaving_the_archive() {
        assert!(!link_target_escapes("a/l", "b.txt"));
        assert!(!link_target_escapes("a/l", "../b.txt"));
        assert!(!link_target_escapes("a/b/l", "./../../c"));
        assert!(link_target_escapes("a/l", "../../x"));
        assert!(link_target_escapes("l", "../x"));
        assert!(link_target_escapes("a/l", "/etc/passwd"));
        assert!(link_target_escapes("a/l", "C:\\Windows"));
        assert!(link_target_escapes("a/l", ""));
        // Climbing out and back in still left the archive on the way.
        assert!(link_target_escapes("l", "../l2"));
    }

    /// Tar entries written with raw names (the tar library refuses `..`): unsafe ones are kept
    /// under `[unsafe]/`, links inside the archive are left out, a hard link to an entry under
    /// `[unsafe]/` resolves to its data, absolute names are counted (ADR 0065 addendum 2026-11-27).
    #[test]
    fn tar_unsafe_entries_kept() {
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("u.tar");
        {
            let mut b = tar::Builder::new(File::create(&path).expect("ok"));
            let mut add = |name: &str, et: tar::EntryType, link: &str, data: &[u8]| {
                let mut h = tar::Header::new_gnu();
                h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
                h.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_entry_type(et);
                h.set_cksum();
                b.append(&h, data).expect("ok");
            };
            add("a/b.txt", tar::EntryType::Regular, "", b"inside");
            add("../../evil.txt", tar::EntryType::Regular, "", b"evil");
            add("a/in", tar::EntryType::Symlink, "b.txt", b"");
            add("a/up", tar::EntryType::Symlink, "../../x", b"");
            add("../sym", tar::EntryType::Symlink, "b.txt", b"");
            add("h", tar::EntryType::Link, "../../evil.txt", b"");
            add("h2", tar::EntryType::Link, "/missing", b"");
            add("/abs.txt", tar::EntryType::Regular, "", b"abs");
            add("dev", tar::EntryType::Char, "", b"");
            b.finish().expect("ok");
        }
        let src = TarSource::open(&path).expect("ok");
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "[unsafe]/[..]/[..]/evil.txt",
                "[unsafe]/[..]/sym",
                "[unsafe]/a/up",
                "[unsafe]/h2",
                "a/b.txt",
                "abs.txt",
                "h"
            ]
        );
        let read = |p: &str| {
            let mut v = Vec::new();
            src.open(p)
                .expect("open")
                .read_to_end(&mut v)
                .expect("read");
            v
        };
        assert_eq!(read("[unsafe]/[..]/[..]/evil.txt"), b"evil");
        assert_eq!(read("[unsafe]/a/up"), b"../../x");
        assert_eq!(read("[unsafe]/[..]/sym"), b"b.txt");
        assert_eq!(read("[unsafe]/h2"), b"/missing");
        assert_eq!(read("h"), b"evil");
        assert_eq!(read("abs.txt"), b"abs");
        assert_eq!(src.entry("[unsafe]/h2").map(|e| e.size), Some(8));
        let w = src.warnings();
        assert!(
            w.iter().any(|x| x.starts_with(
                "tar: 4 unsafe entries kept under [unsafe]/ (1 name climbing out of the archive \
                 (..), 2 symbolic links with a target outside the archive, 1 hard link to a \
                 target not in the archive; links hold their target as content); first: \
                 \"../../evil.txt\"; 1 entry with an absolute name"
            )),
            "{w:?}"
        );
    }

    /// Without a usable central directory the entries come from the local headers: a name with
    /// `..` is kept under `[unsafe]/` there too.
    #[test]
    fn zip_recovered_unsafe_name_kept() {
        let bytes = zip_bytes(
            &[("ok.txt", b"fine"), ("../x.txt", b"climb")],
            zip::CompressionMethod::Stored,
        );
        let cd = bytes
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("central directory");
        let src = open_bytes(&bytes[..cd]).expect("recovered");
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["[unsafe]/[..]/x.txt", "ok.txt"]);
        let mut v = Vec::new();
        src.open("[unsafe]/[..]/x.txt")
            .expect("open")
            .read_to_end(&mut v)
            .expect("read");
        assert_eq!(v, b"climb");
        assert!(
            src.warnings()
                .iter()
                .any(|x| x.starts_with("zip: 1 unsafe entry kept under [unsafe]/")),
            "{:?}",
            src.warnings()
        );
    }

    /// Zip with a name twice: the last one stays at the path, the first one is kept as a version.
    #[test]
    fn zip_duplicate_paths_kept() {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        // The zip writer refuses a duplicate name; write the second one under a placeholder of
        // the same length and patch it in both headers.
        w.start_file("d/x.txt", opts).expect("ok");
        w.write_all(b"first").expect("ok");
        w.start_file("d/y.txt", opts).expect("ok");
        w.write_all(b"second").expect("ok");
        let mut bytes = w.finish().expect("ok").into_inner();
        let mut i = 0;
        while let Some(p) = bytes[i..].windows(7).position(|x| x == b"d/y.txt") {
            bytes[i + p..i + p + 7].copy_from_slice(b"d/x.txt");
            i += p + 7;
        }
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("d.zip");
        std::fs::write(&path, &bytes).expect("write");
        let src = ZipSource::open(&path).expect("open");
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["[deleted]/copy-1/d/x.txt", "d/x.txt"]);
        let read = |p: &str| {
            let mut v = Vec::new();
            src.open(p)
                .expect("open")
                .read_to_end(&mut v)
                .expect("read");
            v
        };
        assert_eq!(read("d/x.txt"), b"second");
        assert_eq!(read("[deleted]/copy-1/d/x.txt"), b"first");
        assert!(
            src.warnings().iter().any(|x| x.contains("1 further copy")),
            "{:?}",
            src.warnings()
        );
    }

    /// First-wins containers keep the first copy at the path; the later ones are numbered by
    /// their occurrence.
    #[test]
    fn keep_duplicates_first_wins() {
        let mut v: Vec<(Entry, u8)> = vec![
            (Entry::new("b", 1), 0),
            (Entry::new("a", 1), 1),
            (Entry::new("b", 2), 2),
            (Entry::new("b", 3), 3),
        ];
        let note = keep_duplicates(&mut v, "AD1", false).expect("note");
        let got: Vec<(&str, u8)> = v.iter().map(|(e, i)| (e.path.as_str(), *i)).collect();
        assert_eq!(
            got,
            [
                ("[deleted]/copy-2/b", 2),
                ("[deleted]/copy-3/b", 3),
                ("a", 1),
                ("b", 0)
            ]
        );
        assert!(note.starts_with("AD1: 2 further copies"), "{note}");
        let mut none: Vec<(Entry, u8)> = vec![(Entry::new("a", 1), 0)];
        assert!(keep_duplicates(&mut none, "x", true).is_none());
    }

    fn zip_bytes(files: &[(&str, &[u8])], method: zip::CompressionMethod) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default().compression_method(method);
        for (name, data) in files {
            w.start_file(*name, opts).expect("ok");
            w.write_all(data).expect("ok");
        }
        w.finish().expect("ok").into_inner()
    }

    /// ZIP times (ADR 0088): the MS-DOS date/time is local time without zone and is marked as
    /// such, in the central directory and when recovering from local headers; an extended
    /// timestamp (0x5455) or NTFS extra field (0x000a) gives UTC.
    #[test]
    fn zip_dos_time_is_local_extra_fields_are_utc() {
        let bytes = zip_bytes(&[("a.txt", b"hello")], zip::CompressionMethod::Stored);
        let src = open_bytes(&bytes).expect("ok");
        let e = &src.entries()[0];
        assert!(e.mtime.is_some());
        assert_eq!(e.local_times, crate::LOCAL_MTIME);
        // Without central directory: recovered from the local header, still local.
        let cd = bytes
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("central directory");
        let src = open_bytes(&bytes[..cd]).expect("recovered");
        let e = &src.entries()[0];
        assert!(e.mtime.is_some());
        assert_eq!(e.local_times, crate::LOCAL_MTIME);

        use super::super::zipscan::extra_utc_mtime;
        // Extended timestamp: flag bit 0 = modification time present.
        let mut ut = vec![0x55, 0x54, 5, 0, 1];
        ut.extend_from_slice(&1_700_000_000u32.to_le_bytes());
        assert_eq!(extra_utc_mtime(&ut), Some(1_700_000_000));
        // Flag without the modification time: no UTC time.
        let mut ut_no_m = vec![0x55, 0x54, 5, 0, 2];
        ut_no_m.extend_from_slice(&1_700_000_000u32.to_le_bytes());
        assert_eq!(extra_utc_mtime(&ut_no_m), None);
        // NTFS extra field: reserved, tag 1 (size 24) with mtime, atime, ctime as FILETIME.
        let ft = (1_700_000_000u64 + 11_644_473_600) * 10_000_000;
        let mut ntfs = vec![0x0a, 0x00, 32, 0, 0, 0, 0, 0, 1, 0, 24, 0];
        for _ in 0..3 {
            ntfs.extend_from_slice(&ft.to_le_bytes());
        }
        assert_eq!(extra_utc_mtime(&ntfs), Some(1_700_000_000));
        // Both present: the extended timestamp wins; other fields are skipped.
        let mut both = vec![0x01, 0x00, 0, 0];
        both.extend_from_slice(&ntfs);
        let mut ut2 = vec![0x55, 0x54, 5, 0, 1];
        ut2.extend_from_slice(&1_600_000_000u32.to_le_bytes());
        both.extend_from_slice(&ut2);
        assert_eq!(extra_utc_mtime(&both), Some(1_600_000_000));
        assert_eq!(extra_utc_mtime(&[]), None);
    }

    /// Opening a compressed entry again reuses the unpacked data (memory and temp file);
    /// readers stay independent of each other.
    #[test]
    fn zip_reopen_uses_unpacked_entries() {
        let small: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let big: Vec<u8> = (0..(MEM_LIMIT as usize + 100_000))
            .map(|i| (i / 4096 % 7) as u8)
            .collect();
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("x.zip");
        let bytes = zip_bytes(
            &[("a/small.bin", &small), ("a/big.vmdk", &big)],
            zip::CompressionMethod::Deflated,
        );
        std::fs::write(&path, bytes).expect("ok");
        let src = ZipSource::open(&path).expect("ok");
        for (name, want) in [("a/small.bin", &small), ("a/big.vmdk", &big)] {
            let mut r1 = src.open(name).expect("ok");
            let mut r2 = src.open(name).expect("ok");
            // Interleaved reads and seeks of two readers on the same unpacked data.
            let mut a = vec![0u8; 1000];
            let mut b = vec![0u8; 1000];
            r1.seek(SeekFrom::Start(5000)).expect("ok");
            r1.read_exact(&mut a).expect("ok");
            r2.read_exact(&mut b).expect("ok");
            assert_eq!(a, want[5000..6000]);
            assert_eq!(b, want[..1000]);
            let mut rest = Vec::new();
            r2.read_to_end(&mut rest).expect("ok");
            assert_eq!(rest.len(), want.len() - 1000);
            assert!(rest == want[1000..], "{name}");
        }
        let st = src.unpacked.state.lock().expect("ok");
        assert_eq!(st.slots.len(), 2);
        assert_eq!(st.temps, 1);
        assert!(src.unpacked.loading.lock().expect("ok").is_empty());
        drop(st);
        // Parallel opens of the same large entry (read-ahead threads): all read the same
        // bytes from one unpacked copy.
        let src = ZipSource::open(&path).expect("ok");
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let mut v = Vec::new();
                    src.open("a/big.vmdk")
                        .expect("ok")
                        .read_to_end(&mut v)
                        .expect("ok");
                    assert!(v == big);
                });
            }
        });
        let st = src.unpacked.state.lock().expect("ok");
        assert_eq!((st.slots.len(), st.temps), (1, 1));
        assert!(src.unpacked.loading.lock().expect("ok").is_empty());
    }

    #[test]
    fn nested_zip_stored_and_deflated() {
        let big = vec![7u8; 200_000];
        let inner = zip_bytes(
            &[
                ("/private/var/mobile/a.db", b"inner-a"),
                ("/private/var/big.bin", &big),
                ("extra.plist", b"from-inner"),
            ],
            zip::CompressionMethod::Deflated,
        );
        for method in [
            zip::CompressionMethod::Stored,
            zip::CompressionMethod::Deflated,
        ] {
            let dir = tempfile::tempdir().expect("ok");
            let path = dir.path().join("x.zip");
            let outer = zip_bytes(
                &[
                    ("DEV_files_full.zip", &inner),
                    ("DEV_keychain.plist", b"keys"),
                    ("extra.plist", b"from-outer"),
                ],
                method,
            );
            std::fs::write(&path, outer).expect("ok");
            let src = open_zip(&path).expect("ok");
            assert_eq!(src.kind(), "zip+zip");
            let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
            assert_eq!(
                paths,
                [
                    "DEV_keychain.plist",
                    "extra.plist",
                    "private/var/big.bin",
                    "private/var/mobile/a.db"
                ],
                "{method:?}"
            );
            let read = |p: &str| {
                let mut v = Vec::new();
                src.open(p).expect("ok").read_to_end(&mut v).expect("ok");
                v
            };
            assert_eq!(read("private/var/mobile/a.db"), b"inner-a");
            assert_eq!(read("private/var/big.bin"), big);
            assert_eq!(read("DEV_keychain.plist"), b"keys");
            assert_eq!(read("extra.plist"), b"from-inner");
            // Hash over the archive as given, not over a temp file.
            assert_eq!(
                src.image_hash().expect("ok"),
                hash_files(std::slice::from_ref(&path)).expect("ok")
            );
        }
    }

    /// Damaged inner zip: the outer one stays readable, with a note.
    #[test]
    fn damaged_inner_zip_is_a_warning() {
        let mut seed = 1u32;
        let noise: Vec<u8> = (0..150_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (seed >> 16) as u8
            })
            .collect();
        let inner = zip_bytes(&[("a.bin", &noise)], zip::CompressionMethod::Stored);
        let mut outer = zip_bytes(
            &[
                ("DEV_files_full.zip", &inner),
                ("DEV_keychain.plist", b"keys"),
            ],
            zip::CompressionMethod::Deflated,
        );
        // In the middle of the compressed data of the first entry (header 30 bytes + name).
        let csize = u32::from_le_bytes([outer[18], outer[19], outer[20], outer[21]]) as usize;
        assert!(csize > 100_000);
        for b in &mut outer[30 + 18 + csize / 2..30 + 18 + csize / 2 + 64] {
            *b ^= 0x55;
        }
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("x.zip");
        std::fs::write(&path, outer).expect("ok");
        let src = open_zip(&path).expect("ok");
        assert_eq!(src.kind(), "zip");
        let w = src.warnings();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("DEV_files_full.zip"), "{w:?}");
        let mut v = Vec::new();
        src.open("DEV_keychain.plist")
            .expect("ok")
            .read_to_end(&mut v)
            .expect("ok");
        assert_eq!(v, b"keys");
        assert!(src.open("DEV_files_full.zip").is_err());
    }

    /// Entry that unpacks larger than stated in the directory: error, and the
    /// temp file does not grow beyond the stated size.
    #[test]
    fn unpack_to_temp_is_bounded_by_declared_size() {
        let big = vec![0u8; 4 << 20];
        let mut z = zip_bytes(&[("big.bin", &big)], zip::CompressionMethod::Deflated);
        // Set the uncompressed size in the central directory (offset 24 in the entry) to 1000.
        let cd = z.windows(4).rposition(|w| w == b"PK\x01\x02").expect("ok");
        z[cd + 24..cd + 28].copy_from_slice(&1000u32.to_le_bytes());
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("x.zip");
        std::fs::write(&path, &z).expect("ok");
        let data = File::open(&path).expect("ok");
        let ar = zip::ZipArchive::new(File::open(&path).expect("ok")).expect("ok");
        let m = zip_member(&ar, &data, 0, 0).expect("ok");
        assert_eq!(m.size, 1000);
        match unpack_member(&data, 0, z.len() as u64, &m, true) {
            Err(ImageError::Corrupt { detail, .. }) => {
                assert!(detail.contains("1001 instead of 1000"), "{detail}")
            }
            other => panic!("{:?}", other.map(|_| ())),
        }
    }

    /// Compressed entries are unpacked without the archive lock: size and CRC-32 from the
    /// directory apply. An entry that unpacks larger than stated is an error
    /// (previously it was unpacked into memory without limit), the rest stay readable.
    #[test]
    fn deflated_member_is_bounded_and_checked() {
        let big: Vec<u8> = (0..(1u32 << 20)).map(|i| (i / 4096) as u8).collect();
        let good = zip_bytes(
            &[("a.bin", &big), ("b.txt", b"hallo")],
            zip::CompressionMethod::Deflated,
        );
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("x.zip");
        let read = |src: &ZipSource, p: &str| -> Result<Vec<u8>> {
            let mut v = Vec::new();
            src.open(p)?.read_to_end(&mut v)?;
            Ok(v)
        };
        std::fs::write(&path, &good).expect("ok");
        let src = ZipSource::open(&path).expect("ok");
        // Read in parallel: the same bytes from all threads.
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..8 {
                        assert_eq!(read(&src, "a.bin").expect("ok"), big);
                        assert_eq!(read(&src, "b.txt").expect("ok"), b"hallo");
                    }
                });
            }
        });
        // First entry in the central directory: CRC-32 at 16, uncompressed size at 24.
        let cd = good
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("ok");
        for (at, val, want) in [
            (24, 1000u32, "1001 instead of 1000"),
            (16, 0xDEAD_BEEF, "CRC-32"),
        ] {
            let mut z = good.clone();
            z[cd + at..cd + at + 4].copy_from_slice(&val.to_le_bytes());
            std::fs::write(&path, &z).expect("ok");
            let src = ZipSource::open(&path).expect("ok");
            match read(&src, "a.bin") {
                Err(ImageError::Corrupt { detail, .. }) => {
                    assert!(detail.contains(want), "{detail}")
                }
                other => panic!("{want}: {:?}", other.map(|v| v.len())),
            }
            assert_eq!(read(&src, "b.txt").expect("ok"), b"hallo");
        }
    }

    #[test]
    fn small_inner_zip_stays_a_file() {
        let inner = zip_bytes(&[("a.txt", b"a")], zip::CompressionMethod::Stored);
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("x.zip");
        let big = vec![1u8; 100_000];
        std::fs::write(
            &path,
            zip_bytes(
                &[("attach.zip", &inner), ("data.bin", &big)],
                zip::CompressionMethod::Deflated,
            ),
        )
        .expect("ok");
        let src = open_zip(&path).expect("ok");
        assert_eq!(src.kind(), "zip");
        assert_eq!(src.entries().len(), 2);
    }

    /// Hand-made zip entry: `(name, method, stored data, uncompressed data)`.
    struct Raw<'a> {
        name: &'a str,
        method: u16,
        data: Vec<u8>,
        plain: &'a [u8],
        /// Sizes only in a data descriptor (`Some(with signature)`).
        descriptor: Option<bool>,
    }

    fn deflate(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b).expect("ok");
        e.finish().expect("ok")
    }

    /// Local headers, central directory and end record; returns the archive and the offset of
    /// the central directory.
    fn build(entries: &[Raw<'_>]) -> (Vec<u8>, usize) {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for e in entries {
            let at = out.len() as u32;
            let crc = crc32fast::hash(e.plain);
            let (c, u) = (e.data.len() as u32, e.plain.len() as u32);
            let flags: u16 = if e.descriptor.is_some() { 8 } else { 0 };
            let (hc, hs, hu) = if e.descriptor.is_some() {
                (0, 0, 0)
            } else {
                (crc, c, u)
            };
            let mut fixed = Vec::new();
            fixed.extend_from_slice(&20u16.to_le_bytes());
            fixed.extend_from_slice(&flags.to_le_bytes());
            fixed.extend_from_slice(&e.method.to_le_bytes());
            fixed.extend_from_slice(&0u16.to_le_bytes());
            fixed.extend_from_slice(&0x5b21u16.to_le_bytes()); // 2025-09-01
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&fixed);
            for v in [hc, hs, hu] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(e.name.as_bytes());
            out.extend_from_slice(&e.data);
            if let Some(sig) = e.descriptor {
                if sig {
                    out.extend_from_slice(b"PK\x07\x08");
                }
                for v in [crc, c, u] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&fixed);
            for v in [crc, c, u] {
                central.extend_from_slice(&v.to_le_bytes());
            }
            central.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0u8; 12]);
            central.extend_from_slice(&at.to_le_bytes());
            central.extend_from_slice(e.name.as_bytes());
        }
        let cd = out.len();
        out.extend_from_slice(&central);
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&(cd as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        (out, cd)
    }

    fn read_all(src: &ZipSource, p: &str) -> Result<Vec<u8>> {
        let mut v = Vec::new();
        src.open(p)?.read_to_end(&mut v)?;
        Ok(v)
    }

    fn open_bytes(bytes: &[u8]) -> Result<ZipSource> {
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("x.zip");
        std::fs::write(&path, bytes).expect("ok");
        open_zip(&path)
    }

    fn sample<'a>(big: &'a [u8], small: &'a [u8]) -> Vec<Raw<'a>> {
        vec![
            Raw {
                name: "dir/a.bin",
                method: 8,
                data: deflate(big),
                plain: big,
                descriptor: Some(true),
            },
            Raw {
                name: "b.txt",
                method: 0,
                data: small.to_vec(),
                plain: small,
                descriptor: None,
            },
            Raw {
                name: "c.bin",
                method: 8,
                data: deflate(small),
                plain: small,
                descriptor: Some(false),
            },
            Raw {
                name: "d.bz2data",
                method: 12,
                data: b"BZh9 not really".to_vec(),
                plain: b"x",
                descriptor: None,
            },
        ]
    }

    /// Damaged or missing central directory: the entries are recovered from the local headers
    /// (with data descriptors, with and without signature), with a warning.
    #[test]
    fn zip_without_central_directory_is_recovered() {
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 253) as u8).collect();
        let small = b"PK\x03\x04 looks like a header but is content".to_vec();
        let (good, cd) = build(&sample(&big, &small));
        // The intact archive reads through the zip library; the bzip2 entry is only listed.
        let src = open_bytes(&good).expect("ok");
        assert_eq!(read_all(&src, "dir/a.bin").expect("ok"), big);
        let w = src.warnings();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(
            w[0].contains("bzip2 (12) not supported: d.bz2data"),
            "{w:?}"
        );
        assert!(matches!(
            read_all(&src, "d.bz2data"),
            Err(ImageError::Unsupported(_))
        ));

        let mut corrupt = good.clone();
        for b in &mut corrupt[cd..] {
            *b ^= 0x5a;
        }
        let mut zeroed_sig = good.clone();
        zeroed_sig[cd..cd + 4].copy_from_slice(b"XXXX");
        for damaged in [
            good[..cd].to_vec(),
            good[..cd + 30].to_vec(),
            corrupt,
            zeroed_sig,
        ] {
            let src = open_bytes(&damaged).expect("recovered");
            let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
            assert_eq!(paths, ["b.txt", "c.bin", "d.bz2data", "dir/a.bin"]);
            let w = src.warnings();
            assert!(
                w[0].contains("central directory damaged or missing"),
                "{w:?}"
            );
            assert!(w[0].contains("4 entries recovered"), "{w:?}");
            assert!(w.iter().any(|w| w.contains("bzip2")), "{w:?}");
            assert_eq!(read_all(&src, "dir/a.bin").expect("ok"), big);
            assert_eq!(read_all(&src, "b.txt").expect("ok"), small);
            assert_eq!(read_all(&src, "c.bin").expect("ok"), small);
            assert!(read_all(&src, "d.bz2data").is_err());
            let e = &src.entries()[0];
            assert_eq!(e.size, small.len() as u64);
            assert_eq!(e.mtime, Some(days_from_civil(2025, 9, 1) * 86_400));
        }
    }

    /// Truncated inside an entry or garbage between entries: the entries before it stay
    /// readable, the scan stops with a warning.
    #[test]
    fn zip_scan_stops_at_corrupt_entry() {
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 253) as u8).collect();
        let small = b"hello".to_vec();
        let entries = sample(&big, &small);
        let (good, _) = build(&entries);
        let second = good
            .windows(4)
            .enumerate()
            .filter(|(_, w)| *w == b"PK\x03\x04")
            .map(|(i, _)| i)
            .nth(1)
            .expect("ok");
        // Cut in the middle of the first (descriptor) entry: nothing to recover.
        assert!(open_bytes(&good[..second / 2]).is_err());
        // Cut in the middle of the stored entry: the first stays.
        let cut = second + 30 + "b.txt".len() + 2;
        let src = open_bytes(&good[..cut]).expect("ok");
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["dir/a.bin"]);
        assert!(
            src.warnings()
                .iter()
                .any(|w| w.contains("b.txt") && w.contains("truncated")),
            "{:?}",
            src.warnings()
        );
        assert_eq!(read_all(&src, "dir/a.bin").expect("ok"), big);
        // Overwritten header of the second entry.
        let mut bad = good[..good.len() - 30].to_vec();
        bad[second..second + 4].copy_from_slice(b"\0\0\0\0");
        let src = open_bytes(&bad).expect("ok");
        assert_eq!(src.entries().len(), 1);
        assert!(
            src.warnings()
                .iter()
                .any(|w| w.contains(&format!("no local file header at offset {second}"))),
            "{:?}",
            src.warnings()
        );
    }

    /// LZMA entries (method 14) are unpacked, through the central directory and the scan.
    #[test]
    fn zip_lzma_entry() {
        let plain: Vec<u8> = (0..100_000u32)
            .map(|i| (i / 100 % 26) as u8 + b'a')
            .collect();
        let mut alone = Vec::new();
        lzma_rs::lzma_compress(&mut &plain[..], &mut alone).expect("ok");
        // LZMA-alone: 5 bytes properties, 8 bytes size, stream → zip: version, length 5, props.
        let mut data = vec![0x10, 0x02, 5, 0];
        data.extend_from_slice(&alone[..5]);
        data.extend_from_slice(&alone[13..]);
        let (z, cd) = build(&[Raw {
            name: "l.txt",
            method: 14,
            data,
            plain: &plain,
            descriptor: None,
        }]);
        for bytes in [z.clone(), z[..cd].to_vec()] {
            let src = open_bytes(&bytes).expect("ok");
            assert_eq!(read_all(&src, "l.txt").expect("ok"), plain);
        }
    }
}
