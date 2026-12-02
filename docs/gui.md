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
| ✅ **Verify after writing** | Reads everything back and compares it (on by default) |
| ⚠️ **Warnings** | "All data will be erased", and a red note if the image may not boot from USB |
| 📊 **Progress** | Phase (Writing / Verifying), percentage and speed |
| ▶️ **Write** | Asks for confirmation, then writes. During a write it becomes **Cancel** |

> [!WARNING]
> **Cancelling mid-write leaves the drive unusable** until it is written again or reformatted.

The dialog asks for administrator rights (UAC) when it starts. If you decline, nothing happens.

## Command line options

```text
sticksmith-gui.exe [IMAGE]
```

`IMAGE` is optional; the right-click entry passes the clicked file.

## Uninstalling

Run `uninstall.ps1`, or `sticksmith context-menu uninstall`. See the [README](../README.md#️-uninstall).

## Troubleshooting

- **The menu entry is missing**: run `sticksmith context-menu status`. Re-run `install.ps1` if it says "not registered".
- **"Insert a USB drive"**: no eligible USB drive found. See [Safety](safety.md) for what is excluded.
- **The entry stopped working after moving the folder**: the entry stores the path of `sticksmith-gui.exe`; re-run `install.ps1` from the new location.
