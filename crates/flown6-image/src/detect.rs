//! Format detection and opening of an image – by content (magic bytes), not by
//! extension. Extensions are only used to find follow-up segments (split raw, E02, …).
//!
//! Order: directory (iTunes backup recognised by `Manifest.db`/`Manifest.mbdb`/`Manifest.plist`,
//! otherwise directory) → EWF (E01/S01/Ex01; L01/Lx01 rejected) → AFF1 (rejected)
//! → zip (AFF4 if it contains `information.turtle`, otherwise zip archive; an inner zip with
//! ≥ 90 % of the data is opened, the remaining entries stay visible next to it) → gzip (tar.gz or
//! gzip-compressed raw) → adb backup → VMDK → VHDX → VDI → QCOW2 → VHD (footer at the end) →
//! raw CD/DVD formats (`MEDIA DESCRIPTOR` → mds, `[CloneCD]` → ccd, cue sheet text → cue,
//! footer `NERO`/`NER5` → nrg, DiscJuggler footer → cdi, `.mdf`/`.img`/`.bin` with a
//! descriptor next to it, sync pattern in sector 0/16 → bin; plain `.iso` stays raw) →
//! tar → raw (with split segments). A PST/OST (`!BDN`) or MSG file on its own is a single-file
//! source; the mail container layer opens it (ADR 0085). So is a OneNote section or table of
//! contents (ADR 0092).

use crate::container::{
    ad1, adb, aff1, aff4, archive, cdimage, ewf, itunes, qcow2, raw, util, vdi, vhd, vhdx, vmdk,
    volume::VolumeSource,
};
use crate::directory::DirectorySource;
use crate::mailbox::SingleFileSource;
use crate::{BlockDevice, ImageError, ImageSource, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// An opened container: it yields either files directly or a block stream.
pub enum Container {
    Files(Box<dyn ImageSource>),
    Block {
        device: Arc<dyn BlockDevice>,
        /// Start of the chain, e.g. `raw`, `e01`, `ex01`, `aff4`, `vmdk`, `vhd`, `vhdx`, `vdi`, `qcow2`,
        /// `cue`, `bin`, `nrg`, `mds`, `cdi`, `ccd`.
        kind: String,
        /// Container files in reading order (for `image_hash`).
        files: Vec<PathBuf>,
    },
}

fn block(dev: impl BlockDevice + 'static, kind: &str, files: Vec<PathBuf>) -> Result<Container> {
    Ok(Container::Block {
        device: Arc::new(dev),
        kind: kind.to_string(),
        files,
    })
}

/// Detects the container format and opens it without looking for file systems.
pub fn open_container(path: &Path) -> Result<Container> {
    open_container_inner(path, false)
}

/// Hashes of the media data that the acquiring tool stored in the image (E01/Ex01 `hash`/
/// `digest` sections, AFF4 `aff4:hash` of the image), for comparison with the content read.
/// `None` when the format stores none or the image cannot be opened.
pub fn stored_hashes(path: &Path) -> Option<ewf::StoredHashes> {
    let head = util::head(path, 16).ok()?;
    let stored = if ewf::is_ewf(&head) || ewf::has_e01_extension(path) {
        ewf::EwfDevice::open(path).ok()?.stored_hashes().clone()
    } else if head.starts_with(b"PK") && aff4::is_aff4_zip(path) {
        aff4::Aff4Device::open(path).ok()?.stored_hashes().clone()
    } else {
        return None;
    };
    Some(stored).filter(|h| !h.is_empty())
}

/// Per-file hashes stored inside a logical AFF4 container (AFF4-L, `aff4:hash` of each
/// FileImage), by path. `None` if `path` is no AFF4-L volume or holds no per-file hash.
pub fn stored_file_hashes(
    path: &Path,
) -> Option<std::collections::HashMap<String, ewf::StoredHashes>> {
    let head = util::head(path, 16).ok()?;
    if !(head.starts_with(b"PK") && aff4::is_aff4_zip(path)) {
        return None;
    }
    let src = aff4::open_if_logical(path).ok()??;
    Some(src.file_hashes()).filter(|m| !m.is_empty())
}

/// Paths of a logical AFF4 container that are listed under another name than the container holds
/// ([`aff4::Aff4LogicalSource::renamed`]): path of the entry → path in the container. Empty for
/// everything else.
pub fn stored_file_names(path: &Path) -> std::collections::HashMap<String, String> {
    match aff4::open_if_logical(path) {
        Ok(Some(src)) => src.renamed().clone(),
        _ => Default::default(),
    }
}

/// Note when an encrypted iTunes backup is read as an archive without a password.
const ITUNES_LOCKED: &str = "encrypted iTunes/Finder backup – contents not readable without a \
     password; only unencrypted parts (Info.plist, Status.plist, Manifest.plist) and raw names";

/// `locked_as_files`: do not reject an encrypted iTunes backup but open it as
/// ordinary files with a note (runs with `allow_empty`, ADR 0065).
fn open_container_inner(path: &Path, locked_as_files: bool) -> Result<Container> {
    if !path.exists() {
        return Err(ImageError::NotFound(path.display().to_string()));
    }
    if path.is_dir() {
        if itunes::is_backup_dir(path) {
            match itunes::ItunesSource::open(path) {
                Ok(b) => return Ok(Container::Files(Box::new(b))),
                Err(crate::ImageError::Encrypted(_)) if locked_as_files => {
                    let mut d = DirectorySource::open(path)?;
                    d.push_warning(ITUNES_LOCKED.into());
                    return Ok(Container::Files(Box::new(d)));
                }
                Err(e) => return Err(e),
            }
        }
        return Ok(Container::Files(Box::new(DirectorySource::open(path)?)));
    }
    let head = util::head(path, 4096)?;
    if ewf::is_logical(&head) {
        return Err(ewf::logical_unsupported(path));
    }
    // Destroyed header (ADR 0065): take the extension `.E01` or `.tar` as a hint.
    if !ewf::is_ewf(&head)
        && ewf::has_e01_extension(path)
        && let Ok(dev) = ewf::EwfDevice::open(path)
    {
        let files = dev.files();
        return block(dev, "e01", files);
    }
    if !archive::looks_like_tar(&head)
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("tar"))
        && let Ok(tar) = archive::TarSource::open(path)
        && !tar.entries().is_empty()
    {
        return Ok(Container::Files(Box::new(tar)));
    }
    if ewf::is_ewf(&head) {
        let dev = ewf::EwfDevice::open(path)?;
        let files = dev.files();
        let kind = if head.starts_with(ewf::SIG_EWF2) {
            "ex01"
        } else {
            "e01"
        };
        return block(dev, kind, files);
    }
    if aff1::is_aff1(&head) {
        return Err(aff1::unsupported(path));
    }
    if ad1::is_ad1(&head) {
        return Ok(Container::Files(Box::new(ad1::Ad1Source::open(path)?)));
    }
    // A mail store or message on its own (ADR 0085): one file; its attachments come from the
    // mail container layer like those of a PST inside an image.
    // A OneNote section or table of contents on its own (ADR 0092).
    if let Some((kind, _)) = flown6_onenote::detect(&head) {
        let kind = match kind {
            flown6_onenote::Kind::Section => "one",
            flown6_onenote::Kind::Toc => "onetoc2",
        };
        return Ok(Container::Files(Box::new(SingleFileSource::open(
            path, kind,
        )?)));
    }
    if head.starts_with(flown6_mail::PST_MAGIC) {
        return Ok(Container::Files(Box::new(SingleFileSource::open(
            path, "pst",
        )?)));
    }
    if head.starts_with(flown6_mail::CFB_MAGIC)
        && std::fs::File::open(path)
            .ok()
            .is_some_and(|mut f| flown6_mail::detect(&mut f) == Some(flown6_mail::Format::Msg))
    {
        return Ok(Container::Files(Box::new(SingleFileSource::open(
            path, "msg",
        )?)));
    }
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        // Read the central directory only once: an AFF4 volume is recognised by
        // `information.turtle` in the already opened archive (with hundreds of thousands of entries on
        // a slow drive every read of the directory costs many seconds).
        let zip = match archive::open_zip(path) {
            Ok(z) => z,
            // Not readable as an ordinary archive: maybe an AFF4 volume (parsed only once more).
            Err(e) => {
                return match aff4::open_if_aff4(path)? {
                    Some(img) => aff4_container(img),
                    None => Err(e),
                };
            }
        };
        if zip.entry("information.turtle").is_some() {
            return open_aff4(path);
        }
        return archive_or_backup(zip, path, locked_as_files, archive::ZipSource::push_warning);
    }
    if head.starts_with(b"\x1f\x8b") {
        let f = std::fs::File::open(path)?;
        let (tmp, note) = archive::decompress_to_temp(flate2::read::MultiGzDecoder::new(
            std::io::BufReader::new(f),
        ))?;
        let mut first = vec![0u8; 512];
        let n = util::pread(&tmp, 0, &mut first)?;
        if archive::looks_like_tar(&first[..n]) {
            let mut tar = archive::TarSource::from_temp(tmp, "tar.gz", path)?;
            if let Some(n) = note {
                tar.push_warning(n);
            }
            return archive_or_backup(tar, path, locked_as_files, archive::TarSource::push_warning);
        }
        let mut dev = raw::HandleDevice::new(tmp)?;
        if let Some(n) = note {
            dev.note(n);
        }
        return block(dev, "gzip", vec![path.to_path_buf()]);
    }
    if adb::is_adb(&head) {
        return Ok(Container::Files(Box::new(adb::AdbSource::open(path)?)));
    }
    if head.starts_with(vmdk::MAGIC) || vmdk::is_descriptor(&head) {
        let dev = vmdk::VmdkDevice::open(path)?;
        let files = dev.files();
        return block(dev, "vmdk", files);
    }
    if head.starts_with(vhdx::SIGNATURE) {
        let dev = vhdx::VhdxDevice::open(path)?;
        let files = dev.files();
        return block(dev, "vhdx", files);
    }
    if vdi::is_vdi(&head) {
        let dev = vdi::VdiDevice::open(path)?;
        let files = dev.files();
        return block(dev, "vdi", files);
    }
    if head.starts_with(qcow2::MAGIC) {
        let dev = qcow2::Qcow2Device::open(path)?;
        let files = dev.files();
        return block(dev, "qcow2", files);
    }
    if vhd::is_vhd(path) {
        let dev = vhd::VhdDevice::open(path)?;
        let files = dev.files();
        return block(dev, "vhd", files);
    }
    if let Some((dev, kind)) = cdimage::open(path, &head)? {
        let files = dev.files();
        return block(dev, kind, files);
    }
    if archive::looks_like_tar(&head) {
        let tar = archive::TarSource::open(path)?;
        return archive_or_backup(tar, path, locked_as_files, archive::TarSource::push_warning);
    }
    let (dev, files) = raw::open(path)?;
    block(dev, "raw", files)
}

/// AFF4 volume: logical (AFF4-L, ADR 0061, files) or disk image (blocks).
fn open_aff4(path: &Path) -> Result<Container> {
    aff4_container(aff4::open_any(path)?)
}

fn aff4_container(img: aff4::Aff4Image) -> Result<Container> {
    match img {
        aff4::Aff4Image::Logical(l) => Ok(Container::Files(l)),
        aff4::Aff4Image::Disk(dev) => {
            let files = dev.files();
            block(*dev, "aff4", files)
        }
    }
}

/// An archive (zip, tar), or the iTunes/Finder backup inside it. A damaged backup (ADR 0065) is
/// read as an ordinary archive instead of aborting; an encrypted one stays an error (password
/// needed), except in runs (`locked_as_files`).
fn archive_or_backup<S: ImageSource + 'static>(
    mut src: S,
    path: &Path,
    locked_as_files: bool,
    push_warning: fn(&mut S, String),
) -> Result<Container> {
    if let Some(pre) = itunes::backup_prefix(src.entries()) {
        match itunes::open_in_archive(&src, &pre, path) {
            Ok(b) => return Ok(Container::Files(Box::new(b))),
            Err(ImageError::Encrypted(_)) if locked_as_files => {
                push_warning(&mut src, ITUNES_LOCKED.into());
            }
            Err(e @ ImageError::Encrypted(_)) => return Err(e),
            Err(e) => push_warning(
                &mut src,
                format!("iTunes backup not readable ({e}); read as an archive with raw names"),
            ),
        }
    }
    Ok(Container::Files(Box::new(src)))
}

/// Opens a VM disk (VDI, VMDK, VHDX, QCOW2, VHD) from a block device, e.g. a file in
/// an image (ADR 0038). `siblings` opens extent files of a VMDK descriptor.
/// `None`: not a VM disk format.
pub(crate) fn open_vm_disk(
    file: util::Backing,
    siblings: util::Siblings<'_>,
) -> Result<Option<(Arc<dyn BlockDevice>, &'static str)>> {
    let mut head = vec![0u8; 4096];
    let n = util::pread(&file, 0, &mut head)?;
    head.truncate(n);
    let dev: (Arc<dyn BlockDevice>, &'static str) = if vdi::is_vdi(&head) {
        (Arc::new(vdi::VdiDevice::open_dev(file, Vec::new())?), "vdi")
    } else if head.starts_with(vmdk::MAGIC) || vmdk::is_descriptor(&head) {
        (
            Arc::new(vmdk::VmdkDevice::open_dev(file, None, siblings)?),
            "vmdk",
        )
    } else if head.starts_with(vhdx::SIGNATURE) {
        (
            Arc::new(vhdx::VhdxDevice::open_dev(file, Vec::new())?),
            "vhdx",
        )
    } else if head.starts_with(qcow2::MAGIC) {
        (
            Arc::new(qcow2::Qcow2Device::open_dev_with(
                file,
                Vec::new(),
                Some(siblings),
                0,
            )?),
            "qcow2",
        )
    } else if vhd::is_vhd_dev(&file) {
        (Arc::new(vhd::VhdDevice::open_dev(file, Vec::new())?), "vhd")
    } else {
        return Ok(None);
    };
    Ok(Some(dev))
}

/// Opens an image: directory, archive, backup or block container with partition table
/// and file system(s).
pub fn open_image(path: &Path) -> Result<Box<dyn ImageSource>> {
    open_image_with(path, &crate::crypt::Keys::default())
}

/// Like [`open_image`]; encrypted volumes are unlocked with `keys` (BitLocker, LUKS).
pub fn open_image_with(path: &Path, keys: &crate::crypt::Keys) -> Result<Box<dyn ImageSource>> {
    let opts = crate::OpenOptions {
        keys: keys.clone(),
        ..Default::default()
    };
    open_image_opts(path, &opts, &mut |_| {})
}

/// Like [`open_image`] with all settings: keys and carving in unallocated space
/// (ADR 0028; block containers only, no effect for directories, archives and backups).
/// `progress` receives the carving messages.
pub fn open_image_opts(
    path: &Path,
    opts: &crate::OpenOptions,
    progress: &mut dyn FnMut(&str),
) -> Result<Box<dyn ImageSource>> {
    let src: Box<dyn ImageSource> = match open_container_inner(path, opts.allow_empty)? {
        Container::Files(src) => src,
        Container::Block {
            device,
            kind,
            files,
        } => Box::new(VolumeSource::open_opts(
            device, &kind, files, opts, progress,
        )?),
    };
    let src = if opts.skip_nested {
        src
    } else {
        crate::nested::open_nested(src, opts, progress)
    };
    Ok(crate::realnames::wrap(src))
}
