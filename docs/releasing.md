# 🚀 Releasing

Releases are automated: pushing a version tag builds everything and publishes a GitHub release with rich, generated notes.

## Steps

1. **Bump the version** in `Cargo.toml` (and run `cargo build` so `Cargo.lock` follows).
2. **Update `CHANGELOG.md`**: move the `## [Unreleased]` content into a new `## [X.Y.Z] - YYYY-MM-DD` section. It is shown in the release's collapsible changelog.
3. **Optional: hand-written highlights** in `.github/release-notes/vX.Y.Z.md` (see [format](#-release-notes-format)). [`v0.1.0.md`](../.github/release-notes/v0.1.0.md) is the example. Without this file the notes contain the changelog section under "What's new".
4. **Preview locally** (no publishing involved):
   ```powershell
   .\scripts\package.ps1 -Target x86_64-pc-windows-msvc
   .\scripts\package.ps1 -Target aarch64-pc-windows-msvc
   .\scripts\release-notes.ps1 -Tag vX.Y.Z      # writes release-notes.md, release-title.txt, dist\SHA256SUMS.txt
   ```
   You can also run `release-notes.ps1 -DistDir <folder>` against the downloaded assets of an existing release.
5. Commit and push to `main`, wait for [CI](../.github/workflows/ci.yml) to pass.
6. **Tag and push**:
   ```powershell
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```
7. The [release workflow](../.github/workflows/release.yml) then builds x64 and ARM64 with `scripts/package.ps1`, runs `scripts/release-notes.ps1` (checksums, notes, title; the notes are previewed on the run summary) and creates the GitHub release with all assets.

> [!IMPORTANT]
> The tag must match the version in `Cargo.toml` (`v0.1.0` for `0.1.0`), because the zip names come from `Cargo.toml` while the notes look up the changelog and the per-release file by tag.

> [!TIP]
> **No release run started?** GitHub sometimes delays or drops tag push events. Start the workflow by hand for the existing tag:
> ```powershell
> gh workflow run release.yml -f tag=vX.Y.Z
> ```
> It builds the code of that tag. Re-running is safe: if the release already exists the workflow only prints a warning and **never modifies it**.

## 📝 Release notes format

`scripts/release-notes.ps1` fills [`.github/release-notes/template.md`](../.github/release-notes/template.md) (banner, screenshot, download table with sizes, install steps, warnings, checksums, changelog, docs links) with the per-release file `.github/release-notes/<tag>.md`:

| Part of the file | Used as |
| --- | --- |
| First line `# <title>` (optional) | The release title, removed from the body. Default: `Sticksmith <tag>` |
| Text before the first `## ` heading | `{{INTRO}}`, shown under the banner |
| First `## ` heading up to a line `<!-- footer -->` | `{{TOP}}`, shown above the download table (e.g. Highlights) |
| After the `<!-- footer -->` line | `{{BOTTOM}}`, shown below the checksums (e.g. Tested, Known limitations, What's next) |

With no `<!-- footer -->` marker everything goes to `{{TOP}}` and `{{BOTTOM}}` is empty. Without a per-release file the intro is `**Sticksmith X.Y.Z**`, the top is "What's new" with the changelog section, and the collapsible changelog block is left out.

The script also writes `dist\SHA256SUMS.txt` and fails if one of the four zips is missing, the tag is not `vX.Y.Z`, or a `{{placeholder}}` is left over. A missing changelog section is a warning.

## ✏️ Changing the notes of a published release

Never re-run the workflow for that (it leaves existing releases alone). Instead regenerate the notes from the published assets:

```powershell
gh release download vX.Y.Z --dir C:\temp\rel
.\scripts\release-notes.ps1 -Tag vX.Y.Z -DistDir C:\temp\rel -OutFile C:\temp\notes.md -TitleFile C:\temp\title.txt
gh release edit vX.Y.Z --title (Get-Content C:\temp\title.txt -Raw).Trim() --notes-file C:\temp\notes.md
```

> [!NOTE]
> `release-notes.ps1` rewrites `SHA256SUMS.txt` in the folder you give it. The hashes stay the same as long as the zips are the published ones.

## Notes

- Builds are **unsigned**. The generated notes already explain SmartScreen.
- The workflow uses only the built-in `GITHUB_TOKEN` and official `actions/*` actions.
