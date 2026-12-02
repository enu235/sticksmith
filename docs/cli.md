# ⌨️ CLI reference

```text
sticksmith <COMMAND>
```

## `sticksmith list`

Lists physical disks. **Works without administrator rights.**

Columns: disk number, model, bus type (USB, NVMe, SATA, ...), size, removable flag, drive letters of its volumes, and a `[SYSTEM]` marker on the disk that hosts Windows.

## `sticksmith write <IMAGE> [options]`

Raw-writes the image to a disk and verifies it. **Requires an elevated (Administrator) terminal.**

| Option | Description |
| --- | --- |
| `<IMAGE>` | Path to the `.iso` / `.img` file |
| `--disk <N>` | Target disk number (see `list`). Omit to choose interactively from the eligible USB disks |
| `--yes` | Skip all confirmation prompts, including the non-bootable-image prompt |
| `--no-verify` | Skip the read-back verification |
| `--allow-non-usb` | Allow non-USB disks. The system disk and the image's own disk are **always** refused |

Flow: checks → warning naming disk, model, size and drive letters → you type `yes` → lock/dismount volumes → write → flush → verify → refresh partition table.

> [!WARNING]
> `--yes` removes the safety net of the confirmation prompt. Double-check `--disk`.

### Examples

```powershell
sticksmith write debian.iso                       # interactive disk choice
sticksmith write debian.iso --disk 2              # explicit disk, still asks to confirm
sticksmith write debian.iso --disk 2 --yes        # fully non-interactive
sticksmith write rescue.img --disk 3 --allow-non-usb
```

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
