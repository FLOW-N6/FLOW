//! Images inside the image (ADR 0038): a FAT image containing a VDI, a split VMDK (descriptor +
//! extent) and a raw FAT image (`tests/data/gen_nested.sh`).

#![allow(clippy::unwrap_used)]

use flown6_image::{ImageSource, OpenOptions, open_image, open_image_opts};
use std::io::Read;
use std::path::{Path, PathBuf};

fn data(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(p)
}

fn stage(dir: &Path, src: &str, name: &str) -> PathBuf {
    let mut v = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(data(src)).unwrap())
        .read_to_end(&mut v)
        .unwrap();
    let p = dir.join(name);
    std::fs::write(&p, v).unwrap();
    p
}

fn read(src: &dyn ImageSource, p: &str) -> Vec<u8> {
    let mut v = Vec::new();
    src.open(p)
        .unwrap_or_else(|e| panic!("{p}: {e}"))
        .read_to_end(&mut v)
        .unwrap();
    v
}

#[test]
fn opens_images_inside_an_image() {
    let d = tempfile::tempdir().unwrap();
    let outer = stage(d.path(), "nested/nested_outer.img.gz", "outer.img");
    let disk = stage(d.path(), "raw/disk_gpt.img.gz", "disk_gpt.img");
    let usb = stage(d.path(), "raw/fat.img.gz", "fat.img");
    let src = open_image(&outer).unwrap();
    let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"readme.txt"));
    // The container files stay visible as files.
    assert!(paths.contains(&"VMs/alpha/alpha.vdi"));
    assert!(paths.contains(&"VMs/beta/disk-s001.vmdk"));
    // No separate image for the extent of a split VMDK.
    assert!(
        !paths
            .iter()
            .any(|p| p.starts_with("[image]/VMs/beta/disk-s001.vmdk/"))
    );

    let direct = open_image(&disk).unwrap();
    let plain = open_image(&usb).unwrap();
    for (prefix, reference) in [
        ("[image]/VMs/alpha/alpha.vdi/", &direct),
        ("[image]/VMs/beta/disk.vmdk/", &direct),
        ("[image]/images/usb.img/", &plain),
    ] {
        let inner: Vec<&str> = paths
            .iter()
            .filter_map(|p| p.strip_prefix(prefix))
            .collect();
        let want: Vec<&str> = reference
            .entries()
            .iter()
            .map(|e| e.path.as_str())
            .collect();
        assert_eq!(inner, want, "{prefix}");
        for e in reference.entries() {
            assert_eq!(
                read(src.as_ref(), &format!("{prefix}{}", e.path)),
                read(reference.as_ref(), &e.path),
                "{prefix}{}",
                e.path
            );
            let n = src.entry(&format!("{prefix}{}", e.path)).unwrap();
            assert_eq!(n.size, e.size);
            assert_eq!(n.mtime, e.mtime);
        }
    }
    assert!(src.warnings().is_empty(), "{:?}", src.warnings());
}

#[test]
fn nested_can_be_switched_off() {
    let d = tempfile::tempdir().unwrap();
    let outer = stage(d.path(), "nested/nested_outer.img.gz", "outer.img");
    let opts = OpenOptions {
        skip_nested: true,
        ..Default::default()
    };
    let src = open_image_opts(&outer, &opts, &mut |_| {}).unwrap();
    assert!(!src.entries().iter().any(|e| e.path.starts_with("[image]/")));
}
