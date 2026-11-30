//! `flowN6 portable <case.db | fall> --out <folder>` – portable case for handing over (ADR 0032):
//! case file (or a case with all exhibits, ADR 0033), all media, sidecar and FLOW Explore
//! in a new folder. `flowN6 portable --verify <package>` checks a package against its
//! `SHA256SUMS.txt`.

use crate::out::{self, CliResult, input, internal};
use flown6_view::{PortableOptions, ViewerSource};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct Args {
    /// Case file (case.db) or case with exhibits (folder with fall.json); only read. With
    /// `--verify`: the package folder.
    pub case: PathBuf,
    /// Target folder; must not exist or must be empty.
    #[arg(long, required_unless_present = "verify")]
    pub out: Option<PathBuf>,
    /// Check a package (folder with SHA256SUMS.txt) instead of creating one: every listed file is
    /// re-hashed; a difference or a missing file is exit 2. Files the checksum file does not list
    /// are reported as a warning.
    #[arg(long, conflicts_with = "out")]
    pub verify: bool,
    /// Image of the case: media not in the media store come from it. For a case with
    /// exhibits one `<id>=<image>` per exhibit (repeatable); without a value the image from
    /// fall.json applies, if present.
    #[arg(long)]
    pub image: Vec<String>,
    /// For a case with exhibits, do not use the images from fall.json.
    #[arg(long)]
    pub no_fall_images: bool,
    /// Largest media file in the package (e.g. 50M, 2G); `all` = no limit.
    #[arg(long, default_value = "all")]
    pub max_media_size: String,
    /// Media as a folder case.media/ with one file per medium instead of an uncompressed
    /// case.media.zip (ADR 0036), e.g. for a target drive with FAT32 (at most 4 GB per file).
    #[arg(long)]
    pub media_folder: bool,
    /// Do not include the sidecar (tags, notes, reports, lists).
    #[arg(long)]
    pub no_notes: bool,
    /// Include the sidecar, but without the entries of the imported lists (hits stay; a
    /// new matching is not possible for the recipient).
    #[arg(long, conflicts_with = "no_notes")]
    pub no_list_entries: bool,
    /// Folder with FLOW Explore (FLOW-Explore[.exe]); default: next to this program.
    #[arg(long, conflicts_with = "no_viewer")]
    pub viewer: Option<PathBuf>,
    /// Package without the viewer (only the case folder).
    #[arg(long)]
    pub no_viewer: bool,
    /// Also copy the fixed WebView2 runtime (folder WebView2/ next to the viewer).
    #[arg(long)]
    pub with_webview2: bool,
    /// Catalog for embedded media (blob in a DB); default FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// Additional hash set (SHA-256/MD5 per line); hits are not copied.
    #[arg(long)]
    pub hashset: Option<PathBuf>,
    /// Detail map (.pmtiles, ADR 0070): the tiles around the locations of the case go into the
    /// package as map.pmtiles; the viewer shows them offline.
    #[arg(long)]
    pub map: Option<PathBuf>,
    /// Size limit of the map extract (e.g. 200M, 1G).
    #[arg(long, default_value = "500M", requires = "map")]
    pub map_size: String,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

/// `--verify`: re-hash the package against its checksum file.
fn verify(dir: &std::path::Path, json: bool) -> CliResult {
    let c = flown6_view::portable::verify_package(dir, None).map_err(|e| {
        flown6_log::report_any!(e);
        match e {
            flown6_view::ViewError::Input(m) => input(anyhow::anyhow!(m)),
            other => internal(other),
        }
    })?;
    if json {
        out::json("portable-verify", &c)?;
    } else {
        println!(
            "{} files ({} bytes) checked against {}",
            c.files,
            c.bytes,
            c.manifest.display()
        );
        for f in &c.mismatched {
            println!("  DIFFERENT: {f}");
        }
        for f in &c.missing {
            println!("  MISSING: {f}");
        }
        for l in &c.invalid_lines {
            println!("  INVALID LINE: {l}");
        }
        for f in &c.notes_changed {
            println!("  changed since the handover (tags/notes of the recipient): {f}");
        }
        for f in &c.unlisted {
            println!("  NOT LISTED (added after the handover?): {f}");
        }
        if c.ok && c.unlisted.is_empty() {
            println!("Verification: all files match");
        } else if c.ok {
            println!(
                "Verification: all files of the handover match; {} file(s) were added later",
                c.unlisted.len()
            );
        }
    }
    if c.ok {
        Ok(())
    } else {
        Err(crate::out::validation(anyhow::anyhow!(
            "Package does not match its checksums: {} different, {} missing, {} invalid lines",
            c.mismatched.len(),
            c.missing.len(),
            c.invalid_lines.len()
        )))
    }
}

pub fn run(a: Args, json: bool) -> CliResult {
    if a.verify {
        return verify(&a.case, json);
    }
    let Some(out_dir) = a.out.clone() else {
        return Err(input(anyhow::anyhow!("--out is required")));
    };
    let max = super::parse_size_or_all(&a.max_media_size).map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!(e))
    })?;
    let map_budget = super::parse_size_or_all(&a.map_size)
        .map_err(|e| {
            flown6_log::report_any!(e);
            input(anyhow::anyhow!(e))
        })?
        .unwrap_or(u64::MAX);
    if let Some(m) = &a.map
        && !m.is_file()
    {
        return Err(input(anyhow::anyhow!(
            "Map file not found: {}",
            m.display()
        )));
    }
    let is_fall = flown6_case::fall::is_fall(&a.case);
    if !is_fall && !a.case.is_file() {
        return Err(input(anyhow::anyhow!(
            "Case file or case not found: {}",
            a.case.display()
        )));
    }
    // Images: a single one for a case file, one per exhibit for a case.
    let mut image = None;
    let mut fall_images: BTreeMap<String, Box<dyn flown6_image::ImageSource>> = BTreeMap::new();
    if is_fall {
        let f = flown6_case::fall::Fall::open(&a.case).map_err(input)?;
        let mut paths: BTreeMap<String, PathBuf> = BTreeMap::new();
        if !a.no_fall_images {
            for e in &f.manifest.exhibits {
                if let Some(p) = f.image_path(e).filter(|p| p.exists()) {
                    paths.insert(e.id.clone(), p);
                }
            }
        }
        for spec in &a.image {
            let Some((id, p)) = spec.split_once('=') else {
                return Err(input(anyhow::anyhow!(
                    "For a case with exhibits: --image <id>=<image> (e.g. A1=/path/image.E01)"
                )));
            };
            if f.exhibit(id.trim()).is_none() {
                return Err(input(anyhow::anyhow!(
                    "No exhibit {} in the case",
                    id.trim()
                )));
            }
            paths.insert(id.trim().to_string(), PathBuf::from(p));
        }
        for p in paths.values() {
            super::check_not_evidence(p, &out_dir, "--out")?;
        }
        for (id, p) in paths {
            out::progress(&format!("Exhibit {id}: image {}", p.display()));
            fall_images.insert(id, super::open_image(&p)?);
        }
    } else {
        match a.image.as_slice() {
            [] => {}
            [p] => {
                super::check_not_evidence(Path::new(p), &out_dir, "--out")?;
                image = Some(super::open_image(Path::new(p))?);
            }
            _ => {
                return Err(input(anyhow::anyhow!(
                    "At most one --image for a case file"
                )));
            }
        }
    }
    let opts = PortableOptions {
        max_media_bytes: max,
        include_notes: !a.no_notes,
        include_list_entries: !a.no_list_entries,
        media_zip: !a.media_folder,
        viewer: match (a.no_viewer, a.viewer) {
            (true, _) => ViewerSource::None,
            (false, Some(d)) => ViewerSource::Dir(d),
            (false, None) => ViewerSource::Auto,
        },
        webview2: a.with_webview2,
        catalog_root: a.catalog.or_else(crate::env_catalog),
        hashset: a.hashset,
        map: a.map,
        map_budget,
        ..Default::default()
    };
    // Ctrl+C: orderly cancellation; the library empties the target folder again (exit 3).
    let cancel = crate::cancel::begin();
    let result = if is_fall {
        let images: flown6_view::portable::Images = fall_images
            .iter()
            .map(|(k, v)| (k.clone(), v.as_ref()))
            .collect();
        flown6_view::export_portable_fall(
            &a.case,
            &out_dir,
            &images,
            &opts,
            Some(&cancel),
            &mut |m| out::progress(m),
        )
    } else {
        flown6_view::export_portable(
            &a.case,
            &out_dir,
            image.as_deref(),
            &opts,
            Some(&cancel),
            &mut |m| out::progress(m),
        )
    };
    drop(cancel);
    if crate::cancel::requested() && result.is_err() {
        return Err(crate::out::abort(anyhow::anyhow!(
            "cancelled; the target folder was emptied again"
        )));
    }
    let r = result.map_err(|e| {
        flown6_log::report_any!(e);
        match e {
            flown6_view::ViewError::Input(m) | flown6_view::ViewError::Image(m) => {
                input(anyhow::anyhow!(m))
            }
            flown6_view::ViewError::Case(e) => input(e),
            // Read-only target, disk full, unreadable media store …: the environment, not a bug.
            flown6_view::ViewError::Io(e) => input(anyhow::anyhow!(
                "Building the package in {} failed: {e}",
                out_dir.display()
            )),
            other => internal(other),
        }
    })?;
    for w in &r.warnings {
        out::progress(&format!("Warning: {w}"));
    }
    if json {
        return out::json("portable", &r);
    }
    let m = &r.media;
    println!("Portable case created in {}", r.out.display());
    match &r.fall {
        Some(f) => {
            println!(
                "  Case “{}” with {} exhibit(s); case index {}",
                f.name,
                f.exhibits.len(),
                if f.index_copied {
                    "taken over"
                } else {
                    "rebuilt"
                }
            );
            for e in &f.exhibits {
                println!(
                    "    {} {}: {} (sha256 {}), media {} of {}",
                    e.id,
                    e.name,
                    e.case_db.display(),
                    e.case_sha256,
                    e.media.included,
                    e.media.total
                );
            }
        }
        None => println!("  {} (sha256 {})", r.case_db.display(), r.case_sha256),
    }
    println!(
        "  Media: {} of {} ({} bytes; {} from the media store, {} from the image), {} too large, {} missing, {} blocked",
        m.included, m.total, m.bytes, m.from_store, m.from_image, m.too_large, m.missing, m.blocked
    );
    if r.media_zip {
        println!("  Media as uncompressed ZIP (case.media.zip + case.media.idx)");
    }
    println!(
        "  Notes: {}, viewer: {}",
        match (r.notes_included, r.list_entries_included) {
            (true, true) => "yes",
            (true, false) => "yes, without list entries",
            _ => "no",
        },
        r.viewer.as_deref().unwrap_or("not included")
    );
    if let Some(map) = &r.map {
        println!(
            "  Map: {} ({} tiles, {} bytes, zoom up to {}, {} area(s) with locations)",
            map.file, map.tiles, map.bytes, map.max_zoom, map.areas
        );
    }
    println!(
        "  {} files, {} bytes; checksums in {}",
        r.files,
        r.bytes,
        r.manifest.display()
    );
    if m.missing > 0 && !r.image_used {
        println!(
            "  Note: missing media are not in the media store – with --image <image> (for a case <id>=<image>) they come from the image."
        );
    }
    Ok(())
}
