//! raw (dd): one file or segments `name.001`, `name.002`, … of fixed size.

use crate::util::{Finish, ImageWriter, Suspended, numbered};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

pub struct RawWriter {
    base: PathBuf,
    /// Segment size; `None` = one file.
    segment: Option<u64>,
    files: Vec<PathBuf>,
    out: Option<BufWriter<File>>,
    in_segment: u64,
    total: u64,
}

impl RawWriter {
    /// `path` is the target file (`fall.raw`) or, for segments, the name without number (`fall` → `fall.001`).
    pub fn create(path: &Path, segment: Option<u64>) -> io::Result<RawWriter> {
        let mut w = RawWriter {
            base: path.to_path_buf(),
            segment: segment.filter(|s| *s > 0),
            files: Vec::new(),
            out: None,
            in_segment: 0,
            total: 0,
        };
        w.next_file()?;
        Ok(w)
    }

    /// First file that `create` would create.
    pub fn first_file(path: &Path, segment: Option<u64>) -> PathBuf {
        if segment.is_some_and(|s| s > 0) {
            numbered(path, 1)
        } else {
            path.to_path_buf()
        }
    }

    fn next_file(&mut self) -> io::Result<()> {
        if let Some(mut o) = self.out.take() {
            o.flush()?;
            o.get_ref().sync_all()?;
        }
        let p = match self.segment {
            Some(_) => numbered(&self.base, self.files.len() + 1),
            None => self.base.clone(),
        };
        let f = File::options()
            .write(true)
            .create_new(true)
            .open(&p)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    io::Error::new(e.kind(), format!("{} already exists", p.display()))
                } else {
                    e
                }
            })?;
        self.files.push(p);
        self.out = Some(BufWriter::with_capacity(4 << 20, f));
        self.in_segment = 0;
        Ok(())
    }
}

impl ImageWriter for RawWriter {
    fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let room = match self.segment {
                Some(s) => {
                    if self.in_segment >= s {
                        self.next_file()?;
                    }
                    (s - self.in_segment) as usize
                }
                None => usize::MAX,
            };
            let n = data.len().min(room);
            if let Some(o) = self.out.as_mut() {
                o.write_all(&data[..n])?;
            }
            self.in_segment += n as u64;
            self.total += n as u64;
            data = &data[n..];
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>, _fin: &Finish) -> io::Result<Vec<PathBuf>> {
        let flushed = match self.out.take() {
            Some(mut o) => o.flush().and_then(|()| o.get_ref().sync_all()),
            None => Ok(()),
        };
        // If finalizing fails (e.g. target full), no half image is left behind.
        if let Err(e) = flushed {
            self.abort();
            return Err(e);
        }
        Ok(std::mem::take(&mut self.files))
    }

    fn abort(mut self: Box<Self>) {
        self.out = None;
        for f in &self.files {
            let _ = std::fs::remove_file(f);
        }
    }

    fn suspend(mut self: Box<Self>) -> Option<Suspended> {
        if self.segment.is_some() {
            self.abort();
            return None;
        }
        // Write what can still be written; an error (target full) is expected here.
        let mut out = self.out.take()?;
        let _ = out.flush();
        let (f, _) = out.into_parts();
        let _ = f.sync_all();
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        Some(Suspended {
            kept: len.min(self.total),
            state: None,
        })
    }

    fn checkpoint(&mut self) -> io::Result<Option<Suspended>> {
        // Segmented raw is not resumable (see `suspend`).
        if self.segment.is_some() {
            return Ok(None);
        }
        let Some(o) = self.out.as_mut() else {
            return Ok(None);
        };
        o.flush()?;
        o.get_ref().sync_data()?;
        Ok(Some(Suspended {
            kept: self.total,
            state: None,
        }))
    }
}
