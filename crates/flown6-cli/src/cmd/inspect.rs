//! `flowN6 inspect --image <path> [--package <pkg>] [--file <path>]`: structure without contents.

use crate::out::{self, CliResult, input};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Image (directory, archive, disk image, …); only read.
    #[arg(long)]
    pub image: PathBuf,
    /// All inspectable files of this package.
    #[arg(long)]
    pub package: Option<String>,
    /// One file (path in the image; for LevelDB the directory).
    #[arg(long)]
    pub file: Option<String>,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let image = super::open_image(&a.image)?;
    let files = match (&a.file, &a.package) {
        (Some(f), _) => {
            vec![flown6_engine::inspect::inspect_file(image.as_ref(), f).map_err(input)?]
        }
        (None, Some(p)) => {
            flown6_engine::inspect::inspect_package(image.as_ref(), p).map_err(input)?
        }
        (None, None) => return Err(input(anyhow::anyhow!("specify --file or --package"))),
    };
    if files.is_empty()
        && let Some(p) = &a.package
    {
        out::progress(&format!(
            "No inspectable files of the package “{p}” in the image (`flowN6 list --package {p}` lists all)"
        ));
    }
    if json {
        return out::json("inspect", &serde_json::json!({ "files": files }));
    }
    for f in &files {
        println!("{} [{}] {} bytes", f.path, f.ty, f.size);
        if let Some(e) = &f.error {
            println!("  Error: {e}");
        }
        if let Some(s) = &f.sqlite {
            println!(
                "  SQLite: encoding {}, page_size {}, user_version {}",
                s.encoding, s.page_size, s.user_version
            );
            for t in &s.tables {
                println!(
                    "  Table {} ({}, {} rows{})",
                    t.name,
                    t.kind,
                    t.row_count.map_or("?".into(), |n| n.to_string()),
                    if t.without_rowid {
                        ", WITHOUT ROWID"
                    } else {
                        ""
                    }
                );
                for c in &t.columns {
                    println!(
                        "    {} {}{}{}",
                        c.name,
                        c.decl_type,
                        if c.notnull { " NOT NULL" } else { "" },
                        if c.pk > 0 { " PK" } else { "" }
                    );
                }
            }
            for i in &s.indexes {
                println!(
                    "  Index {} on {}({}){}",
                    i.name,
                    i.table,
                    i.columns.join(", "),
                    if i.unique { " UNIQUE" } else { "" }
                );
            }
            for t in &s.triggers {
                println!("  Trigger {} on {}", t.name, t.table);
            }
            for v in &s.views {
                println!("  View {}", v.name);
            }
        }
        if let Some(t) = &f.tree {
            for p in &t.paths {
                println!("  {} : {} ({}×)", p.path, p.types.join("|"), p.count);
            }
        }
        if let Some(l) = &f.leveldb {
            println!("  {} entries", l.entries);
            for p in &l.prefixes {
                println!("    {:<24} {}", p.prefix, p.count);
            }
        }
    }
    Ok(())
}
