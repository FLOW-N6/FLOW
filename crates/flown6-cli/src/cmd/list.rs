use crate::out::{self, CliResult};
use flown6_engine::layout::{PackageResolver, detect_type, head};
use std::collections::BTreeSet;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Image (directory, archive, disk image, …); only read.
    #[arg(long)]
    pub image: PathBuf,
    /// Only files of this package.
    #[arg(long)]
    pub package: Option<String>,
    /// Only files not touched by any description file of the catalog (needs --catalog).
    #[arg(long)]
    pub unparsed: bool,
    /// Catalog directory for `--unparsed`; default from FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

#[derive(serde::Serialize)]
pub struct Item {
    pub path: String,
    pub size: u64,
    #[serde(rename = "type")]
    pub ty: &'static str,
    pub platform: String,
    pub package: String,
    pub mtime: Option<i64>,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let image = super::open_image(&a.image)?;
    let mut touched: BTreeSet<String> = BTreeSet::new();
    if a.unparsed {
        let root = super::catalog_path(a.catalog)?;
        let catalog = super::load_catalog(&root)?;
        for d in &catalog.descriptions {
            for e in flown6_engine::runner::matched_files(d, image.entries())
                .map_err(crate::out::input)?
            {
                touched.insert(e.path.clone());
            }
        }
    }
    let mut resolver = PackageResolver::new(image.as_ref());
    let mut n = 0usize;
    // Buffered: stdout is otherwise line-buffered, with millions of files one system call per line.
    use std::io::Write;
    let mut w = std::io::BufWriter::with_capacity(1 << 16, std::io::stdout().lock());
    for e in image.entries() {
        if touched.contains(&e.path) {
            continue;
        }
        let pkg = resolver.resolve(&e.path);
        if a.package.as_deref().is_some_and(|p| p != pkg.package) {
            continue;
        }
        let item = Item {
            path: e.path.clone(),
            size: e.size,
            ty: detect_type(&e.path, &head(image.as_ref(), &e.path, 64)),
            platform: pkg.platform,
            package: pkg.package,
            mtime: e.mtime,
        };
        n += 1;
        if json {
            let s = serde_json::to_string(&item).map_err(out::internal)?;
            writeln!(w, "{s}")
        } else {
            writeln!(
                w,
                "{:<8} {:>12}  {}  [{}]",
                item.ty, item.size, item.path, item.package
            )
        }
        .map_err(out::stdout_error)?;
    }
    w.flush().map_err(out::stdout_error)?;
    drop(w);
    if !json {
        eprintln!("{n} files");
    }
    // Damage or unread parts (e.g. a volume that could not be opened) would otherwise go unnoticed.
    for w in image.warnings() {
        eprintln!("Warning: {w}");
    }
    Ok(())
}
