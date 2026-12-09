# Changelog

All notable changes to this project are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.2.0] - 2026-12-09

### Added
- File-copy mode for Windows setup ISOs (and other non-hybrid UEFI ISOs). Sticksmith inspects the image: a hybrid image (`0x55AA` at bytes 510-511) is still written raw; a non-hybrid ISO is mounted read-only (no admin rights needed) and counts as a file-copy image if it has `efi\boot\boot*.efi`, and as a Windows setup image if it also has `sources\boot.wim` or `sources\install.wim|esd|swm`.
- File-copy write sequence: wipe, write an MBR natively (partitions from 1 MiB, type `0x0C` for FAT32, `0x07` for exFAT), format each partition with `Format-Volume`, copy the files, split `install.wim` for the older BIOS target, verify every copied file byte for byte after dismounting the volumes, then assign drive letters.
- Boot target choice for Windows images. **UEFI: FAT32 boot + exFAT** (default): when a file is over 4 GB, an active FAT32 boot partition `BOOT` (at least 2 GiB) holds only the boot files (boot manager, `boot\`, `efi\`, root files, `sources\boot.wim`; not `SetupHost.exe`, which Windows Setup uses to locate its media), and an exFAT partition (`WIN-X64`, `WIN-ARM64`, `WIN-X86`) holds a full copy, so nothing is split; UEFI firmware reads only FAT32 and Windows Setup finds `install.wim` on the second partition. If every file fits on FAT32 the stick has one FAT32 partition (old Windows can't see a second partition on a USB stick). **Older BIOS PCs: FAT32, install.wim split**: one FAT32 partition (capped at 32,000 MiB), `install.wim` over 4 GB split with `Dism /Split-Image /FileSize:3800`; the `.swm` parts are SHA-256 hashed, re-hashed during verify and checked with `Dism /Get-ImageInfo`. Other UEFI images ignore the choice: one FAT32 partition, or one exFAT partition with a warning if a file is over 4 GB.
- Volume labels `WIN-X64`, `WIN-ARM64` and `WIN-X86` for Windows images, otherwise the sanitized ISO label (fallback `STICKSMITH`).
- GUI: "Copy files (Windows installer)" checkbox (ticked automatically for detected images), "Boot target:" dropdown with a grey note. New progress phases "Partitioning and formatting", "Copying files", "Splitting install.wim" and "Assigning drive letter".
- CLI: `sticksmith info <IMAGE>` (no admin needed), `write --mode auto|raw|file-copy` and `write --bios` (older BIOS PCs: one FAT32 partition, install.wim split). Step lines are timestamped `[HH:MM:SS]`.
- Format script guards: it re-checks the disk size, refuses system/boot disks, requires a USB bus (unless `--allow-non-usb`) and finds the partition by exact offset and size.
- BIOS boot code for Windows x64/x86 images in file-copy mode (in both layouts). After the files are copied and verified, Sticksmith copies the image's own `boot\bootsect.exe` to a private temp folder, checks that it has a valid Microsoft Authenticode signature, runs `bootsect /nt60 <drive>: /mbr /force` against the FAT32 boot partition, and verifies sector 0 and the partition entries. A failure does not fail the write (the stick still boots on UEFI); the result is printed by the CLI and shown by the GUI. New progress phase "Installing BIOS boot code"; `sticksmith info` reports whether the image gets BIOS boot code.

### Changed
- Windows ISOs are no longer a "use Rufus or the Media Creation Tool" case: they are detected and copied as files by default. Forcing a raw write of one shows a warning.
- An image with no boot signature is now a warning in the plan / confirmation text instead of a separate extra confirmation. The GUI shows a single confirmation dialog.
- `--yes` skips the one confirmation prompt; `sticksmith write` now prints the plan before asking.

## [0.1.0] - 2026-12-02

Initial release of Sticksmith.

### Added
- `sticksmith-gui.exe`: native Windows dialog to write an ISO/IMG to a USB drive, with drive dropdown, verify option, progress, cancel and DPI-aware layout. Elevates itself via UAC.
- Explorer right-click entry "Write to USB drive" for `.iso` and `.img` files, installed per-user without admin rights (`sticksmith context-menu install`).
- `sticksmith` command line tool: `list`, `write` and `context-menu install|uninstall|status`.
- Raw, sector-aligned, unbuffered writing with read-back verification. Clears the old partition table first and writes the first block (partition table / ISO header) last, so Windows does not re-enumerate the disk mid-write. Failed chunks are retried and errors name the byte offset.
- Safety checks: refuses the Windows system disk, the disk holding the image, non-USB disks (unless `--allow-non-usb`) and images larger than the disk; re-checks the disk identity right before writing; warns about images without a boot signature.
- Volumes on the target disk are locked and dismounted for the duration of the write.
- `install.ps1` / `uninstall.ps1` for the release zip, and x64 and ARM64 builds.
