<#
.SYNOPSIS
  Builds a release for one target and creates the full and CLI-only zips in dist\.
.EXAMPLE
  .\scripts\package.ps1 -Target aarch64-pc-windows-msvc
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc')][string]$Target,
    [string]$Version
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (-not $Version) {
    $m = Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $m) { throw 'Could not read the version from Cargo.toml' }
    $Version = $m.Matches[0].Groups[1].Value
}
$arch = if ($Target -like 'x86_64*') { 'x64' } else { 'arm64' }

Write-Host "Building Sticksmith $Version for $Target ($arch)..." -ForegroundColor Cyan
cargo build --release --locked --target $Target
if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit code $LASTEXITCODE)" }

$bin = Join-Path $root "target\$Target\release"
$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null

function New-Zip($name, $files) {
    $stage = Join-Path ([IO.Path]::GetTempPath()) ("sticksmith-stage-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    try {
        foreach ($f in $files) { Copy-Item -LiteralPath $f -Destination $stage }
        $zip = Join-Path $dist $name
        if (Test-Path $zip) { Remove-Item $zip -Force }
        Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal
        $zip
    } finally {
        Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$common = @((Join-Path $root 'README.md'), (Join-Path $root 'LICENSE'))
$cli = Join-Path $bin 'sticksmith.exe'
$gui = Join-Path $bin 'sticksmith-gui.exe'

$full = New-Zip "sticksmith-$Version-windows-$arch.zip" (@($cli, $gui, (Join-Path $root 'scripts\install.ps1'), (Join-Path $root 'scripts\uninstall.ps1')) + $common)
$cliOnly = New-Zip "sticksmith-cli-$Version-windows-$arch.zip" (@($cli) + $common)

foreach ($z in $full, $cliOnly) {
    $item = Get-Item $z
    Write-Host ("  {0}  ({1:N0} KB)" -f $item.Name, ($item.Length / 1KB)) -ForegroundColor Green
}
