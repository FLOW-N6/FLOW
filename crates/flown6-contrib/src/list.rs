//! File list of an image with type detection (agent tool `flown6_list_files`; same output as
//! `flowN6 list --json`). Never returns file contents.

use flown6_engine::layout::{PackageResolver, detect_type, head};
use flown6_image::ImageSource;
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub path: String,
    pub size: u64,
    #[serde(rename = "type")]
    pub ty: &'static str,
    pub platform: String,
    pub package: String,
    pub mtime: Option<i64>,
}

/// Files of the image; `package` filters, `catalog` + `unparsed` hides files already touched.
pub fn list_files(
    image: &dyn ImageSource,
    package: Option<&str>,
    catalog: Option<&flown6_catalog::Catalog>,
) -> Result<Vec<Item>, String> {
    let mut touched: BTreeSet<String> = BTreeSet::new();
    if let Some(c) = catalog {
        for d in &c.descriptions {
            for e in flown6_engine::runner::matched_files(d, image.entries())
                .map_err(|e| e.to_string())?
            {
                touched.insert(e.path.clone());
            }
        }
    }
    let mut resolver = PackageResolver::new(image);
    let mut out = Vec::new();
    for e in image.entries() {
        if touched.contains(&e.path) {
            continue;
        }
        let pkg = resolver.resolve(&e.path);
        if package.is_some_and(|p| p != pkg.package) {
            continue;
        }
        out.push(Item {
            path: e.path.clone(),
            size: e.size,
            ty: detect_type(&e.path, &head(image, &e.path, 64)),
            platform: pkg.platform,
            package: pkg.package,
            mtime: e.mtime,
        });
    }
    Ok(out)
}
