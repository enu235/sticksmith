use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use indicatif::{ProgressBar, ProgressStyle};

use sticksmith::win::{self, DiskInfo};
use sticksmith::plan::{self, FileSystem, PartContent, FAT32_PART_MAX, MIB};
use sticksmith::writer::{self, human_size, BootTarget, ImageKind, Mode, Options, Phase};

#[derive(Parser)]
#[command(
    name = "sticksmith",
    version,
    about = "Write an ISO/IMG image to a USB stick: raw (dd-style), or a file copy for Windows setup ISOs, with verification"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List physical disks
    List,
    /// Write an ISO to a disk (requires an elevated terminal)
    Write(WriteArgs),
    /// Show how an image would be written (raw or file copy)
    Info {
        /// Path to the ISO/IMG image
        image: PathBuf,
    },
    /// Manage the Explorer right-click entry for .iso/.img files
    ContextMenu {
        #[command(subcommand)]
        action: MenuAction,
    },
}

#[derive(Subcommand)]
enum MenuAction {
    /// Register "Write to USB drive" for .iso and .img (current user only)
    Install,
    /// Remove the entries registered by `install`
    Uninstall,
    /// Show whether the entries are registered
    Status,
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    /// File copy for Windows setup (and other non-hybrid UEFI) ISOs, raw for everything else
    Auto,
    /// Copy the image byte for byte, even a Windows setup ISO
    Raw,
    /// Format the drive and copy the image's files, even if it is not a recognized Windows ISO
    FileCopy,
}

#[derive(Args)]
struct WriteArgs {
    /// Path to the ISO image
    iso: PathBuf,
    /// Target physical disk number (see `sticksmith list`)
    #[arg(long)]
    disk: Option<u32>,
    /// Skip confirmation prompts
    #[arg(long)]
    yes: bool,
    /// Skip read-back verification
    #[arg(long)]
    no_verify: bool,
    /// Allow writing to non-USB disks (the system disk is always refused)
    #[arg(long)]
    allow_non_usb: bool,
    /// How to write the image
    #[arg(long, value_enum, default_value_t = ModeArg::Auto)]
    mode: ModeArg,
    /// Make the stick boot on older BIOS PCs too: one FAT32 partition, install.wim split with DISM (slower)
    #[arg(long)]
    bios: bool,
    /// Dev/testing: write to a regular file instead of a disk
    #[arg(long, hide = true)]
    to_file: Option<PathBuf>,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::List => cmd_list(),
        Cmd::Write(a) => cmd_write(a),
        Cmd::Info { image } => cmd_info(&image),
        Cmd::ContextMenu { action } => match action {
            MenuAction::Install => menu_install(),
            MenuAction::Uninstall => menu_uninstall(),
            MenuAction::Status => menu_status(),
        },
    }
}

// ---------------------------------------------------------------- helpers

fn letters_str(d: &DiskInfo) -> String {
    if d.letters.is_empty() {
        "-".to_string()
    } else {
        d.letters.join(" ")
    }
}

fn print_disks(disks: &[&DiskInfo]) {
    println!(
        "{:>4}  {:<32} {:<8} {:>10}  {:<9} Volumes",
        "Disk", "Model", "Bus", "Size", "Removable"
    );
    for d in disks {
        println!(
            "{:>4}  {:<32} {:<8} {:>10}  {:<9} {:<12} {}",
            d.number,
            d.model,
            d.bus_name(),
            human_size(d.size),
            if d.removable { "yes" } else { "no" },
            letters_str(d),
            if d.is_system { "[SYSTEM]" } else { "" }
        );
    }
}

fn prompt(msg: &str) -> Result<String> {
    print!("{msg}");
    io::stdout().flush().ok();
    let mut line = String::new();
    let n = io::stdin().read_line(&mut line).context("failed to read from stdin")?;
    if n == 0 {
        bail!("no input (stdin closed)");
    }
    Ok(line.trim().to_string())
}

/// indicatif bars: one per phase, created on the first update of that phase.
struct CliProgress {
    current: Option<(Phase, ProgressBar)>,
    /// (file count, bytes) of a file-copy plan, for the "Copying" line.
    files: Option<(u64, u64)>,
    /// Size of the install.wim being split.
    split: Option<u64>,
    /// Partitions being created, e.g. "FAT32 boot 2.1 GB + exFAT 13.4 GB" (file-copy mode).
    format_text: String,
}

/// Timestamped line so a run redirected to a log can be followed.
fn step(msg: &str) {
    println!("[{}] {msg}", win::local_time_hms());
}

impl CliProgress {
    fn new() -> Self {
        CliProgress { current: None, files: None, split: None, format_text: String::new() }
    }

    fn update(&mut self, phase: Phase, done: u64, total: u64) {
        // Finalizing continues the write bar.
        if phase == Phase::Finalizing {
            if let Some((p, pb)) = &mut self.current {
                if *p == Phase::Writing {
                    *p = Phase::Finalizing;
                    pb.set_message("Finalize");
                }
            }
        }
        if self.current.as_ref().map(|(p, _)| *p) != Some(phase) {
            let prev = self.current.as_ref().map(|(p, _)| *p);
            match phase {
                Phase::Formatting if self.format_text.is_empty() => {
                    step(&format!("Partitioning and formatting ({})", human_size(total)))
                }
                Phase::Formatting => step(&format!("Partitioning ({}) and formatting", self.format_text)),
                Phase::Copying => match self.files {
                    Some((n, b)) => step(&format!("Copying {n} files ({})", human_size(b))),
                    None => step(&format!("Copying files ({})", human_size(total))),
                },
                Phase::Splitting => match self.split {
                    Some(n) => step(&format!("Splitting install.wim ({}) with DISM", human_size(n))),
                    None => step("Splitting install.wim with DISM"),
                },
                Phase::Verifying => step("Verifying"),
                Phase::BootCode => step("Installing BIOS boot code"),
                Phase::Finalizing if prev != Some(Phase::Writing) => step("Assigning drive letter"),
                _ => {}
            }
            self.finish();
            let pb = if matches!(phase, Phase::Preparing | Phase::Formatting | Phase::BootCode) {
                if phase == Phase::Preparing {
                    step("Preparing drive (wipe: clearing the old partition table)");
                }
                ProgressBar::hidden()
            } else if phase == Phase::Finalizing && prev != Some(Phase::Writing) {
                ProgressBar::hidden()
            } else {
                let pb = ProgressBar::new(total);
                pb.set_style(
                    ProgressStyle::with_template(
                        "{msg:<8} [{bar:40.cyan/blue}] {bytes}/{total_bytes} {bytes_per_sec} ETA {eta}",
                    )
                    .expect("valid progress template")
                    .progress_chars("#>-"),
                );
                pb.set_message(match phase {
                    Phase::Writing => "Writing",
                    Phase::Finalizing => "Finalize",
                    Phase::Copying => "Copying",
                    Phase::Splitting => "Splitting",
                    _ => "Verify",
                });
                pb
            };
            self.current = Some((phase, pb));
        }
        if let Some((_, pb)) = &self.current {
            pb.set_position(done);
        }
    }

    fn finish(&mut self) {
        if let Some((_, pb)) = self.current.take() {
            pb.finish();
        }
    }
}

// ---------------------------------------------------------------- list

fn cmd_list() -> Result<()> {
    let disks = win::list_disks()?;
    if disks.is_empty() {
        println!("No physical disks found.");
        return Ok(());
    }
    let refs: Vec<&DiskInfo> = disks.iter().collect();
    print_disks(&refs);
    Ok(())
}

// ---------------------------------------------------------------- write

fn cmd_write(a: WriteArgs) -> Result<()> {
    let iso_len = writer::image_len(&a.iso)?;
    let never_cancel = AtomicBool::new(false);

    // Dev path: same pipeline against a regular file, no disk checks.
    if let Some(path) = &a.to_file {
        validate_to_file(path, &a.iso)?;
        check_hybrid(&a.iso, a.yes)?;
        let mut iso = std::fs::File::open(&a.iso)
            .with_context(|| format!("cannot open {}", a.iso.display()))?;
        let mut dst = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        if !dst.metadata().context("cannot stat target")?.is_file() {
            bail!("{} is not a regular file", path.display());
        }
        let mut bars = CliProgress::new();
        let res = writer::pipeline(
            &mut iso,
            iso_len,
            &mut dst,
            512,
            !a.no_verify,
            |p, d, t| bars.update(p, d, t),
            &never_cancel,
        );
        bars.finish();
        res?;
        println!("Done: wrote {} bytes to {}", iso_len, path.display());
        return Ok(());
    }

    if !win::is_elevated()? {
        bail!("writing to a disk requires administrator rights: run from an elevated (Administrator) terminal");
    }

    // Decide how to write: raw or file copy. Auto follows the detection; --mode overrides it.
    let kind = inspect_logged(&a.iso)?;
    let copy = match a.mode {
        ModeArg::Auto => plan::auto_copy(&kind),
        ModeArg::Raw => false,
        ModeArg::FileCopy => true,
    };
    let file_info = if copy {
        Some(match &kind {
            ImageKind::FileCopy(i) => i.clone(),
            _ => writer::scan_for_copy(&a.iso)?,
        })
    } else {
        None
    };
    let warning = plan::mode_warning(&kind, copy, file_info.as_ref());
    let target = if a.bios { BootTarget::Bios } else { BootTarget::Uefi };
    // Fails early when the image cannot be written for this target (the drive size is not known yet).
    if let Some(i) = &file_info {
        plan::plan_layout(i, target, u64::MAX / 2)?;
    }
    let mode = if copy { Mode::FileCopy } else { Mode::Raw };

    let disk: DiskInfo = match a.disk {
        Some(n) => win::list_disks()?
            .into_iter()
            .find(|d| d.number == n)
            .with_context(|| format!("disk {n} not found (see `sticksmith list`)"))?,
        None => {
            let list = writer::eligible_targets(&a.iso)?;
            if list.is_empty() {
                bail!("no eligible USB disks found (insert a USB stick, or pass --disk N)");
            }
            println!("Eligible USB disks:");
            print_disks(&list.iter().collect::<Vec<_>>());
            let ans = prompt("Type the disk number to write to: ")?;
            let n: u32 = ans.parse().with_context(|| format!("'{ans}' is not a disk number"))?;
            list.into_iter()
                .find(|d| d.number == n)
                .with_context(|| format!("disk {n} is not in the eligible list"))?
        }
    };

    writer::validate(&a.iso, &disk, a.allow_non_usb)?;
    println!();
    let mut layout = None;
    if let Some(info) = &file_info {
        let l = plan::plan_layout(info, target, disk.size)?;
        println!("Plan: {}", l.describe(info));
        for (i, p) in l.parts.iter().enumerate() {
            let role = if l.two_partitions() && i == 0 { " boot" } else { "" };
            println!(
                "  Partition {}: {}{role}, {}, label {}{}",
                i + 1,
                p.fs.ps_name(),
                human_size(p.length),
                p.label,
                if p.active { ", active" } else { "" }
            );
        }
        println!("  {} files, {}", info.file_count, human_size(info.total_bytes));
        if l.parts.len() == 1 && l.parts[0].fs == FileSystem::Fat32 && disk.size > FAT32_PART_MAX + 2 * MIB {
            println!(
                "  On drives larger than {0} only the first {0} is used (FAT32 limit); the rest stays unallocated.",
                human_size(FAT32_PART_MAX)
            );
        }
        if let Some(w) = &l.warning {
            println!("WARNING: {w}");
        }
        if a.bios && !info.windows {
            println!("Note: --bios is ignored: this image is not a Windows installer.");
        }
        layout = Some(l);
    } else {
        println!("Plan: write the image raw, byte for byte ({}).", human_size(iso_len));
        if a.bios {
            println!("Note: --bios is ignored for raw writes.");
        }
    }
    if let Some(w) = warning {
        println!("WARNING: {w}");
    }

    if !a.yes {
        println!();
        println!("!!! WARNING !!!");
        println!(
            "ALL DATA on disk {} ({}, {}, volumes: {}) will be PERMANENTLY ERASED.",
            disk.number,
            disk.model,
            human_size(disk.size),
            letters_str(&disk)
        );
        let ans = prompt("Type 'yes' to continue: ")?;
        if ans != "yes" {
            bail!("aborted");
        }
    }

    let opts = Options { verify: !a.no_verify, allow_non_usb: a.allow_non_usb, mode, target };
    let mut bars = CliProgress::new();
    if let (Some(i), Some(l)) = (&file_info, &layout) {
        bars.files = Some((l.copy_files(i) as u64, l.copy_bytes(i)));
        bars.format_text = l.format_text();
        if l.parts.iter().any(|p| p.content == PartContent::SplitWim) {
            bars.split = Some(i.install_size);
        }
    }
    let res = writer::write_image(&a.iso, &disk, &opts, |p, d, t| bars.update(p, d, t), &never_cancel);
    bars.finish();
    let summary = res?;

    if let Some(b) = &summary.bios_boot {
        println!("{}", b.message());
    }
    if summary.file_copy {
        println!("Done: the drive is {} (disk {}).", summary.ready_text(), disk.number);
    } else {
        println!("Done: wrote {} to disk {}.", human_size(iso_len), disk.number);
    }
    Ok(())
}

fn inspect_logged(image: &Path) -> Result<ImageKind> {
    step("Inspecting image");
    writer::inspect(image)
}

fn cmd_info(image: &Path) -> Result<()> {
    let len = writer::image_len(image)?;
    println!("Image : {}", image.display());
    println!("Size  : {}", human_size(len));
    match writer::inspect(image)? {
        ImageKind::Hybrid => {
            println!("Kind  : hybrid image (boot signature 0x55AA)");
            println!("Mode  : written raw, byte for byte (--mode file-copy copies its files instead; that may not boot)");
        }
        ImageKind::Other => {
            println!("Kind  : image without a boot signature or UEFI boot loader");
            println!("Mode  : written raw; it may not boot from USB");
        }
        ImageKind::FileCopy(info) => {
            println!("Kind  : {}", info.kind_text());
            println!("Mode  : file copy (--mode raw writes it byte for byte instead)");
            println!("Files : {} files, {}", info.file_count, human_size(info.total_bytes));
            match info.bios_skip {
                None => println!("BIOS  : boot code is installed with the image's bootsect.exe"),
                Some(r) => println!("BIOS  : no boot code ({r})"),
            }
            if let Some(n) = &info.install_name {
                println!("Setup : {n} ({})", human_size(info.install_size));
            }
            if info.windows {
                println!("Boot targets:");
                for t in BootTarget::ALL {
                    let name = if t == BootTarget::default() { "UEFI (default)" } else { "--bios" };
                    let text = match plan::plan_layout(&info, t, u64::MAX / 2) {
                        Ok(l) => {
                            let sizes: Vec<String> = l.parts.iter().map(|p| format!("{} ({})", p.fs.ps_name(), p.label)).collect();
                            format!("{} [{}]", l.describe_plan(&info), sizes.join(" + "))
                        }
                        Err(e) => format!("not possible: {e}"),
                    };
                    println!("  {name:<16} {text}");
                }
            } else {
                match plan::plan_layout(&info, BootTarget::default(), u64::MAX / 2) {
                    Ok(l) => {
                        println!("Layout: {}", l.describe_plan(&info));
                        if let Some(w) = &l.warning {
                            println!("WARNING: {w}");
                        }
                    }
                    Err(e) => println!("Layout: not possible: {e}"),
                }
            }
        }
    }
    Ok(())
}

/// Guard for the dev `--to-file` path: regular files only, never device
/// namespace paths, never the ISO itself.
fn validate_to_file(path: &Path, iso: &Path) -> Result<()> {
    let abs = std::path::absolute(path)
        .with_context(|| format!("cannot resolve {}", path.display()))?;
    for p in [path, abs.as_path()] {
        let s = p.to_string_lossy().to_lowercase();
        for prefix in [r"\\.\", r"\\?\", "//./", "//?/"] {
            if s.starts_with(prefix) {
                bail!("--to-file must be a regular file, not a device path: {}", p.display());
            }
        }
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) => {
            if !m.is_file() {
                bail!("{} exists and is not a regular file", path.display());
            }
            let t = std::fs::canonicalize(path)
                .with_context(|| format!("cannot canonicalize {}", path.display()))?;
            let i = std::fs::canonicalize(iso)
                .with_context(|| format!("cannot canonicalize {}", iso.display()))?;
            if t == i {
                bail!("--to-file target is the ISO itself");
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("cannot stat {}", path.display()));
        }
    }
    Ok(())
}

fn check_hybrid(image: &Path, yes: bool) -> Result<()> {
    if writer::has_boot_signature(image)? {
        return Ok(());
    }
    println!();
    println!("WARNING: this ISO has no 0x55AA boot signature at bytes 510-511.");
    println!("It does not look USB-bootable when raw-written (e.g. Windows install ISOs).");
    println!("Write those to a USB drive (not --to-file) so Sticksmith can copy their files instead.");
    if !yes {
        let ans = prompt("Type 'yes' to write it anyway: ")?;
        if ans != "yes" {
            bail!("aborted");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- context menu

const EXTENSIONS: [&str; 2] = [".iso", ".img"];
const VERB: &str = "sticksmith.write";
const MENU_TEXT: &str = "Write to USB drive";

fn menu_key(ext: &str) -> String {
    format!(r"Software\Classes\SystemFileAssociations\{ext}\shell\{VERB}")
}

fn gui_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot determine the path of sticksmith.exe")?;
    let dir = exe.parent().context("sticksmith.exe has no parent directory")?;
    let gui = dir.join("sticksmith-gui.exe");
    if !gui.is_file() {
        bail!(
            "{} not found next to sticksmith.exe (build/install the whole package, e.g. `cargo install --path .`)",
            gui.display()
        );
    }
    let s = gui.to_string_lossy();
    Ok(PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()))
}

fn menu_install() -> Result<()> {
    let gui = gui_exe()?;
    let gui_s = gui.to_string_lossy().into_owned();
    for ext in EXTENSIONS {
        let key = menu_key(ext);
        win::reg_set_string(&key, None, MENU_TEXT)?;
        win::reg_set_string(&key, Some("MUIVerb"), MENU_TEXT)?;
        win::reg_set_string(&key, Some("Icon"), &format!("\"{gui_s}\",0"))?;
        win::reg_set_string(&key, Some("MultiSelectModel"), "Single")?;
        win::reg_set_string(&format!(r"{key}\command"), None, &format!("\"{gui_s}\" \"%1\""))?;
        println!("Registered '{MENU_TEXT}' for {ext}");
    }
    win::notify_assoc_changed();
    println!("Command: \"{gui_s}\" \"%1\"");
    Ok(())
}

fn menu_uninstall() -> Result<()> {
    for ext in EXTENSIONS {
        let removed = win::reg_delete_tree(&menu_key(ext))?;
        println!("{ext}: {}", if removed { "removed" } else { "not registered" });
    }
    win::notify_assoc_changed();
    Ok(())
}

fn menu_status() -> Result<()> {
    for ext in EXTENSIONS {
        let key = menu_key(ext);
        match win::reg_get_string(&format!(r"{key}\command"), None) {
            Some(cmd) => println!("{ext}: registered -> {cmd}"),
            None => println!("{ext}: not registered"),
        }
    }
    Ok(())
}
