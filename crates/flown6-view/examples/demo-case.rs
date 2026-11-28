//! Create a demo case file: `cargo run -p flown6-view --example demo-case -- out/case.db [--serve]`
//!
//! Writes a deterministic case file with made-up data and the media store next to it.
//! With `--lists` also lists in the sidecar (hash "highlight", hash "block", terms), matched;
//! with `--export <dir>` the HTML export, with `--serve` the viewer afterwards (like `flowN6 view`).

#[path = "../tests/support/demo.rs"]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod demo;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(out) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!(
            "usage: demo-case <case.db> [--lists] [--export <dir>] [--serve] [--no-open] [--port N]"
        );
        std::process::exit(1);
    };
    let path = std::path::PathBuf::from(out);
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty())
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        eprintln!("{e}");
        std::process::exit(1);
    }
    let store = flown6_case::store::default_store(&path);
    let _ = std::fs::remove_dir_all(&store);
    let d = demo::build(&path);
    eprintln!(
        "Case file: {} (media store {})",
        d.case.display(),
        d.store.display()
    );
    if args.iter().any(|a| a == "--lists")
        && let Err(e) = seed_lists(&path)
    {
        eprintln!("{e}");
        std::process::exit(1);
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--export")
        .and_then(|i| args.get(i + 1))
    {
        match flown6_view::export_html(
            &path,
            std::path::Path::new(dir),
            flown6_view::HtmlExportOptions::default(),
        ) {
            Ok(r) => eprintln!(
                "HTML export: {} ({} media copied)",
                r.index.display(),
                r.media_copied
            ),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }
    if args.iter().any(|a| a == "--serve") {
        let mut opts = flown6_view::ViewOptions::new(&path);
        opts.no_open = args.iter().any(|a| a == "--no-open");
        opts.port = args
            .iter()
            .position(|a| a == "--port")
            .and_then(|i| args.get(i + 1))
            .and_then(|p| p.parse().ok());
        if let Err(e) = flown6_view::serve(opts) {
            eprintln!("{e}");
            std::process::exit(if e.is_input_error() { 1 } else { 4 });
        }
    }
}

/// Create and match three lists (for comparing viewer ↔ HTML export).
fn seed_lists(case: &std::path::Path) -> flown6_case::Result<()> {
    use flown6_case::lists::{self, Kind, Policy};
    use flown6_case::notes::Notes;
    let sidecar = flown6_case::store::default_notes(case);
    let notes = std::sync::Mutex::new(Notes::open_unbound(&sidecar)?);
    let conn = flown6_case::open_read_only(case)?;
    conn.execute(
        "ATTACH DATABASE ?1 AS notes",
        [sidecar.to_string_lossy().as_ref()],
    )?;
    let sha = |seed: u8, w: u32, h: u32| flown6_catalog::sha256_hex(&demo::png(seed, w, h));
    let specs = [
        (
            "Fallbilder",
            Kind::Hash,
            Policy::Alert,
            format!("{} Foto 0\n", sha(0, 48, 40)),
        ),
        (
            "Gesperrt",
            Kind::Hash,
            Policy::Block,
            format!("{}\n", sha(1, 56, 44)),
        ),
        (
            "Begriffe",
            Kind::Keyword,
            Policy::Alert,
            "Nordtor\nSeil\n".to_string(),
        ),
    ];
    let case_sha = flown6_case::file_sha256(case).ok();
    for (name, kind, policy, raw) in specs {
        let src = lists::read_list_text(kind, None, &raw)?;
        let id = {
            let n = notes.lock().unwrap_or_else(|e| e.into_inner());
            lists::create_from_source(&n, name, kind, policy, &src, "Demo")?.id
        };
        let with_notes = |f: &mut dyn FnMut(&Notes) -> flown6_case::Result<()>| {
            let g = notes.lock().unwrap_or_else(|e| e.into_inner());
            f(&g)
        };
        lists::run_match(&conn, &with_notes, id, case_sha.as_deref(), &|_| false)?;
    }
    Ok(())
}
