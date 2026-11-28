//! Quick check without the engine: `cargo run -p flown6-catalog --example check -- <catalog-dir> [<file.yaml>...]`.
//! Runs schema and static checks (check 1). Full validation is done by `flowN6 validate`.

use std::path::{Path, PathBuf};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(root) = args.first() else {
        eprintln!("usage: check <catalog-dir> [files...]");
        std::process::exit(1);
    };
    let root = Path::new(root);
    let files: Vec<PathBuf> = if args.len() > 1 {
        args[1..].iter().map(PathBuf::from).collect()
    } else {
        flown6_catalog::description_files(&root.join("descriptions")).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1);
        })
    };
    let tpl = flown6_catalog::third_party_licenses(root);
    let mut bad = 0;
    for f in &files {
        match flown6_catalog::load_file(f) {
            Err(flown6_catalog::CatalogError::Invalid { issues, .. }) => {
                bad += 1;
                for i in issues {
                    println!("FAIL {}: {i}", f.display());
                }
            }
            Err(e) => {
                bad += 1;
                println!("FAIL {}: {e}", f.display());
            }
            Ok(l) => {
                let ctx = flown6_catalog::CheckContext {
                    catalog_root: root,
                    enforce_path: true,
                    third_party_licenses: tpl.as_deref(),
                };
                let issues = flown6_catalog::static_checks(&l, &ctx);
                if issues.is_empty() {
                    println!("ok   {}", l.desc.id);
                } else {
                    bad += 1;
                    for i in issues {
                        println!("FAIL {}: {i}", f.display());
                    }
                }
            }
        }
    }
    println!("{} files, {} failing", files.len(), bad);
    std::process::exit(if bad > 0 { 2 } else { 0 });
}
