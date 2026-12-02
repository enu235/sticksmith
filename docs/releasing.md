# 🚀 Releasing

Releases are automated: pushing a version tag builds everything and publishes a GitHub release.

## Steps

1. **Bump the version** in `Cargo.toml` (and run `cargo build` so `Cargo.lock` follows).
2. **Update `CHANGELOG.md`**: rename `## [Unreleased]` content into a new `## [X.Y.Z] - YYYY-MM-DD` section. The release notes are taken from this section.
3. Commit and push to `main`, wait for [CI](../.github/workflows/ci.yml) to pass.
4. **Tag and push**:
   ```powershell
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```
5. The [release workflow](../.github/workflows/release.yml) then:
   - builds x64 and ARM64 with `scripts/package.ps1`,
   - creates `SHA256SUMS.txt`,
   - writes release notes (changelog section + downloads table),
   - creates the GitHub release with all assets.

> [!IMPORTANT]
> The tag must match the version in `Cargo.toml` (`v0.1.0` for `0.1.0`), because the zip names come from `Cargo.toml` while the notes look up the changelog by tag.

## Local dry run

```powershell
.\scripts\package.ps1 -Target x86_64-pc-windows-msvc
Get-ChildItem dist
```

## Notes

- Builds are **unsigned**. Mention SmartScreen in the notes if users report it (already in the README FAQ).
- The workflow uses only the built-in `GITHUB_TOKEN` and official `actions/*` actions.
