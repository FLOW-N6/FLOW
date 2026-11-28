//! Demo case file for the "Relations" view (ADR 0030):
//! `cargo run -p flown6-view --example relations-demo -- out/case.db [--export <dir>] [--serve] [--no-open] [--port N]`
//!
//! Made-up data: messages, calls, emails, address book and locations.

#[path = "../tests/support/relations_demo.rs"]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod relations_demo;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(out) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!(
            "usage: relations-demo <case.db> [--export <dir>] [--serve] [--no-open] [--port N]"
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
    let _ = std::fs::remove_file(&path);
    relations_demo::build(&path);
    eprintln!("Case file: {}", path.display());
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
    };
    if let Some(dir) = value("--export") {
        match flown6_view::export_html(
            &path,
            std::path::Path::new(dir),
            flown6_view::HtmlExportOptions::default(),
        ) {
            Ok(r) => eprintln!("HTML export: {}", r.index.display()),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }
    if args.iter().any(|a| a == "--serve") {
        let mut opts = flown6_view::ViewOptions::new(&path);
        opts.no_open = args.iter().any(|a| a == "--no-open");
        opts.port = value("--port").and_then(|p| p.parse().ok());
        if let Err(e) = flown6_view::serve(opts) {
            eprintln!("{e}");
            std::process::exit(if e.is_input_error() { 1 } else { 4 });
        }
    }
}
