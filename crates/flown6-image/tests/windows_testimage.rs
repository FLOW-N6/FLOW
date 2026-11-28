//! Comparison with a real test image written by Windows (ADR 0028), created with
//! `tools/windows-testimage.ps1`. The image is too large for the repository; the test only runs with
//! `FLOWN6_WINDOWS_TESTIMAGE=<folder with flow-deleted.vhd and expected.json>`:
//!
//! ```sh
//! FLOWN6_WINDOWS_TESTIMAGE=/path/to/flow-testimage cargo test --release -p flown6-image \
//!     --test windows_testimage -- --ignored --nocapture
//! ```
//!
//! Checked: allocated files with content; every deleted file whose content the reader returns
//! has exactly the original content (no wrong content); on NTFS with shadow copies all
//! deleted files come back with content; no file appears twice as a bare name when
//! its content is already there; remnants of moves to the recycle bin do not appear.

#![allow(clippy::unwrap_used)]

use flown6_image::{ImageSource, OpenOptions, open_image_opts};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;

fn sha(src: &dyn ImageSource, path: &str) -> String {
    let mut r = src.open(path).unwrap();
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = r.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
#[ignore = "needs FLOWN6_WINDOWS_TESTIMAGE"]
fn windows_written_image_matches_expectation() {
    let Some(dir) = std::env::var_os("FLOWN6_WINDOWS_TESTIMAGE").map(PathBuf::from) else {
        eprintln!("FLOWN6_WINDOWS_TESTIMAGE not set – skipped");
        return;
    };
    let text = std::fs::read_to_string(dir.join("expected.json")).unwrap();
    let expected: serde_json::Value =
        serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap();
    let src = open_image_opts(
        &dir.join("flow-deleted.vhd"),
        &OpenOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    let prefix = HashMap::from([("ntfs", "p1"), ("fat32", "p2"), ("exfat", "p3")]);
    let mut problems = Vec::new();
    for v in expected["volumes"].as_array().unwrap() {
        let fs = v["fs"].as_str().unwrap();
        let p = prefix[fs];
        let shadows = v["shadows"].as_u64().unwrap_or(0);
        // Content of every returned file of this volume, by SHA-256.
        let mut by_sha: HashMap<String, Vec<String>> = HashMap::new();
        let mut deleted_names: HashMap<String, Vec<String>> = HashMap::new();
        for e in src
            .entries()
            .iter()
            .filter(|e| e.path.starts_with(&format!("{p}/")))
        {
            if e.path.contains("/filler_") || e.path.contains("System Volume Information") {
                continue;
            }
            if let Some(rest) = e.path.strip_prefix(&format!("{p}/[deleted]/")) {
                let (state, orig) = rest.split_once('/').unwrap();
                deleted_names
                    .entry(orig.to_string())
                    .or_default()
                    .push(format!("{state}:{}", e.size));
            }
            if e.size > 0 && !e.path.contains(':') {
                by_sha
                    .entry(sha(src.as_ref(), &e.path))
                    .or_default()
                    .push(e.path.clone());
            }
        }
        let files = v["files"].as_array().unwrap();
        let known: HashSet<&str> = files
            .iter()
            .map(|f| f["sha256"].as_str().unwrap())
            .collect();
        for f in files {
            let (path, fate, sum) = (
                f["path"].as_str().unwrap(),
                f["fate"].as_str().unwrap(),
                f["sha256"].as_str().unwrap(),
            );
            if path.contains("filler_") {
                continue;
            }
            let hits = by_sha.get(sum).cloned().unwrap_or_default();
            println!("{fs:6} {fate:28} {path:46} {}", hits.join(", "));
            if fate == "present" && !hits.contains(&format!("{p}/{path}")) {
                problems.push(format!(
                    "{fs}: allocated file {path} missing or wrong content"
                ));
            }
            if fate.starts_with("deleted") && shadows > 0 && hits.is_empty() {
                problems.push(format!("{fs}: {path} without content despite shadow copy"));
            }
        }
        // Every returned content of a deleted entry is that of a known file.
        for (s, paths) in &by_sha {
            for path in paths.iter().filter(|x| x.contains("/[deleted]/")) {
                if !known.contains(s.as_str()) {
                    problems.push(format!("{fs}: {path} has unknown content"));
                }
            }
        }
        // No bare name next to an entry with content of the same file.
        for (orig, states) in &deleted_names {
            let full = states.iter().any(|s| !s.ends_with(":0"));
            let empty: Vec<_> = states.iter().filter(|s| s.ends_with(":0")).collect();
            if full && !empty.is_empty() && !orig.contains(':') {
                problems.push(format!("{fs}: {orig} twice: {states:?}"));
            }
        }
        // Remnants of moves to the recycle bin.
        for f in files.iter().filter(|f| f["fate"] == "recycle-bin") {
            let path = f["path"].as_str().unwrap();
            let name = path.rsplit('/').next().unwrap();
            let tail = &name[1..];
            // Directory entries only (FAT/exFAT); a shadow copy rightly shows the file
            // at its former location.
            let remnant = deleted_names.iter().any(|(k, states)| {
                k.starts_with("bin/")
                    && k.ends_with(tail)
                    && states.iter().any(|s| s.starts_with("dirent:"))
            });
            if remnant {
                problems.push(format!("{fs}: move remnant of {path} appears as deleted"));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
