# 🔨 Building

## Requirements

| Need | Notes |
| --- | --- |
| 🦀 **Rust 1.87+** | Install with [rustup](https://rustup.rs) (`stable-msvc` toolchain) |
| 🧱 **MSVC Build Tools** | *Visual Studio Build Tools* with the **Desktop development with C++** workload (linker + Windows SDK, which also provides `rc.exe` for the GUI's icon and manifest) |

```powershell
git clone https://github.com/enu235/sticksmith
cd sticksmith
cargo build --release
```

Output: `target\release\sticksmith.exe` and `target\release\sticksmith-gui.exe`.

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```

## ARM64

- **On an ARM PC**: in the Visual Studio Installer add the individual component **MSVC v143 - VS 2022 C++ ARM64 build tools** (and the "Windows SDK"). A plain `cargo build --release` then builds natively.
- **Targeting ARM64 from x64** (or the reverse): add the Rust target and the matching MSVC component, then pass `--target`.

```powershell
rustup target add aarch64-pc-windows-msvc      # or x86_64-pc-windows-msvc
cargo build --release --target aarch64-pc-windows-msvc
```

Output is under `target\<triple>\release\`. For x64 targets from an ARM PC install the component **MSVC v143 - VS 2022 C++ x64/x86 build tools**.

## Packaging

`scripts\package.ps1` builds one target and creates both zips in `dist\`:

```powershell
.\scripts\package.ps1 -Target x86_64-pc-windows-msvc
.\scripts\package.ps1 -Target aarch64-pc-windows-msvc
```

| Zip | Contents |
| --- | --- |
| `sticksmith-<ver>-windows-<arch>.zip` | `sticksmith.exe`, `sticksmith-gui.exe`, `install.ps1`, `uninstall.ps1`, `README.md`, `LICENSE` |
| `sticksmith-cli-<ver>-windows-<arch>.zip` | `sticksmith.exe`, `README.md`, `LICENSE` |

`<arch>` is `x64` or `arm64`.

## Project layout

| Path | Purpose |
| --- | --- |
| `src/copy.rs` | OS-independent copy and verify core (unit tested) |
| `src/win.rs` | All Win32 / IOCTL / registry wrappers |
| `src/writer.rs` | Safety checks and the write pipeline shared by CLI and GUI |
| `src/main.rs` | The `sticksmith` CLI |
| `src/bin/sticksmith-gui.rs` | The native dialog |
| `build.rs`, `sticksmith-gui.rc`, `assets/` | Icon and manifest embedded in the GUI exe |
