//! Check AD1 against the acquisition MD5: ad1_verify <image.ad1> [every-nth]
use flown6_image::ImageSource;
use flown6_image::container::ad1::Ad1Source;
use std::io::Read;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let step: usize = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let t = std::time::Instant::now();
    let src = Ad1Source::open(std::path::Path::new(&a[1])).expect("open");
    eprintln!("open: {:?}, {} entries", t.elapsed(), src.entries().len());
    let (mut ok, mut bad, mut nohash, mut bytes) = (0u64, 0u64, 0u64, 0u64);
    for (i, e) in src.entries().iter().enumerate() {
        if i % step != 0 {
            continue;
        }
        let Some(want) = src.acquisition_md5(&e.path).map(str::to_string) else {
            nohash += 1;
            continue;
        };
        let mut buf = Vec::new();
        if let Err(err) = src
            .open(&e.path)
            .and_then(|mut r| r.read_to_end(&mut buf).map_err(Into::into))
        {
            bad += 1;
            eprintln!("ERROR {}: {err}", e.path);
            continue;
        }
        bytes += buf.len() as u64;
        let got: String = {
            use md5::{Digest, Md5};
            Md5::digest(&buf)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };
        if got == want {
            ok += 1
        } else {
            bad += 1;
            if bad <= 10 {
                eprintln!("MISMATCH {} want {want} got {got} size {}", e.path, e.size);
            }
        }
    }
    eprintln!(
        "checked ok={ok} bad={bad} no_hash={nohash} bytes={bytes} in {:?}",
        t.elapsed()
    );
}
