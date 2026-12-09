# ⌨️ CLI reference

```text
sticksmith <COMMAND>
```

## `sticksmith list`

Lists physical disks. **Works without administrator rights.**

Columns: disk number, model, bus type (USB, NVMe, SATA, ...), size, removable flag, drive letters of its volumes, and a `[SYSTEM]` marker on the disk that hosts Windows.

## `sticksmith write <IMAGE> [options]`

Writes the image to a disk and verifies it, raw or as a file copy depending on the image (see `--mode`). **Requires an elevated (Administrator) terminal.**

| Option | Description |
| --- | --- |
| `<IMAGE>` | Path to the `.iso` / `.img` file |
| `--disk <N>` | Target disk number (see `list`). Omit to choose interactively from the eligible USB disks |
| `--yes` | Skip the confirmation prompt |
| `--no-verify` | Skip the read-back verification |
| `--allow-non-usb` | Allow non-USB disks. The system disk and the image's own disk are **always** refused |
| `--mode <auto\|raw\|file-copy>` | How to write the image (default `auto`, see below) |
| `--bios` | Make the stick boot on older BIOS PCs too: one FAT32 partition, install.wim split with DISM (slower). Ignored, with a note, for raw writes and non-Windows images |

### Modes

| `--mode` | Effect |
| --- | --- |
| `auto` | File copy for images detected as file-copy images (Windows setup and other non-hybrid UEFI ISOs), raw for everything else |
| `raw` | Copy the image byte for byte, even a Windows setup ISO (a warning is printed) |
| `file-copy` | Format the drive and copy the image's files, even if it is not a recognized Windows ISO (a warning is printed; it needs `efi\boot\boot*.efi` to boot) |

### Boot target (file-copy mode, Windows images)

| Flag | Layout |
| --- | --- |
| (default) | If a file is over 4 GB: an active FAT32 boot partition `BOOT` (at least 2 GiB) with only the boot files (boot manager, `boot\`, `efi\`, `sources\boot.wim`), plus an exFAT partition (`WIN-X64`, `WIN-ARM64`, `WIN-X86`) with a full copy. Nothing is split. If every file fits on FAT32: one FAT32 partition with everything |
| `--bios` | One FAT32 partition (capped at 32,000 MiB, 33.6 GB); `install.wim` over 4 GB is split with DISM, which adds about 30 minutes. Any other file over 4 GB is refused with "Choose \"UEFI: FAT32 boot + exFAT\" to copy it whole." |

Other UEFI images (not Windows installers) ignore `--bios`: one FAT32 partition, or one exFAT partition with a warning if a file is over 4 GB. If the drive is too small for the layout, the write is refused before anything is touched.

For Windows x64 and x86 images the last step installs BIOS boot code with the image's own signed `bootsect.exe` (step "Installing BIOS boot code", see [How it works](how-it-works.md#bios-boot-code)). Before `Done` the CLI prints one of:

- `BIOS boot code installed: the stick boots on UEFI and older BIOS PCs.`
- `Note: no BIOS boot code (<reason>); the stick boots on UEFI PCs only.`
- `WARNING: the BIOS boot code could not be installed (<error>). The stick boots on UEFI PCs only.`

A failed boot code step does not fail the write or change the exit code.

Flow (raw): inspect → checks → plan and warnings → warning naming disk, model, size and drive letters → you type `yes` → lock/dismount volumes → write → flush → verify → refresh partition table.

Flow (file copy): inspect → checks → plan (the partitions), notes and warnings → you type `yes` → wipe → write MBR → format each partition → copy files → split `install.wim` (`--bios` only, when over 4 GB) → verify every file on every partition → assign drive letters → install BIOS boot code (Windows x64/x86 images). The `.swm` parts are hashed after DISM and checked again during verify, plus a `Dism /Get-ImageInfo` check.

Progress lines are timestamped `[HH:MM:SS]` so a run redirected to a log can be followed. With `--no-verify` the copied files are not compared.

> [!WARNING]
> `--yes` removes the safety net of the confirmation prompt. Double-check `--disk`.

### Examples

```powershell
sticksmith write debian.iso                       # interactive disk choice
sticksmith write debian.iso --disk 2              # explicit disk, still asks to confirm
sticksmith write debian.iso --disk 2 --yes        # fully non-interactive
sticksmith write rescue.img --disk 3 --allow-non-usb
sticksmith write C:\Images\Win11.iso --disk 2                 # Windows ISO: FAT32 boot + exFAT partitions
sticksmith write C:\Images\Win11.iso --disk 2 --bios          # one FAT32 partition for older BIOS PCs
sticksmith write C:\Images\Win11.iso --disk 2 --mode raw      # force a raw write (warns)
```

## `sticksmith info <IMAGE>`

Shows how an image would be written. **Works without administrator rights** (a non-hybrid ISO is mounted read-only to look inside).

```powershell
sticksmith info C:\Images\Win11.iso
```

It prints the path and size, then the kind (`hybrid image (boot signature 0x55AA)`, `Windows setup image (x64)`, `UEFI image (x64)` or an image without a boot signature or UEFI boot loader) and the mode. For file-copy images it also lists the file count and size, the setup file, and a `BIOS` line saying whether BIOS boot code is installed (or why not). For Windows images it then lists the two boot targets (`UEFI (default)` and `--bios`) with the partitions each would create, or why one is not possible.

## `sticksmith context-menu <install|uninstall|status>`

Manages the Explorer entry **Write to USB drive** for `.iso` and `.img`. Per-user (`HKCU`), no admin needed.

| Subcommand | Effect |
| --- | --- |
| `install` | Registers the entries pointing at the `sticksmith-gui.exe` next to `sticksmith.exe` (errors if it is missing) |
| `uninstall` | Removes only the `sticksmith.write` keys |
| `status` | Shows whether each extension is registered and the command used |

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `1` | Any failure (safety refusal, missing admin rights, I/O error, verification mismatch, aborted by you). The message is printed to stderr |
| `2` | Invalid command line (reported by the argument parser) |
