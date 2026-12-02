//! Shared safety checks and write pipeline used by both the CLI and the GUI.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};

use crate::copy::{self, copy_holdback, verify_image, zero_range, AlignedBuf, Cancelled};
use crate::win::{self, DiskInfo};

pub const CHUNK: usize = 4 * 1024 * 1024;
const ALIGN: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Clearing the old partition table (real disks only).
    Preparing,
    Writing,
    /// Writing the held-back first block (partition table / ISO header).
    Finalizing,
    Verifying,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub verify: bool,
    pub allow_non_usb: bool,
}

/// Decimal units: bytes below 1 MB are shown as KB/B, otherwise MB, GB, TB.
pub fn human_size(bytes: u64) -> String {
    let b = bytes as f64;
    if bytes >= 1_000_000_000_000 {
        format!("{:.1} TB", b / 1e12)
    } else if bytes >= 1_000_000_000 {
        format!("{:.1} GB", b / 1e9)
    } else if bytes >= 1_000_000 {
        format!("{:.1} MB", b / 1e6)
    } else if bytes >= 1_000 {
        format!("{:.1} KB", b / 1e3)
    } else {
        format!("{bytes} B")
    }
}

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

/// Write `image` to `disk`: validate, open, re-check identity, lock/dismount,
/// copy, sync, verify, update properties.
pub fn write_image(
    image: &Path,
    disk: &DiskInfo,
    opts: &Options,
    mut progress: impl FnMut(Phase, u64, u64),
    cancel: &AtomicBool,
) -> Result<()> {
    validate(image, disk, opts.allow_non_usb)?;
    let iso_len = image_len(image)?;
    let mut iso = File::open(image).with_context(|| format!("cannot open {}", image.display()))?;
    let number = disk.number;

    // Open the disk and re-confirm its identity before locking or writing anything.
    let mut dst = win::open_disk_rw(number)?;
    let (model, bus, _) = win::describe(&dst).context("cannot re-query the opened disk")?;
    let (disk_size, sector) = win::disk_geometry(&dst)?;
    if model != disk.model || bus != disk.bus || disk_size != disk.size {
        bail!("disk {number} changed since it was listed (was it unplugged?)");
    }
    if bus != win::BUS_USB && !opts.allow_non_usb {
        bail!("disk {number} is not a USB disk; pass --allow-non-usb to override");
    }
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

    // Prepare: drop the old partition table so Windows does not re-enumerate the disk
    // while we write, and wipe the first and last MiB (old boot signature, backup GPT).
    progress(Phase::Preparing, 0, iso_len);
    win::delete_drive_layout(&dst).context("preparing drive: clearing the partition table")?;
    win::update_disk_properties(&dst).context("preparing drive: refreshing disk properties")?;
    std::thread::sleep(std::time::Duration::from_secs(1));
    let mut zbuf = AlignedBuf::new(copy::HOLD as usize, ALIGN);
    let edge = copy::HOLD.min(disk_size);
    zero_range(&mut dst, 0, edge, zbuf.as_mut_slice())
        .map_err(io_err)
        .context("preparing drive: zeroing the start of the disk")?;
    zero_range(&mut dst, disk_size - edge, edge, zbuf.as_mut_slice())
        .map_err(io_err)
        .context("preparing drive: zeroing the end of the disk")?;
    dst.sync_all().context("preparing drive: flush failed")?;

    pipeline(&mut iso, iso_len, &mut dst, sector, opts.verify, progress, cancel)?;

    // Make Windows re-read the partition table, then release volumes.
    if let Err(e) = win::update_disk_properties(&dst) {
        eprintln!("warning: {e:#} (replug the stick if Windows does not show it)");
    }
    drop(dst);
    drop(locks);
    Ok(())
}
