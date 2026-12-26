//! Versions of a file (ADR 0064): deleted files, files from shadow copies and other
//! earlier states lie in `entries()` under `[deleted]/<state>/<path>` (ADR 0026), so that every
//! path stays unique. For display they belong at their original location: this module
//! splits such paths, assigns the state to a kind and groups all versions of a path
//! together. Imager (tree), processing (case) and viewer (table) use the same logic.

use crate::{DELETED_DIR, Entry};

/// Kind of a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StateKind {
    /// Allocated file in the current state.
    Current,
    /// From a shadow copy (VSS) with number (1 = oldest).
    Snapshot(usize),
    /// Earlier state of a file system with versions (session of a CD, generation, checkpoint),
    /// or a further copy of a path that occurs more than once in an archive (`copy-<n>`).
    Earlier,
    /// Deleted, content recovered from the metadata (may be overwritten).
    Deleted,
    /// Deleted, only the name is known (journals, directory remnants) – no content.
    NameOnly,
    /// Carved: without path and name, does not belong in the tree.
    Carved,
}

impl StateKind {
    /// Short name for database and API: `current`, `snapshot`, `earlier`, `deleted`, `name-only`,
    /// `carved`.
    pub fn as_str(self) -> &'static str {
        match self {
            StateKind::Current => "current",
            StateKind::Snapshot(_) => "snapshot",
            StateKind::Earlier => "earlier",
            StateKind::Deleted => "deleted",
            StateKind::NameOnly => "name-only",
            StateKind::Carved => "carved",
        }
    }
}

/// Assigns a state (`deleted` of an [`Entry`]) to its kind. A discriminator of a further file
/// with the same path (`mft#81`, [`crate::STATE_DISC`]) does not change the kind.
pub fn state_kind(state: Option<&str>, size: u64) -> StateKind {
    let Some(s) = state else {
        return StateKind::Current;
    };
    let s = s.split_once(crate::STATE_DISC).map_or(s, |(base, _)| base);
    if let Some(n) = s.strip_prefix("vss-").and_then(|n| n.parse().ok()) {
        return StateKind::Snapshot(n);
    }
    if s == "carved" || s.starts_with("carved-") {
        return StateKind::Carved;
    }
    // NTFS: `$UsnJrnl`, `$I30` slack and `$LogFile` only yield names; so does an MFT remnant
    // without data, and a directory entry without data (ext4 `dirent`) too. FAT also calls its
    // deleted entries `dirent`, but yields the content.
    // APFS: an earlier state (`xid-<n>`) without content is the earlier name of a file that
    // still exists (renamed or moved), or a deleted file whose extents could not be read back.
    if matches!(s, "usn" | "i30" | "logfile")
        || ((matches!(s, "mft" | "dirent") || s.starts_with("xid-")) && size == 0)
    {
        return StateKind::NameOnly;
    }
    if s.starts_with("session")
        || s.starts_with("gen")
        || s.starts_with("checkpoint")
        || s.starts_with("copy-")
    {
        return StateKind::Earlier;
    }
    StateKind::Deleted
}

/// Splits a path from `entries()`: `(state, original path)`. The `[deleted]` folder
/// may also lie under a prefix (partition, volume in the image): `p2/[deleted]/mft/a/b` →
/// `(Some("mft"), "p2/a/b")`. Paths without `[deleted]` come back unchanged. The state keeps a
/// discriminator of a further file with the same path (`mft#81`); [`state_kind`] ignores it.
pub fn split_state(path: &str) -> (Option<&str>, std::borrow::Cow<'_, str>) {
    // Without allocation: runs per entry (millions of times for large images).
    let dl = DELETED_DIR.len();
    let marked = |s: &str| s.len() > dl && s.starts_with(DELETED_DIR) && s.as_bytes()[dl] == b'/';
    let at = if marked(path) {
        Some(0)
    } else {
        path.match_indices('/')
            .map(|(i, _)| i + 1)
            .find(|&i| marked(&path[i..]))
    };
    let Some(at) = at else {
        return (None, path.into());
    };
    let rest = &path[at + dl + 1..];
    let Some((state, orig)) = rest.split_once('/') else {
        return (None, path.into());
    };
    if at == 0 {
        (Some(state), orig.into())
    } else {
        (Some(state), format!("{}{orig}", &path[..at]).into())
    }
}

/// Is `name` [`DELETED_DIR`], possibly already in further brackets (`[[deleted]]`)? Such a name
/// from the source is reserved and gets one more pair ([`real_name`]).
fn is_reserved(name: &str) -> bool {
    let inner = name.trim_start_matches('[');
    let open = name.len() - inner.len();
    let word = inner.trim_end_matches(']');
    open > 0 && inner.len() - word.len() == open && word == "deleted"
}

/// The name of a real file or folder as a path component: `[deleted]` belongs to FLOW's own tree
/// of deleted files, so a real `[deleted]` is written `[[deleted]]`, a real `[[deleted]]`
/// `[[[deleted]]]` and so on (ADR 0064 addendum 2026-12-26). `None`: the name stays as it is.
/// Reversed by [`source_name`].
pub fn real_name(name: &str) -> Option<String> {
    is_reserved(name).then(|| format!("[{name}]"))
}

/// The name in the source for a name written by [`real_name`]; `None` if it was not changed.
pub fn source_name(name: &str) -> Option<&str> {
    (is_reserved(name) && name != DELETED_DIR).then(|| &name[1..name.len() - 1])
}

/// Writes the real names of a path with [`real_name`]; `None` if nothing changes. With `state`
/// (`deleted` of the entry) the first `[deleted]/<state>` (also `<state>#<disc>`) is FLOW's own
/// and stays; without it every `[deleted]` is a real name.
pub fn real_path(path: &str, state: Option<&str>) -> Option<String> {
    // Without allocation for all other paths (millions of entries).
    if !path.contains(DELETED_DIR) {
        return None;
    }
    let segs: Vec<&str> = path.split('/').collect();
    let own = state.and_then(|s| {
        (0..segs.len().saturating_sub(1)).find(|&i| {
            segs[i] == DELETED_DIR
                && segs[i + 1]
                    .strip_prefix(s)
                    .is_some_and(|r| r.is_empty() || r.starts_with(crate::STATE_DISC))
        })
    });
    let mut changed = false;
    let out: Vec<std::borrow::Cow<'_, str>> = segs
        .iter()
        .enumerate()
        .map(|(i, s)| match real_name(s) {
            Some(n) if own != Some(i) => {
                changed = true;
                n.into()
            }
            _ => (*s).into(),
        })
        .collect();
    changed.then(|| out.join("/"))
}

/// The path as it stands in the source for one with names written by [`real_name`] (also the
/// path that runs before 2026-12-26 gave the file); `None` if it holds no such name. FLOW's own
/// `[deleted]/<state>` stays. The name of a stream (`:ads`) after a file name stays too.
pub fn source_path(path: &str) -> Option<String> {
    if !path.contains("[[deleted]]") {
        return None;
    }
    let mut changed = false;
    let out: Vec<String> = path
        .split('/')
        .map(|seg| {
            let (name, stream) = match seg.find(':') {
                Some(i) => seg.split_at(i),
                None => (seg, ""),
            };
            match source_name(name) {
                Some(n) => {
                    changed = true;
                    format!("{n}{stream}")
                }
                None => seg.to_string(),
            }
        })
        .collect();
    changed.then(|| out.join("/"))
}

/// Note for the run report when files lie at names written by [`real_name`].
pub fn real_names_note(entries: &[Entry]) -> Option<String> {
    let mut n = 0u64;
    let mut first = None;
    for e in entries {
        if let Some(p) = source_path(&e.path) {
            n += 1;
            first.get_or_insert_with(|| format!("{} (in the source {p})", e.path));
        }
    }
    let first = first?;
    Some(format!(
        "{n} file(s) with a real file or folder name [deleted] in the path: it is shown as \
         [[deleted]], because [deleted]/ holds the deleted files FLOW found; first: {first}"
    ))
}

/// Discriminator suffix of a duplicate deleted name as runs before 2026-11-27 appended it to the
/// file name (`a.txt.81`, `a.txt.83-41`, `a.txt.4711.2`; an alternate data stream after it,
/// `a.txt.81:ads`): `(name without it, discriminator)`. Whether it is one, only the existence of
/// the name without it in the same state tells (a real name may end in `.2024` too).
pub fn legacy_dup_suffix(name: &str) -> Option<(String, &str)> {
    // The stream part (`:ads`, `:rsrc`) stays after the name.
    let (base, stream) = match name.find(':') {
        Some(i) => (&name[..i], &name[i..]),
        None => (name, ""),
    };
    let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit());
    // `.<n>`, `.<n>-<m>` and `.<n>.<k>` (FAT: start cluster, then a counter).
    let mut cut = None;
    if let Some((head, last)) = base.rsplit_once('.') {
        if digits(last) {
            cut = Some(head.len());
            if let Some((h2, prev)) = head.rsplit_once('.')
                && digits(prev)
                && !h2.is_empty()
                && h2.contains('.')
            {
                // Only when what remains still has an extension of its own (`a.txt.4711.2`).
                cut = Some(h2.len());
            }
        } else if let Some((a, b)) = last.split_once('-')
            && digits(a)
            && digits(b)
        {
            cut = Some(head.len());
        }
    }
    let at = cut.filter(|&c| c > 0)?;
    let disc = &base[at + 1..];
    Some((format!("{}{stream}", &base[..at]), disc))
}

/// Path of a duplicate deleted file in the encoding of runs before 2026-11-27 for one in the
/// current encoding: `[deleted]/mft#81/d/a.txt` → `[deleted]/mft/d/a.txt.81` (a stream after the
/// discriminator: `a.txt.81:ads`). `None` without a discriminator.
pub fn legacy_dup_path(path: &str) -> Option<String> {
    let (at, state, rest) = state_segment(path)?;
    let (base, disc) = state.split_once(crate::STATE_DISC)?;
    let (dir, name) = match rest.rfind('/') {
        Some(i) => (&rest[..=i], &rest[i + 1..]),
        None => ("", rest),
    };
    let name = match name.find(':') {
        Some(i) => format!("{}.{disc}{}", &name[..i], &name[i..]),
        None => format!("{name}.{disc}"),
    };
    Some(format!(
        "{}{}/{base}/{dir}{name}",
        &path[..at],
        crate::DELETED_DIR
    ))
}

/// The current encoding of a path that a run before 2026-11-27 wrote for a duplicate deleted
/// file: `[deleted]/mft/d/a.txt.81` → `[deleted]/mft#81/d/a.txt`. `None` if the name has no
/// such suffix; whether it was one, the caller checks (the path without it exists in the same
/// state, or the record is found under the new path).
pub fn reencode_legacy_dup(path: &str) -> Option<String> {
    let (at, state, rest) = state_segment(path)?;
    if state.contains(crate::STATE_DISC) {
        return None;
    }
    let (dir, name) = match rest.rfind('/') {
        Some(i) => (&rest[..=i], &rest[i + 1..]),
        None => ("", rest),
    };
    let (name, disc) = legacy_dup_suffix(name)?;
    Some(format!(
        "{}{}/{state}{}{disc}/{dir}{name}",
        &path[..at],
        crate::DELETED_DIR,
        crate::STATE_DISC
    ))
}

/// `(position of "[deleted]", state, path after the state)` of a path with a state segment.
fn state_segment(path: &str) -> Option<(usize, &str, &str)> {
    let dl = DELETED_DIR.len();
    let marked = |s: &str| s.len() > dl && s.starts_with(DELETED_DIR) && s.as_bytes()[dl] == b'/';
    let at = if marked(path) {
        0
    } else {
        path.match_indices('/')
            .map(|(i, _)| i + 1)
            .find(|&i| marked(&path[i..]))?
    };
    let (state, rest) = path[at + dl + 1..].split_once('/')?;
    Some((at, state, rest))
}

/// Like [`split_state`], with kind.
pub fn locate(e: &Entry) -> (StateKind, std::borrow::Cow<'_, str>) {
    let (state, orig) = split_state(&e.path);
    let state = e.deleted.as_deref().or(state);
    (entry_kind(state, e.size, e.recorded_size), orig)
}

/// Like [`state_kind`], knowing the size the file system still names: a deleted file whose
/// content was overwritten is deleted, not a bare name.
pub fn entry_kind(state: Option<&str>, size: u64, recorded_size: Option<u64>) -> StateKind {
    match state_kind(state, size) {
        StateKind::NameOnly if recorded_size.is_some() => StateKind::Deleted,
        k => k,
    }
}

/// The content of the entry is not known: only its name (journals, directory remnants), or the
/// file system still names a size whose data is lost (`recorded_size`). Such an entry reads as
/// zero bytes, but it is no empty file: it gets no hash (not the SHA-256 of zero bytes), so it
/// never groups as a duplicate of real empty files nor matches a hash list.
pub fn content_unknown(path: &str, size: u64, recorded_size: Option<u64>) -> bool {
    size == 0
        && (recorded_size.is_some() || state_kind(split_state(path).0, 0) == StateKind::NameOnly)
}

/// [`content_unknown`] of an entry.
pub fn entry_content_unknown(e: &Entry) -> bool {
    e.size == 0
        && (e.recorded_size.is_some()
            || state_kind(e.deleted.as_deref().or(split_state(&e.path).0), 0)
                == StateKind::NameOnly)
}

/// Relation of a version to the current state of the same file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compare {
    /// There is no file under this path today.
    NoCurrent,
    /// Size and modification time (or hash) match.
    Same,
    /// Different.
    Differs,
    /// Not comparable (no content).
    Unknown,
}

impl Compare {
    pub fn as_str(self) -> &'static str {
        match self {
            Compare::NoCurrent => "no-current",
            Compare::Same => "same",
            Compare::Differs => "differs",
            Compare::Unknown => "unknown",
        }
    }
}

/// Compares a version with the current state: by hash if both have one, otherwise by
/// size and modification time.
pub fn compare(
    kind: StateKind,
    v: (u64, Option<i64>, Option<&str>),
    cur: Option<(u64, Option<i64>, Option<&str>)>,
) -> Compare {
    let Some(cur) = cur else {
        return Compare::NoCurrent;
    };
    if kind == StateKind::NameOnly {
        return Compare::Unknown;
    }
    if let (Some(a), Some(b)) = (v.2, cur.2) {
        return if a.eq_ignore_ascii_case(b) {
            Compare::Same
        } else {
            Compare::Differs
        };
    }
    if v.0 == cur.0 && v.1 == cur.1 {
        Compare::Same
    } else {
        Compare::Differs
    }
}

/// Order of the versions of a path: current first, then shadow copies from newest to oldest,
/// earlier states, deleted ones, bare names.
pub fn version_order(k: StateKind) -> (u8, std::cmp::Reverse<usize>) {
    match k {
        StateKind::Current => (0, std::cmp::Reverse(0)),
        StateKind::Snapshot(n) => (1, std::cmp::Reverse(n)),
        StateKind::Earlier => (2, std::cmp::Reverse(0)),
        StateKind::Deleted => (3, std::cmp::Reverse(0)),
        StateKind::NameOnly => (4, std::cmp::Reverse(0)),
        StateKind::Carved => (5, std::cmp::Reverse(0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_states_also_below_a_prefix() {
        assert_eq!(split_state("a/b.txt"), (None, "a/b.txt".into()));
        assert_eq!(
            split_state("[deleted]/vss-2/Windows/x"),
            (Some("vss-2"), "Windows/x".into())
        );
        assert_eq!(
            split_state("p2/[deleted]/mft/a/b"),
            (Some("mft"), "p2/a/b".into())
        );
        assert_eq!(split_state("[deleted]"), (None, "[deleted]".into()));
    }

    /// A real folder `[deleted]` is never taken for FLOW's tree of deleted files, and its name can
    /// always be told from any other real name.
    #[test]
    fn real_deleted_folders_are_unambiguous() {
        assert_eq!(real_name("[deleted]").as_deref(), Some("[[deleted]]"));
        assert_eq!(real_name("[[deleted]]").as_deref(), Some("[[[deleted]]]"));
        for n in [
            "deleted",
            "[deleted",
            "deleted]",
            "[[deleted]",
            "[Deleted]",
            "x[deleted]",
            "",
        ] {
            assert_eq!(real_name(n), None, "{n}");
            assert_eq!(source_name(n), None, "{n}");
        }
        assert_eq!(source_name("[[deleted]]"), Some("[deleted]"));
        assert_eq!(source_name("[deleted]"), None);

        assert_eq!(real_path("a/b.txt", None), None);
        assert_eq!(
            real_path("[deleted]/mft/a.txt", None).as_deref(),
            Some("[[deleted]]/mft/a.txt")
        );
        assert_eq!(real_path("[deleted]/mft/a.txt", Some("mft")), None);
        assert_eq!(real_path("p2/[deleted]/mft#81/a.txt", Some("mft")), None);
        // A deleted file that lay in a real folder of that name.
        let p = real_path("[deleted]/vss-1/d/[deleted]/a.txt", Some("vss-1")).expect("changed");
        assert_eq!(p, "[deleted]/vss-1/d/[[deleted]]/a.txt");
        assert_eq!(
            source_path(&p).as_deref(),
            Some("[deleted]/vss-1/d/[deleted]/a.txt")
        );
        assert_eq!(split_state("[[deleted]]/mft/a.txt").0, None);
        assert_eq!(
            split_state(&p),
            (Some("vss-1"), "d/[[deleted]]/a.txt".into())
        );
        assert_eq!(
            source_path("x/[[deleted]]:ads").as_deref(),
            Some("x/[deleted]:ads")
        );
        assert_eq!(source_path("[deleted]/mft/a.txt"), None);
    }

    /// A further deleted file with the same path keeps its true path; its discriminator lies in
    /// the state, so it stacks with the other versions (ADR 0064 addendum 2026-11-27).
    #[test]
    fn duplicate_names_keep_their_path() {
        let e = crate::Entry::deleted_in("mft", Some("81"), "docs/twice.txt", 15);
        assert_eq!(e.path, "[deleted]/mft#81/docs/twice.txt");
        assert_eq!(e.deleted.as_deref(), Some("mft"));
        let (state, orig) = split_state("p2/[deleted]/mft#81/docs/twice.txt");
        assert_eq!((state, &*orig), (Some("mft#81"), "p2/docs/twice.txt"));
        assert_eq!(state_kind(state, 15), StateKind::Deleted);
        assert_eq!(state_kind(Some("usn#83-41"), 0), StateKind::NameOnly);
        assert_eq!(
            legacy_dup_path("p2/[deleted]/mft#81/docs/twice.txt:ads").as_deref(),
            Some("p2/[deleted]/mft/docs/twice.txt.81:ads")
        );
        assert_eq!(
            reencode_legacy_dup("p2/[deleted]/mft/docs/twice.txt.81:ads").as_deref(),
            Some("p2/[deleted]/mft#81/docs/twice.txt:ads")
        );
        assert_eq!(
            reencode_legacy_dup("[deleted]/usn/report.txt.83-41").as_deref(),
            Some("[deleted]/usn#83-41/report.txt")
        );
        assert_eq!(
            reencode_legacy_dup("[deleted]/dirent/a.txt.4711.2").as_deref(),
            Some("[deleted]/dirent#4711.2/a.txt")
        );
        assert_eq!(
            legacy_dup_path("[deleted]/dirent#4711.2/a.txt").as_deref(),
            Some("[deleted]/dirent/a.txt.4711.2")
        );
        assert_eq!(reencode_legacy_dup("[deleted]/mft/twice.txt"), None);
        assert_eq!(reencode_legacy_dup("docs/twice.txt.81"), None);
        assert_eq!(legacy_dup_path("[deleted]/mft/twice.txt"), None);
        assert_eq!(legacy_dup_suffix("v1.2"), Some(("v1".to_string(), "2")));
        assert_eq!(legacy_dup_suffix(".81"), None);
        assert_eq!(legacy_dup_suffix("notes.txt"), None);
    }

    #[test]
    fn kinds() {
        assert_eq!(state_kind(None, 1), StateKind::Current);
        assert_eq!(state_kind(Some("vss-3"), 1), StateKind::Snapshot(3));
        assert_eq!(state_kind(Some("mft"), 10), StateKind::Deleted);
        assert_eq!(state_kind(Some("mft"), 0), StateKind::NameOnly);
        assert_eq!(state_kind(Some("usn"), 0), StateKind::NameOnly);
        assert_eq!(state_kind(Some("carved"), 9), StateKind::Carved);
        assert_eq!(state_kind(Some("session-1"), 9), StateKind::Earlier);
        assert_eq!(state_kind(Some("copy-2"), 9), StateKind::Earlier);
        assert_eq!(state_kind(Some("unalloc"), 9), StateKind::Deleted);
        assert_eq!(state_kind(Some("xid-5"), 0), StateKind::NameOnly);
        assert_eq!(state_kind(Some("xid-5"), 14), StateKind::Deleted);
    }

    #[test]
    fn content_unknown_only_without_data() {
        assert!(content_unknown("[deleted]/usn/a.txt", 0, None));
        assert!(content_unknown("p1/[deleted]/i30/a.txt", 0, None));
        assert!(content_unknown(
            "[deleted]/journal/gone/over.bin",
            0,
            Some(50_000)
        ));
        // A real empty file, deleted or not, has the hash of zero bytes.
        assert!(!content_unknown("$BadClus", 0, None));
        assert!(!content_unknown("[deleted]/journal/empty.txt", 0, None));
        assert!(!content_unknown("[deleted]/mft/a.txt", 10, None));
        let mut e = Entry::deleted("usn", "[deleted]/usn/x", 0);
        assert!(entry_content_unknown(&e));
        e = Entry::deleted("journal", "[deleted]/journal/x", 0);
        assert!(!entry_content_unknown(&e));
        e.recorded_size = Some(9);
        assert!(entry_content_unknown(&e));
    }

    #[test]
    fn compares() {
        let k = StateKind::Snapshot(1);
        assert_eq!(compare(k, (1, Some(5), None), None), Compare::NoCurrent);
        assert_eq!(
            compare(k, (1, Some(5), None), Some((1, Some(5), None))),
            Compare::Same
        );
        assert_eq!(
            compare(k, (1, Some(5), None), Some((1, Some(6), None))),
            Compare::Differs
        );
        assert_eq!(
            compare(k, (1, Some(5), Some("AB")), Some((2, Some(6), Some("ab")))),
            Compare::Same
        );
        assert_eq!(
            compare(StateKind::NameOnly, (0, None, None), Some((1, None, None))),
            Compare::Unknown
        );
    }
}
