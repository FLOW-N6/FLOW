//! Container layer: formats that deliver files (archives, backups) or block streams.
//!
//! * Files directly: [`archive`] (tar, tar.gz, zip), [`itunes`] (iTunes/Finder backup),
//!   [`adb`] (Android `.ab` backup).
//! * Block streams ([`crate::BlockDevice`]): [`raw`] (raw/dd, split raw), [`ewf`] (E01/Ex01),
//!   [`aff4`], [`vmdk`], [`vhd`], [`vhdx`], [`vdi`], [`qcow2`], [`cdimage`] (raw CD/DVD formats cue/bin,
//!   nrg, mds/mdf, cdi, ccd); AFF1 is only detected ([`aff1`]).
//! * [`volume`] turns a block stream into an [`crate::ImageSource`] via the partition table
//!   and a file system probe.
//!
//! All readers are pure Rust, read-only, and treat every number from the image as
//! untrusted (overflows, indices and sizes are checked).

pub mod ad1;
pub mod adb;
pub mod aff1;
pub mod aff4;
pub mod archive;
pub mod cdimage;
pub mod ewf;
pub mod itunes;
pub mod qcow2;
pub mod raw;
pub mod vdi;
pub mod vhd;
pub mod vhdx;
pub mod vmdk;
pub mod volume;

pub(crate) mod util;
pub(crate) mod zipscan;
