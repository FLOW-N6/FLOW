//! Carving throughput on a block container (development tool):
//! carve_bench <image> [unit bytes, default 4096] [start MiB] [length MiB] [threads, 0 = auto] [fragments 0/1]
//! Treats the whole range as unallocated and prints time, throughput and finds per type.
use flown6_image::carve::{CarveOptions, carve_full};
use flown6_image::fs::FreeSpace;
use flown6_image::{BlockDevice, Container, open_container};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Counts read calls and bytes (re-reads by the validators show up here).
struct Counted {
    inner: std::sync::Arc<dyn BlockDevice>,
    calls: AtomicU64,
    bytes: AtomicU64,
}

impl BlockDevice for Counted {
    fn size(&self) -> u64 {
        self.inner.size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read_at(offset, buf)?;
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let Some(path) = a.get(1) else {
        eprintln!("carve_bench <image> [unit] [start MiB] [length MiB] [threads] [fragments]");
        std::process::exit(2);
    };
    let arg = |i: usize, d: u64| a.get(i).and_then(|s| s.parse::<u64>().ok()).unwrap_or(d);
    let unit = arg(2, 4096) as u32;
    let start = arg(3, 0) << 20;
    let len = arg(4, u64::MAX >> 20) << 20;
    let threads = arg(5, 0) as usize;
    let fragments = arg(6, 0) != 0;
    let dev = match open_container(std::path::Path::new(path)) {
        Ok(Container::Block { device, .. }) => device,
        Ok(Container::Files(_)) => {
            eprintln!("not a block container");
            std::process::exit(2);
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let dev = Counted {
        inner: dev,
        calls: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
    };
    let size = dev.size();
    let free = FreeSpace::new(
        unit,
        vec![(start, len.min(size.saturating_sub(start)))],
        size,
    );
    let opts = CarveOptions {
        fragments,
        threads,
        ..Default::default()
    };
    let t = Instant::now();
    let run = carve_full(&dev, &free, &opts, &[], None, &mut |_, _| {});
    let s = t.elapsed().as_secs_f64();
    let mut by: BTreeMap<(&str, bool), (u64, u64)> = BTreeMap::new();
    let mut digest = 0u64;
    for c in &run.found {
        let e = by.entry((c.ext, c.complete)).or_default();
        e.0 += 1;
        e.1 += c.len;
        digest = digest
            .wrapping_mul(0x100_0000_01B3)
            .wrapping_add(c.offset ^ c.len.rotate_left(32));
    }
    println!(
        "{} MiB in {s:.2}s = {:.0} MiB/s, {} finds, {} small, {} disks, digest {digest:016x}",
        free.bytes() >> 20,
        (free.bytes() >> 20) as f64 / s,
        run.found.len(),
        run.filtered_small,
        run.disks.len()
    );
    println!(
        "  reads: {} calls, {} MiB",
        dev.calls.load(Ordering::Relaxed),
        dev.bytes.load(Ordering::Relaxed) >> 20
    );
    for ((ext, complete), (n, bytes)) in by {
        println!(
            "  {ext:6} {:9} {n:7} {:10} MiB",
            if complete { "complete" } else { "fragment" },
            bytes >> 20
        );
    }
}
