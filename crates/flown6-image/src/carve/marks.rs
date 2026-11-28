//! End markers far ahead of a header: the end-of-central-directory of a ZIP (`PK\x05\x06`) and
//! `%%EOF`/`%PDF-` of a PDF. A header without a valid end is searched up to 4 GiB (ZIP) or
//! 1 GiB (PDF) ahead. Every piece of the device is searched once for all of them, shared by all
//! threads, and only for as long as a thread still needs it: with a cache per thread (or none
//! at all) every fragmented ZIP or PDF read the same gigabytes again, and on several threads
//! the run read many times the size of the unallocated space.
//!
//! The marks of a piece depend only on the bytes of the device, so the result stays independent
//! of the number of threads and of the order in which the pieces are searched.

use super::read_full;
use crate::BlockDevice;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

/// Granularity of the index.
pub(super) const PIECE: u64 = 1 << 20;
/// Pieces kept before old ones are dropped (1 GiB of index; its size is a few bytes per piece).
const MIN_KEEP: usize = 1024;
/// Bytes after a mark that belong to it (EOCD: up to the offset of the central directory).
const TAIL: usize = 20;

/// A marker at an absolute device offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mark {
    /// `PK\x05\x06` with size and offset of the central directory (if readable).
    Eocd(Option<(u32, u32)>),
    /// `%%EOF`.
    PdfEof,
    /// `%PDF-`.
    PdfStart,
}

type Piece = Arc<[(u64, Mark)]>;
type Slot = Arc<OnceLock<Piece>>;

/// Marks per piece, shared by the threads of one carving run.
pub(super) struct Marks {
    /// Pieces and the size above which pieces far behind are dropped.
    pieces: Mutex<(HashMap<u64, Slot>, usize)>,
    /// Pieces this far behind the requesting position are dropped (other threads may still be
    /// a few segments behind; if they need a dropped piece, it is searched again).
    keep_behind: u64,
}

impl Marks {
    pub(super) fn new(keep_behind: u64) -> Marks {
        Marks {
            pieces: Mutex::new((HashMap::new(), MIN_KEEP)),
            keep_behind: keep_behind.div_ceil(PIECE),
        }
    }

    fn piece(&self, dev: &dyn BlockDevice, no: u64) -> Piece {
        let slot = {
            let mut guard = self.lock();
            let (map, limit) = &mut *guard;
            if map.len() > *limit {
                // Amortised: only after the map has doubled since the last time.
                let min = no.saturating_sub(self.keep_behind);
                map.retain(|&k, _| k >= min);
                *limit = (2 * map.len()).max(MIN_KEEP);
            }
            map.entry(no).or_default().clone()
        };
        // Searched outside the map's lock; a thread that needs the same piece meanwhile waits
        // for it instead of reading it a second time (threads searching ahead from neighbouring
        // segments ask for the same pieces at the same time).
        slot.get_or_init(|| search(dev, no)).clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (HashMap<u64, Slot>, usize)> {
        self.pieces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Marks in one piece: those that start in it (the bytes after it are read along).
fn search(dev: &dyn BlockDevice, no: u64) -> Piece {
    let start = no * PIECE;
    let mut buf = vec![0u8; PIECE as usize + TAIL];
    let got = read_full(dev, start, &mut buf);
    let buf = &buf[..got];
    let own = got.min(PIECE as usize);
    let mut out = Vec::new();
    for (i, &b) in buf[..own].iter().enumerate() {
        if b != b'P' && b != b'%' {
            continue;
        }
        let Some(w) = buf.get(i..i + 5) else { break };
        let mark = match w {
            [b'P', b'K', 5, 6, _] => {
                let fields = buf.get(i + 12..i + 20).map(|f| {
                    let v = |o: usize| u32::from_le_bytes([f[o], f[o + 1], f[o + 2], f[o + 3]]);
                    (v(0), v(4))
                });
                Mark::Eocd(fields)
            }
            b"%%EOF" => Mark::PdfEof,
            b"%PDF-" => Mark::PdfStart,
            _ => continue,
        };
        out.push((start + i as u64, mark));
    }
    out.into()
}

/// View of a thread on [`Marks`]: keeps the pieces of the current search window so that
/// consecutive candidates do not ask the shared index again.
pub(super) struct MarkView<'a> {
    shared: &'a Marks,
    local: BTreeMap<u64, Piece>,
}

impl<'a> MarkView<'a> {
    pub(super) fn new(shared: &'a Marks) -> MarkView<'a> {
        MarkView {
            shared,
            local: BTreeMap::new(),
        }
    }

    /// Calls `f` for the marks in `from..to` (absolute) in ascending order until it returns
    /// `false`.
    pub(super) fn each(
        &mut self,
        dev: &dyn BlockDevice,
        from: u64,
        to: u64,
        mut f: impl FnMut(u64, Mark) -> bool,
    ) {
        let to = to.min(dev.size());
        if from >= to {
            return;
        }
        let first = from / PIECE;
        // Pieces before the start are no longer needed by this thread (candidates ascend
        // within a segment; a new segment simply asks the shared index again).
        if self.local.keys().next().is_some_and(|&k| k < first) {
            self.local = self.local.split_off(&first);
        }
        for no in first..=(to - 1) / PIECE {
            let piece = match self.local.get(&no) {
                Some(p) => p.clone(),
                None => {
                    let p = self.shared.piece(dev, no);
                    self.local.insert(no, p.clone());
                    p
                }
            };
            let lo = piece.partition_point(|&(at, _)| at < from);
            for &(at, mark) in &piece[lo..] {
                if at >= to || !f(at, mark) {
                    return;
                }
            }
        }
    }
}
