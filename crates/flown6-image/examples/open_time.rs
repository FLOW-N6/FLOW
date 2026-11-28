//! Time to open an image with different options (diagnostics for the viewer's raw source).
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = std::path::Path::new(&args[0]);
    for (name, snap, nested) in [
        ("plain", true, true),
        ("no-nested", false, true),
        ("no-snapshots", true, false),
        ("full", false, false),
    ] {
        let opts = flown6_image::OpenOptions {
            skip_snapshots: snap,
            skip_nested: nested,
            ..Default::default()
        };
        let t = Instant::now();
        match flown6_image::open_image_opts(path, &opts, &mut |_| {}) {
            Ok(i) => println!(
                "{name}: {:.1} s, {} entries",
                t.elapsed().as_secs_f64(),
                i.entries().len()
            ),
            Err(e) => println!("{name}: error {e} after {:.1} s", t.elapsed().as_secs_f64()),
        }
    }
}
