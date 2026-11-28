//! Image files on the host, read normally or past the operating system's file cache.
//!
//! Right after an acquisition the image files are still in the file cache: an ordinary read
//! would check the cached pages, not what reached the target disk. [`open_container_uncached`]
//! opens a block image (raw, E01, AFF4) with uncached handles: Linux `O_DIRECT`, Windows
//! `FILE_FLAG_NO_BUFFERING` (both need buffer, offset and length aligned to [`ALIGN`]; every read
//! goes through an aligned bounce buffer), macOS `F_NOCACHE` (keeps the reads out of the cache,
//! but pages already cached may still be served). The readers themselves are the same as for
//! every other image, so the verification of a fresh acquisition does not depend on the code
//! that wrote it.
//!
//! The mode applies to the files opened while [`open_container_uncached`] runs (a thread-local
//! switch for the opening thread); the opened handles then read uncached from every thread.

use crate::container::util::PosRead;
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io;
use std::path::Path;

/// Alignment of buffer, offsets and lengths for uncached reads: a multiple of every common
/// logical sector size (512 and 4096 bytes).
pub(crate) const ALIGN: usize = 4096;

thread_local! {
    static UNCACHED: Cell<bool> = const { Cell::new(false) };
    static BOUNCE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// A host file of an image: a normal handle, or an uncached one (see the module).
pub(crate) struct HostFile {
    file: File,
    uncached: bool,
}

impl From<File> for HostFile {
    fn from(file: File) -> HostFile {
        HostFile {
            file,
            uncached: false,
        }
    }
}

impl HostFile {
    /// Opens `path`; uncached while [`open_container_uncached`] runs on this thread. An uncached
    /// handle is tried at once (first block), so that a file system that does not allow it
    /// fails here and not in the middle of the reading.
    pub(crate) fn open(path: &Path) -> io::Result<HostFile> {
        if !UNCACHED.with(Cell::get) {
            return File::open(path).map(HostFile::from);
        }
        let f = HostFile {
            file: open_uncached(path)?,
            uncached: true,
        };
        let mut probe = [0u8; 1];
        f.pos_read(0, &mut probe)?;
        Ok(f)
    }

    pub(crate) fn len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }
}

impl PosRead for HostFile {
    fn pos_read(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        if !self.uncached || buf.is_empty() {
            return self.file.pos_read(off, buf);
        }
        let a = ALIGN as u64;
        let start = off / a * a;
        let end = (off + buf.len() as u64).div_ceil(a) * a;
        let span = (end - start) as usize;
        BOUNCE.with(|b| {
            let mut b = b.borrow_mut();
            if b.len() < span + ALIGN {
                b.resize(span + ALIGN, 0);
            }
            let skip = (ALIGN - b.as_ptr() as usize % ALIGN) % ALIGN;
            let win = &mut b[skip..skip + span];
            let mut done = 0usize;
            while done < span {
                match self.file.pos_read(start + done as u64, &mut win[done..]) {
                    Ok(0) => break,
                    Ok(n) => {
                        done += n;
                        // Uncached reads deliver whole blocks: a short read is the end of file.
                        if !done.is_multiple_of(ALIGN) {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            let lead = (off - start) as usize;
            let n = done.saturating_sub(lead).min(buf.len());
            buf[..n].copy_from_slice(&win[lead..lead + n]);
            Ok(n)
        })
    }
}

/// Opens a block image like [`crate::open_container`], with uncached handles for the image
/// files (raw, E01, AFF4; see the module). An error if the file system does not allow uncached
/// reads – the caller then reads normally and says so.
pub fn open_container_uncached(path: &Path) -> crate::Result<crate::Container> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            UNCACHED.with(|u| u.set(false));
        }
    }
    UNCACHED.with(|u| u.set(true));
    let _reset = Reset;
    crate::open_container(path)
}

#[cfg(target_os = "linux")]
fn open_uncached(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(path)
}

#[cfg(target_os = "macos")]
fn open_uncached(path: &Path) -> io::Result<File> {
    use std::os::fd::AsRawFd;
    let f = File::open(path)?;
    // SAFETY: fcntl on a file descriptor owned by `f`; F_NOCACHE only changes caching.
    if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(f)
}

#[cfg(windows)]
fn open_uncached(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    /// `FILE_FLAG_NO_BUFFERING` (winbase.h).
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_NO_BUFFERING)
        .open(path)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn open_uncached(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "uncached reading is not implemented on this system",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Reads at arbitrary offsets and lengths give the file's bytes (aligned bounce buffer,
    /// short end).
    #[test]
    fn uncached_reads_match_the_file() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("f.bin");
        let data: Vec<u8> = (0..(3 * ALIGN as u32 * 100 + 12_345))
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8)
            .collect();
        File::create(&p)
            .and_then(|mut f| f.write_all(&data))
            .expect("write");
        UNCACHED.with(|u| u.set(true));
        let f = HostFile::open(&p);
        UNCACHED.with(|u| u.set(false));
        // Some file systems (tmpfs) refuse uncached handles: nothing to test there.
        let Ok(f) = f else { return };
        assert!(f.uncached);
        for (off, len) in [
            (0u64, 100usize),
            (4095, 3),
            (8191, 4098),
            (500_000, 300_000),
            (data.len() as u64 - 7, 100),
        ] {
            let mut b = vec![0u8; len];
            let n = crate::container::util::pread(&f, off, &mut b).expect("read");
            let want = &data[off as usize..(off as usize + len).min(data.len())];
            assert_eq!(&b[..n], want, "at {off}");
        }
        let mut b = [0u8; 10];
        assert_eq!(f.pos_read(data.len() as u64 + 5, &mut b).expect("eof"), 0);
    }

    #[test]
    fn the_switch_applies_only_while_opening() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("raw.dd");
        std::fs::write(&p, vec![7u8; 8192]).expect("write");
        let _ = open_container_uncached(&p);
        assert!(!UNCACHED.with(Cell::get));
        assert!(!HostFile::open(&p).expect("open").uncached);
    }
}
