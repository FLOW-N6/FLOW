use super::*;
use crate::MemDevice;

const UUID: &str = "AbCdEf0123456789AbCdEf0123456789";
const MDA_SIZE: usize = 64 * 1024;
/// pe_start: 128 KiB; extent: 64 KiB.
const PE_START: usize = 128 * 1024;
const EXT: usize = 64 * 1024;

fn vg_text(seqno: u64, lvs: &str) -> String {
    format!(
        "vg0 {{\nid = \"vgid\"\nseqno = {seqno}\nformat = \"lvm2\"\nstatus = [\"RESIZEABLE\", \"READ\", \"WRITE\"]\n\
         extent_size = 128\nphysical_volumes {{\npv0 {{\nid = \"AbCdEf-0123-4567-89Ab-CdEf-0123-456789\"\n\
         pe_start = 256\npe_count = 10\n}}\npv1 {{\nid = \"other-uuid\"\npe_start = 256\npe_count = 10\n}}\n}}\n\
         logical_volumes {{\n{lvs}}}\n}}\n# Generated\ncontents = \"Text Format Volume Group\"\nversion = 1\n"
    )
}

fn lv(name: &str, id: &str, segs: &str) -> String {
    format!("{name} {{\nid = \"{id}\"\nstatus = [\"READ\", \"WRITE\", \"VISIBLE\"]\n{segs}}}\n")
}

fn linear(n: usize, start: u64, count: u64, pv: &str, pe: u64) -> String {
    format!(
        "segment{n} {{\nstart_extent = {start}\nextent_count = {count}\ntype = \"striped\"\nstripe_count = 1\n\
         stripes = [\n\"{pv}\", {pe}\n]\n}}\n"
    )
}

/// PV image with label in sector 1 and a metadata area at 4 KiB. `older` are written into the
/// ring buffer before the current text.
fn pv_image(current: &str, older: &[&str]) -> Vec<u8> {
    let mut img = vec![0u8; PE_START + 10 * EXT];
    for (i, b) in img.iter_mut().enumerate().skip(PE_START) {
        *b = ((i / EXT) as u8).wrapping_mul(16) ^ (i as u8);
    }
    let l = 512;
    img[l..l + 8].copy_from_slice(b"LABELONE");
    img[l + 8..l + 16].copy_from_slice(&1u64.to_le_bytes());
    img[l + 20..l + 24].copy_from_slice(&32u32.to_le_bytes());
    img[l + 24..l + 32].copy_from_slice(b"LVM2 001");
    let p = l + 32;
    img[p..p + 32].copy_from_slice(UUID.as_bytes());
    let n = img.len() as u64;
    img[p + 32..p + 40].copy_from_slice(&n.to_le_bytes());
    img[p + 40..p + 48].copy_from_slice(&(PE_START as u64).to_le_bytes());
    // (0,0) at p+56, then metadata area
    img[p + 72..p + 80].copy_from_slice(&4096u64.to_le_bytes());
    img[p + 80..p + 88].copy_from_slice(&(MDA_SIZE as u64).to_le_bytes());
    let crc = lvm_crc(&img[l + 20..l + 512]);
    img[l + 16..l + 20].copy_from_slice(&crc.to_le_bytes());

    let m = 4096;
    img[m + 4..m + 20].copy_from_slice(MDA_MAGIC);
    img[m + 20..m + 24].copy_from_slice(&1u32.to_le_bytes());
    img[m + 24..m + 32].copy_from_slice(&4096u64.to_le_bytes());
    img[m + 32..m + 40].copy_from_slice(&(MDA_SIZE as u64).to_le_bytes());
    let mut off = 512usize;
    for t in older.iter().chain(std::iter::once(&current)) {
        img[m + off..m + off + t.len()].copy_from_slice(t.as_bytes());
        img[m + off + t.len()] = 0;
        if std::ptr::eq(*t, current) {
            img[m + 40..m + 48].copy_from_slice(&(off as u64).to_le_bytes());
            img[m + 48..m + 56].copy_from_slice(&(t.len() as u64).to_le_bytes());
            let c = lvm_crc(t.as_bytes());
            img[m + 56..m + 60].copy_from_slice(&c.to_le_bytes());
        }
        off += (t.len() + 1).div_ceil(512) * 512;
    }
    let c = lvm_crc(&img[m + 4..m + 512]);
    img[m..m + 4].copy_from_slice(&c.to_le_bytes());
    img
}

fn run(img: Vec<u8>) -> Result<Option<Assembled>> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    let mut head = vec![0u8; 8192.min(dev.size() as usize)];
    dev.read_exact_at(0, &mut head).unwrap();
    assemble(&dev, &head)
}

fn read(v: &Volume, off: u64, len: usize) -> Vec<u8> {
    let mut b = vec![0u8; len];
    v.dev.read_exact_at(off, &mut b).unwrap();
    b
}

/// Expected content of the PV at byte `pv_off`.
fn pv_byte(pv_off: usize) -> u8 {
    ((pv_off / EXT) as u8).wrapping_mul(16) ^ (pv_off as u8)
}

#[test]
fn crc_matches_reference() {
    // Known value: CRC with initial value 0xf597a6cf over empty data is the initial value.
    assert_eq!(lvm_crc(b""), INITIAL_CRC);
}

#[test]
fn linear_striped_and_missing_pv() {
    let lvs = lv(
        "root",
        "id-root",
        &(linear(1, 0, 2, "pv0", 0) + &linear(2, 2, 1, "pv0", 5)),
    ) + &lv(
        "st",
        "id-st",
        "segment1 {\nstart_extent = 0\nextent_count = 2\ntype = \"striped\"\nstripe_count = 2\n\
             stripe_size = 8\nstripes = [\"pv0\", 2, \"pv0\", 3]\n}\n",
    ) + &lv("far", "id-far", &linear(1, 0, 1, "pv1", 0))
        + &lv("one", "id-one", &linear(1, 0, 1, "pv0", 4));
    let a = run(pv_image(&vg_text(5, &lvs), &[])).unwrap().unwrap();
    assert_eq!(a.scheme, "lvm2");
    let names: Vec<_> = a.volumes.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, vec!["vg0-root", "vg0-st", "vg0-one"]);
    assert_eq!(a.warnings.len(), 1, "{:?}", a.warnings);
    assert!(
        a.warnings[0].contains("\"far\"") && a.warnings[0].contains("pv1"),
        "{:?}",
        a.warnings
    );
    let root = &a.volumes[0];
    assert_eq!(root.dev.size(), 3 * EXT as u64);
    assert_eq!(root.start, None);
    assert_eq!(
        read(root, 10, 4),
        (10..14).map(|i| pv_byte(PE_START + i)).collect::<Vec<_>>()
    );
    // Extent 2 of the LV lies on PV extent 5.
    let o = 2 * EXT + 7;
    assert_eq!(read(root, o as u64, 1)[0], pv_byte(PE_START + 5 * EXT + 7));
    // Stripes of 4 KiB: chunk 1 of the LV = chunk 0 of PV extent 3.
    let st = &a.volumes[1];
    assert_eq!(read(st, 4096, 1)[0], pv_byte(PE_START + 3 * EXT));
    assert_eq!(
        read(st, 8192 + 5, 1)[0],
        pv_byte(PE_START + 2 * EXT + 4096 + 5)
    );
    assert_eq!(a.volumes[2].start, Some((PE_START + 4 * EXT) as u64));
}

/// Truncated image: the part of an LV past the end of the PV reads as zeros, with a warning.
#[test]
fn lv_beyond_the_end_is_reported() {
    let lvs = lv("one", "id-one", &linear(1, 0, 2, "pv0", 8));
    let mut img = pv_image(&vg_text(5, &lvs), &[]);
    let whole = run(img.clone()).unwrap().unwrap();
    assert!(whole.warnings.is_empty(), "{:?}", whole.warnings);
    img.truncate(PE_START + 9 * EXT + 512);
    let a = run(img).unwrap().unwrap();
    assert!(
        a.warnings
            .iter()
            .any(|w| w.contains(&format!("{} bytes of the logical volumes", EXT - 512))),
        "{:?}",
        a.warnings
    );
}

/// Thin LV: blocks never written are zeros, blocks whose mapping is damaged are read errors.
#[test]
fn thin_lv_with_damaged_metadata() {
    let hidden =
        |name: &str, seg: &str| lv(name, &format!("id-{name}"), seg).replace(", \"VISIBLE\"", "");
    let lvs = lv(
        "t",
        "id-t",
        "segment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"thin\"\nthin_pool = \"pool\"\n\
             device_id = 1\n}\n",
    ) + &hidden(
        "pool",
        "segment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"thin-pool\"\nmetadata = \"tmeta\"\n\
             pool = \"tdata\"\n}\n",
    ) + &hidden("tmeta", &linear(1, 0, 1, "pv0", 0))
        + &hidden("tdata", &linear(1, 0, 1, "pv0", 1));
    // Blocks of 4 KiB: virtual 0 → 5, 2 → 6.
    let mut img = pv_image(&vg_text(5, &lvs), &[]);
    let meta = thin::tests::sample(8);
    img[PE_START..PE_START + meta.len()].copy_from_slice(&meta);
    let a = run(img.clone()).unwrap().unwrap();
    assert!(a.warnings.is_empty(), "{:?}", a.warnings);
    let v = &a.volumes[0];
    assert_eq!(read(v, 8192, 1)[0], pv_byte(PE_START + EXT + 6 * 4096));
    assert_eq!(read(v, 4096, 4096), vec![0; 4096]);

    img[PE_START + 4 * 4096..PE_START + 5 * 4096].fill(0);
    let a = run(img).unwrap().unwrap();
    assert_eq!(
        a.warnings,
        [format!(
            "LVM2 vg0: thin metadata of pool \"pool\" damaged, {} bytes of a thin LV are not readable",
            EXT - 8192
        )]
    );
    let v = &a.volumes[0];
    assert_eq!(read(v, 0, 1)[0], pv_byte(PE_START + EXT + 5 * 4096));
    assert_eq!(read(v, 4096, 4096), vec![0; 4096]);
    assert!(v.dev.read_exact_at(8192, &mut [0u8; 16]).is_err());
}

#[test]
fn deleted_lv_from_older_metadata() {
    let keep = lv("keep", "id-keep", &linear(1, 0, 1, "pv0", 0));
    let old1 = vg_text(
        3,
        &(keep.clone() + &lv("gone", "id-gone", &linear(1, 0, 2, "pv0", 6))),
    );
    let old2 = vg_text(
        4,
        &(keep.clone() + &lv("reused", "id-reused", &linear(1, 0, 1, "pv0", 8))),
    );
    let cur = vg_text(
        5,
        &(keep + &lv("now", "id-now", &linear(1, 0, 1, "pv0", 8))),
    );
    let a = run(pv_image(&cur, &[&old1, &old2])).unwrap().unwrap();
    let names: Vec<_> = a.volumes.iter().map(|v| v.name.as_str()).collect();
    // "reused" lies on extents in use today and is not returned.
    assert_eq!(names, vec!["vg0-keep", "vg0-now", "vg0-gone-deleted-seq3"]);
    let g = &a.volumes[2];
    assert_eq!(g.start, Some((PE_START + 6 * EXT) as u64));
    assert_eq!(read(g, 1, 1)[0], pv_byte(PE_START + 6 * EXT + 1));
}

#[test]
fn cycles_and_unsupported_types() {
    let lvs = lv(
        "a",
        "id-a",
        "segment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"mirror\"\nmirror_count = 1\nmirrors = [\"a\", 0]\n}\n",
    ) + &lv(
        "c",
        "id-c",
        "segment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"cache\"\n}\n",
    ) + &lv(
        "r5",
        "id-r5",
        "segment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"raid5_ls\"\nraids = [\"x\", \"y\"]\n}\n",
    );
    let a = run(pv_image(&vg_text(1, &lvs), &[])).unwrap().unwrap();
    assert!(a.volumes.is_empty());
    assert_eq!(a.warnings.len(), 3, "{:?}", a.warnings);
    assert!(a.warnings[0].contains("cyclic"), "{:?}", a.warnings);
    assert!(a.warnings[1].contains("cache"), "{:?}", a.warnings);
    assert!(a.warnings[2].contains("raid5_ls"), "{:?}", a.warnings);
}

#[test]
fn foreign_pv_uuid_is_error_and_no_label_is_none() {
    let mut t = vg_text(1, "");
    t = t.replace("AbCdEf-0123", "XXXXXX-0123");
    assert!(run(pv_image(&t, &[])).is_err());
    assert!(run(vec![0u8; 300_000]).unwrap().is_none());
}

#[test]
fn hostile_images_never_panic() {
    let lvs = lv("root", "id-root", &linear(1, 0, 2, "pv0", 0));
    let img = pv_image(&vg_text(5, &lvs), &[&vg_text(4, "")]);
    for cut in (0..8192).step_by(97) {
        let _ = run(img[..cut.max(1)].to_vec());
    }
    let mut seed = 99u32;
    for _ in 0..300 {
        let mut m = img.clone();
        for _ in 0..8 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let i = (seed as usize >> 4) % 8192;
            m[i] ^= 1 << (seed % 8);
        }
        if let Ok(Some(a)) = run(m) {
            for v in a.volumes {
                let mut b = [0u8; 512];
                let _ = v.dev.read_at(0, &mut b);
            }
        }
    }
}
