//! Portable case (ADR 0032): package of case file, media store and image; blocked media,
//! size limit, notes, viewer files, checksums, cancellation. The working case stays unchanged.
//! Plus a case with exhibits (ADR 0033) and finishing in the package folder ("portable only").

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use flown6_case::{CaseWriter, MediaRow, SourceFileRow};
use flown6_view::portable::{self, MANIFEST_FILE, START_CASE_FILE};
use flown6_view::{PortableOptions, ViewerSource, export_portable};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn sha(data: &[u8]) -> String {
    flown6_catalog::hex(&Sha256::digest(data))
}

fn without_locks(mut t: BTreeSet<String>) -> BTreeSet<String> {
    use flown6_case::fall::{BUILD_LOCK, LOCK, READERS_LOCK};
    for name in [LOCK, BUILD_LOCK, READERS_LOCK] {
        t.remove(name);
    }
    t
}

fn tree(dir: &Path) -> BTreeSet<String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.insert(
                    p.strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(dir, dir, &mut out);
    out
}

struct Fixture {
    case: PathBuf,
    image: PathBuf,
    in_store: String,
    only_image: String,
    carved: String,
    blocked: String,
    damaged: String,
    large: String,
    gone: String,
}

fn media(w: &CaseWriter, data: &[u8], sf: i64, range: Option<(i64, i64)>) -> String {
    let s = sha(data);
    w.add_media(&MediaRow {
        sha256: s.clone(),
        md5: String::new(),
        sha1: None,
        mime: Some("application/octet-stream".into()),
        size: data.len() as u64,
        source_file_id: Some(sf),
        offset: range.map(|r| r.0),
        length: range.map(|r| r.1),
        thumb: None,
        perceptual: None,
    })
    .unwrap();
    s
}

fn fixture(root: &Path) -> Fixture {
    let dir = root.join("arbeit").join("Fall A");
    let image = root.join("image");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(image.join("m")).unwrap();
    let case = dir.join("case.db");
    let w = CaseWriter::create(&case).unwrap();
    w.set_meta("image_kind", "directory").unwrap();
    let store = flown6_case::store::default_store(&case);
    let file = |name: &str, data: &[u8], in_image: bool| -> i64 {
        if in_image {
            std::fs::write(image.join("m").join(name), data).unwrap();
        }
        w.add_source_file(&SourceFileRow {
            path: format!("m/{name}"),
            size: data.len() as u64,
            sha256: sha(data),
            md5: String::new(),
            sha1: None,
            mtime: None,
            ctime: None,
            atime: None,
            btime: None,
            inode: None,
            local_times: None,
            ..Default::default()
        })
        .unwrap()
    };
    let put = |s: &str, data: &[u8]| {
        let p = flown6_case::store::media_path(&store, s).unwrap();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
    };

    let a = b"im store und im image".to_vec();
    let in_store = media(&w, &a, file("a.bin", &a, true), None);
    put(&in_store, &a);

    let b = b"nur im image".to_vec();
    let only_image = media(&w, &b, file("b.bin", &b, true), None);

    let container = b"....GECARVTES MEDIUM....".to_vec();
    let c = &container[4..20];
    let carved = media(
        &w,
        c,
        file("unallocated.bin", &container, true),
        Some((4, 16)),
    );

    let d = b"gesperrt".to_vec();
    let blocked = media(&w, &d, file("d.bin", &d, true), None);
    put(&blocked, &d);

    let e = b"im store beschaedigt, im image richtig".to_vec();
    let damaged = media(&w, &e, file("e.bin", &e, true), None);
    put(&damaged, b"kaputt");

    let f = vec![7u8; 4096];
    let large = media(&w, &f, file("f.bin", &f, true), None);
    put(&large, &f);

    let g = b"nirgends mehr vorhanden".to_vec();
    let gone = media(&w, &g, file("g.bin", &g, false), None);

    w.finish(&[]).unwrap();
    std::fs::write(
        dir.join("case.hashset.txt"),
        format!("# gesperrt\n{blocked}\n"),
    )
    .unwrap();
    std::fs::write(dir.join("run.json"), br#"{"image":{"path":"/x/image"}}"#).unwrap();
    let notes = flown6_case::notes::Notes::open(
        &flown6_case::store::default_notes(&case),
        &flown6_case::file_sha256(&case).unwrap(),
    )
    .unwrap();
    notes
        .add_note("r:abc", "Hinweis für die Kollegin", "tester")
        .unwrap();
    drop(notes);
    Fixture {
        case,
        image,
        in_store,
        only_image,
        carved,
        blocked,
        damaged,
        large,
        gone,
    }
}

/// Every file of the package is in the checksum file with the right SHA-256, and vice versa.
fn check_manifest(out: &Path) {
    let text = std::fs::read_to_string(out.join(MANIFEST_FILE)).unwrap();
    let mut listed = BTreeSet::new();
    for line in text.lines() {
        let (h, rel) = line.split_once("  ").unwrap();
        assert_eq!(sha(&std::fs::read(out.join(rel)).unwrap()), h, "{rel}");
        listed.insert(rel.to_string());
    }
    let mut on_disk = tree(out);
    on_disk.remove(MANIFEST_FILE);
    assert_eq!(listed, on_disk);
}

#[test]
fn package_with_image_viewer_and_notes() {
    let tmp = tempfile::tempdir().unwrap();
    let f = fixture(tmp.path());
    let before = tree(f.case.parent().unwrap());
    let case_sha = flown6_case::file_sha256(&f.case).unwrap();

    // Viewer folder as in the portable app (the content does not matter for the test).
    let app = tmp.path().join("app");
    std::fs::create_dir_all(app.join("WebView2/sub")).unwrap();
    std::fs::write(app.join("FLOW-Explore.exe"), b"MZ viewer").unwrap();
    std::fs::write(app.join("WebView2Loader.dll"), b"MZ loader").unwrap();
    std::fs::write(app.join("LICENSE"), b"AGPL").unwrap();
    std::fs::write(app.join("THIRD_PARTY_LICENSES"), b"andere").unwrap();
    std::fs::write(app.join("WebView2/sub/runtime.bin"), b"rt").unwrap();
    std::fs::write(app.join("FLOW-Process.exe"), b"MZ nicht ins paket").unwrap();

    let image = flown6_image::open_image(&f.image).unwrap();
    let out = tmp.path().join("paket");
    let mut log = vec![];
    let r = export_portable(
        &f.case,
        &out,
        Some(image.as_ref()),
        &PortableOptions {
            viewer: ViewerSource::Dir(app.clone()),
            webview2: true,
            ..Default::default()
        },
        None,
        &mut |m| log.push(m.to_string()),
    )
    .unwrap();

    assert_eq!(r.case_sha256, case_sha);
    assert_eq!(r.case_db, out.join("Fall A/case.db"));
    assert_eq!(flown6_case::file_sha256(&r.case_db).unwrap(), case_sha);
    let m = &r.media;
    assert_eq!(
        (m.total, m.included, m.from_store, m.from_image),
        (7, 5, 2, 3),
        "{m:?}"
    );
    assert_eq!(
        (m.blocked, m.missing, m.too_large, m.damaged),
        (1, 1, 0, 1),
        "{m:?}"
    );
    assert_eq!(m.missing_sample, vec![f.gone.clone()]);
    // Media as an uncompressed ZIP with index (ADR 0036), not a folder.
    assert!(r.media_zip);
    let store = out.join("Fall A/case.media");
    assert!(!store.exists());
    assert!(out.join("Fall A/case.media.zip").is_file());
    assert!(out.join("Fall A/case.media.idx").is_file());
    let ms = flown6_case::store::MediaStore::new(&store);
    for s in [&f.in_store, &f.only_image, &f.carved, &f.damaged, &f.large] {
        let loc = ms.locate(s).unwrap();
        assert!(loc.in_zip());
        assert_eq!(&sha(&loc.read(u64::MAX).unwrap()), s);
    }
    for s in [&f.blocked, &f.gone] {
        assert!(ms.locate(s).is_none());
    }
    // Every ZIP program reads the same bytes (CRC-32 checked).
    let mut za =
        zip::ZipArchive::new(std::fs::File::open(out.join("Fall A/case.media.zip")).unwrap())
            .unwrap();
    assert_eq!(za.len(), 5);
    for i in 0..za.len() {
        let mut e = za.by_index(i).unwrap();
        let name = e.name().unwrap().to_string();
        let mut d = vec![];
        std::io::Read::read_to_end(&mut e, &mut d).unwrap();
        assert_eq!(e.compression(), zip::CompressionMethod::Stored);
        assert_eq!(&name[3..], sha(&d), "{name}");
        assert_eq!(&name[..3], &format!("{}/", &name[3..5]));
    }
    drop(za);
    assert!(
        std::fs::read_to_string(out.join("README.txt"))
            .unwrap()
            .contains("case.media.zip")
    );
    // What is blocked stays blocked at the recipient.
    let hs = std::fs::read_to_string(out.join("Fall A/case.hashset.txt")).unwrap();
    assert!(hs.contains(&f.blocked));
    assert!(out.join("Fall A/run.json").is_file());

    // Sidecar as a valid copy with the note.
    assert!(r.notes_included);
    let n = rusqlite::Connection::open(out.join("Fall A/case.notes.db")).unwrap();
    let text: String = n
        .query_row("SELECT text FROM notes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(text, "Hinweis für die Kollegin");
    drop(n);

    // Viewer, portable mode, start case; other programs do not come along.
    assert_eq!(r.viewer.as_deref(), Some("FLOW-Explore.exe"));
    assert!(r.webview2_included);
    for p in [
        "FLOW-Explore.exe",
        "WebView2Loader.dll",
        "LICENSE",
        "THIRD_PARTY_LICENSES",
        "WebView2/sub/runtime.bin",
        "portable.txt",
        "README.txt",
        START_CASE_FILE,
    ] {
        assert!(out.join(p).is_file(), "{p}");
    }
    assert!(!out.join("FLOW-Process.exe").exists());
    assert_eq!(
        portable::start_case_in(&out),
        Some(out.join("Fall A/case.db"))
    );
    check_manifest(&out);
    assert!(
        r.warnings.iter().any(|w| w.contains("does not match")),
        "{:?}",
        r.warnings
    );

    // The working case is unchanged: no new files, same case file.
    assert_eq!(tree(f.case.parent().unwrap()), before);
    assert_eq!(flown6_case::file_sha256(&f.case).unwrap(), case_sha);

    // The copied case can be opened.
    flown6_case::open_read_only(&r.case_db).unwrap();
}

#[test]
fn package_without_image_notes_and_viewer_respects_the_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let f = fixture(tmp.path());
    let out = tmp.path().join("paket");
    std::fs::create_dir_all(&out).unwrap(); // an empty folder is allowed
    let r = export_portable(
        &f.case,
        &out,
        None,
        &PortableOptions {
            max_media_bytes: Some(1024),
            include_notes: false,
            viewer: ViewerSource::None,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    let m = &r.media;
    assert_eq!((m.included, m.from_store, m.from_image), (1, 1, 0), "{m:?}");
    // Too large: f; not in the store or damaged there: b, carved, e, g.
    assert_eq!((m.too_large, m.missing, m.blocked), (1, 4, 1), "{m:?}");
    assert_eq!(m.too_large_sample, vec![f.large.clone()]);
    assert!(!r.notes_included && r.viewer.is_none());
    assert!(!out.join("Fall A/case.notes.db").exists());
    assert!(!out.join(START_CASE_FILE).exists() && !out.join("portable.txt").exists());
    assert!(out.join("README.txt").is_file());
    assert!(
        r.warnings.iter().any(|w| w.contains("without the image")),
        "{:?}",
        r.warnings
    );
    check_manifest(&out);
}

#[test]
fn refuses_non_empty_target_and_cleans_up_after_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let f = fixture(tmp.path());
    let opts = PortableOptions {
        viewer: ViewerSource::None,
        ..Default::default()
    };

    // The case folder itself (not empty) is not a target.
    let e = export_portable(
        &f.case,
        f.case.parent().unwrap(),
        None,
        &opts,
        None,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(
        e.is_input_error() && e.to_string().contains("not empty"),
        "{e}"
    );
    assert!(f.case.is_file());

    // Viewer required but not present: error before anything is written.
    let out = tmp.path().join("paket");
    let e = export_portable(
        &f.case,
        &out,
        None,
        &PortableOptions {
            viewer: ViewerSource::Dir(tmp.path().join("leer")),
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(e.to_string().contains("FLOW Explore not found"), "{e}");
    assert!(!out.exists());

    // Cancellation: nothing half-done is left behind.
    let cancel = AtomicBool::new(true);
    let e = export_portable(&f.case, &out, None, &opts, Some(&cancel), &mut |_| {}).unwrap_err();
    assert_eq!(e.to_string(), "Cancelled");
    assert!(!out.exists());

    // Key figures for the UI.
    let i = portable::info(&f.case, &ViewerSource::None).unwrap();
    assert_eq!((i.media_total, i.media_in_store), (7, 4));
    assert!(i.notes && i.viewer.is_none());
    assert_eq!(i.image.as_deref(), Some("/x/image"));
}

/// Notes without list entries: lists and hits stay, the entries and the path of the source
/// are removed from the copy (also from free pages), the working case keeps everything. A new
/// match in the copy is rejected instead of emptying the hits.
#[test]
fn notes_without_list_entries() {
    use flown6_case::lists::{Entry, FileHit, Format, Kind, NewList, Parsed, Policy, run_match};
    use flown6_case::notes::Notes;

    let tmp = tempfile::tempdir().unwrap();
    let f = fixture(tmp.path());
    let notes_path = flown6_case::store::default_notes(&f.case);
    let secret = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";
    let id = {
        let n = Notes::open_unbound(&notes_path).unwrap();
        let l = n
            .create_list(
                &NewList {
                    name: "Vertrauliche Liste",
                    kind: Kind::Hash,
                    policy: Policy::Alert,
                    format: Format::Lines,
                    source: Some("/geheim/pfad/liste.txt"),
                    source_sha256: None,
                    source_size: None,
                },
                "tester",
            )
            .unwrap();
        let entry = |v: &str| Entry {
            algo: "sha256".into(),
            value: v.into(),
            category: None,
            label: None,
        };
        n.set_entries(
            l.id,
            &Parsed {
                entries: vec![entry(secret), entry(&f.in_store)],
                ..Default::default()
            },
        )
        .unwrap();
        n.store_hits(
            l.id,
            &[FileHit {
                sha256: f.in_store.clone(),
                algo: "sha256".into(),
                value: f.in_store.clone(),
                category: None,
                label: None,
                distance: None,
            }],
            &[],
            None,
            None,
        )
        .unwrap();
        l.id
    };

    let out = tmp.path().join("paket");
    let r = export_portable(
        &f.case,
        &out,
        None,
        &PortableOptions {
            include_list_entries: false,
            viewer: ViewerSource::None,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    assert!(r.notes_included && !r.list_entries_included);
    let copy = out.join("Fall A/case.notes.db");
    let count = |p: &Path, sql: &str| -> i64 {
        rusqlite::Connection::open(p)
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(count(&copy, "SELECT count(*) FROM lists"), 1);
    assert_eq!(count(&copy, "SELECT count(*) FROM list_file_hits"), 1);
    assert_eq!(count(&copy, "SELECT count(*) FROM list_entries"), 0);
    assert_eq!(
        count(&copy, "SELECT count(*) FROM lists WHERE source IS NOT NULL"),
        0
    );
    assert_eq!(count(&copy, "SELECT count(*) FROM notes"), 1);
    // No entry is left anywhere in the file, and no side file is left behind.
    let raw = std::fs::read(&copy).unwrap();
    let has = |needle: &str| raw.windows(needle.len()).any(|w| w == needle.as_bytes());
    assert!(!has(secret));
    // The path of the source file is only in the activity log (append-only, stays unchanged).
    assert_eq!(
        count(
            &copy,
            "SELECT count(*) FROM activity WHERE detail LIKE '%/geheim/pfad%'"
        ),
        1
    );
    for side in [
        "case.notes.db-wal",
        "case.notes.db-journal",
        "case.notes.db-shm",
    ] {
        assert!(!out.join("Fall A").join(side).exists(), "{side}");
    }
    check_manifest(&out);
    // The working case keeps its entries.
    assert_eq!(count(&notes_path, "SELECT count(*) FROM list_entries"), 2);

    // New match in the copy: rejected, hits and status unchanged.
    let case = flown6_case::open_read_only(&r.case_db).unwrap();
    let n = Notes::open_unbound(&copy).unwrap();
    let e = run_match(&case, &|f| f(&n), id, None, &|_| true).unwrap_err();
    assert!(e.to_string().contains("not handed over"), "{e}");
    drop(n);
    assert_eq!(count(&copy, "SELECT count(*) FROM list_file_hits"), 1);
    assert_eq!(
        count(
            &copy,
            "SELECT count(*) FROM lists WHERE status = 'matching'"
        ),
        0
    );

    // With entries (default) everything goes along.
    let out2 = tmp.path().join("paket2");
    let r2 = export_portable(
        &f.case,
        &out2,
        None,
        &PortableOptions {
            viewer: ViewerSource::None,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    assert!(r2.list_entries_included);
    assert_eq!(
        count(
            &out2.join("Fall A/case.notes.db"),
            "SELECT count(*) FROM list_entries"
        ),
        2
    );
}

/// Viewer folder as in the portable app (content arbitrary).
fn app_dir(root: &Path) -> PathBuf {
    let app = root.join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("FLOW-Explore.exe"), b"MZ viewer").unwrap();
    std::fs::write(app.join("LICENSE"), b"AGPL").unwrap();
    app
}

fn set_mtime(p: &Path, secs: u64) {
    std::fs::File::options()
        .write(true)
        .open(p)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
        .unwrap();
}

/// Case with two exhibits: both case files with media, run report, case index (taken over),
/// sidecar and hash set of the case; the viewer opens the case in the package via `start-case.txt`
/// without rebuilding the index. A copied package (new modification times) stays valid without a rebuild.
#[test]
fn fall_with_exhibits() {
    use flown6_case::fall::{Fall, IndexPlan};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let a = support::demo::build(&root.join("einzeln/a/case.db"));
    let b = support::demo::build(&root.join("einzeln/b/case.db"));
    std::fs::write(root.join("einzeln/a/run.json"), b"{}").unwrap();
    let mut f = Fall::create(&root.join("Fall 7"), "Testfall", Some("AZ 7/26")).unwrap();
    f.add_exhibit(
        "A1",
        "Telefon",
        &a.case,
        Some(&root.join("gibt-es-nicht.E01")),
        "test",
    )
    .unwrap();
    // The second exhibit lies in the case folder as after processing.
    let b_in = f.exhibit_dir("A2").join("case.db");
    std::fs::create_dir_all(b_in.parent().unwrap()).unwrap();
    std::fs::copy(&b.case, &b_in).unwrap();
    std::fs::rename(&b.store, flown6_case::store::default_store(&b_in)).unwrap();
    f.add_exhibit("A2", "Tablet", &b_in, None, "test").unwrap();
    f.build_index(&mut |_| {}).unwrap();
    // Blocked via the hash set of the case: one media item of A1.
    let blocked = a.stored_media[0].clone();
    std::fs::write(f.dir.join("fall.hashset.txt"), format!("{blocked}\n")).unwrap();
    f.notes()
        .unwrap()
        .add_note("r:x", "Notiz im Fall", "test")
        .unwrap();
    let before = without_locks(tree(&f.dir));

    let app = app_dir(root);
    let out = root.join("paket");
    let r = flown6_view::export_portable(
        &f.dir,
        &out,
        None,
        &PortableOptions {
            viewer: ViewerSource::Dir(app),
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    let fr = r.fall.as_ref().unwrap();
    assert!(fr.index_copied);
    assert_eq!(
        fr.exhibits
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        ["A1", "A2"]
    );
    for (e, src) in fr.exhibits.iter().zip([&a.case, &b_in]) {
        assert_eq!(e.case_sha256, flown6_case::file_sha256(src).unwrap());
        assert_eq!(
            e.case_db,
            out.join(format!("Fall 7/asservate/{}/case.db", e.id))
        );
    }
    let n = a.stored_media.len() as u64;
    // Both demo exhibits have the same media: the hash set of the case blocks in both.
    for e in &fr.exhibits {
        assert_eq!((e.media.blocked, e.media.from_store), (1, n - 1), "{e:?}");
    }
    assert_eq!(r.media.missing, 2, "{:?}", r.media);
    assert!(out.join("Fall 7/asservate/A1/run.json").is_file());
    assert!(
        std::fs::read_to_string(out.join("Fall 7/fall.hashset.txt"))
            .unwrap()
            .contains(&blocked)
    );
    assert!(out.join("Fall 7/fall.notes.db").is_file());
    assert_eq!(
        portable::start_case_in(&out),
        Some(out.join("Fall 7/fall.json"))
    );
    check_manifest(&out);

    // fall.json in the package: relative case files, no image, same identifier (sidecar binding).
    let pkg = Fall::open(&out.join("Fall 7")).unwrap();
    assert_eq!(pkg.manifest.id, f.manifest.id);
    assert_eq!(pkg.manifest.reference.as_deref(), Some("AZ 7/26"));
    for e in &pkg.manifest.exhibits {
        assert_eq!(e.case, format!("asservate/{}/case.db", e.id));
        assert!(e.image.is_none());
    }
    assert_eq!(pkg.index_plan(), IndexPlan::Fresh);

    // The working case stays as it was (lock files of the case aside, ADR 0075: exporting reads
    // the index as a registered reader).
    assert_eq!(without_locks(tree(&f.dir)), before);

    // Copied (e.g. unpacked): new modification times, same content – no rebuild.
    let index_sha = flown6_case::file_sha256(&pkg.index_path()).unwrap();
    for e in &pkg.manifest.exhibits {
        set_mtime(&pkg.case_path(e), 1_000_000);
    }
    assert_eq!(pkg.index_plan(), IndexPlan::Fresh);
    assert_ne!(
        flown6_case::file_sha256(&pkg.index_path()).unwrap(),
        index_sha
    );
    let c = rusqlite::Connection::open(pkg.index_path()).unwrap();
    let count: i64 = c
        .query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))
        .unwrap();
    assert!(count > 0);
    drop(c);

    // The viewer opens the case in the package; the media item stays blocked, the note is there.
    let st =
        flown6_view::prepare(&flown6_view::ViewOptions::new(out.join("Fall 7/fall.json"))).unwrap();
    assert!(st.blocked(&blocked, None));
    drop(st);

    // Content changed: then rebuild after all.
    let a1 = pkg.case_path(&pkg.manifest.exhibits[0]);
    rusqlite::Connection::open(&a1)
        .unwrap()
        .execute_batch("CREATE TABLE x(y)")
        .unwrap();
    assert!(matches!(pkg.index_plan(), IndexPlan::Rebuild(_)));
}

/// A case whose index does not match the exhibits: the index is built in the package.
#[test]
fn fall_without_fresh_index_is_built_in_the_package() {
    use flown6_case::fall::{Fall, IndexPlan};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let a = support::demo::build(&root.join("einzeln/a/case.db"));
    let mut f = Fall::create(&root.join("fall"), "Ohne Index", None).unwrap();
    f.add_exhibit("A1", "Telefon", &a.case, None, "test")
        .unwrap();
    assert!(!f.index_path().exists());
    let out = root.join("paket");
    let r = flown6_view::export_portable_fall(
        &f.dir,
        &out,
        &portable::Images::new(),
        &PortableOptions {
            viewer: ViewerSource::None,
            include_notes: false,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    assert!(!r.fall.unwrap().index_copied);
    assert!(!f.index_path().exists(), "working case unchanged");
    let pkg = Fall::open(&out.join("fall")).unwrap();
    assert_eq!(pkg.index_plan(), IndexPlan::Fresh);
    assert!(!out.join("fall/fall.notes.db").exists());
    check_manifest(&out);

    // Target in the case folder: rejected.
    let e = flown6_view::export_portable(
        &f.dir,
        &f.dir.join("x"),
        None,
        &PortableOptions::default(),
        None,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(e.to_string().contains("inside the case folder"), "{e}");
}

/// "Portable only": the case is already in the package folder; viewer, start case, readme
/// and checksums over all files are added.
#[test]
fn finalize_in_place_single_case_and_fall() {
    use flown6_case::fall::Fall;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let app = app_dir(root);
    let opts = PortableOptions {
        viewer: ViewerSource::Dir(app),
        max_media_bytes: Some(1),
        ..Default::default()
    };

    // Single case file
    let out = root.join("paket");
    let d = support::demo::build(&out.join("Fall X/case.db"));
    let r = flown6_view::finalize_in_place(&d.case, &out, &opts, None, &mut |_| {}).unwrap();
    assert_eq!(r.case_sha256, flown6_case::file_sha256(&d.case).unwrap());
    assert_eq!(r.media.included, d.stored_media.len() as u64);
    assert_eq!(r.media.too_large, 1, "{:?}", r.media);
    // Media already in the run's media store count as such, not as fetched from the image.
    assert_eq!(
        (r.media.from_store, r.media.from_image),
        (d.stored_media.len() as u64, 0),
        "{:?}",
        r.media
    );
    assert_eq!(
        portable::start_case_in(&out),
        Some(out.join("Fall X/case.db"))
    );
    let readme = std::fs::read_to_string(out.join("README.txt")).unwrap();
    assert!(
        readme.contains(&format!("{} from the media store", d.stored_media.len())),
        "{readme}"
    );
    assert!(!readme.contains("fetched from the image"), "{readme}");
    check_manifest(&out);

    // Case with exhibit
    let out2 = root.join("paket2");
    let mut f = Fall::create(&out2.join("Neu"), "Neu", None).unwrap();
    let c = f.exhibit_dir("A1").join("case.db");
    support::demo::build(&c);
    f.add_exhibit("A1", "Telefon", &c, None, "test").unwrap();
    f.build_index(&mut |_| {}).unwrap();
    let r = flown6_view::finalize_in_place(&f.dir, &out2, &opts, None, &mut |_| {}).unwrap();
    assert_eq!(r.fall.as_ref().unwrap().exhibits.len(), 1);
    assert_eq!(
        portable::start_case_in(&out2),
        Some(out2.join("Neu/fall.json"))
    );
    check_manifest(&out2);

    // Not directly in the package folder: rejected.
    let e = flown6_view::finalize_in_place(&d.case, root, &opts, None, &mut |_| {}).unwrap_err();
    assert!(e.to_string().contains("not located directly"), "{e}");
}

/// A passed-on case with media in the ZIP (ADR 0036) can itself be passed on again,
/// as a folder or as a ZIP; the media then come from the ZIP.
#[test]
fn zipped_package_can_be_passed_on() {
    let tmp = tempfile::tempdir().unwrap();
    let f = fixture(tmp.path());
    let image = flown6_image::open_image(&f.image).unwrap();
    let first = tmp.path().join("eins");
    let r1 = export_portable(
        &f.case,
        &first,
        Some(image.as_ref()),
        &PortableOptions {
            viewer: ViewerSource::None,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    assert!(r1.media_zip);

    let second = tmp.path().join("zwei");
    let r2 = export_portable(
        &r1.case_db,
        &second,
        None,
        &PortableOptions {
            viewer: ViewerSource::None,
            media_zip: false,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    assert!(!r2.media_zip);
    assert_eq!(r2.media.from_store, r1.media.included);
    assert_eq!(r2.media.bytes, r1.media.bytes);
    let store = second.join("Fall A/case.media");
    for s in [&f.in_store, &f.only_image, &f.carved, &f.damaged, &f.large] {
        let p = flown6_case::store::media_path(&store, s).unwrap();
        assert_eq!(&sha(&std::fs::read(&p).unwrap()), s);
    }
    check_manifest(&second);

    let third = tmp.path().join("drei");
    let r3 = export_portable(
        &r1.case_db,
        &third,
        None,
        &PortableOptions {
            viewer: ViewerSource::None,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    assert!(r3.media_zip);
    assert_eq!(r3.media.from_store, r1.media.included);
    let (a, b) = (
        flown6_case::store::MediaStore::new(&first.join("Fall A/case.media")),
        flown6_case::store::MediaStore::new(&third.join("Fall A/case.media")),
    );
    assert_eq!(a.zip().list().unwrap(), b.zip().list().unwrap());
    check_manifest(&third);
}

/// ADR 0060: a supplement source goes along as an exhibit; the working folder `contrib/` (with
/// `private/`: values confirmed on the device, details of the reviewing person) does not.
#[test]
fn fall_with_supplement_leaves_contrib_behind() {
    use flown6_case::fall::Fall;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let a = support::demo::build(&root.join("einzeln/a/case.db"));
    let b = support::demo::build(&root.join("einzeln/b/case.db"));
    let mut f = Fall::create(&root.join("Fall 8"), "Mit Ergänzung", None).unwrap();
    f.add_exhibit("A1", "Telefon", &a.case, None, "test")
        .unwrap();
    f.add_supplement("A1", 1, &b.case, "test").unwrap();
    f.build_index(&mut |_| {}).unwrap();
    let private = f.dir.join("contrib/1/private");
    std::fs::create_dir_all(&private).unwrap();
    std::fs::write(private.join("verification.json"), b"{\"truth\":[]}").unwrap();
    std::fs::write(f.dir.join("contrib/1/round.json"), b"{}").unwrap();

    let out = root.join("paket");
    flown6_view::export_portable(
        &f.dir,
        &out,
        None,
        &PortableOptions {
            viewer: ViewerSource::Dir(app_dir(root)),
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    let pkg = Fall::open(&out.join("Fall 8")).unwrap();
    let sup = pkg
        .exhibit("A1-E1")
        .expect("supplement source in the package");
    assert_eq!(sup.supplement.as_ref().map(|s| s.round), Some(1));
    assert!(pkg.case_path(sup).is_file());
    let leaked: Vec<String> = walkdir(&out)
        .into_iter()
        .filter(|p| p.contains("contrib") || p.contains("verification.json"))
        .collect();
    assert!(leaked.is_empty(), "{leaked:?}");
}

fn walkdir(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walkdir(&p));
        } else {
            out.push(p.display().to_string());
        }
    }
    out
}

/// The copied case file is compared with the SHA-256 its run recorded in `run.json`: a case file
/// changed after the run is still handed over, but the report says so.
#[test]
fn case_file_changed_after_the_run_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let f = fixture(tmp.path());
    let run = |sha: &str| {
        std::fs::write(
            flown6_case::store::default_run_report(&f.case),
            serde_json::json!({ "case": { "path": f.case.display().to_string(), "sha256": sha } })
                .to_string(),
        )
        .unwrap();
    };
    let opts = PortableOptions {
        include_notes: false,
        viewer: ViewerSource::None,
        ..Default::default()
    };
    let changed = |r: &flown6_view::portable::PortableReport| {
        r.warnings
            .iter()
            .any(|w| w.contains("It was changed after the run"))
    };
    run(&sha(&std::fs::read(&f.case).unwrap()));
    let out = tmp.path().join("same");
    let r = export_portable(&f.case, &out, None, &opts, None, &mut |_| {}).unwrap();
    assert!(!changed(&r), "{:?}", r.warnings);

    run(&"0".repeat(64));
    let out = tmp.path().join("changed");
    let r = export_portable(&f.case, &out, None, &opts, None, &mut |_| {}).unwrap();
    assert!(changed(&r), "{:?}", r.warnings);
    check_manifest(&out);
}

/// `verify_package` re-hashes the package against `SHA256SUMS.txt`: a changed sidecar is reported
/// as expected work of the recipient, a changed case file or a missing file is a failure.
#[test]
fn verify_package_detects_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let f = fixture(tmp.path());
    let out = tmp.path().join("paket");
    let r = export_portable(
        &f.case,
        &out,
        None,
        &PortableOptions {
            viewer: ViewerSource::None,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    let c = portable::verify_package(&out, None).unwrap();
    assert!(c.ok, "{c:?}");
    assert_eq!(c.files, r.files);
    assert!(c.mismatched.is_empty() && c.missing.is_empty() && c.notes_changed.is_empty());
    assert!(c.unlisted.is_empty(), "{:?}", c.unlisted);

    // Files added after the handover are reported (a warning, not a failure); the viewer's own
    // files are not.
    std::fs::write(out.join("Fall A/extra.db"), b"added").unwrap();
    std::fs::create_dir_all(out.join("flown6-data")).unwrap();
    std::fs::write(out.join("flown6-data/settings.json"), b"{}").unwrap();
    std::fs::write(out.join("Fall A/case.db-wal"), b"").unwrap();
    let c = portable::verify_package(&out, None).unwrap();
    assert!(c.ok, "{c:?}");
    assert_eq!(c.unlisted, vec!["Fall A/extra.db".to_string()]);
    std::fs::remove_file(out.join("Fall A/extra.db")).unwrap();
    std::fs::remove_file(out.join("Fall A/case.db-wal")).unwrap();

    // The recipient works with the case: the sidecar changes, that is not a failure.
    let notes = out.join("Fall A/case.notes.db");
    if notes.is_file() {
        rusqlite::Connection::open(&notes)
            .unwrap()
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS t_recipient(x); INSERT INTO t_recipient VALUES (1);",
            )
            .unwrap();
        let c = portable::verify_package(&out, None).unwrap();
        assert!(c.ok, "{c:?}");
        assert_eq!(c.notes_changed, vec!["Fall A/case.notes.db".to_string()]);
    }

    // A changed case file and a missing file are failures.
    let case = out.join("Fall A/case.db");
    let mut bytes = std::fs::read(&case).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    std::fs::write(&case, &bytes).unwrap();
    std::fs::remove_file(out.join("README.txt")).unwrap();
    let c = portable::verify_package(&out, None).unwrap();
    assert!(!c.ok);
    assert_eq!(c.mismatched, vec!["Fall A/case.db".to_string()]);
    assert_eq!(c.missing, vec!["README.txt".to_string()]);

    // A line that leaves the package is never followed.
    std::fs::write(
        out.join(MANIFEST_FILE),
        format!("{}  ../outside.txt\n", "0".repeat(64)),
    )
    .unwrap();
    let c = portable::verify_package(&out, None).unwrap();
    assert!(!c.ok);
    assert_eq!(c.invalid_lines.len(), 1);
    assert_eq!(c.files, 0);
}

/// A package never takes along the run report of another case file in the same folder
/// (cli-02): a case file `other.db` takes `other.run.json`, or a folder-wide `run.json` only if it
/// names `other.db` with its SHA-256; otherwise a warning.
#[test]
fn foreign_run_report_is_not_copied() {
    let tmp = tempfile::tempdir().unwrap();
    let f = fixture(tmp.path());
    let other = f.case.with_file_name("other.db");
    std::fs::copy(&f.case, &other).unwrap();
    let other_sha = sha(&std::fs::read(&other).unwrap());
    let report = |path: &Path, named: &Path, sha: &str| {
        std::fs::write(
            path,
            serde_json::json!({ "case": { "path": named.display().to_string(), "sha256": sha }, "image": { "path": "/img" } })
                .to_string(),
        )
        .unwrap();
    };
    let opts = PortableOptions {
        include_notes: false,
        viewer: ViewerSource::None,
        ..Default::default()
    };
    let run_json = f.case.with_file_name("run.json");
    let reports_in = |out: &Path| -> Vec<String> {
        tree(out)
            .into_iter()
            .filter(|p| p.ends_with("run.json"))
            .collect()
    };
    let foreign = |r: &flown6_view::portable::PortableReport| {
        r.warnings
            .iter()
            .any(|w| w.contains("belongs to another case file"))
    };
    // run.json of case.db: not for other.db.
    report(&run_json, &f.case, &sha(&std::fs::read(&f.case).unwrap()));
    let out = tmp.path().join("p1");
    let r = export_portable(&other, &out, None, &opts, None, &mut |_| {}).unwrap();
    assert!(reports_in(&out).is_empty(), "{:?}", reports_in(&out));
    assert!(foreign(&r), "{:?}", r.warnings);
    // A folder-wide run.json naming other.db but with another hash: another run's.
    report(&run_json, &other, &"0".repeat(64));
    let out = tmp.path().join("p2");
    let r = export_portable(&other, &out, None, &opts, None, &mut |_| {}).unwrap();
    assert!(reports_in(&out).is_empty());
    assert!(foreign(&r), "{:?}", r.warnings);
    assert!(
        !r.warnings
            .iter()
            .any(|w| w.contains("changed after the run")),
        "{:?}",
        r.warnings
    );
    // Its own report: copied under the name readers of the copy look for.
    report(
        &flown6_case::store::default_run_report(&other),
        &other,
        &other_sha,
    );
    let out = tmp.path().join("p3");
    let r = export_portable(&other, &out, None, &opts, None, &mut |_| {}).unwrap();
    assert!(!foreign(&r), "{:?}", r.warnings);
    let got = reports_in(&out);
    assert!(
        got.len() == 1 && got[0].ends_with("other.run.json"),
        "{got:?}"
    );
    check_manifest(&out);
}
