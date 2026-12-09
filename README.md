<div align="center">

<img src="assets/banner.svg" alt="Sticksmith - Forge bootable USB sticks from the Windows right-click menu" width="100%">

<br>

[![Latest release](https://img.shields.io/github/v/release/enu235/sticksmith?style=for-the-badge&color=5b3fd6&logo=github)](https://github.com/enu235/sticksmith/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/enu235/sticksmith/total?style=for-the-badge&color=0067c0&logo=windows11)](https://github.com/enu235/sticksmith/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/enu235/sticksmith/ci.yml?branch=main&style=for-the-badge&label=CI)](https://github.com/enu235/sticksmith/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-2ecc71?style=for-the-badge)](LICENSE)
![Platform](https://img.shields.io/badge/Windows-10%20%7C%2011-0078d4?style=for-the-badge&logo=windows11&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-1.87%2B-dea584?style=for-the-badge&logo=rust&logoColor=white)

**Right-click an `.iso` or `.img`, pick a USB drive, done.** Raw write or Windows-setup file copy, both with verification, built with safety first.

*Why the name? A smith forges things; Sticksmith forges bootable USB sticks.*

</div>

---

> [!WARNING]
> **Writing an image ERASES everything on the target drive.** Sticksmith refuses the Windows system disk and asks for confirmation, but always double-check the drive letter and size in the dialog.

> [!IMPORTANT]
> Sticksmith picks the right method for the image. **Hybrid images** (Ubuntu, Fedora, Debian, Proxmox, GParted, ...) are copied **byte for byte**, like `dd` or Etcher. **Windows install ISOs** are not hybrid, so Sticksmith formats the drive and copies their files instead. See [Windows ISOs](#-windows-isos).

## ✨ Features

- 🖱️ **Right-click integration**: "Write to USB drive" for `.iso` and `.img` files, installed per user, no admin needed to install
- 🪟 **Small native dialog**: modelled on Windows' own "Burn disc image" window, DPI-aware
- 🔌 **USB drives only by default**: the list refreshes live as you plug and unplug sticks
- 🪟 **Windows install ISOs**: detected automatically; the files are copied onto a FAT32 boot partition plus an exFAT partition holding everything, so `install.wim` is not split; `--bios` / "Older BIOS PCs" splits it onto one FAT32 partition instead ([details](#-windows-isos))
- ✅ **Read-back verification**: every byte (or every copied file) is read back and compared (can be switched off)
- 🛡️ **Safety first**: never touches your system disk or the disk holding the image; re-checks the drive's identity right before writing ([details](docs/safety.md))
- ⚡ **Fast and tiny**: unbuffered, sector-aligned 4 MiB writes; a single small `.exe`, no runtime needed
- 🧰 **Command line too**: `sticksmith list` / `info` / `write` for scripting and terminals ([CLI reference](docs/cli.md))
- 💪 **x64 and ARM64** builds

<div align="center">

![sticksmith dialog](docs/images/dialog.png)

</div>

## 🚀 Quick start

1. **Download** the *full* zip for your PC from the [Releases page](https://github.com/enu235/sticksmith/releases/latest) (see [Downloads](#-downloads)).
2. **Extract** it anywhere.
3. **Right-click `install.ps1` → Run with PowerShell**. No administrator rights needed.
   Or from a PowerShell prompt in the extracted folder:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\install.ps1
   ```
4. **Right-click any `.iso` or `.img`** file and choose **Write to USB drive**.
   On Windows 11 it is in the classic menu: click **Show more options** first, or hold **Shift** while you right-click to jump straight there.
5. Pick the USB drive, accept the UAC prompt and click **Write**.

> [!TIP]
> Don't want to install anything? Run `sticksmith-gui.exe` directly, or `sticksmith-gui.exe path\to\file.iso`. The dialog asks for administrator rights itself.

More in the [GUI guide](docs/gui.md).

## 📦 Downloads

Get them from the [latest release](https://github.com/enu235/sticksmith/releases/latest). Replace `<ver>` with the version number.

| Flavour | 🖥️ x64 (Intel / AMD) | 💪 ARM64 (Snapdragon, etc.) |
| --- | --- | --- |
| ⭐ **Full**: GUI, right-click menu, installer | `sticksmith-<ver>-windows-x64.zip` | `sticksmith-<ver>-windows-arm64.zip` |
| 🧰 **CLI only**: just `sticksmith.exe` | `sticksmith-cli-<ver>-windows-x64.zip` | `sticksmith-cli-<ver>-windows-arm64.zip` |

**Which one do I need?**

- Most people: **Full**. It gives you the right-click menu.
- Scripts, servers, or you simply prefer a terminal: **CLI only**.
- Intel or AMD processor: **x64**. Snapdragon or other ARM laptops (Surface Pro X, Copilot+ PCs): **ARM64**. Not sure? Settings → System → About → *System type*.

Each release also contains `SHA256SUMS.txt`.

## 🪟 Windows ISOs

Windows install ISOs are not hybrid images, so a raw write does not boot. Sticksmith looks inside the image (it mounts it read-only, no admin rights needed) and, when it finds a UEFI boot loader, switches to **file-copy mode** automatically. In the dialog this is the ticked **Copy files (Windows installer)** box; on the command line it is `--mode auto`.

What happens: the drive is wiped, partitioned, formatted, and the files from the ISO are copied and verified. UEFI firmware (including Surface and most PCs) reads only FAT32, but FAT32 can't hold an `install.wim` over 4 GB. You choose the **boot target**:

| Boot target | Layout | Notes |
| --- | --- | --- |
| **UEFI: FAT32 boot + exFAT** (default) | A 2 GiB (or larger) active FAT32 partition `BOOT` with only the boot files (boot manager, `boot\`, `efi\`, `sources\boot.wim`), and an exFAT partition (`WIN-X64`, `WIN-ARM64` or `WIN-X86`) with a full copy of the ISO | Nothing is split. UEFI loads the boot files from FAT32; Windows Setup finds `install.wim` on the exFAT partition by itself. Needs Windows 10 version 1703 or later media (older Windows can't see a second partition on a USB stick) |
| **Older BIOS PCs: FAT32, install.wim split** | One FAT32 partition | `install.wim` over 4 GB is split into `.swm` parts that Windows Setup reads automatically (adds about 30 minutes); uses at most the first 32,000 MiB (33.6 GB) of the drive |

If no file in the image is over 4 GB (older Windows ISOs, `install.esd` media), the default also uses one FAT32 partition with everything copied, so those sticks work with old Windows too. Other (non-Windows) UEFI images ignore the choice: one FAT32 partition, or one exFAT partition with a warning if a file is over 4 GB.

For Windows x64 and x86 images the last step installs BIOS boot code on the FAT32 boot partition using the image's own, Microsoft-signed `boot\bootsect.exe`, so the stick can also boot on older BIOS PCs; if that step fails the stick still boots on UEFI PCs. Limits: splitting can't handle a solid-compressed (UUP-built) `install.wim` and the older BIOS target blocks on any other file over 4 GB. Check an image first with `sticksmith info C:\Images\Win11.iso`. The mechanics are in [How it works](docs/how-it-works.md#file-copy-mode).

## 🔬 How it works

```mermaid
sequenceDiagram
    autonumber
    actor U as You
    participant E as Explorer
    participant G as sticksmith-gui
    participant W as Windows
    U->>E: Right-click image, "Write to USB drive"
    E->>G: Start sticksmith-gui.exe "image.iso"
    G->>W: Ask for administrator rights (UAC)
    U->>W: Accept
    G->>W: List disks, run safety checks
    U->>G: Choose drive, confirm, click Write
    G->>W: Re-check drive identity
    G->>W: Lock and dismount the drive's volumes
    G->>W: Clear old partition table
    G->>W: Raw write in 4 MiB aligned chunks
    G->>W: Write partition table last (first MiB)
    G->>W: Flush to the device
    G->>W: Read back and compare (verify)
    G->>W: Ask Windows to re-read the partition table
    G-->>U: Done, the drive is ready
```

That diagram shows the raw write used for hybrid images. For Windows setup ISOs the middle steps are different: the drive is wiped, an MBR is written (a FAT32 boot partition plus an exFAT partition, or one partition), the partitions are formatted, and the files are copied, split (older BIOS target only) and verified. See [Windows ISOs](#-windows-isos).

The deep dive is in [How it works](docs/how-it-works.md).

## 🛡️ Safety

Sticksmith is deliberately cautious. It will **refuse** to write when:

| 🚫 Refused | 💡 Why |
| --- | --- |
| The disk holding **Windows** | You would destroy your running system |
| The disk holding the **image file** itself | You would overwrite the source mid-copy |
| A **non-USB** disk (unless `--allow-non-usb` in the CLI) | Keeps internal drives out of reach |
| An image **larger** than the drive (file-copy mode: files that don't fit the partition) | It cannot fit |
| A drive whose **identity changed** since you picked it | Disk numbers can shift when sticks are re-plugged |
| Running **without administrator rights** | Raw disk access requires it |

It also shows a warning when the chosen method doesn't suit the image, for example a Windows ISO written raw, or an image with no boot signature or UEFI boot loader. File-copy mode adds its own checks before formatting. Full details: [Safety](docs/safety.md).

## ⌨️ CLI quick reference

```powershell
sticksmith list                                  # show physical disks
sticksmith write ubuntu.iso                      # pick a USB disk interactively
sticksmith write ubuntu.iso --disk 2             # write to disk 2
sticksmith write ubuntu.iso --disk 2 --yes       # no confirmation prompts
sticksmith info C:\Images\Win11.iso              # how would this image be written? (no admin needed)
sticksmith write C:\Images\Win11.iso --disk 2 --bios   # Windows ISO: one FAT32 partition for older BIOS PCs
sticksmith context-menu install                  # register the right-click entry
sticksmith context-menu uninstall                # remove it again
```

`write` needs an elevated (Administrator) terminal. Every option is documented in the [CLI reference](docs/cli.md).

## 🗑️ Uninstall

Run `uninstall.ps1` from the release zip (right-click → *Run with PowerShell*). It removes the right-click entries, the PATH entry and the two program files in `%LOCALAPPDATA%\Programs\Sticksmith` (the folder itself is removed only if nothing else is in it). If you registered the entries by hand: `sticksmith context-menu uninstall`.

## ❓ FAQ

<details>
<summary><b>Windows SmartScreen says "unrecognized app" / "Windows protected your PC"</b></summary>

The release builds are **not code-signed** (certificates cost money). Click *More info → Run anyway*. `install.ps1` also removes the "downloaded from the internet" mark from the extracted files. You can verify downloads with `SHA256SUMS.txt`, or [build from source](docs/building.md) yourself.
</details>

<details>
<summary><b>Why does it need administrator rights?</b></summary>

Windows only allows raw access to a physical disk (`\\.\PhysicalDriveN`) and locking its volumes for administrators (file-copy mode needs it to partition and format the drive too). The dialog requests this through the normal UAC prompt. Installing the right-click entry needs no admin rights (it only writes to your own user registry).
</details>

<details>
<summary><b>My Windows stick doesn't show up in the boot menu</b></summary>

The default layout needs UEFI firmware (its FAT32 boot partition). For an older BIOS-only PC write the ISO again with **Older BIOS PCs: FAT32, install.wim split** (`--bios` on the command line). Also make sure you didn't untick **Copy files (Windows installer)**: a Windows ISO written raw usually doesn't boot.
</details>

<details>
<summary><b>"Older BIOS PCs" says my image can't be copied</b></summary>

FAT32 cannot hold files over 4 GB. Sticksmith splits `install.wim` for you, but any other file over 4 GB (an `install.esd`) blocks that option, and UUP-built ISOs with a solid-compressed `install.wim` can't be split either. Use the default **UEFI: FAT32 boot + exFAT** target, which copies such files whole, or an official ISO.
</details>

<details>
<summary><b>I have an <code>.img.xz</code> / <code>.img.gz</code> / <code>.zip</code> file</b></summary>

Decompress it first (7-Zip works for all of them) and write the resulting `.img` or `.iso`. Sticksmith writes files exactly as they are.
</details>

<details>
<summary><b>My USB drive is not in the list</b></summary>

Only **USB** disks that are large enough, are not the system disk and do not hold the image are shown. Check `sticksmith list` to see everything Windows reports. Some card readers and USB-to-SATA adapters report a different bus type; the CLI can write to those with `--allow-non-usb` (use with care).
</details>

<details>
<summary><b>Can I get the drive back to normal afterwards?</b></summary>

Yes. After a raw write the drive often shows as unreadable or tiny. Reformat it in *Disk Management* (delete the volumes, create a new one) or with `diskpart` → `clean`.
</details>

## 🔨 Building from source

```powershell
cargo build --release
```

Needs Rust 1.87+ and the Visual Studio Build Tools. See [Building](docs/building.md) (including ARM64 and cross-compiling) and [Releasing](docs/releasing.md).

## 📚 Documentation

| 📖 Guide | What's inside |
| --- | --- |
| [GUI guide](docs/gui.md) | The dialog and its file-copy options, right-click menu, install and uninstall |
| [CLI reference](docs/cli.md) | Every command, flag and exit code |
| [How it works](docs/how-it-works.md) | IOCTLs, volume locking, alignment, file-copy mode, verification |
| [Safety](docs/safety.md) | Every check and the reasoning behind it |
| [Building](docs/building.md) | Toolchain, ARM64, cross-compiling |
| [Releasing](docs/releasing.md) | Version bump, tag, automated release |
| [Changelog](CHANGELOG.md) | What changed in each version |

## 🗺️ Roadmap

- 🪟 Windows 11 compact-menu integration (signed package with an `IExplorerCommand` handler)
- 🌙 Dark mode for the dialog
- 🗜️ Compressed images (`.img.xz`, `.gz`, `.zst`) written directly
- ✍️ Code signing for the release builds

## 📄 License

[MIT](LICENSE) © 2026 enu235
