//! OS-independent planning logic for "file copy" mode (Windows setup sticks and other
//! UEFI ISOs written as FAT32 and/or exFAT partitions with the image's files copied onto them).

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

pub const MIB: u64 = 1024 * 1024;
/// Largest file a FAT32 volume can hold.
pub const FAT32_MAX_FILE: u64 = 4_294_967_295;
/// Windows' formatter refuses FAT32 volumes above 32 GB, so the partition is capped.
pub const FAT32_PART_MAX: u64 = 32_000 * MIB;
/// Free space required in addition to the content.
pub const SPACE_SLACK: u64 = 64 * MIB;
/// `/FileSize` passed to DISM when splitting install.wim (MB).
pub const SPLIT_SIZE_MB: u32 = 3800;
/// Smallest FAT32 boot partition of the two-partition layout (the size that was tested).
pub const BOOT_PART_MIN: u64 = 2048 * MIB;
/// Volume label of the FAT32 boot partition in the two-partition layout.
pub const BOOT_LABEL: &str = "BOOT";

/// File systems of the partitions Sticksmith creates (an internal detail; users choose a
/// `BootTarget`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileSystem {
    ExFat,
    Fat32,
}

impl FileSystem {
    pub fn ps_name(self) -> &'static str {
        match self {
            FileSystem::Fat32 => "FAT32",
            FileSystem::ExFat => "exFAT",
        }
    }
    /// MBR partition type byte: FAT32 LBA (0x0C) or exFAT (0x07).
    pub fn part_type(self) -> u8 {
        match self {
            FileSystem::Fat32 => 0x0C,
            FileSystem::ExFat => 0x07,
        }
    }
    /// Largest partition the Windows formatter accepts for this file system.
    pub fn max_partition(self) -> Option<u64> {
        match self {
            FileSystem::Fat32 => Some(FAT32_PART_MAX),
            FileSystem::ExFat => None,
        }
    }
}

/// What the stick should boot on (Windows images; other images ignore it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BootTarget {
    /// FAT32 boot partition plus an exFAT partition holding every file, so install.wim is not
    /// split. Small images stay on one FAT32 partition.
    #[default]
    Uefi,
    /// One FAT32 partition, install.wim split with DISM.
    Bios,
}

impl BootTarget {
    /// Dropdown order; the first entry is the default.
    pub const ALL: [BootTarget; 2] = [BootTarget::Uefi, BootTarget::Bios];

    /// Text shown in the GUI dropdown.
    pub fn ui_label(self) -> &'static str {
        match self {
            BootTarget::Uefi => "UEFI: FAT32 boot + exFAT",
            BootTarget::Bios => "Older BIOS PCs: FAT32, install.wim split",
        }
    }

    /// Short grey note under the dropdown.
    pub fn note(self) -> &'static str {
        match self {
            BootTarget::Uefi => "Boots on UEFI PCs. For older BIOS-only PCs choose \"Older BIOS PCs\".",
            BootTarget::Bios => "Boots on UEFI and older BIOS PCs. Splitting install.wim adds about 30 minutes.",
        }
    }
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

/// What the first 64 KiB of an image look like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// 0x55 0xAA at bytes 510-511: a hybrid image that can be raw-written.
    Hybrid,
    /// ISO 9660 / UDF volume descriptors (sector 16 onwards, 2048-byte sectors).
    Optical,
    Unknown,
}

pub fn probe_header(buf: &[u8]) -> Probe {
    if buf.len() >= 512 && buf[510] == 0x55 && buf[511] == 0xAA {
        return Probe::Hybrid;
    }
    for sector in 16..24usize {
        let off = sector * 2048 + 1;
        if let Some(id) = buf.get(off..off + 5) {
            if id == b"CD001" || id == b"BEA01" || id == b"NSR02" || id == b"NSR03" {
                return Probe::Optical;
            }
        }
    }
    Probe::Unknown
}

#[derive(Debug, Clone)]
pub struct FileCopyInfo {
    /// EFI architectures found: "x64", "arm64", "x86".
    pub arches: Vec<&'static str>,
    pub windows: bool,
    pub install_name: Option<String>,
    pub install_size: u64,
    pub needs_split: bool,
    pub total_bytes: u64,
    pub file_count: usize,
    /// Files larger than FAT32 can hold (install.wim, or other big files).
    pub big_files: usize,
    /// Files of the FAT32 boot partition in the two-partition layout (see `is_boot_file`).
    pub boot_files: usize,
    /// Bytes of those files.
    pub boot_bytes: u64,
    /// Reason this image cannot be copied to FAT32 with install.wim split (another file is
    /// too large), if any.
    pub problem: Option<String>,
    /// ISO volume label.
    pub label: String,
    /// BIOS boot code can be installed: a Windows x64/x86 image with `bootmgr` and
    /// `boot\bootsect.exe`.
    pub bios: bool,
    /// Why no BIOS boot code is installed (`None` when `bios` is true).
    pub bios_skip: Option<&'static str>,
}

/// One partition entry `check_mbr` expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MbrEntry {
    pub part_type: u8,
    pub start_lba: u64,
    pub sectors: u64,
}

/// MBR facts `check_mbr` expects of the stick after the BIOS boot code step: entry 1 (the
/// active boot partition) and, in the two-partition layout, entry 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MbrExpect {
    pub entries: Vec<MbrEntry>,
}

impl MbrExpect {
    /// The entries of `layout` on a disk with `sector`-byte sectors.
    pub fn new(layout: &Layout, sector: u32) -> MbrExpect {
        let s = sector.max(1) as u64;
        MbrExpect {
            entries: layout
                .parts
                .iter()
                .map(|p| MbrEntry { part_type: p.part_type(), start_lba: p.offset / s, sectors: p.length / s })
                .collect(),
        }
    }
}

/// Check sector 0 of the stick: 0x55AA signature, boot code present, partition entry 1 active,
/// and every expected entry with the expected type, start and length.
pub fn check_mbr(sector: &[u8], expect: &MbrExpect) -> Result<(), String> {
    if sector.len() < 512 {
        return Err(format!("sector 0 is only {} bytes", sector.len()));
    }
    if sector[510] != 0x55 || sector[511] != 0xAA {
        return Err("sector 0 has no 0x55AA signature".to_string());
    }
    let code = sector[..440].iter().filter(|&&b| b != 0).count();
    if code < 64 {
        return Err(format!("sector 0 has no boot code ({code} non-zero bytes in the first 440)"));
    }
    for (i, want) in expect.entries.iter().enumerate().take(4) {
        let n = i + 1;
        let e = &sector[446 + 16 * i..462 + 16 * i];
        if i == 0 && e[0] != 0x80 {
            return Err(format!("partition 1 is not active (status {:#04x})", e[0]));
        }
        if e[4] != want.part_type {
            return Err(format!("partition {n} has type {:#04x}, expected {:#04x}", e[4], want.part_type));
        }
        let start = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as u64;
        if start != want.start_lba {
            return Err(format!("partition {n} starts at sector {start}, expected {}", want.start_lba));
        }
        let count = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as u64;
        // An MBR cannot hold a count above u32::MAX, so only smaller partitions are compared.
        if want.sectors <= u32::MAX as u64 && count != want.sectors {
            return Err(format!("partition {n} has {count} sectors, expected {}", want.sectors));
        }
    }
    Ok(())
}

impl FileCopyInfo {
    pub fn arch_text(&self) -> String {
        self.arches.join(", ")
    }

    /// Volume label for the data/only partition (FAT rules, which also suit exFAT).
    pub fn fat_label(&self) -> String {
        if self.windows {
            match self.arches.first() {
                Some(&"arm64") => "WIN-ARM64".to_string(),
                Some(&"x86") => "WIN-X86".to_string(),
                _ => "WIN-X64".to_string(),
            }
        } else {
            sanitize_label(&self.label)
        }
    }

    /// "Windows setup image (x64)" or "UEFI image (x64)".
    pub fn kind_text(&self) -> String {
        let what = if self.windows { "Windows setup image" } else { "UEFI image" };
        format!("{what} ({})", self.arch_text())
    }
}

/// Default for "copy files" vs raw: file copy for images detected as file-copy images
/// (Windows setup and other non-hybrid UEFI ISOs), raw otherwise.
pub fn auto_copy(kind: &ImageKind) -> bool {
    matches!(kind, ImageKind::FileCopy(_))
}

/// Warning for writing an image of `kind` raw (`copy == false`) or as a file copy, where
/// `info` is what a file copy would write. `None` when the choice matches the detection.
pub fn mode_warning(kind: &ImageKind, copy: bool, info: Option<&FileCopyInfo>) -> Option<&'static str> {
    match (kind, copy) {
        (ImageKind::Hybrid, false) => None,
        (ImageKind::FileCopy(i), false) if i.windows => {
            Some("Windows ISOs written as a raw image usually don't boot from USB.")
        }
        (ImageKind::FileCopy(_), false) => {
            Some("This image isn't USB-bootable when written raw; copying its files is recommended.")
        }
        (ImageKind::Other, false) => {
            Some("This image has no boot signature or UEFI boot loader; it may not boot from USB.")
        }
        (ImageKind::FileCopy(_), true) => None,
        (_, true) if info.is_some_and(|i| i.windows) => None,
        (_, true) => Some("This image isn't a recognized Windows installer; a file copy may not boot."),
    }
}

#[derive(Debug, Clone)]
pub enum ImageKind {
    /// Raw-write (hybrid boot sector).
    Hybrid,
    /// Format FAT32 and copy the files.
    FileCopy(FileCopyInfo),
    /// Neither: raw-write with a "may not boot" warning.
    Other,
}

#[derive(Debug, Clone)]
pub struct CopyPlan {
    /// Files copied as they are (relative paths, sizes).
    pub copy: Vec<(PathBuf, u64)>,
    /// sources\install.wim when it exceeds the FAT32 limit and must be split.
    pub split: Option<(PathBuf, u64)>,
    /// Bytes of `copy`.
    pub copy_bytes: u64,
    /// Bytes of everything (copy + split).
    pub total_bytes: u64,
    pub file_count: usize,
    pub problem: Option<String>,
}

fn key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// Whether a file belongs on the FAT32 boot partition of the two-partition layout: every
/// file outside the top-level `sources` folder (boot manager, `boot\`, `efi\`, root files),
/// plus `sources\boot.wim`, and nothing else from `sources\`. Windows Setup takes the first
/// drive whose `sources\SetupHost.exe` matches as its installation media, so the boot
/// partition must not hold `SetupHost.exe` or Setup would never look at the exFAT partition
/// that has `install.wim`. Matched case-insensitively.
pub fn is_boot_file(rel: &Path) -> bool {
    let k = key(rel);
    !k.starts_with("sources\\") || k == "sources\\boot.wim"
}

/// Which files of the image a partition receives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartContent {
    /// Every file, copied whole.
    All,
    /// Only what the FAT32 boot partition of the two-partition layout needs (see
    /// `is_boot_file`); files over 4 GB are left out as a safety net.
    BootFiles,
    /// Every file, but sources\install.wim is split with DISM (FAT32 only).
    SplitWim,
}

pub fn plan_file_copy(files: &[(PathBuf, u64)], content: PartContent) -> Result<CopyPlan> {
    if files.is_empty() {
        bail!("the image contains no files");
    }
    let mut plan = CopyPlan {
        copy: Vec::new(),
        split: None,
        copy_bytes: 0,
        total_bytes: 0,
        file_count: 0,
        problem: None,
    };
    for (p, size) in files {
        let big = *size > FAT32_MAX_FILE;
        match content {
            PartContent::All => {}
            PartContent::BootFiles if big || !is_boot_file(p) => continue,
            PartContent::BootFiles => {}
            PartContent::SplitWim if big => {
                if key(p) == "sources\\install.wim" {
                    plan.split = Some((p.clone(), *size));
                    plan.total_bytes += size;
                    plan.file_count += 1;
                    continue;
                }
                if plan.problem.is_none() {
                    plan.problem = Some(format!(
                        "{} is {}; FAT32 cannot store files larger than 4 GB, so this image cannot be copied to a FAT32 drive.",
                        p.display(),
                        human_size(*size)
                    ));
                }
            }
            PartContent::SplitWim => {}
        }
        plan.total_bytes += size;
        plan.file_count += 1;
        plan.copy_bytes += size;
        plan.copy.push((p.clone(), *size));
    }
    Ok(plan)
}

impl PartContent {
    /// (files, bytes) the copy phase handles for a partition with this content (the split
    /// wim is not copied as is).
    pub fn copy_counts(self, info: &FileCopyInfo) -> (usize, u64) {
        match self {
            PartContent::All => (info.file_count, info.total_bytes),
            PartContent::BootFiles => (info.boot_files, info.boot_bytes),
            PartContent::SplitWim if info.needs_split => (info.file_count - 1, info.total_bytes - info.install_size),
            PartContent::SplitWim => (info.file_count, info.total_bytes),
        }
    }
}

/// One partition of a planned stick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionPlan {
    pub offset: u64,
    pub length: u64,
    pub fs: FileSystem,
    /// Only the first partition is active (the BIOS/MBR boot partition).
    pub active: bool,
    pub label: String,
    pub content: PartContent,
}

impl PartitionPlan {
    pub fn part_type(&self) -> u8 {
        self.fs.part_type()
    }
}

/// How the stick is partitioned and what goes where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub parts: Vec<PartitionPlan>,
    /// Boot caveat that applies to this layout, if any.
    pub warning: Option<String>,
}

impl Layout {
    /// FAT32 boot partition plus an exFAT partition with a full copy.
    pub fn two_partitions(&self) -> bool {
        self.parts.len() > 1
    }

    /// Total bytes the copy phase handles over all partitions.
    pub fn copy_bytes(&self, info: &FileCopyInfo) -> u64 {
        self.parts.iter().map(|p| p.content.copy_counts(info).1).sum()
    }

    /// Total files the copy phase handles over all partitions.
    pub fn copy_files(&self, info: &FileCopyInfo) -> usize {
        self.parts.iter().map(|p| p.content.copy_counts(info).0).sum()
    }

    /// "FAT32 boot 2.1 GB + exFAT 13.4 GB" or "FAT32 15.0 GB".
    pub fn format_text(&self) -> String {
        let two = self.two_partitions();
        self.parts
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let boot = if two && i == 0 { " boot" } else { "" };
                format!("{}{boot} {}", p.fs.ps_name(), human_size(p.length))
            })
            .collect::<Vec<_>>()
            .join(" + ")
    }

    /// "Windows setup image (x64). A FAT32 boot partition and ..." (`info` is the image the
    /// layout was made for).
    pub fn describe(&self, info: &FileCopyInfo) -> String {
        format!("{}. {}", info.kind_text(), self.describe_plan(info))
    }

    /// What the partitions hold, without the image kind.
    pub fn describe_plan(&self, info: &FileCopyInfo) -> String {
        let big = match &info.install_name {
            Some(n) if info.install_size > FAT32_MAX_FILE => {
                format!(" ({n} {} copied whole)", human_size(info.install_size))
            }
            _ => String::new(),
        };
        if self.two_partitions() {
            return format!("A FAT32 boot partition and an exFAT partition with all files{big}.");
        }
        let p = &self.parts[0];
        match (p.fs, p.content, &info.install_name) {
            (_, PartContent::SplitWim, Some(n)) if info.needs_split => {
                format!("One FAT32 partition, {n} ({}) split.", human_size(info.install_size))
            }
            (fs, _, _) => format!("One {} partition with all files.", fs.ps_name()),
        }
    }
}

/// Size of the FAT32 boot partition of the two-partition layout for `boot_bytes` of boot
/// files: at least `BOOT_PART_MIN`, or the files plus 25% and 256 MiB, rounded up to MiB.
pub fn boot_partition_size(boot_bytes: u64) -> u64 {
    let want = (boot_bytes + boot_bytes / 4 + 256 * MIB).div_ceil(MIB) * MIB;
    want.max(BOOT_PART_MIN)
}

/// Partitions for `info` on a disk of `disk_size` bytes. `target` applies to Windows images
/// only. Fails when the image cannot be written that way or does not fit.
pub fn plan_layout(info: &FileCopyInfo, target: BootTarget, disk_size: u64) -> Result<Layout> {
    let single = |fs: FileSystem, content: PartContent, warning: Option<String>| -> Result<Layout> {
        let length = partition_size(disk_size, fs.max_partition());
        if info.total_bytes + SPACE_SLACK > length {
            bail!(
                "the image's files ({}) do not fit on the {} {} partition",
                human_size(info.total_bytes),
                human_size(length),
                fs.ps_name()
            );
        }
        let part = PartitionPlan { offset: MIB, length, fs, active: true, label: info.fat_label(), content };
        Ok(Layout { parts: vec![part], warning })
    };
    if !info.windows {
        // One FAT32 partition when every file fits, else exFAT with a boot caveat.
        return if info.big_files == 0 {
            single(FileSystem::Fat32, PartContent::All, None)
        } else {
            single(
                FileSystem::ExFat,
                PartContent::All,
                Some(
                    "This image has a file over 4 GB, so it is written to an exFAT partition; it may only boot on PCs whose firmware can read exFAT."
                        .to_string(),
                ),
            )
        };
    }
    match target {
        BootTarget::Bios => {
            if let Some(p) = &info.problem {
                bail!("{p} Choose \"{}\" to copy it whole.", BootTarget::Uefi.ui_label());
            }
            let content = if info.needs_split { PartContent::SplitWim } else { PartContent::All };
            single(FileSystem::Fat32, content, None)
        }
        // Nothing over 4 GB: one FAT32 partition, which also works for old Windows that
        // cannot see a second partition on a USB stick.
        BootTarget::Uefi if info.big_files == 0 => single(FileSystem::Fat32, PartContent::All, None),
        BootTarget::Uefi => {
            let usable = partition_size(disk_size, None);
            let boot = boot_partition_size(info.boot_bytes);
            let need = boot + info.total_bytes + SPACE_SLACK;
            if boot > FAT32_PART_MAX || need > usable {
                bail!(
                    "the image's files ({}) and a {} FAT32 boot partition need {}, but the drive offers {}",
                    human_size(info.total_bytes),
                    human_size(boot),
                    human_size(need),
                    human_size(usable)
                );
            }
            Ok(Layout {
                parts: vec![
                    PartitionPlan {
                        offset: MIB,
                        length: boot,
                        fs: FileSystem::Fat32,
                        active: true,
                        label: BOOT_LABEL.to_string(),
                        content: PartContent::BootFiles,
                    },
                    PartitionPlan {
                        offset: MIB + boot,
                        length: usable - boot,
                        fs: FileSystem::ExFat,
                        active: false,
                        label: info.fat_label(),
                        content: PartContent::All,
                    },
                ],
                warning: None,
            })
        }
    }
}

/// Look at the file list of a mounted ISO. `None` if it has no `efi\boot\boot*.efi`.
pub fn analyze_files(files: &[(PathBuf, u64)], iso_label: &str) -> Option<FileCopyInfo> {
    let mut arches: Vec<&'static str> = Vec::new();
    let mut windows = false;
    let mut bootmgr = false;
    let mut bootsect = false;
    let mut install: Option<(String, u64)> = None;
    for (p, size) in files {
        match key(p).as_str() {
            "efi\\boot\\bootx64.efi" => arches.push("x64"),
            "efi\\boot\\bootaa64.efi" => arches.push("arm64"),
            "efi\\boot\\bootia32.efi" => arches.push("x86"),
            "bootmgr" => bootmgr = true,
            "boot\\bootsect.exe" => bootsect = true,
            "sources\\boot.wim" => windows = true,
            "sources\\install.wim" | "sources\\install.esd" | "sources\\install.swm" => {
                windows = true;
                install = Some((
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    *size,
                ));
            }
            _ => {}
        }
    }
    if arches.is_empty() {
        return None;
    }
    let plan = plan_file_copy(files, PartContent::SplitWim).ok()?;
    let big_files = files.iter().filter(|(_, n)| *n > FAT32_MAX_FILE).count();
    let boot: Vec<u64> =
        files.iter().filter(|(p, n)| *n <= FAT32_MAX_FILE && is_boot_file(p)).map(|(_, n)| *n).collect();
    let (install_name, install_size) = match install {
        Some((n, s)) => (Some(n), s),
        None => (None, 0),
    };
    let bios_skip = if !windows {
        Some("the image is not a Windows installer")
    } else if !arches.iter().any(|a| *a == "x64" || *a == "x86") {
        Some("ARM64 PCs boot with UEFI only")
    } else if !bootmgr || !bootsect {
        Some("the image has no bootmgr or boot\\bootsect.exe")
    } else {
        None
    };
    Some(FileCopyInfo {
        bios: bios_skip.is_none(),
        bios_skip,
        arches,
        windows,
        install_name,
        install_size,
        needs_split: plan.split.is_some(),
        total_bytes: plan.total_bytes,
        file_count: plan.file_count,
        big_files,
        boot_files: boot.len(),
        boot_bytes: boot.iter().sum(),
        problem: plan.problem,
        label: iso_label.to_string(),
    })
}

/// FAT volume labels: upper-case A-Z, 0-9, `_` and `-`, at most 11 characters.
pub fn sanitize_label(s: &str) -> String {
    let mut out: String = s
        .chars()
        .filter_map(|c| {
            let c = c.to_ascii_uppercase();
            match c {
                'A'..='Z' | '0'..='9' | '_' | '-' => Some(c),
                ' ' => Some('_'),
                _ => None,
            }
        })
        .take(11)
        .collect();
    if out.is_empty() {
        out = "STICKSMITH".to_string();
    }
    out
}

/// Size of the single partition: the disk minus 1 MiB at each end, capped, rounded down to MiB.
pub fn partition_size(disk_size: u64, max: Option<u64>) -> u64 {
    let avail = disk_size.saturating_sub(2 * MIB);
    let size = match max {
        Some(m) => avail.min(m),
        None => avail,
    };
    size / MIB * MIB
}

/// Extract a percentage from a DISM progress line such as `[=====  25.0%  ]`.
pub fn parse_dism_progress(line: &str) -> Option<f32> {
    let pct = line.find('%')?;
    let before = &line[..pct];
    let digits: String = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let v: f32 = digits.parse().ok()?;
    Some(v.clamp(0.0, 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(p: &str, s: u64) -> (PathBuf, u64) {
        (PathBuf::from(p), s)
    }

    fn header(sector16_id: Option<&[u8]>, sig: bool) -> Vec<u8> {
        let mut b = vec![0u8; 64 * 1024];
        if sig {
            b[510] = 0x55;
            b[511] = 0xAA;
        }
        if let Some(id) = sector16_id {
            b[16 * 2048 + 1..16 * 2048 + 1 + id.len()].copy_from_slice(id);
        }
        b
    }

    #[test]
    fn probe_detects_kinds() {
        assert_eq!(probe_header(&header(None, true)), Probe::Hybrid);
        assert_eq!(probe_header(&header(Some(b"CD001"), true)), Probe::Hybrid);
        assert_eq!(probe_header(&header(Some(b"CD001"), false)), Probe::Optical);
        assert_eq!(probe_header(&header(Some(b"NSR02"), false)), Probe::Optical);
        assert_eq!(probe_header(&header(Some(b"BEA01"), false)), Probe::Optical);
        assert_eq!(probe_header(&header(None, false)), Probe::Unknown);
        assert_eq!(probe_header(&[0u8; 100]), Probe::Unknown);
        // A descriptor in a later volume-descriptor sector counts too.
        let mut b = header(None, false);
        b[19 * 2048 + 1..19 * 2048 + 6].copy_from_slice(b"NSR03");
        assert_eq!(probe_header(&b), Probe::Optical);
    }

    #[test]
    fn plan_splits_big_install_wim() {
        let files = vec![
            f("bootmgr", 400_000),
            f("sources/install.wim", 5_000_000_000),
            f("Sources\\boot.wim", 600_000_000),
        ];
        let plan = plan_file_copy(&files, PartContent::SplitWim).unwrap();
        assert_eq!(plan.split.as_ref().unwrap().1, 5_000_000_000);
        assert_eq!(plan.copy.len(), 2);
        assert_eq!(plan.copy_bytes, 600_400_000);
        assert_eq!(plan.total_bytes, 5_600_400_000);
        assert_eq!(plan.file_count, 3);
        assert!(plan.problem.is_none());
    }

    #[test]
    fn plan_keeps_small_wim_and_limit_boundary() {
        let files = vec![f("sources\\install.wim", FAT32_MAX_FILE), f("a.bin", 1)];
        let plan = plan_file_copy(&files, PartContent::SplitWim).unwrap();
        assert!(plan.split.is_none());
        assert!(plan.problem.is_none());
        assert_eq!(plan.copy.len(), 2);
    }

    #[test]
    fn plan_reports_oversized_non_wim_files() {
        let files = vec![f("sources\\install.esd", 4_500_000_000), f("x", 1)];
        let plan = plan_file_copy(&files, PartContent::SplitWim).unwrap();
        let p = plan.problem.unwrap();
        assert!(p.contains("install.esd") && p.contains("4 GB"), "{p}");
        assert!(plan_file_copy(&[], PartContent::SplitWim).is_err());
    }

    #[test]
    fn boot_files_rule() {
        for ok in ["bootmgr", "bootmgr.efi", "boot\\bcd", "Boot/BCD", "efi/boot/bootx64.efi", "setup.exe", "autorun.inf", "sources/boot.wim", "Sources\\BOOT.WIM"] {
            assert!(is_boot_file(Path::new(ok)), "{ok}");
        }
        for no in ["sources/setuphost.exe", "sources\\setup.exe", "sources/install.wim", "Sources/install.esd", "sources/en-us/setup.exe.mui", "sources/sxs/x.cab"] {
            assert!(!is_boot_file(Path::new(no)), "{no}");
        }
        // Only the top-level sources folder is special.
        assert!(is_boot_file(Path::new("support/sources/x")));
        let files = vec![
            f("bootmgr", 5),
            f("sources/boot.wim", 7),
            f("sources/setuphost.exe", 3),
            f("sources/install.wim", 5_000_000_000),
            f("setup.exe", 2),
        ];
        let plan = plan_file_copy(&files, PartContent::BootFiles).unwrap();
        let names: Vec<_> = plan.copy.iter().map(|(p, _)| p.to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["bootmgr", "sources/boot.wim", "setup.exe"]);
        assert_eq!(plan.copy_bytes, 14);
        // A big file outside sources is still skipped (FAT32 cannot hold it).
        let plan = plan_file_copy(&[f("big.iso", 5_000_000_000), f("bootmgr", 1)], PartContent::BootFiles).unwrap();
        assert_eq!(plan.copy.len(), 1);
    }

    #[test]
    fn plan_all_and_small_contents() {
        let files = vec![f("sources/install.wim", 5_000_000_000), f("sources/install.esd", 4_500_000_000), f("x", 1)];
        let all = plan_file_copy(&files, PartContent::All).unwrap();
        assert!(all.split.is_none() && all.problem.is_none());
        assert_eq!((all.copy.len(), all.copy_bytes, all.file_count), (3, all.total_bytes, 3));
        let small = plan_file_copy(&files, PartContent::BootFiles).unwrap();
        assert!(small.split.is_none() && small.problem.is_none());
        assert_eq!((small.copy.len(), small.copy_bytes, small.file_count), (1, 1, 1));
        assert_eq!(small.copy[0].0, PathBuf::from("x"));
        assert_eq!(FileSystem::ExFat.part_type(), 0x07);
        assert_eq!(FileSystem::Fat32.part_type(), 0x0C);
        assert_eq!(FileSystem::ExFat.max_partition(), None);
        assert_eq!(FileSystem::Fat32.max_partition(), Some(FAT32_PART_MAX));
    }

    #[test]
    fn content_counts() {
        let win = vec![f("efi/boot/bootx64.efi", 1), f("sources/boot.wim", 2), f("sources/install.wim", 5_000_000_000)];
        let i = analyze_files(&win, "X").unwrap();
        assert_eq!((i.big_files, i.boot_files, i.boot_bytes), (1, 2, 3));
        assert_eq!(PartContent::SplitWim.copy_counts(&i), (2, 3));
        assert_eq!(PartContent::BootFiles.copy_counts(&i), (2, 3));
        assert_eq!(PartContent::All.copy_counts(&i), (3, 5_000_000_003));
        let small = analyze_files(&[f("efi/boot/bootx64.efi", 1), f("sources/boot.wim", 2)], "X").unwrap();
        assert_eq!(PartContent::SplitWim.copy_counts(&small), (2, 3));
    }

    #[test]
    fn analyze_windows_and_uefi_images() {
        let win = vec![
            f("EFI/Boot/bootx64.efi", 1),
            f("sources/install.wim", 5_000_000_000),
            f("sources/boot.wim", 2),
        ];
        let i = analyze_files(&win, "CCSA_X64FRE").unwrap();
        assert!(i.windows && i.needs_split);
        assert_eq!(i.arches, vec!["x64"]);
        assert_eq!(i.install_name.as_deref(), Some("install.wim"));
        assert_eq!(i.fat_label(), "WIN-X64");
        assert_eq!(i.kind_text(), "Windows setup image (x64)");

        let arm = vec![f("efi\\boot\\bootaa64.efi", 1), f("sources\\install.esd", 10)];
        assert_eq!(analyze_files(&arm, "X").unwrap().fat_label(), "WIN-ARM64");

        let linux = vec![f("efi/boot/bootx64.efi", 1), f("casper/vmlinuz", 5)];
        let i = analyze_files(&linux, "Ubuntu 24.04 amd64").unwrap();
        assert!(!i.windows);
        assert_eq!(i.fat_label(), "UBUNTU_2404");

        assert!(analyze_files(&[f("boot/grub/stage2", 1)], "X").is_none());
    }

    #[test]
    fn boot_target_defaults_and_texts() {
        assert_eq!(BootTarget::default(), BootTarget::Uefi);
        assert_eq!(BootTarget::ALL[0], BootTarget::default());
        assert_eq!(
            BootTarget::ALL.map(|t| t.ui_label()),
            ["UEFI: FAT32 boot + exFAT", "Older BIOS PCs: FAT32, install.wim split"]
        );
        assert_eq!(
            BootTarget::Uefi.note(),
            "Boots on UEFI PCs. For older BIOS-only PCs choose \"Older BIOS PCs\"."
        );
        assert_eq!(
            BootTarget::Bios.note(),
            "Boots on UEFI and older BIOS PCs. Splitting install.wim adds about 30 minutes."
        );
    }

    const GIB: u64 = 1_073_741_824;

    fn win_info(arch: &str, install: &str, size: u64) -> FileCopyInfo {
        let efi = format!("efi/boot/{}", if arch == "arm64" { "bootaa64.efi" } else { "bootx64.efi" });
        let files = vec![f(&efi, 1_000_000), f("sources/boot.wim", 500_000_000), f(install, size), f("setup.exe", 100_000_000), f("sources/setuphost.exe", 1_000)];
        analyze_files(&files, "X").unwrap()
    }

    #[test]
    fn layout_windows_big_wim_uefi_is_two_partitions() {
        let i = win_info("arm64", "sources/install.wim", 8_200_000_000);
        let disk = 16_000_000_000;
        let l = plan_layout(&i, BootTarget::Uefi, disk).unwrap();
        assert!(l.two_partitions() && l.warning.is_none());
        let (b, d) = (&l.parts[0], &l.parts[1]);
        assert_eq!((b.offset, b.length), (MIB, 2 * GIB));
        assert_eq!((b.fs, b.part_type(), b.active, b.label.as_str(), b.content), (FileSystem::Fat32, 0x0C, true, "BOOT", PartContent::BootFiles));
        assert_eq!(d.offset, MIB + 2 * GIB);
        assert_eq!(d.offset + d.length, MIB + (disk - 2 * MIB) / MIB * MIB);
        assert_eq!(d.length % MIB, 0);
        assert_eq!((d.fs, d.part_type(), d.active, d.label.as_str(), d.content), (FileSystem::ExFat, 0x07, false, "WIN-ARM64", PartContent::All));
        // The boot files only (no sources\ files but boot.wim), a full copy on the data partition.
        assert_eq!(l.copy_files(&i), 3 + 5);
        assert_eq!(l.copy_bytes(&i), 601_000_000 + 8_801_001_000);
        assert_eq!(l.format_text(), "FAT32 boot 2.1 GB + exFAT 13.8 GB");
        let d = l.describe(&i);
        assert_eq!(
            d,
            "Windows setup image (arm64). A FAT32 boot partition and an exFAT partition with all files (install.wim 8.2 GB copied whole)."
        );
    }

    #[test]
    fn boot_partition_sizing() {
        assert_eq!(boot_partition_size(0), 2 * GIB);
        assert_eq!(boot_partition_size(900_000_000), 2 * GIB);
        // 4 GB of boot files: 4 GB * 1.25 + 256 MiB, rounded up to MiB, beats 2 GiB.
        let big = boot_partition_size(4_000_000_000);
        assert!(big > 2 * GIB && big.is_multiple_of(MIB) && big >= 5_000_000_000 + 256 * MIB);
    }

    #[test]
    fn layout_windows_small_uefi_is_one_fat32() {
        let i = win_info("x64", "sources/install.esd", 3_000_000_000);
        let l = plan_layout(&i, BootTarget::Uefi, 16_000_000_000).unwrap();
        assert_eq!(l.parts.len(), 1);
        let p = &l.parts[0];
        assert_eq!((p.offset, p.fs, p.active, p.content, p.label.as_str()), (MIB, FileSystem::Fat32, true, PartContent::All, "WIN-X64"));
        assert_eq!(p.length, (16_000_000_000 - 2 * MIB) / MIB * MIB);
        assert_eq!(l.describe(&i), "Windows setup image (x64). One FAT32 partition with all files.");
        // The FAT32 size cap applies.
        let l = plan_layout(&i, BootTarget::Uefi, 64_000_000_000).unwrap();
        assert_eq!(l.parts[0].length, FAT32_PART_MAX);
        assert_eq!(l.format_text(), "FAT32 33.6 GB");
    }

    #[test]
    fn layout_bios_splits_into_one_fat32() {
        let i = win_info("x64", "sources/install.wim", 8_200_000_000);
        let l = plan_layout(&i, BootTarget::Bios, 32_000_000_000).unwrap();
        assert_eq!(l.parts.len(), 1);
        let p = &l.parts[0];
        assert_eq!((p.fs, p.active, p.content), (FileSystem::Fat32, true, PartContent::SplitWim));
        assert_eq!(l.describe(&i), "Windows setup image (x64). One FAT32 partition, install.wim (8.2 GB) split.");
        assert_eq!(l.copy_files(&i), 4);
        // An unsplittable big file is an error that points at the UEFI option.
        let esd = win_info("x64", "sources/install.esd", 4_500_000_000);
        let e = plan_layout(&esd, BootTarget::Bios, 32_000_000_000).unwrap_err().to_string();
        assert!(e.contains("install.esd") && e.contains("4 GB") && e.contains("UEFI: FAT32 boot + exFAT"), "{e}");
        let u = plan_layout(&esd, BootTarget::Uefi, 32_000_000_000).unwrap();
        assert!(u.two_partitions());
        // A small image behaves the same for both targets.
        let small = win_info("x64", "sources/install.esd", 3_000_000_000);
        assert_eq!(
            plan_layout(&small, BootTarget::Bios, 16_000_000_000).unwrap(),
            plan_layout(&small, BootTarget::Uefi, 16_000_000_000).unwrap()
        );
    }

    #[test]
    fn layout_non_windows_images_ignore_the_target() {
        let fits = analyze_files(&[f("efi/boot/bootx64.efi", 1), f("casper/vmlinuz", 5)], "Ubuntu").unwrap();
        for t in BootTarget::ALL {
            let l = plan_layout(&fits, t, 8_000_000_000).unwrap();
            assert_eq!(l.parts.len(), 1);
            assert_eq!((l.parts[0].fs, l.parts[0].label.as_str()), (FileSystem::Fat32, "UBUNTU"));
            assert!(l.warning.is_none());
        }
        let big = analyze_files(&[f("efi/boot/bootx64.efi", 1), f("live/filesystem.squashfs", 4_400_000_000)], "Debian live").unwrap();
        for t in BootTarget::ALL {
            let l = plan_layout(&big, t, 16_000_000_000).unwrap();
            assert_eq!(l.parts.len(), 1);
            assert_eq!((l.parts[0].fs, l.parts[0].active, l.parts[0].length), (FileSystem::ExFat, true, (16_000_000_000 - 2 * MIB) / MIB * MIB));
            assert!(l.warning.as_deref().unwrap().contains("exFAT"));
            assert_eq!(l.describe(&big), "UEFI image (x64). One exFAT partition with all files.");
        }
    }

    #[test]
    fn layout_errors_when_nothing_fits() {
        let i = win_info("x64", "sources/install.wim", 8_200_000_000);
        // Boot partition (2 GiB) plus the full copy (about 8.8 GB) does not fit on 10 GB.
        let e = plan_layout(&i, BootTarget::Uefi, 10_000_000_000).unwrap_err().to_string();
        assert!(e.contains("FAT32 boot partition") && e.contains("the drive offers"), "{e}");
        // 11 GB is enough.
        assert!(plan_layout(&i, BootTarget::Uefi, 11_500_000_000).is_ok());
        let e = plan_layout(&i, BootTarget::Bios, 8_000_000_000).unwrap_err().to_string();
        assert!(e.contains("do not fit") && e.contains("FAT32"), "{e}");
    }

    #[test]
    fn mode_resolution_and_warnings() {
        let win = analyze_files(&[f("efi/boot/bootx64.efi", 1), f("sources/boot.wim", 2)], "X").unwrap();
        let linux = analyze_files(&[f("efi/boot/bootx64.efi", 1), f("casper/vmlinuz", 5)], "Ubuntu").unwrap();
        let k_win = ImageKind::FileCopy(win.clone());
        let k_uefi = ImageKind::FileCopy(linux.clone());

        // Auto: file copy only for detected file-copy images.
        assert!(auto_copy(&k_win) && auto_copy(&k_uefi));
        assert!(!auto_copy(&ImageKind::Hybrid) && !auto_copy(&ImageKind::Other));

        // Choices that match the detection need no warning.
        assert_eq!(mode_warning(&k_win, true, Some(&win)), None);
        assert_eq!(mode_warning(&k_uefi, true, Some(&linux)), None);
        assert_eq!(mode_warning(&ImageKind::Hybrid, false, None), None);

        // Overrides and undetected images warn.
        assert!(mode_warning(&k_win, false, None).unwrap().starts_with("Windows ISOs written as a raw image"));
        assert!(mode_warning(&k_uefi, false, None).unwrap().contains("written raw"));
        assert!(mode_warning(&ImageKind::Other, false, None).unwrap().contains("may not boot"));
        let forced = mode_warning(&ImageKind::Hybrid, true, Some(&linux)).unwrap();
        assert_eq!(forced, "This image isn't a recognized Windows installer; a file copy may not boot.");
        assert_eq!(mode_warning(&ImageKind::Other, true, None), Some(forced));
        assert_eq!(mode_warning(&ImageKind::Hybrid, true, Some(&win)), None);
    }

    #[test]
    fn big_files_of_non_windows_images_are_a_fat32_problem() {
        let files = vec![f("efi/boot/bootx64.efi", 1), f("live/filesystem.squashfs", 4_400_000_000)];
        let i = analyze_files(&files, "Debian live").unwrap();
        assert!(!i.windows && !i.needs_split && i.big_files == 1);
        let p = i.problem.as_deref().unwrap();
        assert!(p.starts_with("live") && p.contains("filesystem.squashfs is 4.4 GB"), "{p}");
        assert_eq!(i.fat_label(), "DEBIAN_LIVE");
        assert_eq!(analyze_files(&files, "").unwrap().fat_label(), "STICKSMITH");
    }

    #[test]
    fn bios_boot_detection() {
        let win = |extra: &[&str], efi: &str| {
            let mut v = vec![f(efi, 1), f("sources/boot.wim", 2)];
            v.extend(extra.iter().map(|p| f(p, 1)));
            analyze_files(&v, "X").unwrap()
        };
        let i = win(&["bootmgr", "boot/bootsect.exe"], "efi/boot/bootx64.efi");
        assert!(i.bios && i.bios_skip.is_none());
        assert!(win(&["BOOTMGR", "Boot\\BootSect.exe"], "efi/boot/bootia32.efi").bios);
        // Missing files, wrong location, ARM64-only and non-Windows images get no BIOS boot code.
        let i = win(&["bootmgr"], "efi/boot/bootx64.efi");
        assert!(!i.bios && i.bios_skip.unwrap().contains("bootsect.exe"));
        assert!(!win(&["sub/bootmgr", "boot/bootsect.exe"], "efi/boot/bootx64.efi").bios);
        let i = win(&["bootmgr", "boot/bootsect.exe"], "efi/boot/bootaa64.efi");
        assert!(!i.bios && i.bios_skip.unwrap().contains("ARM64"));
        let linux = analyze_files(&[f("efi/boot/bootx64.efi", 1), f("bootmgr", 1), f("boot/bootsect.exe", 1)], "X").unwrap();
        assert!(!linux.bios && linux.bios_skip.unwrap().contains("not a Windows"));
    }

    fn good_mbr() -> Vec<u8> {
        let mut b = vec![0u8; 512];
        for (i, x) in b[..440].iter_mut().enumerate() {
            *x = (i % 251) as u8 + 1;
        }
        b[446] = 0x80;
        b[450] = 0x0C;
        b[454..458].copy_from_slice(&2048u32.to_le_bytes());
        b[458..462].copy_from_slice(&30_000_000u32.to_le_bytes());
        b[510] = 0x55;
        b[511] = 0xAA;
        b
    }

    fn one(part_type: u8, start_lba: u64, sectors: u64) -> MbrExpect {
        MbrExpect { entries: vec![MbrEntry { part_type, start_lba, sectors }] }
    }

    #[test]
    fn mbr_check() {
        let ex = one(0x0C, 2048, 30_000_000);
        assert_eq!(check_mbr(&good_mbr(), &ex), Ok(()));
        assert!(check_mbr(&[0u8; 4096], &ex).is_err());
        assert!(check_mbr(&good_mbr()[..100], &ex).is_err());
        let mut b = good_mbr();
        b[450] = 0x07;
        assert!(check_mbr(&b, &ex).unwrap_err().contains("type"));
        let mut b = good_mbr();
        b[454..458].copy_from_slice(&63u32.to_le_bytes());
        assert!(check_mbr(&b, &ex).unwrap_err().contains("starts at"));
        let mut b = good_mbr();
        b[458] ^= 1;
        assert!(check_mbr(&b, &ex).unwrap_err().contains("sectors"));
        let mut b = good_mbr();
        b[446] = 0;
        assert!(check_mbr(&b, &ex).unwrap_err().contains("not active"));
        let mut b = good_mbr();
        b[510] = 0;
        assert!(check_mbr(&b, &ex).unwrap_err().contains("0x55AA"));
        // No boot code (an MBR written by us before bootsect ran).
        let mut b = good_mbr();
        b[..440].fill(0);
        assert!(check_mbr(&b, &ex).unwrap_err().contains("no boot code"));
    }

    #[test]
    fn mbr_check_two_partitions_from_a_layout() {
        let i = win_info("x64", "sources/install.wim", 8_200_000_000);
        let l = plan_layout(&i, BootTarget::Uefi, 16_000_000_000).unwrap();
        let ex = MbrExpect::new(&l, 512);
        assert_eq!(ex.entries.len(), 2);
        assert_eq!((ex.entries[0].part_type, ex.entries[0].start_lba), (0x0C, 2048));
        assert_eq!(ex.entries[1].part_type, 0x07);
        let mut b = good_mbr();
        b[454..458].copy_from_slice(&2048u32.to_le_bytes());
        b[458..462].copy_from_slice(&(ex.entries[0].sectors as u32).to_le_bytes());
        // Entry 2 missing.
        assert!(check_mbr(&b, &ex).unwrap_err().contains("partition 2 has type 0x00"));
        let e2 = &mut b[462..478];
        e2[4] = 0x07;
        e2[8..12].copy_from_slice(&(ex.entries[1].start_lba as u32).to_le_bytes());
        e2[12..16].copy_from_slice(&(ex.entries[1].sectors as u32).to_le_bytes());
        assert_eq!(check_mbr(&b, &ex), Ok(()));
        b[462 + 8] ^= 1;
        assert!(check_mbr(&b, &ex).unwrap_err().contains("partition 2 starts at"));
        b[462 + 8] ^= 1;
        b[462 + 12] ^= 1;
        assert!(check_mbr(&b, &ex).unwrap_err().contains("partition 2 has"));
        // 4K-sector disks: 1 MiB is LBA 256.
        let l1 = plan_layout(&win_info("x64", "sources/install.esd", 3_000_000_000), BootTarget::Uefi, 8_000_000_000).unwrap();
        let ex4k = MbrExpect::new(&l1, 4096);
        assert_eq!(ex4k.entries.len(), 1);
        assert_eq!(ex4k.entries[0].start_lba, 256);
        assert_eq!(ex4k.entries[0].sectors, l1.parts[0].length / 4096);
    }

    #[test]
    fn label_sanitizer() {
        assert_eq!(sanitize_label("win-x64"), "WIN-X64");
        assert_eq!(sanitize_label("My Disc!"), "MY_DISC");
        assert_eq!(sanitize_label("a_very_long_label_name"), "A_VERY_LONG");
        assert_eq!(sanitize_label("!!!"), "STICKSMITH");
        assert_eq!(sanitize_label(""), "STICKSMITH");
    }

    #[test]
    fn partition_sizes() {
        assert_eq!(partition_size(16_000_000_000, Some(FAT32_PART_MAX)), (16_000_000_000 - 2 * MIB) / MIB * MIB);
        assert_eq!(partition_size(64_000_000_000, Some(FAT32_PART_MAX)), FAT32_PART_MAX);
        assert_eq!(partition_size(10 * MIB, None), 8 * MIB);
        // exFAT: whole disk minus the 1 MiB head and tail, MiB-aligned.
        assert_eq!(partition_size(64_000_000_000, FileSystem::ExFat.max_partition()), (64_000_000_000 - 2 * MIB) / MIB * MIB);
        assert_eq!(partition_size(MIB, None), 0);
        assert_eq!(partition_size(100 * MIB + 5, None) % MIB, 0);
    }

    #[test]
    fn dism_progress_parser() {
        assert_eq!(parse_dism_progress("[==========================100.0%==========================]"), Some(100.0));
        assert_eq!(parse_dism_progress("[=====                      25.0%                           ]"), Some(25.0));
        assert_eq!(parse_dism_progress("[                           0.0%                           ]"), Some(0.0));
        assert_eq!(parse_dism_progress("[=  7%"), Some(7.0));
        assert_eq!(parse_dism_progress("Deployment Image Servicing and Management tool"), None);
        assert_eq!(parse_dism_progress("%"), None);
    }
}
