//! Sequential read throughput of a block container (development tool):
//! dev_read <image> [read size in KiB, default 4096] [max MiB]
//! Prints the media throughput and the warnings of the container.
use flown6_image::{Container, open_container};
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let Some(path) = a.get(1) else {
        eprintln!("dev_read <image> [read size KiB] [max MiB]");
        std::process::exit(2);
    };
    let kib: usize = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(4096);
    let max: u64 = a
        .get(3)
        .and_then(|s| s.parse::<u64>().ok())
        .map_or(u64::MAX, |m| m << 20);
    let t = Instant::now();
    let dev = match open_container(std::path::Path::new(path)) {
        Ok(Container::Block { device, kind, .. }) => {
            eprintln!("{kind}: {} bytes, open {:?}", device.size(), t.elapsed());
            device
        }
        Ok(Container::Files(_)) => {
            eprintln!("not a block container");
            std::process::exit(2);
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let size = dev.size().min(max);
    let mut buf = vec![0u8; kib << 10];
    let t = Instant::now();
    let mut pos = 0u64;
    let mut sum = 0u64;
    while pos < size {
        let n = (size - pos).min(buf.len() as u64) as usize;
        if let Err(e) = dev.read_exact_at(pos, &mut buf[..n]) {
            eprintln!("read error at {pos}: {e}");
            break;
        }
        sum = sum.wrapping_add(u64::from(buf[n - 1]));
        pos += n as u64;
    }
    let s = t.elapsed().as_secs_f64();
    println!(
        "{pos} bytes in {s:.2}s = {:.1} MB/s (check {sum})",
        pos as f64 / s / 1e6
    );
    for w in dev.warnings() {
        println!("warning: {w}");
    }
}
