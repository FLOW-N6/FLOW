//! Copy files from an image into a directory (development tool):
//! img_cat <image> <target directory> <path in image>...
use std::io::Read;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("img_cat <image> <target directory> <path>...");
        std::process::exit(2);
    }
    let src = flown6_image::open_image(std::path::Path::new(&a[1])).expect("Image");
    let out = std::path::Path::new(&a[2]);
    for p in &a[3..] {
        match src.open(p) {
            Ok(mut r) => {
                let mut b = Vec::new();
                r.read_to_end(&mut b).expect("read");
                let dst = out.join(p.replace('/', "__"));
                std::fs::write(&dst, &b).expect("write");
                println!("{p}: {} bytes", b.len());
            }
            Err(e) => eprintln!("{p}: {e}"),
        }
    }
}
