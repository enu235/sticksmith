<!--
Release notes template, filled in by scripts/release-notes.ps1 (this comment is stripped).
Placeholders:
  {{VERSION}}   version without the leading "v" (0.1.0)
  {{TAG}}       git tag (v0.1.0)
  {{REPO}}      owner/name
  {{INTRO}}     text before the first "## " heading of .github/release-notes/<tag>.md
  {{TOP}}       from the first "## " heading up to the footer marker line
  {{BOTTOM}}    everything after the footer marker line
  {{DOWNLOADS}} 2x2 download table with sizes
  {{CHECKSUMS}} File | SHA-256 table
  {{CHANGELOG}} this version's CHANGELOG.md section
The changelog-details block is dropped when there is no per-release file.
-->
<p align="center">
  <img src="https://raw.githubusercontent.com/{{REPO}}/{{TAG}}/assets/banner.svg" alt="Sticksmith: forge bootable USB sticks from the Windows right-click menu" width="100%">
</p>

{{INTRO}}

<p align="center">
  <img src="https://raw.githubusercontent.com/{{REPO}}/{{TAG}}/docs/images/dialog.png" alt="The Sticksmith dialog" width="460">
</p>

{{TOP}}

## 📦 Which download?

{{DOWNLOADS}}

Most people want **Full**. Not sure which processor you have? **Settings → System → About → System type**.

## 🚀 Install in 30 seconds

1. Download the **Full** zip for your PC and extract it anywhere.
2. Right-click **`install.ps1` → Run with PowerShell**. No admin rights needed.
3. Right-click any `.iso` or `.img` → **Write to USB drive**.
   On Windows 11, click **Show more options** first, or hold **Shift** while you right-click.

Prefer not to install? Run `sticksmith-gui.exe` directly, or `sticksmith-gui.exe path\to\image.iso`. To remove everything later, run `uninstall.ps1`.

> [!IMPORTANT]
> **Linux and rescue ISOs** (Ubuntu, Fedora, Debian, Alpine, Proxmox, GParted, ...) are written **raw**, byte for byte, like `dd` or Etcher. **Windows install ISOs** are detected automatically and their files are copied onto a stick that boots on UEFI PCs. For an older BIOS-only PC, choose **Older BIOS PCs** as the boot target.

> [!WARNING]
> Writing an image **erases everything** on the target drive. Check the drive name and size in the dialog before you click **Write**.

## 🔐 Verify your download

These builds are **not code-signed** yet, so SmartScreen may say *Windows protected your PC*: click **More info → Run anyway**. You can check any download against `SHA256SUMS.txt`:

```powershell
Get-FileHash .\sticksmith-{{VERSION}}-windows-x64.zip -Algorithm SHA256
```

{{CHECKSUMS}}

{{BOTTOM}}

<!-- changelog-details -->
<details>
<summary><b>📝 Full changelog for {{VERSION}}</b></summary>

{{CHANGELOG}}

</details>
<!-- /changelog-details -->

📚 [README](https://github.com/{{REPO}}#readme) · [GUI guide](https://github.com/{{REPO}}/blob/{{TAG}}/docs/gui.md) · [CLI reference](https://github.com/{{REPO}}/blob/{{TAG}}/docs/cli.md) · [Safety](https://github.com/{{REPO}}/blob/{{TAG}}/docs/safety.md) · [How it works](https://github.com/{{REPO}}/blob/{{TAG}}/docs/how-it-works.md)
