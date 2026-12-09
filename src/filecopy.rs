//! "File copy" mode: build a stick with MBR partitions and copy the image's files onto them
//! (see `plan::plan_layout`):
//! - Windows image with a file over 4 GB, UEFI target: an active FAT32 boot partition with
//!   only the boot files (see `plan::is_boot_file`), and an exFAT partition with a full copy.
//!   UEFI firmware reads FAT32 only; Windows Setup finds install.wim on the second partition.
//!   Setup takes the first drive whose `sources\SetupHost.exe` matches as its media, so the
//!   boot partition must not hold it.
//! - Windows image, older BIOS target: one FAT32 partition, install.wim split with DISM, as
//!   Microsoft documents for Windows install media.
//! - Everything fits on FAT32: one FAT32 partition, nothing split.
//! - Other UEFI images with a file over 4 GB: one exFAT partition.
//!
//! For Windows x64/x86 images the last step installs BIOS boot code on the first partition
//! with the image's own, signature-checked `bootsect.exe`; if that fails the stick still
//! boots on UEFI PCs.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};

use crate::copy::{read_full, Cancelled};
use crate::plan::{self, CopyPlan, Layout};
use crate::sha256::Sha256;
use crate::win::{self, DiskInfo, FolderMount, IsoMount};
use crate::writer::{self, BiosBoot, Options, Phase, WriteSummary, CHUNK};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// All regular files below `root` (relative paths, sizes), sorted.
pub fn scan_dir(root: &Path) -> io::Result<Vec<(PathBuf, u64)>> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, u64)>) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            let path = entry.path();
            if ft.is_dir() {
                walk(root, &path, out)?;
            } else if ft.is_file() {
                let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
                out.push((rel, entry.metadata()?.len()));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    out.sort();
    Ok(out)
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Cancelled.into())
    } else {
        Ok(())
    }
}

/// Copy `plan`'s files; `done` counts bytes over all partitions, `total` is their sum.
fn copy_files(
    iso: &Path,
    usb: &Path,
    plan: &CopyPlan,
    done: &mut u64,
    total: u64,
    progress: &mut impl FnMut(Phase, u64, u64),
    cancel: &AtomicBool,
) -> Result<()> {
    let mut buf = vec![0u8; CHUNK];
    progress(Phase::Copying, *done, total);
    for (rel, _) in &plan.copy {
        check_cancel(cancel)?;
        let src_path = iso.join(rel);
        let dst_path = usb.join(rel);
        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create folder {}", parent.display()))?;
        }
        let mut src = File::open(&src_path)
            .with_context(|| format!("cannot read {} from the image", rel.display()))?;
        let mut dst = File::create(&dst_path)
            .with_context(|| format!("cannot create {} on the drive", rel.display()))?;
        loop {
            check_cancel(cancel)?;
            let n = src
                .read(&mut buf)
                .with_context(|| format!("read of {} failed", rel.display()))?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])
                .with_context(|| format!("write of {} failed", rel.display()))?;
            *done += n as u64;
            progress(Phase::Copying, *done, total);
        }
    }
    Ok(())
}

/// SHA-256 of a file, reporting bytes read.
fn hash_file(path: &Path, cancel: &AtomicBool, mut on_bytes: impl FnMut(u64)) -> Result<[u8; 32]> {
    let mut f = File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut buf = vec![0u8; CHUNK];
    let mut h = Sha256::new();
    loop {
        check_cancel(cancel)?;
        let n = read_full(&mut f, &mut buf).with_context(|| format!("read of {} failed", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        on_bytes(n as u64);
        if n < buf.len() {
            break;
        }
    }
    Ok(h.finish())
}

/// The split pieces (`install.swm`, `install2.swm`, ...) in `<usb>\sources`, with sizes.
fn list_swms(usb: &Path) -> Result<Vec<(PathBuf, u64)>> {
    let dir = usb.join("sources");
    let mut out = Vec::new();
    for e in fs::read_dir(&dir).with_context(|| format!("cannot list {}", dir.display()))? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_lowercase();
        if name.starts_with("install") && name.ends_with(".swm") {
            out.push((e.path(), e.metadata()?.len()));
        }
    }
    out.sort();
    Ok(out)
}

/// Compare `plan`'s files with the stick; `done` counts bytes over all partitions.
fn verify_files(
    iso: &Path,
    usb: &Path,
    plan: &CopyPlan,
    done: &mut u64,
    total: u64,
    progress: &mut impl FnMut(Phase, u64, u64),
    cancel: &AtomicBool,
) -> Result<()> {
    let mut a = vec![0u8; CHUNK];
    let mut b = vec![0u8; CHUNK];
    progress(Phase::Verifying, *done, total);
    for (rel, size) in &plan.copy {
        let mut src = File::open(iso.join(rel))
            .with_context(|| format!("cannot read {} from the image", rel.display()))?;
        let mut dst = File::open(usb.join(rel))
            .with_context(|| format!("cannot read {} back from the drive", rel.display()))?;
        let mut offset = 0u64;
        while offset < *size {
            check_cancel(cancel)?;
            let want = (*size - offset).min(CHUNK as u64) as usize;
            let n = read_full(&mut src, &mut a[..want])
                .with_context(|| format!("read of {} failed", rel.display()))?;
            let m = read_full(&mut dst, &mut b[..want])
                .with_context(|| format!("read-back of {} failed at offset {offset}", rel.display()))?;
            if n < want || m < want {
                bail!("verification FAILED: {} is shorter than expected at offset {offset}", rel.display());
            }
            if let Some(i) = a[..want].iter().zip(&b[..want]).position(|(x, y)| x != y) {
                bail!("verification FAILED: {} differs at byte offset {}", rel.display(), offset + i as u64);
            }
            offset += want as u64;
            *done += want as u64;
            progress(Phase::Verifying, *done, total);
        }
    }
    Ok(())
}

fn dism_path() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    Path::new(&root).join(r"System32\Dism.exe")
}

fn spawn_reader<R: Read + Send + 'static>(mut r: R, tx: mpsc::Sender<String>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut line = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    for &c in &buf[..n] {
                        // DISM redraws its progress bar with carriage returns.
                        if c == b'\r' || c == b'\n' {
                            if !line.is_empty() {
                                let _ = tx.send(String::from_utf8_lossy(&line).into_owned());
                                line.clear();
                            }
                        } else {
                            line.push(c);
                        }
                    }
                }
            }
        }
        if !line.is_empty() {
            let _ = tx.send(String::from_utf8_lossy(&line).into_owned());
        }
    })
}

struct DismResult {
    success: bool,
    tail: Vec<String>,
}

/// Run DISM hidden, reporting progress percentages; kills it when cancelled.
fn run_dism(args: &[String], mut on_percent: impl FnMut(f32), cancel: &AtomicBool) -> Result<DismResult> {
    let dism = dism_path();
    let mut child = Command::new(&dism)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .with_context(|| format!("cannot run {}", dism.display()))?;
    let (tx, rx) = mpsc::channel::<String>();
    let mut readers = Vec::new();
    if let Some(o) = child.stdout.take() {
        readers.push(spawn_reader(o, tx.clone()));
    }
    if let Some(e) = child.stderr.take() {
        readers.push(spawn_reader(e, tx.clone()));
    }
    drop(tx);
    let mut tail: Vec<String> = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                if let Some(p) = plan::parse_dism_progress(&line) {
                    on_percent(p);
                } else if !line.trim().is_empty() {
                    tail.push(line.trim().to_string());
                    if tail.len() > 12 {
                        tail.remove(0);
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Cancelled.into());
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait().context("waiting for DISM failed")?;
    for r in readers {
        let _ = r.join();
    }
    Ok(DismResult { success: status.success(), tail })
}

fn split_wim(
    wim: &Path,
    swm: &Path,
    size: u64,
    progress: &mut impl FnMut(Phase, u64, u64),
    cancel: &AtomicBool,
) -> Result<()> {
    if let Some(parent) = swm.parent() {
        fs::create_dir_all(parent).with_context(|| format!("cannot create {}", parent.display()))?;
    }
    progress(Phase::Splitting, 0, size);
    let args = vec![
        "/English".to_string(),
        "/Split-Image".to_string(),
        format!("/ImageFile:{}", wim.display()),
        format!("/SWMFile:{}", swm.display()),
        format!("/FileSize:{}", plan::SPLIT_SIZE_MB),
    ];
    let res = run_dism(&args, |p| progress(Phase::Splitting, (size as f64 * p as f64 / 100.0) as u64, size), cancel)?;
    if !res.success {
        bail!(
            "DISM could not split install.wim.\n{}\n\nThis image's install.wim uses solid compression (typical of ISOs built from UUP files). Use an official ISO from microsoft.com/software-download.",
            res.tail.join("\n")
        );
    }
    Ok(())
}

fn check_swm(swm: &Path, cancel: &AtomicBool) -> Result<()> {
    let args = vec!["/English".to_string(), "/Get-ImageInfo".to_string(), format!("/ImageFile:{}", swm.display())];
    let res = run_dism(&args, |_| {}, cancel)?;
    if !res.success {
        bail!("verification FAILED: DISM cannot read the split image {}.\n{}", swm.display(), res.tail.join("\n"));
    }
    Ok(())
}

/// Flush everything Windows still caches for the volume to the stick.
fn flush_volume(volume_guid_path: &str) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dev = format!(r"\\.\{}", volume_guid_path.trim_start_matches(r"\\?\").trim_end_matches('\\'));
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE
        .open(&dev)
        .with_context(|| format!("cannot open {dev} to flush it"))?;
    f.sync_all().with_context(|| format!("flushing {dev} failed"))
}

/// Windows-setup / UEFI file-copy write. See the module docs.
pub fn write_file_copy(
    image: &Path,
    disk: &DiskInfo,
    opts: &Options,
    mut progress: impl FnMut(Phase, u64, u64),
    cancel: &AtomicBool,
) -> Result<WriteSummary> {
    writer::validate(image, disk, opts.allow_non_usb)?;
    if !win::is_elevated()? {
        bail!("writing to a disk requires administrator rights: run from an elevated (Administrator) terminal");
    }

    // Mount and plan before touching the disk.
    let mut iso = Some(IsoMount::mount(image)?);
    let iso_path = iso.as_ref().map(|i| i.path().to_path_buf()).unwrap_or_default();
    let files = scan_dir(iso_path.as_path()).context("cannot list the files of the image")?;
    let label = win::volume_label(iso_path.as_path()).unwrap_or_default();
    let info = plan::analyze_files(&files, &label)
        .context("this image has no UEFI boot loader (efi\\boot\\boot*.efi) and cannot be written as a file-copy stick")?;
    let layout = plan::plan_layout(&info, opts.target, disk.size)?;
    let mut plans: Vec<CopyPlan> = Vec::new();
    for part in &layout.parts {
        let p = plan::plan_file_copy(&files, part.content)?;
        if let Some(problem) = &p.problem {
            bail!("{problem}");
        }
        plans.push(p);
    }
    let copy_total: u64 = plans.iter().map(|p| p.copy_bytes).sum();
    check_cancel(cancel)?;

    // Prepare: identity re-check, lock/dismount, wipe. The handles are released before formatting.
    progress(Phase::Preparing, 0, 0);
    {
        let (mut dst, disk_size, _sector) = writer::open_verified(disk, opts)?;
        let volumes = win::enumerate_volumes()?;
        let _locks = win::lock_and_dismount(disk.number, &volumes)?;
        writer::wipe_disk(&mut dst, disk_size)?;
        // Write the partition table ourselves; Windows only formats.
        let parts: Vec<win::MbrPart> = layout
            .parts
            .iter()
            .map(|p| win::MbrPart { offset: p.offset, length: p.length, part_type: p.part_type(), active: p.active })
            .collect();
        win::write_mbr_layout(&dst, &parts)?;
    }
    check_cancel(cancel)?;
    progress(Phase::Formatting, 0, layout.parts.iter().map(|p| p.length).sum());
    let mut volumes: Vec<String> = Vec::new();
    for part in &layout.parts {
        check_cancel(cancel)?;
        volumes.push(win::format_partition(
            disk.number,
            disk,
            opts.allow_non_usb,
            part.fs,
            &part.label,
            part.offset,
            part.length,
        )?);
    }
    let mut usbs: Vec<FolderMount> = Vec::new();
    for (i, v) in volumes.iter().enumerate() {
        // One folder per partition: a shared folder would be treated as a leftover and remounted.
        let dir = win::temp_mount_dir(&format!("usb{i}"));
        if usbs.iter().any(|u| u.path() == dir) {
            bail!("internal error: two partitions would share the mount folder {}", dir.display());
        }
        let m = FolderMount::new(dir, v)?;
        m.check_volume(v)?;
        usbs.push(m);
    }

    let mut done = 0u64;
    for ((usb, plan), v) in usbs.iter().zip(&plans).zip(&volumes) {
        usb.check_volume(v)?;
        copy_files(iso_path.as_path(), usb.path(), plan, &mut done, copy_total, &mut progress, cancel)?;
    }

    // Split install.wim (single FAT32 partition only) and hash what DISM wrote.
    let mut swm_path = PathBuf::new();
    let mut swm_part: Option<usize> = None;
    let mut swm_hashes: Vec<(PathBuf, u64, [u8; 32])> = Vec::new();
    for (i, plan) in plans.iter().enumerate() {
        if let Some((rel, size)) = &plan.split {
            let usb = &usbs[i];
            swm_path = usb.path().join("sources").join("install.swm");
            swm_part = Some(i);
            split_wim(&iso_path.join(rel), &swm_path, *size, &mut progress, cancel)?;
            let swms = list_swms(usb.path())?;
            let swm_total: u64 = swms.iter().map(|(_, n)| n).sum();
            let mut hashed = 0u64;
            for (p, n) in swms {
                let h = hash_file(&p, cancel, |b| {
                    hashed += b;
                    progress(Phase::Splitting, size + hashed, size + swm_total);
                })?;
                swm_hashes.push((p, n, h));
            }
        }
    }
    // The ISO is no longer needed unless it is compared against.
    if !opts.verify {
        drop(iso.take());
    }

    // Flush each volume's cache to the stick, with or without verify.
    for v in &volumes {
        flush_volume(v)?;
    }

    if opts.verify {
        // Drop Windows' cache so the comparison reads the stick itself.
        for v in &volumes {
            win::dismount_volume(v)?;
        }
        let swm_total: u64 = swm_hashes.iter().map(|(_, n, _)| n).sum();
        let total = copy_total + swm_total;
        let mut done = 0u64;
        progress(Phase::Verifying, 0, total);
        for ((usb, plan), v) in usbs.iter().zip(&plans).zip(&volumes) {
            usb.check_volume(v)?;
            verify_files(iso_path.as_path(), usb.path(), plan, &mut done, total, &mut progress, cancel)?;
        }
        for (p, n, h) in &swm_hashes {
            let again = hash_file(p, cancel, |b| {
                done += b;
                progress(Phase::Verifying, done, total);
            })?;
            if again != *h {
                bail!("verification FAILED: {} differs from what DISM wrote", p.display());
            }
            let _ = n;
        }
        if swm_part.is_some() {
            check_swm(&swm_path, cancel)?;
        }
        drop(iso.take());
    }

    drop(usbs);
    progress(Phase::Finalizing, 0, 0);
    let letters: Vec<Option<String>> = volumes.iter().map(|v| win::ensure_drive_letter(v).ok()).collect();
    let drive_letter = letters.first().cloned().flatten();
    let data_letter = letters.get(1).cloned().flatten();

    // BIOS boot code, on the first (FAT32, active) partition. Never fails the write: the
    // stick already boots on UEFI PCs.
    let bios_boot = match (&info.bios_skip, &drive_letter) {
        (Some(reason), _) => BiosBoot::Skipped(reason.to_string()),
        (None, None) => BiosBoot::Skipped("the boot partition got no drive letter".to_string()),
        (None, Some(letter)) => {
            progress(Phase::BootCode, 0, 0);
            match install_bios_boot(disk.number, letter, &layout) {
                Ok(()) => BiosBoot::Installed,
                Err(e) => BiosBoot::Failed(format!("{e:#}")),
            }
        }
    };
    Ok(WriteSummary {
        file_copy: true,
        drive_letter,
        data_letter,
        two_partitions: layout.two_partitions(),
        bios_boot: Some(bios_boot),
    })
}

/// A new private folder under %TEMP%, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn create() -> Result<TempDir> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("sticksmith-bootsect-{}-{nanos}", std::process::id()));
        // create_dir (not create_dir_all): fail if the name is already taken.
        fs::create_dir(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
        Ok(TempDir(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Install BIOS boot code with the image's own `boot\bootsect.exe`, then check sector 0.
/// The exe is copied from the boot volume `letter` (e.g. "E:") to a private temp folder and
/// run only after PowerShell has confirmed its Microsoft signature (see
/// `win::build_bootsect_script`).
fn install_bios_boot(disk_number: u32, letter: &str, layout: &Layout) -> Result<()> {
    if !win::is_drive_letter(letter) {
        bail!("'{letter}' is not a drive letter");
    }
    let tmp = TempDir::create()?;
    let src = PathBuf::from(format!("{letter}\\boot\\bootsect.exe"));
    let copy = tmp.0.join("bootsect.exe");
    fs::copy(&src, &copy).with_context(|| format!("cannot copy {} to a temporary folder", src.display()))?;
    win::run_bootsect(&copy, letter)?;

    // Read sector 0 through a fresh handle each time: a read right after bootsect's forced
    // dismount can fail or come back as zeros.
    let mut last = String::new();
    for _ in 0..10 {
        thread::sleep(Duration::from_secs(1));
        match win::read_disk_head(disk_number) {
            Ok((bytes, sector)) => match plan::check_mbr(&bytes, &plan::MbrExpect::new(layout, sector)) {
                Ok(()) => return Ok(()),
                Err(e) => last = e,
            },
            Err(e) => last = format!("{e:#}"),
        }
    }
    bail!("bootsect.exe ran, but the boot sector check failed: {last}")
}
