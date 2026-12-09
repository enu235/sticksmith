# 🪟 GUI guide

`sticksmith-gui.exe` is a small native dialog, modelled on Windows' own "Burn disc image" window.

![Sticksmith dialog](images/dialog.png)

## Installing the right-click entry

> [!NOTE]
> You need the **full** release zip (the CLI-only zip has no GUI).

Run `install.ps1` from the extracted zip (right-click → *Run with PowerShell*, no admin needed). It:

1. copies `sticksmith.exe` and `sticksmith-gui.exe` to `%LOCALAPPDATA%\Programs\Sticksmith`,
2. unblocks them (removes the "downloaded from the internet" mark),
3. registers **Write to USB drive** for `.iso` and `.img` files (current user only),
4. adds the folder to your user `PATH` (skip with `-NoPath`).

```powershell
.\install.ps1                          # defaults
.\install.ps1 -InstallDir D:\Tools\sticksmith -NoPath
```

Then right-click any `.iso` or `.img` and choose **Write to USB drive**.

> [!NOTE]
> On Windows 11 the entry lives in the classic context menu: click **Show more options** (or hold **Shift** while right-clicking). Appearing in the compact Windows 11 menu requires a signed app package with an `IExplorerCommand` shell extension, which is planned for a later version.

## Using the dialog

| Element | What it does |
| --- | --- |
| 📄 **Image file** | The image to write, with its size. **Browse…** picks a different one |
| 💾 **Target drive** | USB drives that are safe and large enough; refreshes when you plug or unplug |
| 🪟 **Copy files (Windows installer)** | Ticked automatically when the image is detected as a file-copy image (a Windows setup ISO or another non-hybrid UEFI ISO). Untick it for a raw, byte-for-byte write; tick it on another image to force a file copy |
| 🗂️ **Boot target** | **UEFI: FAT32 boot + exFAT** (default) or **Older BIOS PCs: FAT32, install.wim split**. Enabled only while **Copy files** is ticked and the image is a Windows installer |
| ✅ **Verify after writing** | Reads everything back and compares it (on by default) |
| ⚠️ **Warnings** | "All data on the selected drive will be erased.", a red warning if the chosen method doesn't suit the image, and a grey note under the boot target |
| 📊 **Progress** | Phase (Preparing drive / Partitioning and formatting / Writing / Copying files / Splitting install.wim / Verifying / Finalizing / Assigning drive letter / Installing BIOS boot code), percentage and speed |
| ▶️ **Write** | Asks for confirmation, then writes. During a write the **Close** button becomes **Cancel** |

### Windows ISOs and file copy

When you pick a non-hybrid ISO the dialog briefly shows "Checking image…" while it mounts the image read-only and looks inside. If it has a UEFI boot loader, **Copy files (Windows installer)** is ticked for you and the dialog describes what will happen, for example "Windows setup image (x64). A FAT32 boot partition and an exFAT partition with all files (install.wim 8.2 GB copied whole)." or "Windows setup image (x64). One FAT32 partition, install.wim (8.2 GB) split."

- **Unticked**: the image is written raw. For a Windows ISO a red warning says "Windows ISOs written as a raw image usually don't boot from USB."
- **Ticked on a non-Windows image**: a file copy, with the red warning "This image isn't a recognized Windows installer; a file copy may not boot."
- **UEFI: FAT32 boot + exFAT** (default): when the image has a file over 4 GB (`install.wim`), the stick gets an active FAT32 boot partition (`BOOT`, at least 2 GiB) with only the boot files (boot manager, `boot\`, `efi\`, `sources\boot.wim`), and an exFAT partition with a full copy. UEFI firmware reads the FAT32 partition; Windows Setup finds `install.wim` on the exFAT one, and nothing is split. The drive must hold the boot partition plus the full copy, or **Write** is disabled with a message. If no file is over 4 GB there is just one FAT32 partition, which also works with old Windows that can't see a second partition on a USB stick. Grey note: "Boots on UEFI PCs. For older BIOS-only PCs choose "Older BIOS PCs"."
- **Older BIOS PCs: FAT32, install.wim split**: one FAT32 partition; an `install.wim` over 4 GB is split into `install.swm`, `install2.swm`, ... which Windows Setup reads automatically. On drives larger than 32,000 MiB (33.6 GB) only the first 32,000 MiB are used, because Windows' formatter refuses larger FAT32 volumes. If the image has another file over 4 GB this is blocked and **Write** is disabled. Grey note: "Boots on UEFI and older BIOS PCs. Splitting install.wim adds about 30 minutes."
- **Other UEFI images** (not Windows installers): the dropdown is greyed out. One FAT32 partition, or, if a file is over 4 GB, one exFAT partition with a grey note that it may only boot on PCs whose firmware can read exFAT.

The stick is wiped, partitioned and formatted, so file-copy mode takes longer to start than a raw write. For Windows x64 and x86 images the last step ("Installing BIOS boot code") uses the image's own Microsoft-signed `bootsect.exe`, so the stick can also boot on older BIOS PCs ([details](how-it-works.md#bios-boot-code)). Details: [How it works](how-it-works.md#file-copy-mode).

> [!WARNING]
> **Cancelling mid-write leaves the drive unusable** until it is written again or reformatted.

There is a single confirmation dialog (default answer *No*). It names the drive, says whether the image will be written raw or the drive partitioned (with the partition sizes) and its files copied, repeats any warning, and asks "Continue?". When it finishes, a message says "The drive is ready on E:." for a file copy ("The drive is ready on E: (boot) and F: (files)." with two partitions), followed by the BIOS boot code result ("BIOS boot code installed: ...", "Note: no BIOS boot code (...)"). If the boot code could not be installed, the message is a warning ("WARNING: the BIOS boot code could not be installed (...). The stick boots on UEFI PCs only."); the drive is still usable on UEFI PCs.

The dialog asks for administrator rights (UAC) when it starts. If you decline, nothing happens. Inspecting an image (mounting it read-only) needs no administrator rights.

## Command line options

```text
sticksmith-gui.exe [IMAGE]
```

`IMAGE` is optional; the right-click entry passes the clicked file.

## Uninstalling

Run `uninstall.ps1`, or `sticksmith context-menu uninstall`. See the [README](../README.md#️-uninstall).

## Troubleshooting

- **The menu entry is missing**: run `sticksmith context-menu status`. Re-run `install.ps1` if it says "not registered".
- **"This image cannot be written with these settings."**: the drive is too small for the layout, or **Older BIOS PCs** can't hold the image (a file over 4 GB other than `install.wim`). Use a larger drive or the default **UEFI: FAT32 boot + exFAT**.
- **A Windows stick doesn't boot on an older BIOS-only PC**: write it again with **Older BIOS PCs: FAT32, install.wim split**.
- **"Insert a USB drive"**: no eligible USB drive found. See [Safety](safety.md) for what is excluded.
- **The entry stopped working after moving the folder**: the entry stores the path of `sticksmith-gui.exe`; re-run `install.ps1` from the new location.
