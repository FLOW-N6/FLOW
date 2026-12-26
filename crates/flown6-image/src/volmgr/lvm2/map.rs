//! Generic mapping device for all volume managers (LVM2, MD, LDM): a logical volume is
//! a sorted list of segments; each segment maps a logical range onto a
//! source device (linear, striped or zeros) – like the device-mapper targets `linear`,
//! `striped` and `zero`.

use crate::BlockDevice;
use std::io;
use std::sync::Arc;

/// Maximum number of segments of a volume (thin LVs and snapshots can have many).
pub(crate) const MAX_SEGMENTS: usize = 4_000_000;

/// Target of a segment.
#[derive(Clone)]
pub(crate) enum Target {
    /// Reads zeros (thin gaps, `zero`).
    Zero,
    /// Where the data lies is not known (damaged metadata): reading is an error.
    Lost,
    /// Contiguous from `off` on `dev`.
    Linear { dev: Arc<dyn BlockDevice>, off: u64 },
    /// Round-robin in blocks of `chunk` bytes across `areas` (device, start offset).
    Striped {
        areas: Vec<(Arc<dyn BlockDevice>, u64)>,
        chunk: u64,
    },
}

#[derive(Clone)]
pub(crate) struct Segment {
    pub start: u64,
    pub len: u64,
    pub target: Target,
}

/// A device assembled from segments. Gaps between segments read as zeros.
pub(crate) struct MapDevice {
    segs: Vec<Segment>,
    size: u64,
}

impl MapDevice {
    /// `segs` may be unsorted; overlaps are discarded (the first one wins).
    pub(crate) fn new(mut segs: Vec<Segment>, size: u64) -> MapDevice {
        segs.retain(|s| s.len > 0 && s.start < size);
        segs.sort_by_key(|s| s.start);
        let mut out: Vec<Segment> = Vec::with_capacity(segs.len());
        for mut s in segs {
            if let Some(last) = out.last() {
                let end = last.start.saturating_add(last.len);
                if s.start < end {
                    continue;
                }
            }
            s.len = s.len.min(size - s.start);
            out.push(s);
        }
        MapDevice { segs: out, size }
    }

    /// Bytes of the volume whose segments lie past the end of their source device (truncated
    /// image); they read as zeros.
    pub(crate) fn beyond_end(&self) -> u64 {
        // Part of `len` bytes from `off` that lies past the end of `dev`.
        let cut = |dev: &Arc<dyn BlockDevice>, off: u64, len: u64| {
            len - len.min(dev.size().saturating_sub(off))
        };
        let of = |s: &Segment| match &s.target {
            Target::Zero | Target::Lost => 0,
            Target::Linear { dev, off } => cut(dev, *off, s.len),
            Target::Striped { areas, chunk } => {
                let row = chunk.saturating_mul(areas.len() as u64);
                if row == 0 {
                    return 0;
                }
                let (full, rest) = (s.len / row * chunk, s.len % row);
                areas
                    .iter()
                    .enumerate()
                    .map(|(i, (dev, off))| {
                        let last = rest.saturating_sub(i as u64 * chunk).min(*chunk);
                        cut(dev, *off, full + last)
                    })
                    .fold(0, u64::saturating_add)
            }
        };
        self.segs.iter().map(of).fold(0, u64::saturating_add)
    }

    /// Start offset in the source device `dev` if the whole volume is a single linear segment
    /// on exactly this device.
    pub(crate) fn contiguous_on(&self, dev: &Arc<dyn BlockDevice>) -> Option<u64> {
        match self.segs.as_slice() {
            [
                Segment {
                    start: 0,
                    len,
                    target: Target::Linear { dev: d, off },
                },
            ] if *len == self.size && Arc::ptr_eq(d, dev) => Some(*off),
            _ => None,
        }
    }
}

impl BlockDevice for MapDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let want = buf
            .len()
            .min(usize::try_from(self.size - offset).unwrap_or(usize::MAX));
        let i = self.segs.partition_point(|s| s.start <= offset);
        let seg = i.checked_sub(1).and_then(|k| self.segs.get(k));
        let (seg, rel) = match seg {
            Some(s) if offset - s.start < s.len => (s, offset - s.start),
            _ => {
                // Gap up to the next segment: zeros.
                let next = self.segs.get(i).map_or(self.size, |s| s.start);
                let n = want.min(usize::try_from(next - offset).unwrap_or(usize::MAX));
                buf[..n].fill(0);
                return Ok(n);
            }
        };
        let n = want.min(usize::try_from(seg.len - rel).unwrap_or(usize::MAX));
        match &seg.target {
            Target::Zero => {
                buf[..n].fill(0);
                Ok(n)
            }
            Target::Lost => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "mapping of this part of the volume is lost (metadata damaged)",
            )),
            Target::Linear { dev, off } => {
                let at = off.checked_add(rel).ok_or_else(overflow)?;
                read_or_zero(dev.as_ref(), at, &mut buf[..n])
            }
            Target::Striped { areas, chunk } => {
                let count = areas.len() as u64;
                if count == 0 || *chunk == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "stripe without areas",
                    ));
                }
                let idx = rel / chunk;
                let within = rel % chunk;
                let row = idx / count;
                let (dev, base) = &areas[(idx % count) as usize];
                let at = row
                    .checked_mul(*chunk)
                    .and_then(|v| v.checked_add(*base))
                    .and_then(|v| v.checked_add(within))
                    .ok_or_else(overflow)?;
                let n = n.min(usize::try_from(chunk - within).unwrap_or(usize::MAX));
                read_or_zero(dev.as_ref(), at, &mut buf[..n])
            }
        }
    }
}

/// Reads from the source device; if the range lies past its end (truncated image,
/// segment outside the disk), it reads as zeros instead of cutting the volume off at the
/// end. The zeros count as damage of the file being read ([`crate::damage`]).
fn read_or_zero(dev: &dyn BlockDevice, at: u64, buf: &mut [u8]) -> io::Result<usize> {
    match dev.read_at(at, buf)? {
        0 if !buf.is_empty() => {
            buf.fill(0);
            crate::damage::report(
                &Arc::from("volume beyond the end of the image"),
                crate::damage::DamageKind::Zeroed,
                at,
                buf.len() as u64,
            );
            Ok(buf.len())
        }
        n => Ok(n),
    }
}

fn overflow() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "offset overflow in mapping")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    #[test]
    fn linear_striped_zero_and_gaps() {
        let src: Arc<dyn BlockDevice> =
            Arc::new(MemDevice((0..=255u8).cycle().take(4096).collect()));
        let m = MapDevice::new(
            vec![
                Segment {
                    start: 100,
                    len: 50,
                    target: Target::Zero,
                },
                Segment {
                    start: 0,
                    len: 100,
                    target: Target::Linear {
                        dev: src.clone(),
                        off: 1000,
                    },
                },
                Segment {
                    start: 200,
                    len: 64,
                    target: Target::Striped {
                        areas: vec![(src.clone(), 0), (src.clone(), 2048)],
                        chunk: 16,
                    },
                },
            ],
            300,
        );
        let mut buf = vec![0xAAu8; 300];
        m.read_exact_at(0, &mut buf).unwrap();
        assert_eq!(buf[0], (1000 % 256) as u8);
        assert_eq!(buf[99], (1099 % 256) as u8);
        assert!(buf[100..200].iter().all(|b| *b == 0));
        // Stripes: chunk 0 → area 0 from 0, chunk 1 → area 1 from 2048, chunk 2 → area 0 from 16.
        assert_eq!(buf[200], 0);
        assert_eq!(buf[216], (2048 % 256) as u8);
        assert_eq!(buf[232], 16);
        assert_eq!(buf[248], ((2048 + 16) % 256) as u8);
        assert!(buf[264..].iter().all(|b| *b == 0));
        let mut b = [0u8; 4];
        assert_eq!(m.read_at(300, &mut b).unwrap(), 0);
    }

    /// Segment past the end of the source device (truncated image): zeros instead of aborting.
    #[test]
    fn beyond_source_end_reads_zeros() {
        let src: Arc<dyn BlockDevice> = Arc::new(MemDevice(vec![9u8; 1000]));
        let m = MapDevice::new(
            vec![
                Segment {
                    start: 0,
                    len: 2000,
                    target: Target::Linear {
                        dev: src.clone(),
                        off: 500,
                    },
                },
                Segment {
                    start: 2000,
                    len: 64,
                    target: Target::Striped {
                        areas: vec![(src.clone(), 5000), (src, 0)],
                        chunk: 16,
                    },
                },
            ],
            2064,
        );
        let mut buf = vec![0xAAu8; 2064];
        let ((), damage) = crate::damage::track(|| m.read_exact_at(0, &mut buf).unwrap());
        assert_eq!(damage.zeroed_bytes, 1500 + 32);
        assert_eq!(m.beyond_end(), 1500 + 32);
        assert!(buf[..500].iter().all(|b| *b == 9));
        assert!(buf[500..2000].iter().all(|b| *b == 0));
        assert!(buf[2000..2016].iter().all(|b| *b == 0));
        assert!(buf[2016..2032].iter().all(|b| *b == 9));
    }
}
