use crate::out::{self, CliResult};
use flown6_engine::systems::{
    DetectedSystem, KeyFileCandidate, detect_systems, key_file_candidates,
};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Image: directory, tar/zip, raw/dd, E01, AFF4, AD1 (logical image), VMDK/VHD/VHDX/VDI/QCOW2, iTunes or adb backup.
    #[arg(long)]
    pub image: PathBuf,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

#[derive(serde::Serialize)]
struct Detection {
    image: String,
    kind: String,
    files: usize,
    systems: Vec<DetectedSystem>,
    /// Keystore/keychain files next to the image (matching the detected platforms).
    key_files: Vec<KeyFileCandidate>,
    warnings: Vec<String>,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let image = super::open_image(&a.image)?;
    let systems = detect_systems(image.as_ref());
    let key_files = key_file_candidates(&a.image)
        .into_iter()
        .filter(|k| systems.iter().any(|s| s.platform == k.kind.platform()))
        .collect();
    let d = Detection {
        image: a.image.display().to_string(),
        kind: image.kind(),
        files: image.entries().len(),
        systems,
        key_files,
        warnings: image.warnings(),
    };
    if json {
        return out::json("detect", &d);
    }
    println!("{} ({}, {} files)", d.image, d.kind, d.files);
    if d.systems.is_empty() {
        println!("No operating system detected.");
    }
    for s in &d.systems {
        let roots: Vec<&str> = s
            .roots
            .iter()
            .map(|r| if r.is_empty() { "/" } else { r.as_str() })
            .collect();
        println!(
            "{:<8} {}  [{}]",
            s.platform,
            s.name.as_deref().unwrap_or("-"),
            roots.join(", ")
        );
    }
    for k in &d.key_files {
        println!("{:<8} {}", k.kind.as_str(), k.path.display());
    }
    for w in &d.warnings {
        eprintln!("Warning: {w}");
    }
    Ok(())
}
