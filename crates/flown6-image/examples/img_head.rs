//! Show bytes of a file in the image as a hex dump (development tool):
//! img_head <image> <path in image> [count=64] [offset=0]
use std::io::{Read, Seek, SeekFrom};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("img_head <image> <path> [count] [offset]");
        std::process::exit(2);
    }
    let opts = flown6_image::OpenOptions {
        skip_nested: true,
        ..Default::default()
    };
    let src = flown6_image::open_image_opts(std::path::Path::new(&a[1]), &opts, &mut |_| {})
        .expect("Image");
    let n: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(64);
    let off: u64 = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut r = src.open(&a[2]).expect("open");
    r.seek(SeekFrom::Start(off)).expect("seek");
    let mut b = vec![0u8; n];
    let got = r.read(&mut b).expect("read");
    for (i, c) in b[..got].chunks(16).enumerate() {
        let hex: Vec<String> = c.iter().map(|x| format!("{x:02x}")).collect();
        let asc: String = c
            .iter()
            .map(|&x| {
                if (32..127).contains(&x) {
                    x as char
                } else {
                    '.'
                }
            })
            .collect();
        println!("{:08x}: {:<48} {asc}", off as usize + i * 16, hex.join(" "));
    }
}
