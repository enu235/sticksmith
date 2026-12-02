# 🔬 How it works

A tour of what Sticksmith does between "Write" and "Done". All Win32 code lives in `src/win.rs`; the shared logic is in `src/writer.rs` and the OS-independent copy core in `src/copy.rs`.

## 1. Finding disks (no admin needed)

Physical disks are probed as `\\.\PhysicalDrive0` ... `63`, opened with **access 0** (query only) and share read/write. Two IOCTLs need no access rights:

| IOCTL | Gives us |
| --- | --- |
| `IOCTL_STORAGE_QUERY_PROPERTY` (`StorageDeviceProperty`) | vendor, product, bus type (USB, NVMe, ...), removable flag |
| `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX` | disk size and sector size |

Volumes are enumerated with `FindFirstVolumeW` / `FindNextVolumeW` (this includes volumes **without** a drive letter), mapped to disks with `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`, and to letters with `GetVolumePathNamesForVolumeNameW`.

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

## Cancellation

The progress callback is checked once per chunk. When cancelled the copy stops with a dedicated error and the GUI shows that the drive is unusable until written again.

## The right-click entry

Per-user registry keys under `HKCU\Software\Classes\SystemFileAssociations\<ext>\shell\sticksmith.write` (with a `command` subkey calling `sticksmith-gui.exe "%1"`). The GUI requests elevation itself using `ShellExecuteExW` with the `runas` verb.
