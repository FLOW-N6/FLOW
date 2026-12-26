//! FLOW engine: extractors, typing, catalog runner, validation (the four checks
//! from section 6), redactor and synthesizer.

pub mod abx;
pub mod aes_record;
mod bytes;
mod carved;
pub mod cbor;
pub mod convert;
pub mod crashdump;
pub mod crypto;
pub mod diag;
pub mod encrypted;
pub mod ese;
pub mod evtx;
pub mod exif;
pub mod extract;
pub mod fixture_image;
pub mod heif;
pub mod inspect;
pub mod keychain;
pub mod keychain_backup;
pub mod keyfiles;
pub mod layout;
pub mod lnk;
pub mod mdplist;
pub mod media_store;
pub mod par;
pub mod pe;
pub mod pii_scan;
pub mod postbox;
pub mod prefetch;
pub mod preview;
pub mod proto;
pub mod raw;
pub mod redact;
pub mod registry;
pub mod resources;
pub mod runner;
pub mod sample;
pub mod shellbags;
pub mod shimcache;
pub mod sqlcipher;
pub mod stored_verify;
pub mod synth;
pub mod systems;
pub mod textcodec;
pub mod time;
pub mod typedstream;
pub mod validate;
pub mod value;
pub mod wal;

pub use runner::{
    DamagedFile, ENGINE_BUILD, ENGINE_VERSION, EngineError, RunOptions, RunReport, TargetLock,
    errors_log_path, image_identity_differs, lock_target, problems, remove_stale_lock, run,
};

/// Memory budget per job (ADR 0065): every program using the engine counts allocations per
/// activity; runaway parsers are aborted softly, and hard under a supervisor.
#[global_allocator]
static GUARD_ALLOC: flown6_guard::alloc::GuardAlloc = flown6_guard::alloc::GuardAlloc;
