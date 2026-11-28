//! The frontend (`web/dist`) is embedded into the binary via rust-embed. If the build is missing,
//! compilation stops with instructions instead of shipping an empty viewer.
use std::path::Path;

fn main() {
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    println!(
        "cargo:rerun-if-changed={}",
        dist.join("index.html").display()
    );
    if !dist.join("index.html").is_file() {
        panic!(
            "\n\nflown6-view: frontend build missing ({}).\n\
             Please build it first:\n    cd web && npm ci && npm run build\n\
             (Node.js >= 20; the result web/dist is embedded via rust-embed.)\n\n",
            dist.display()
        );
    }
}
