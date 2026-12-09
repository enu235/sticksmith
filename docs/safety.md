# 🛡️ Safety

Writing raw data to the wrong disk is destructive, so Sticksmith is built around refusing to do that. All checks live in one shared module used by both the GUI and the CLI.

> [!WARNING]
> No tool can protect you from choosing the wrong **USB** drive. Always check the drive letter, model and size shown before confirming.

## Checks

| # | Check | Result | Reason |
| --- | --- | --- | --- |
| 1 | Disk hosts the volume containing `%SystemRoot%` | ❌ always refused | Would destroy the running Windows |
| 2 | Disk hosts the image file | ❌ always refused | The source would be overwritten while being read |
| 3 | Bus type is not USB | ❌ refused unless CLI `--allow-non-usb` | Keeps internal disks out of the normal path. The GUI never allows it |
| 4 | Image larger than the disk | ❌ refused | Cannot fit |
| 5 | Not running as administrator | ❌ refused (`list` is fine) | Raw disk access needs it |
| 6 | Disk identity changed since listing | ❌ refused | Disk numbers shift when devices are re-plugged |
| 7 | The chosen method doesn't suit the image (no `0x55 0xAA` and no UEFI boot loader, a Windows ISO written raw, a file copy of an unrecognized image) | ⚠️ warning in the plan / confirmation text | Probably not USB-bootable. Windows install ISOs are copied as files by default, so this mostly appears when you override the choice |
| 8 | File copy: the image's files (plus the FAT32 boot partition in the two-partition layout) do not fit the drive, or the older BIOS target with a file over 4 GB that can't be split | ❌ refused before anything is written | Cannot fit / FAT32 cannot store it ("Choose \"UEFI: FAT32 boot + exFAT\" to copy it whole.") |
| 9 | File copy: the format script re-checks the disk | ❌ refused | Disk size unchanged, not a system or boot disk, bus is USB (unless `--allow-non-usb`) |
| 10 | File copy: the partition to format must match exactly | ❌ refused | The script formats only the partition whose offset and size equal the ones just written (each partition of the layout in turn), and never partitions or clears the disk |
| 11 | File copy: files differ from the ISO, or the split `.swm` parts changed | ❌ run fails | Every file is compared byte for byte (after a dismount drops the cache); `.swm` parts are re-hashed and checked with DISM |
| 12 | File copy: the image's `bootsect.exe` is not validly signed by Microsoft (signer and issuer `O=Microsoft Corporation`) | ⚠️ BIOS boot code skipped (reported as failed); the write still succeeds | The program from the image is only run after the signature check |
| 13 | File copy: sector 0 doesn't have the expected MBR after bootsect | ⚠️ reported as a BIOS boot code failure; the write still succeeds | Boot code, signature and the partition entries (both, in the two-partition layout) are read back and checked |

The GUI only **lists** drives that pass checks 1-4. Checks 8-13 apply to file-copy mode (Windows setup ISOs and other UEFI images); 12 and 13 only to the BIOS boot code step.

## The BIOS boot code step

For Windows x64/x86 images Sticksmith runs a program from the image: `boot\bootsect.exe`. To keep that safe:

- It is copied from the new stick to a fresh private folder under `%TEMP%` (created with `create_dir`, removed afterwards in every case), so what is checked is what is run.
- A hidden PowerShell script checks the Authenticode signature of the copy (status `Valid`, signer and issuer both `O=Microsoft Corporation`) and runs it only if that passes.
- The drive letter put on the command line is validated to be one letter A-Z plus a colon, and is the **new volume's** letter, so only that volume and sector 0 of that disk are touched (`/nt60 <drive>: /mbr /force`).
- Sector 0 is read back through a fresh read-only handle and checked.

A failure here never fails the write: the stick still boots on UEFI PCs, and the CLI and GUI say that no BIOS boot code was installed.

## Confirmations

- **GUI**: one message box naming drive letter(s), model, size and disk number, what will happen (raw write, or format and copy files with the boot note) and any warning (default answer *No*). The old second popup for non-bootable images is gone: the warning is part of this dialog.
- **CLI**: the plan and any `WARNING:` line are printed, then a loud warning and you must type `yes`. `--yes` skips the prompt.

## Verification

After a raw write, the data is read back and compared with the image (unless `--no-verify` / unchecked in the GUI). A mismatch is reported with its byte offset and the run fails. After a file copy, every copied file is compared with the ISO, and a split `install.wim` is checked by hash and with DISM (see [How it works](how-it-works.md#file-copy-mode)).

## Things to know

> [!NOTE]
> - Cancelling mid-write leaves the drive in an undefined state. Write it again or reformat it.
> - In file-copy mode the drive is repartitioned and formatted, so the whole drive is erased, as with a raw write. Windows x64/x86 file-copy sticks also get BIOS boot code from the image's signed `bootsect.exe` (see above).
> - Volumes on the target are dismounted for the duration. Programs with files open on the stick will lose access.
> - Sticksmith does not use the network and does not collect any data.

## Reporting problems

Found a way to make it write somewhere it should not? Please open an issue (or a private security advisory) with the output of `sticksmith list`.
