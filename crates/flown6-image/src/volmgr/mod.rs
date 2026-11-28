//! Volume managers (ADR 0026): assemble logical volumes from one or more ranges of an image –
//! LVM2, Linux software RAID (MD) and Windows LDM (dynamic disks).
//!
//! All readers work with a single image only. If parts are missing (further physical volumes, RAID members,
//! disks of a spanning LDM group), the affected volume is skipped and reported in
//! `warnings`; RAID 1 and linear/striped LVs on one PV are fully readable.

mod ldm;
mod lvm2;
mod mdraid;

use crate::partition::Partition;
use crate::{BlockDevice, Result};
use std::sync::Arc;

/// A logical volume.
pub struct Volume {
    /// Path-safe name (`vg0-root`, `md0`, `Volume1`); becomes the path prefix.
    pub name: String,
    pub dev: Arc<dyn BlockDevice>,
    /// Start offset in the parent device if the volume lies there contiguously.
    pub start: Option<u64>,
}

/// Result of a volume manager.
pub struct Assembled {
    /// Short name for the format chain: `lvm2`, `md`, `ldm`.
    pub scheme: &'static str,
    pub volumes: Vec<Volume>,
    /// Notes, e.g. missing physical volumes.
    pub warnings: Vec<String>,
}

/// Detects a volume manager on `dev`. `head` are the first
/// [`crate::fs::HEAD_LEN`] bytes (or fewer). `part` is the partition `dev` lies in
/// (`None` for the whole image or a logical volume). LDM is only searched for if
/// `whole_disk` holds (LDM database at the end of the physical disk).
pub fn assemble(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
    part: Option<&Partition>,
    whole_disk: bool,
) -> Result<Option<Assembled>> {
    if whole_disk && let Some(a) = ldm::assemble(dev, head)? {
        return Ok(Some(a));
    }
    if let Some(a) = lvm2::assemble(dev, head)? {
        return Ok(Some(a));
    }
    mdraid::assemble(dev, head, part)
}
