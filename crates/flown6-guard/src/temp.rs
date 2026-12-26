//! Temp-space budget of a run.
//!
//! Evidence decides how much FLOW writes to the temp folder: a decompressed `.gz`/`.tar.gz`/ADB
//! backup, an iTunes backup unpacked from an archive (each entry only bounded by its declared
//! size), a SQLite or LevelDB copy of a huge (sparse) file that a description matches. Without a
//! limit such evidence fills the temp disk and takes down the run and everything else on it.
//!
//! Every temp write goes through a [`Lease`]. There are two kinds:
//!
//! - **Artifact leases** ([`lease`]): copies made for one artifact or derived from evidence
//!   content. They count against one shared budget per process (= per run), by default
//!   [`DEFAULT_LIMIT`], configurable with [`ENV_LIMIT`] (`FLOWN6_TEMP_LIMIT`, bytes with an
//!   optional `K`/`M`/`G`/`T` suffix, binary). A lease gives its bytes back when it is dropped.
//! - **Container leases** ([`container_lease`]): unpacking the exhibit the examiner chose itself
//!   (top-level `.tar.gz`, ADB backup, iTunes backup in a zip). Its size is legitimately the size
//!   of the evidence, so it does not count against the budget.
//!
//! Both kinds stop when the temp folder's free space would drop below a reserve
//! ([`DEFAULT_RESERVE`], [`ENV_RESERVE`]). A refused write fails with an I/O error carrying a
//! [`TempError`]; the artifact (or container) ends with that error and the run continues.

use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// Budget of all artifact temp copies of a run, in bytes (suffix `K`/`M`/`G`/`T` allowed).
pub const ENV_LIMIT: &str = "FLOWN6_TEMP_LIMIT";
/// Free space that must stay in the temp folder, in bytes (suffix allowed).
pub const ENV_RESERVE: &str = "FLOWN6_TEMP_RESERVE";
/// Default budget: 20 GiB.
pub const DEFAULT_LIMIT: u64 = 20 << 30;
/// Default reserve: 2 GiB.
pub const DEFAULT_RESERVE: u64 = 2 << 30;
/// Free space is queried at most once per this many written bytes of a lease.
const CHECK_STEP: u64 = 64 << 20;

/// A temp write was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TempError {
    /// The run's artifact budget would be exceeded.
    Budget { used: u64, needed: u64, limit: u64 },
    /// The temp folder would drop below the reserve.
    Disk {
        free: u64,
        reserve: u64,
        dir: PathBuf,
    },
}

impl fmt::Display for TempError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TempError::Budget {
                used,
                needed,
                limit,
            } => write!(
                f,
                "temp space budget of the run exceeded: {} in use, {} more needed, limit {} \
                 (set {ENV_LIMIT} to raise it)",
                mib(*used),
                mib(*needed),
                mib(*limit)
            ),
            TempError::Disk { free, reserve, dir } => write!(
                f,
                "temp space low: only {} free in {} (reserve {}, set {ENV_RESERVE} to change it)",
                mib(*free),
                dir.display(),
                mib(*reserve)
            ),
        }
    }
}

impl std::error::Error for TempError {}

impl From<TempError> for io::Error {
    fn from(e: TempError) -> io::Error {
        io::Error::other(e)
    }
}

fn mib(b: u64) -> String {
    format!("{} MiB", b >> 20)
}

/// Is `e` a refused temp write (as opposed to an I/O error of the source)?
pub fn is_temp_error(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|i| i.is::<TempError>())
}

/// Parses a byte count with an optional binary suffix (`512M`, `50G`, `1T`, `1048576`).
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let s = s
        .strip_suffix(['b', 'B'])
        .filter(|r| r.ends_with(|c: char| c.is_ascii_alphabetic()))
        .unwrap_or(s);
    let s = s.strip_suffix(['i', 'I']).unwrap_or(s);
    let (num, shift) = match s.chars().last()? {
        'k' | 'K' => (&s[..s.len() - 1], 10),
        'm' | 'M' => (&s[..s.len() - 1], 20),
        'g' | 'G' => (&s[..s.len() - 1], 30),
        't' | 'T' => (&s[..s.len() - 1], 40),
        _ => (s, 0),
    };
    num.trim().parse::<u64>().ok()?.checked_mul(1u64 << shift)
}

/// Shared temp budget (one per process; tests make their own).
#[derive(Debug)]
pub struct TempBudget {
    limit: u64,
    reserve: u64,
    dir: PathBuf,
    used: AtomicU64,
    /// Free space for tests instead of the real query.
    fake_free: Option<u64>,
}

impl TempBudget {
    pub fn new(limit: u64, reserve: u64, dir: PathBuf) -> TempBudget {
        TempBudget {
            limit,
            reserve,
            dir,
            used: AtomicU64::new(0),
            fake_free: None,
        }
    }

    /// Like [`TempBudget::new`], with a fixed free space instead of the file system's (tests).
    pub fn with_free_space(limit: u64, reserve: u64, free: u64) -> TempBudget {
        TempBudget {
            fake_free: Some(free),
            ..TempBudget::new(limit, reserve, std::env::temp_dir())
        }
    }

    /// The process-wide budget: limits from the environment, the system temp folder.
    pub fn global() -> &'static Arc<TempBudget> {
        static G: OnceLock<Arc<TempBudget>> = OnceLock::new();
        G.get_or_init(|| {
            let env = |name| std::env::var(name).ok().and_then(|v| parse_size(&v));
            Arc::new(TempBudget::new(
                env(ENV_LIMIT).unwrap_or(DEFAULT_LIMIT),
                env(ENV_RESERVE).unwrap_or(DEFAULT_RESERVE),
                std::env::temp_dir(),
            ))
        })
    }

    /// Bytes currently held by artifact leases.
    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// New artifact lease (counts against the budget).
    pub fn lease(self: &Arc<Self>) -> Lease {
        Lease::new(self.clone(), true)
    }

    /// New container lease (only the free-space reserve applies).
    pub fn container_lease(self: &Arc<Self>) -> Lease {
        Lease::new(self.clone(), false)
    }

    /// Bytes an optional large copy (preview of a big video) may take now: free space without the
    /// reserve and without what the artifact budget may still claim, so that a preview never costs
    /// the run an artifact. 0 if the free space is unknown.
    pub fn spare(&self) -> u64 {
        self.free()
            .unwrap_or(0)
            .saturating_sub(self.reserve)
            .saturating_sub(self.limit.saturating_sub(self.used()))
    }

    fn free(&self) -> Option<u64> {
        self.fake_free.or_else(|| free_space(&self.dir))
    }

    /// Is there room for `step` more bytes above the reserve?
    fn check_disk(&self, step: u64) -> Result<(), TempError> {
        match self.free() {
            Some(free) if free < self.reserve.saturating_add(step) => Err(TempError::Disk {
                free,
                reserve: self.reserve,
                dir: self.dir.clone(),
            }),
            _ => Ok(()),
        }
    }
}

/// Bytes of one temp copy (or a group of copies with the same lifetime). Dropping the lease
/// gives the bytes back to the budget; drop it together with the temp file or folder.
#[derive(Debug)]
pub struct Lease {
    budget: Arc<TempBudget>,
    counted: bool,
    bytes: AtomicU64,
    /// Free space was last checked for writes up to this many bytes of the lease.
    checked: AtomicU64,
}

impl Lease {
    fn new(budget: Arc<TempBudget>, counted: bool) -> Lease {
        Lease {
            budget,
            counted,
            bytes: AtomicU64::new(0),
            checked: AtomicU64::new(0),
        }
    }

    /// Bytes held.
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    /// Takes `n` more bytes: refused if the budget (artifact lease) or the free space of the
    /// temp folder does not allow it. Nothing is taken on refusal.
    pub fn take(&self, n: u64) -> Result<(), TempError> {
        if n == 0 {
            return Ok(());
        }
        let b = &self.budget;
        if self.counted {
            let before = b.used.fetch_add(n, Ordering::AcqRel);
            if before.saturating_add(n) > b.limit {
                b.used.fetch_sub(n, Ordering::AcqRel);
                return Err(TempError::Budget {
                    used: before,
                    needed: n,
                    limit: b.limit,
                });
            }
        }
        let after = self.bytes.fetch_add(n, Ordering::AcqRel).saturating_add(n);
        if after > self.checked.load(Ordering::Acquire) {
            let step = n.max(CHECK_STEP);
            if let Err(e) = b.check_disk(step) {
                self.give_back(n);
                return Err(e);
            }
            self.checked.fetch_max(after + step, Ordering::AcqRel);
        }
        Ok(())
    }

    /// Gives back `n` bytes (a temp file of this lease was deleted early).
    pub fn give_back(&self, n: u64) {
        let n = n.min(self.bytes.load(Ordering::Acquire));
        self.bytes.fetch_sub(n, Ordering::AcqRel);
        if self.counted {
            self.budget.used.fetch_sub(n, Ordering::AcqRel);
        }
    }

    /// Writer that takes its bytes from this lease before writing them.
    pub fn writer<W: Write>(&self, inner: W) -> LeaseWriter<'_, W> {
        LeaseWriter { lease: self, inner }
    }

    /// `io::copy` from `r` to `w`, the written bytes taken from this lease.
    pub fn copy<R: Read + ?Sized, W: Write>(&self, r: &mut R, w: W) -> io::Result<u64> {
        let mut w = self.writer(w);
        let n = io::copy(r, &mut w)?;
        w.flush()?;
        Ok(n)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.counted {
            self.budget
                .used
                .fetch_sub(*self.bytes.get_mut(), Ordering::AcqRel);
        }
    }
}

/// See [`Lease::writer`].
pub struct LeaseWriter<'a, W> {
    lease: &'a Lease,
    inner: W,
}

impl<W> LeaseWriter<'_, W> {
    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for LeaseWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.lease.take(buf.len() as u64)?;
        match self.inner.write(buf) {
            Ok(n) => {
                self.lease.give_back((buf.len() - n) as u64);
                Ok(n)
            }
            Err(e) => {
                self.lease.give_back(buf.len() as u64);
                Err(e)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// New artifact lease of the process-wide budget.
pub fn lease() -> Lease {
    TempBudget::global().lease()
}

/// New container lease of the process-wide budget (free-space reserve only).
pub fn container_lease() -> Lease {
    TempBudget::global().container_lease()
}

/// Free bytes for unprivileged users on the file system of `dir`; `None` if unknown.
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: c is a valid C string; st is fully written by statvfs.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast)]
        Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let w: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free = 0u64;
        // SAFETY: w is NUL-terminated; the output pointer points to a u64.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                w.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = dir;
        None
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1048576"), Some(1 << 20));
        assert_eq!(parse_size("50G"), Some(50 << 30));
        assert_eq!(parse_size(" 512m "), Some(512 << 20));
        assert_eq!(parse_size("2GiB"), Some(2 << 30));
        assert_eq!(parse_size("1T"), Some(1 << 40));
        assert_eq!(parse_size("4KB"), Some(4 << 10));
        assert_eq!(parse_size("x"), None);
        assert_eq!(parse_size(""), None);
        assert_eq!(parse_size("99999999999T"), None);
    }

    #[test]
    fn budget_is_shared_and_given_back() {
        let b = Arc::new(TempBudget::with_free_space(1000, 0, u64::MAX));
        let a = b.lease();
        let c = b.lease();
        a.take(600).unwrap();
        let e = c.take(500).unwrap_err();
        assert!(matches!(e, TempError::Budget { used: 600, .. }), "{e}");
        assert_eq!(c.bytes(), 0);
        c.take(400).unwrap();
        assert_eq!(b.used(), 1000);
        drop(a);
        assert_eq!(b.used(), 400);
        c.take(500).unwrap();
        c.give_back(300);
        assert_eq!(b.used(), 600);
        drop(c);
        assert_eq!(b.used(), 0);
    }

    #[test]
    fn spare_leaves_reserve_and_open_budget() {
        let b = Arc::new(TempBudget::with_free_space(20 << 30, 2 << 30, 30 << 30));
        assert_eq!(b.spare(), 8 << 30);
        // What the run already holds is no longer in the free space, so it is not kept twice.
        let l = b.lease();
        l.take(5 << 30).expect("take");
        assert_eq!(b.spare(), 13 << 30);
        let tight = Arc::new(TempBudget::with_free_space(20 << 30, 2 << 30, 10 << 30));
        assert_eq!(tight.spare(), 0);
    }

    #[test]
    fn container_lease_ignores_budget_but_not_reserve() {
        let b = Arc::new(TempBudget::with_free_space(10, 0, u64::MAX));
        let l = b.container_lease();
        l.take(1 << 30).unwrap();
        assert_eq!(b.used(), 0);
        let low = Arc::new(TempBudget::with_free_space(u64::MAX, 2 << 30, 1 << 30));
        let e = low.container_lease().take(1).unwrap_err();
        assert!(matches!(e, TempError::Disk { .. }));
        let e = low.lease().take(1).unwrap_err();
        assert!(e.to_string().contains("temp space low"), "{e}");
        assert_eq!(low.used(), 0);
    }

    #[test]
    fn writer_stops_at_the_limit() {
        let b = Arc::new(TempBudget::with_free_space(3 << 20, 0, u64::MAX));
        let l = b.lease();
        let mut src = io::repeat(7).take(10 << 20);
        let mut out = Vec::new();
        let e = l.copy(&mut src, &mut out).unwrap_err();
        assert!(is_temp_error(&e), "{e}");
        assert!(e.to_string().contains(ENV_LIMIT), "{e}");
        assert!(out.len() as u64 <= 3 << 20);
        assert_eq!(l.bytes(), out.len() as u64);
        assert!(!is_temp_error(&io::Error::other("x")));
    }

    #[test]
    fn real_free_space_is_known() {
        let d = tempfile::tempdir().unwrap();
        assert!(free_space(d.path()).is_some_and(|f| f > 0));
    }
}
