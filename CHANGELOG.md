# Changelog

All notable changes to this project are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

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
