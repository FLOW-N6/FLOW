//! Alternate data streams of files and folders of the running system (Windows, ADR 0061 addendum
//! 2026-12-26). Listed through a handle that may only read attributes: nothing is opened for
//! writing and the last-access time does not change.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{
    ERROR_BAD_LENGTH, ERROR_HANDLE_EOF, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FileStreamInfo,
    GetFileInformationByHandleEx, GetVolumeInformationByHandleW,
};

/// `FILE_NAMED_STREAMS` (winnt.h), flag of a volume.
const FILE_NAMED_STREAMS: u32 = 0x0004_0000;

/// Largest list of one file. NTFS keeps it far below (the attribute list ends at 256 KiB).
const MAX_LIST: usize = 16 << 20;

/// A named data stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stream {
    pub name: OsString,
    pub size: u64,
    pub allocated: u64,
}

/// Named data streams of the file or folder `p` in the order of the file system; empty on file
/// systems without streams. `follow`: `p` itself may be a link (root of the selection).
pub(crate) fn streams(p: &Path, follow: bool) -> io::Result<Vec<Stream>> {
    let link = if follow {
        0
    } else {
        FILE_FLAG_OPEN_REPARSE_POINT
    };
    let f = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | link)
        .open(p)?;
    // u64: the structure must be aligned to 8 bytes.
    let mut buf = vec![0u64; 512];
    loop {
        // SAFETY: the handle belongs to `f` and lives across the call; the buffer has the given
        // number of bytes and the alignment of the structure.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                f.as_raw_handle(),
                FileStreamInfo,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
            )
        };
        if ok != 0 {
            let bytes: Vec<u8> = buf.iter().flat_map(|v| v.to_ne_bytes()).collect();
            return parse(&bytes)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "list not readable"));
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error().map(|c| c as u32) {
            // A folder without streams.
            Some(ERROR_HANDLE_EOF) => return Ok(Vec::new()),
            Some(ERROR_MORE_DATA | ERROR_INSUFFICIENT_BUFFER | ERROR_BAD_LENGTH)
                if buf.len() * 8 < MAX_LIST =>
            {
                buf = vec![0u64; buf.len() * 4];
            }
            _ if !supported(&f) => return Ok(Vec::new()),
            _ => return Err(e),
        }
    }
}

/// Does the volume of `f` have named streams? If it does not say: yes, so that the error of the
/// query is reported.
fn supported(f: &File) -> bool {
    let mut flags = 0u32;
    // SAFETY: the handle lives across the call; every unused output is null with length 0.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            f.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            std::ptr::null_mut(),
            0,
        )
    };
    ok == 0 || flags & FILE_NAMED_STREAMS != 0
}

/// `FILE_STREAM_INFO` list: next offset, length of the name in bytes, size, allocated size,
/// `:name:$DATA` in UTF-16.
fn parse(b: &[u8]) -> Option<Vec<Stream>> {
    let u32_at = |o: usize| Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?));
    let u64_at = |o: usize| Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?));
    let mut out = Vec::new();
    let mut at = 0usize;
    loop {
        let next = u32_at(at)? as usize;
        let len = u32_at(at + 4)? as usize;
        let name: Vec<u16> = b
            .get(at + 24..at + 24 + len)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let colon = u16::from(b':');
        let mut parts = name.split(|c| *c == colon).skip(1);
        // `::$DATA` is the content of the file itself.
        if let Some(n) = parts.next().filter(|n| !n.is_empty()) {
            out.push(Stream {
                name: OsString::from_wide(n),
                size: u64_at(at + 8)?,
                allocated: u64_at(at + 16)?,
            });
        }
        if next == 0 {
            return Some(out);
        }
        at = at.checked_add(next)?;
    }
}

/// Path to open the stream `name` of `base`. With the type, so that a name ending in a dot or a
/// space stays as it is.
pub(crate) fn stream_path(base: &Path, name: &OsStr) -> PathBuf {
    // Without a separator at the end (`root.join("")`); the root of a drive keeps its own.
    let mut s = base.components().collect::<PathBuf>().into_os_string();
    s.push(":");
    s.push(name);
    s.push(":$DATA");
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_streams_of_files_and_folders() {
        let d = tempfile::tempdir().expect("tmp");
        let f = d.path().join("a.txt");
        std::fs::write(&f, b"main").expect("w");
        assert_eq!(streams(&f, false).expect("none"), []);
        assert_eq!(streams(d.path(), false).expect("none"), []);
        // More than the first buffer holds, and names Windows would shorten.
        for i in 0..60 {
            let n = format!("stream number {i} with a long name {}", "x".repeat(60));
            std::fs::write(stream_path(&f, OsStr::new(&n)), b"s").expect("s");
        }
        std::fs::write(stream_path(&f, OsStr::new("dot. ")), b"12345").expect("s");
        std::fs::write(stream_path(d.path(), OsStr::new("dir")), b"12").expect("s");
        let s = streams(&f, false).expect("streams");
        assert_eq!(s.len(), 61);
        assert!(s.iter().any(|x| x.name == "dot. " && x.size == 5));
        let s = streams(&d.path().join(""), true).expect("streams");
        assert_eq!((s.len(), s[0].size), (1, 2));
        assert_eq!(
            std::fs::read(stream_path(&d.path().join(""), &s[0].name)).expect("read"),
            b"12"
        );
        assert!(streams(&d.path().join("missing"), false).is_err());
    }

    #[test]
    fn damaged_lists_are_refused() {
        assert_eq!(parse(&[]), None);
        let mut b = vec![0u8; 24];
        b[4] = 200;
        assert_eq!(parse(&b), None);
        b[4] = 0;
        b[0] = 16;
        assert_eq!(parse(&b), None);
    }
}
