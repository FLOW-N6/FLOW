//! Description file schema v1: types, loader, static checks, glob, SELECT-only,
//! ground truth and findings format, PII gate.

pub mod diag;
pub mod findings;
pub mod fixture;
pub mod glob;
pub mod importers;
pub mod level;
pub mod load;
pub mod local;
pub mod magnitude;
pub mod model;
pub mod pack;
pub mod pattern;
pub mod pii;
pub mod sql;
pub mod truth;

pub use level::CATALOG_LEVEL;
pub use load::{
    Catalog, CatalogError, CheckContext, Issue, Loaded, Skipped, description_files,
    find_catalog_root, hex, load_file, parse_yaml, sha256_hex, static_checks, third_party_licenses,
};
pub use model::*;

/// Version of the description file schema.
pub const SCHEMA_VERSION: u32 = 1;
