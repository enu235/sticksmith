//! Shared safety checks and write pipeline used by both the CLI and the GUI.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};

use crate::copy::{self, copy_holdback, verify_image, zero_range, AlignedBuf, Cancelled};
use crate::plan::{self, Probe};
use crate::win::{self, DiskInfo};

pub const CHUNK: usize = 4 * 1024 * 1024;
const ALIGN: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Clearing the old partition table (real disks only).
    Preparing,
    /// File-copy mode: partitioning and formatting the drive.
    Formatting,
    Writing,
    /// Raw mode: writing the held-back first block (partition table / ISO header).
    /// File-copy mode: assigning the drive letter (reported with a total of 0).
    Finalizing,
    Verifying,
    /// File-copy mode: copying the image's files to the new partition.
    Copying,
    /// File-copy mode, FAT32 only (older BIOS target): splitting install.wim with DISM.
    Splitting,
    /// File-copy mode, Windows x64/x86 images: installing BIOS boot code with the image's own
    /// `bootsect.exe` (reported with a total of 0).
    BootCode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// File copy for images detected as file-copy images (Windows setup and other
    /// non-hybrid UEFI ISOs), raw otherwise.
    Auto,
    Raw,
    /// File copy even when the image was not detected as a file-copy image.
    FileCopy,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub verify: bool,
    pub allow_non_usb: bool,
    pub mode: Mode,
    /// What a Windows file-copy stick should boot on (ignored for raw writes and non-Windows
    /// images).
    pub target: BootTarget,
}

/// What `write_image` did.
#[derive(Clone, Debug)]
pub struct WriteSummary {
    pub file_copy: bool,
    /// Drive letter of the new volume, or of the FAT32 boot partition in the two-partition
    /// layout (file-copy mode), e.g. "E:".
    pub drive_letter: Option<String>,
    /// Drive letter of the exFAT partition with the full copy (two-partition layout only).
    pub data_letter: Option<String>,
    /// The stick has a FAT32 boot partition and an exFAT partition.
    pub two_partitions: bool,
    /// Result of the BIOS boot code step (`None` for raw writes).
    pub bios_boot: Option<BiosBoot>,
}

impl WriteSummary {
    /// "ready on D: (boot) and E: (files)", "ready on D:" or "ready" (file-copy mode).
    pub fn ready_text(&self) -> String {
        match (&self.drive_letter, &self.data_letter, self.two_partitions) {
            (Some(b), Some(d), true) => format!("ready on {b} (boot) and {d} (files)"),
            (Some(b), None, true) => format!("ready on {b} (boot); the files partition got no drive letter"),
            (None, Some(d), true) => format!("ready on {d} (files); the boot partition got no drive letter"),
            (Some(l), _, false) => format!("ready on {l}"),
            _ => "ready".to_string(),
        }
    }
}

/// Outcome of the BIOS boot code step. Only `Installed` makes the stick boot on BIOS PCs;
/// the other two still leave a stick that boots on UEFI PCs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BiosBoot {
    Installed,
    /// Not attempted (not a Windows x64/x86 image, no bootsect.exe or bootmgr, no drive letter).
    Skipped(String),
    /// Attempted and failed (or the result did not verify).
    Failed(String),
}

impl BiosBoot {
    /// One-line result for the CLI and the GUI.
    pub fn message(&self) -> String {
        match self {
            BiosBoot::Installed => "BIOS boot code installed: the stick boots on UEFI and older BIOS PCs.".to_string(),
            BiosBoot::Skipped(r) => format!("Note: no BIOS boot code ({r}); the stick boots on UEFI PCs only."),
            BiosBoot::Failed(e) => {
                format!("WARNING: the BIOS boot code could not be installed ({e}). The stick boots on UEFI PCs only.")
            }
        }
    }
}

pub use crate::plan::{BootTarget, FileCopyInfo, ImageKind};

pub use crate::plan::human_size;

/// Length of the image file; errors if it is not a non-empty regular file.
pub fn image_len(image: &Path) -> Result<u64> {
    let meta = std::fs::metadata(image)
        .with_context(|| format!("cannot read image file {}", image.display()))?;
    if !meta.is_file() {
        bail!("{} is not a regular file", image.display());
    }
    if meta.len() == 0 {
        bail!("image file is empty");
    }
    Ok(meta.len())
}

/// True if bytes 510..512 of the image are 0x55 0xAA.
pub fn has_boot_signature(image: &Path) -> Result<bool> {
    let mut f = File::open(image).with_context(|| format!("cannot open {}", image.display()))?;
    let mut sig = [0u8; 512];
    match f.read_exact(&mut sig) {
        Ok(()) => Ok(sig[510] == 0x55 && sig[511] == 0xAA),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e).context("cannot read image header"),
    }
}

/// Decide how an image should be written. Non-hybrid ISOs are mounted read-only (no
/// administrator rights needed) to look inside.
pub fn inspect(image: &Path) -> Result<ImageKind> {
    image_len(image)?;
    let mut f = File::open(image).with_context(|| format!("cannot open {}", image.display()))?;
    let mut hdr = vec![0u8; 64 * 1024];
    let n = copy::read_full(&mut f, &mut hdr).context("cannot read the image header")?;
    hdr.truncate(n);
    match plan::probe_header(&hdr) {
        Probe::Hybrid => Ok(ImageKind::Hybrid),
        Probe::Unknown => Ok(ImageKind::Other),
        Probe::Optical => {
            // Read-only attach works without administrator rights; the files are read by volume GUID path.
            let iso = win::IsoMount::mount_for_scan(image)?;
            let files = crate::filecopy::scan_dir(iso.path()).context("cannot list the files of the image")?;
            let label = win::volume_label(iso.path()).unwrap_or_default();
            Ok(match plan::analyze_files(&files, &label) {
                Some(info) => ImageKind::FileCopy(info),
                None => ImageKind::Other,
            })
        }
    }
}

/// What a file copy of `image` would write, whatever `inspect` decided (used when the user
/// forces file copy on a hybrid or unrecognized image). Errors if the image cannot be
/// mounted as a disc image or has no UEFI boot loader.
pub fn scan_for_copy(image: &Path) -> Result<FileCopyInfo> {
    image_len(image)?;
    let iso = win::IsoMount::mount_for_scan(image)
        .context("cannot open the image as a disc image, so its files cannot be copied")?;
    let files = crate::filecopy::scan_dir(iso.path()).context("cannot list the files of the image")?;
    let label = win::volume_label(iso.path()).unwrap_or_default();
    if files.is_empty() {
        bail!("the image contains no files");
    }
    plan::analyze_files(&files, &label).context(
        "this image has no UEFI boot loader (efi\\boot\\boot*.efi), so a copy of its files cannot boot",
    )
}

struct Gathered {
    len: u64,
    system_disks: Vec<u32>,
    image_disks: Vec<u32>,
}

fn gather(image: &Path) -> Result<Gathered> {
    let len = image_len(image)?;
    let system_disks = win::system_disk_numbers()?;
    let image_disks = win::disks_for_path(image)
        .with_context(|| format!("cannot determine which disk holds {}", image.display()))?;
    Ok(Gathered { len, system_disks, image_disks })
}

/// USB disks that are safe and large enough targets for `image`.
pub fn eligible_targets(image: &Path) -> Result<Vec<DiskInfo>> {
    let ctx = gather(image)?;
    Ok(win::list_disks()?
        .into_iter()
        .filter(|d| {
            d.bus == win::BUS_USB
                && !d.is_system
                && !ctx.system_disks.contains(&d.number)
                && !ctx.image_disks.contains(&d.number)
                && d.size >= ctx.len
        })
        .collect())
}

/// Every pre-write safety check. Run again inside `write_image`.
pub fn validate(image: &Path, disk: &DiskInfo, allow_non_usb: bool) -> Result<()> {
    let ctx = gather(image)?;
    let n = disk.number;
    if disk.is_system || ctx.system_disks.contains(&n) {
        bail!("refusing to write to disk {n}: it hosts the Windows system volume");
    }
    if ctx.image_disks.contains(&n) {
        bail!("refusing to write to disk {n}: it hosts the image file {}", image.display());
    }
    if disk.bus != win::BUS_USB && !allow_non_usb {
        bail!(
            "disk {n} is not a USB disk (bus: {}); pass --allow-non-usb to override",
            disk.bus_name()
        );
    }
    if ctx.len > disk.size {
        bail!("image ({}) is larger than disk {n} ({})", human_size(ctx.len), human_size(disk.size));
    }
    Ok(())
}

/// Cancellation becomes `Cancelled`; other errors already carry offset and length.
fn io_err(e: std::io::Error) -> anyhow::Error {
    if copy::is_cancelled(&e) {
        anyhow::Error::new(Cancelled)
    } else {
        anyhow::Error::new(e)
    }
}

/// Copy + sync + optional verify against any seekable target (raw disk or file).
/// Returns an error whose root cause is `Cancelled` if `cancel` was set.
pub fn pipeline(
    iso: &mut File,
    iso_len: u64,
    dst: &mut File,
    sector: usize,
    verify: bool,
    mut progress: impl FnMut(Phase, u64, u64),
    cancel: &AtomicBool,
) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }
    let mut buf = AlignedBuf::new(CHUNK, ALIGN);

    progress(Phase::Writing, 0, iso_len);
    let mut done = 0u64;
    copy_holdback(
        iso,
        dst,
        iso_len,
        sector,
        buf.as_mut_slice(),
        |is_head, n| {
            done += n;
            let phase = if is_head { Phase::Finalizing } else { Phase::Writing };
            progress(phase, done, iso_len);
            !cancel.load(Ordering::Relaxed)
        },
        |d: &mut File| d.sync_all(),
    )
    .map_err(io_err)?;

    if verify {
        let mut buf2 = AlignedBuf::new(CHUNK, ALIGN);
        iso.seek(SeekFrom::Start(0)).context("cannot rewind image")?;
        dst.seek(SeekFrom::Start(0)).context("cannot rewind target")?;
        progress(Phase::Verifying, 0, iso_len);
        let mut done = 0u64;
        let res = verify_image(
            iso,
            dst,
            iso_len,
            sector,
            buf.as_mut_slice(),
            buf2.as_mut_slice(),
            |n| {
                done += n;
                progress(Phase::Verifying, done, iso_len);
                !cancel.load(Ordering::Relaxed)
            },
        )
        .map_err(io_err)?;
        if let Some(off) = res {
            bail!("verification FAILED: data differs at byte offset {off}");
        }
    }
    Ok(())
}

/// Open the target disk for writing and re-confirm its identity against what was listed.
/// Returns (handle, disk size, sector size).
pub(crate) fn open_verified(disk: &DiskInfo, opts: &Options) -> Result<(File, u64, u32)> {
    let number = disk.number;
    let dst = win::open_disk_rw(number)?;
    let (model, bus, _) = win::describe(&dst).context("cannot re-query the opened disk")?;
    let (disk_size, sector) = win::disk_geometry(&dst)?;
    if model != disk.model || bus != disk.bus || disk_size != disk.size {
        bail!("disk {number} changed since it was listed (was it unplugged?)");
    }
    if bus != win::BUS_USB && !opts.allow_non_usb {
        bail!("disk {number} is not a USB disk; pass --allow-non-usb to override");
    }
    Ok((dst, disk_size, sector))
}

/// Drop the old partition table so Windows does not re-enumerate the disk while we write,
/// and wipe the first and last MiB (old boot signature, backup GPT).
pub(crate) fn wipe_disk(dst: &mut File, disk_size: u64) -> Result<()> {
    win::delete_drive_layout(dst).context("preparing drive: clearing the partition table")?;
    win::update_disk_properties(dst).context("preparing drive: refreshing disk properties")?;
    std::thread::sleep(std::time::Duration::from_secs(1));
    let mut zbuf = AlignedBuf::new(copy::HOLD as usize, ALIGN);
    let edge = copy::HOLD.min(disk_size);
    zero_range(dst, 0, edge, zbuf.as_mut_slice())
        .map_err(io_err)
        .context("preparing drive: zeroing the start of the disk")?;
    zero_range(dst, disk_size - edge, edge, zbuf.as_mut_slice())
        .map_err(io_err)
        .context("preparing drive: zeroing the end of the disk")?;
    dst.sync_all().context("preparing drive: flush failed")?;
    // Let Windows re-read the now-blank disk.
    if let Err(e) = win::update_disk_properties(dst) {
        eprintln!("warning: {e:#}");
    }
    Ok(())
}

/// Write `image` to `disk`. Raw (validate, open, re-check identity, lock/dismount, wipe,
/// copy, sync, verify, update properties) or a file copy onto a freshly formatted
/// FAT32 and/or exFAT partitions (see `filecopy`), depending on `opts.mode`.
pub fn write_image(
    image: &Path,
    disk: &DiskInfo,
    opts: &Options,
    mut progress: impl FnMut(Phase, u64, u64),
    cancel: &AtomicBool,
) -> Result<WriteSummary> {
    let want_file_copy = match opts.mode {
        Mode::Raw => false,
        Mode::Auto => plan::auto_copy(&inspect(image)?),
        Mode::FileCopy => true,
    };
    if want_file_copy {
        return crate::filecopy::write_file_copy(image, disk, opts, progress, cancel);
    }

    validate(image, disk, opts.allow_non_usb)?;
    let iso_len = image_len(image)?;
    let mut iso = File::open(image).with_context(|| format!("cannot open {}", image.display()))?;
    let number = disk.number;

    // Open the disk and re-confirm its identity before locking or writing anything.
    let (mut dst, disk_size, sector) = open_verified(disk, opts)?;
    let sector = sector as usize;
    if sector == 0 || !CHUNK.is_multiple_of(sector) {
        bail!("unsupported sector size {sector}");
    }
    if copy::round_up(iso_len as usize, sector) as u64 > disk_size {
        bail!("image (padded to sector size) does not fit on the disk");
    }

    // Lock and dismount all volumes on the target disk (kept until the end).
    let volumes = win::enumerate_volumes()?;
    let locks = win::lock_and_dismount(number, &volumes)?;

    progress(Phase::Preparing, 0, iso_len);
    wipe_disk(&mut dst, disk_size)?;

    pipeline(&mut iso, iso_len, &mut dst, sector, opts.verify, progress, cancel)?;

    // Make Windows re-read the partition table, then release volumes.
    if let Err(e) = win::update_disk_properties(&dst) {
        eprintln!("warning: {e:#} (replug the stick if Windows does not show it)");
    }
    drop(dst);
    drop(locks);
    Ok(WriteSummary { file_copy: false, drive_letter: None, data_letter: None, two_partitions: false, bios_boot: None })
}
