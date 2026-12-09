# 🔬 How it works

A tour of what Sticksmith does between "Write" and "Done". All Win32 code lives in `src/win.rs`; the shared logic is in `src/writer.rs` and the OS-independent copy core in `src/copy.rs`. File-copy mode lives in `src/filecopy.rs` and its OS-independent planning in `src/plan.rs`.

## 1. Finding disks (no admin needed)

Physical disks are probed as `\\.\PhysicalDrive0` ... `63`, opened with **access 0** (query only) and share read/write. Two IOCTLs need no access rights:

| IOCTL | Gives us |
| --- | --- |
| `IOCTL_STORAGE_QUERY_PROPERTY` (`StorageDeviceProperty`) | vendor, product, bus type (USB, NVMe, ...), removable flag |
| `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX` | disk size and sector size |

Volumes are enumerated with `FindFirstVolumeW` / `FindNextVolumeW` (this includes volumes **without** a drive letter), mapped to disks with `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`, and to letters with `GetVolumePathNamesForVolumeNameW`.

## 1b. Choosing a mode

`inspect` reads the first 64 KiB of the image:

- `0x55 0xAA` at bytes 510-511: a **hybrid** image, written raw (sections 3-8).
- ISO 9660 / UDF volume descriptors but no boot signature: the image is attached read-only without a drive letter (`OpenVirtualDisk` / `AttachVirtualDisk`, no administrator rights needed) and its files are listed. `efi\boot\boot*.efi` makes it a **file-copy** image; `sources\boot.wim` or `sources\install.wim|esd|swm` in addition makes it a **Windows setup** image.
- Anything else: written raw, with a warning that it may not boot.

`--mode` (CLI) and the **Copy files (Windows installer)** checkbox (GUI) override the detection. File-copy mode is described in [File-copy mode](#file-copy-mode) below.

## 2. Safety checks

The disk holding `%SystemRoot%` and the disk holding the image are found via the same disk-extents IOCTL. See [Safety](safety.md).

## 3. Identity re-check

Disk numbers can change if a stick is re-plugged while a prompt is open. So Sticksmith **opens the disk for writing first**, queries model, bus and size again on that very handle and compares them with what you confirmed. Any difference aborts before anything is locked or written.

## 4. Locking and dismounting volumes

Windows blocks writes to a disk region that belongs to a mounted volume (`ERROR_ACCESS_DENIED`). For each volume with an extent on the target disk:

1. open it (`\\?\Volume{GUID}`) read/write,
2. `FSCTL_LOCK_VOLUME` (5 tries, 500 ms apart),
3. if locking keeps failing, a forced `FSCTL_DISMOUNT_VOLUME` (invalidates other programs' open handles) and one more lock attempt,
4. `FSCTL_DISMOUNT_VOLUME`.

The handles stay open until the end; closing them unlocks the volumes.

## 5. Preparing the disk

Writing a new partition table to sector 0 makes Windows re-enumerate the disk and re-create its volumes while we are still writing, and the following writes can then fail (`Incorrect function`, os error 1). Like Rufus and Raspberry Pi Imager, sticksmith avoids this:

1. `IOCTL_DISK_DELETE_DRIVE_LAYOUT` removes the old partition table,
2. `IOCTL_DISK_UPDATE_PROPERTIES` and a one-second pause let Plug and Play settle,
3. the **first and last 1 MiB** of the disk are zeroed (old boot signature, backup GPT) and flushed.

## 6. Unbuffered, aligned writing, first block last

The disk is opened with `FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH`. With `NO_BUFFERING`, **offset, length and memory address must all be sector aligned**, so:

- the image is read in **4 MiB chunks** into a buffer aligned to **4096 bytes**,
- each chunk is filled completely (looping on short reads),
- the final chunk is **zero-padded** up to the next sector multiple (512 or 4096 bytes depending on the drive).

The **first 1 MiB is held back**: Sticksmith writes everything after it first, flushes, and only then writes the first MiB (partition table, ISO header) and flushes again. Until that last write the disk has no partition table, so Windows leaves it alone. Images smaller than 1 MiB are written in one final step.

A failed chunk write is retried up to three more times (after 0.5 s, 1 s, 2 s), seeking back to the chunk first. Errors always name the byte offset and length, for example `write failed at offset 4194304 (4194304 bytes): ...`.

## 7. Flush and verify

`FlushFileBuffers` (`sync_all`) runs after the body and again after the first block. Verification then rewinds the image and the disk, reads both back in aligned chunks (with the same retry) and compares **only the first `image length` bytes** (the padding is ignored). The first mismatch is reported with its byte offset.

## 8. Finishing

`IOCTL_DISK_UPDATE_PROPERTIES` makes Windows re-read the partition table of the freshly written disk, then the volume handles are dropped.

## File-copy mode

Windows setup ISOs are not hybrid images: they have to be laid out as a file system the PC's firmware can read. UEFI firmware, including Surface and most PCs, reads only FAT32, but FAT32 cannot hold the over-4 GB `install.wim` of most Windows images. Sticksmith (`plan_layout` in `src/plan.rs`) picks one of these layouts:

- **Two partitions** (default "UEFI: FAT32 boot + exFAT" target, when a file is over 4 GB): an active FAT32 boot partition `BOOT` at 1 MiB holding only the boot files (the boot manager, `boot\`, `efi\`, root files and `sources\boot.wim`), and an exFAT partition (type `0x07`, not active, labelled `WIN-X64`, `WIN-ARM64` or `WIN-X86`) with a full copy. The firmware boots from FAT32; Windows Setup finds `sources\install.wim` on the exFAT partition by itself, so nothing is split. The boot partition deliberately lacks the rest of `sources\`: Windows Setup treats the first drive whose `sources\SetupHost.exe` matches as its installation media, so a boot partition with `SetupHost.exe` but no `install.wim` makes Setup fail with "A media driver your computer needs is missing". The boot partition is the larger of 2 GiB and the boot files plus 25% and 256 MiB (rounded up to MiB); the exFAT partition takes the rest of the disk minus 1 MiB at each end. The image's files plus the boot partition must fit, or the write is refused up front.
- **One FAT32 partition, install.wim split** ("Older BIOS PCs: FAT32, install.wim split", `--bios`).
- **One FAT32 partition, nothing split** when no file is over 4 GB. Old Windows (before Windows 10 version 1703) can't see a second partition on a USB stick, so these images stay single-partition even with the default target.
- Non-Windows UEFI images ignore the target: one FAT32 partition, or one exFAT partition (with a boot caveat) if a file is over 4 GB.

After the same safety checks, identity re-check and volume locking as above, `src/filecopy.rs` does this:

1. **Wipe.** The old partition table is deleted and the first and last MiB are zeroed (as in section 5).
2. **Write an MBR natively.** `IOCTL_DISK_CREATE_DISK` followed by `IOCTL_DISK_SET_DRIVE_LAYOUT_EX` writes a partition table with the first partition **active** at 1 MiB (and a second one right after it in the two-partition layout). The type byte is `0x0C` for FAT32 and `0x07` for exFAT. This is done directly instead of with the storage cmdlets because Windows shows a removable stick without a valid MBR as a "superfloppy" with a synthetic partition, and the storage cmdlets can't remove that partition.
3. **Format.** For each partition a hidden PowerShell runs `Format-Volume`. The script never partitions or clears the disk. It first re-checks that the disk size is unchanged, that it is not a system or boot disk, and that the bus is USB (unless `--allow-non-usb`), then waits for the partition with the **exact offset and size** that was written, so it cannot format any other partition. A single FAT32 partition is capped at 32,000 MiB (33.6 GB) because Windows' formatter refuses larger FAT32 volumes. Labels: `BOOT` for the boot partition of the two-partition layout, otherwise `WIN-X64`, `WIN-ARM64` or `WIN-X86` for Windows images, or the sanitized ISO label (fallback `STICKSMITH`).
4. **Copy.** Each partition gets its files in 4 MiB chunks: everything on a single partition (except an `install.wim` that is split in the next step), only the boot files on the boot partition and every file on the exFAT partition. Progress covers the bytes of all partitions.
5. **Split (older BIOS target only).** `sources\install.wim` is often over 4 GB, which FAT32 cannot store. It is split with `Dism /Split-Image /FileSize:3800` into `install.swm`, `install2.swm`, and so on, which Windows Setup reads automatically. The `.swm` parts are SHA-256 hashed after DISM wrote them. Solid-compressed WIMs (typical of ISOs built from UUP files) can't be split, and the error says so. Any other file over 4 GB blocks this target up front ("Choose \"UEFI: FAT32 boot + exFAT\" to copy it whole.").
6. **Verify.** The volume is flushed and then **dismounted** so Windows drops its cache and the comparison reads the stick itself. Every copied file on every partition is compared with the ISO byte for byte (the FAT32 file set and the full exFAT copy), the `.swm` parts are hashed again and compared with the first hash, and `Dism /Get-ImageInfo` must be able to read the split image. With verification switched off, the files are flushed but not compared.
7. **Assign drive letters.** Each volume is given a letter and the result ("The drive is ready on E:." or "The drive is ready on E: (boot) and F: (files).") reports them.
8. **BIOS boot code** (Windows x64/x86 images). See [BIOS boot code](#bios-boot-code).

The progress phases are **Preparing** (wipe), **Formatting** (MBR and format), **Copying**, **Splitting**, **Verifying**, **Finalizing** (drive letter) and **BootCode**. The GUI shows them as "Preparing drive", "Partitioning and formatting", "Copying files", "Splitting install.wim", "Verifying", "Assigning drive letter" and "Installing BIOS boot code". The CLI prints a timestamped step line (`[HH:MM:SS]`) for each phase.

### BIOS boot code

The MBR written in step 2 has no boot code, which is enough for UEFI. Legacy BIOS PCs need boot code in sector 0 and a boot sector that loads `bootmgr`. For Windows images with `bootmgr` at the root, a `boot\bootsect.exe`, and an x64 or x86 EFI loader (ARM64 is UEFI only, and an ARM64 `bootsect.exe` can't run on an x64 PC), the last step installs it:

1. The drive letter is checked to be exactly one letter A-Z plus a colon before it goes into any command line.
2. `<drive>:\boot\bootsect.exe` is copied from the **new stick** to a fresh private folder under `%TEMP%` (created with `create_dir`, named with the process id and a timestamp, removed afterwards whatever happens).
3. One hidden Windows PowerShell script (the same mechanism as the format step) runs `Get-AuthenticodeSignature` on the copy. It requires status `Valid` and both the signer certificate subject and its issuer to name `O=Microsoft Corporation`; otherwise it stops with "bootsect.exe in the image is not signed by Microsoft". Only then does it run `bootsect.exe /nt60 <drive>: /mbr /force`, so it touches only the new volume (its drive letter), writes the Windows MBR boot code to sector 0 and the BOOTMGR-loading boot sector to the volume. A non-zero exit code is a failure.
4. Sector 0 of the physical disk is read back through a fresh read-only handle (4096 bytes, a whole number of sectors for 512 and 4K disks; up to 10 attempts, 1 s apart, because a read right after bootsect's forced dismount can fail or return zeros). It must have the `0x55AA` signature, at least 64 non-zero bytes in the first 440, and partition 1 (the FAT32 boot partition) must still be active with the expected type, start (1 MiB) and length; in the two-partition layout partition 2 is checked for its type, start and length too. In that layout `bootsect` runs against the boot partition's drive letter.

If any of this fails, the write does **not** fail: the stick still boots on UEFI PCs. The result is reported as installed, skipped (with the reason) or failed (with the error); the CLI prints it before "Done" and the GUI shows it when the write finishes.

## Cancellation

The progress callback is checked once per chunk. When cancelled the copy stops with a dedicated error and the GUI shows that the drive is unusable until written again.

## The right-click entry

Per-user registry keys under `HKCU\Software\Classes\SystemFileAssociations\<ext>\shell\sticksmith.write` (with a `command` subkey calling `sticksmith-gui.exe "%1"`). The GUI requests elevation itself using `ShellExecuteExW` with the `runas` verb.
