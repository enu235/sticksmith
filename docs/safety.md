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
| 7 | Image has no `0x55 0xAA` at bytes 510-511 | ⚠️ extra confirmation | Probably not USB-bootable when raw-written (e.g. Windows install ISOs) |

The GUI only **lists** drives that pass checks 1-4.

## Confirmations

- **GUI**: a message box naming drive letter(s), model, size and disk number (default answer *No*), plus a second one for non-bootable images.
- **CLI**: a loud warning, then you must type `yes`. `--yes` skips the prompts.

## Verification

After writing, the data is read back and compared with the image (unless `--no-verify` / unchecked in the GUI). A mismatch is reported with its byte offset and the run fails.

## Things to know

> [!NOTE]
> - Cancelling mid-write leaves the drive in an undefined state. Write it again or reformat it.
> - Volumes on the target are dismounted for the duration. Programs with files open on the stick will lose access.
> - Sticksmith does not use the network and does not collect any data.

## Reporting problems

Found a way to make it write somewhere it should not? Please open an issue (or a private security advisory) with the output of `sticksmith list`.
