<#
.SYNOPSIS
  Installs Sticksmith for the current user (no administrator rights needed).
.DESCRIPTION
  Copies sticksmith.exe and sticksmith-gui.exe next to this script into -InstallDir,
  registers the "Write to USB drive" right-click entry for .iso/.img files and
  (unless -NoPath) adds the install directory to your user PATH.
.PARAMETER InstallDir
  Target directory. Default: $env:LOCALAPPDATA\Programs\Sticksmith
.PARAMETER NoPath
  Do not add the install directory to the user PATH.
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\Sticksmith'),
    [switch]$NoPath
)

$ErrorActionPreference = 'Stop'
$exes = 'sticksmith.exe', 'sticksmith-gui.exe'
$completed = New-Object System.Collections.Generic.List[string]

function Write-Step($text) { Write-Host "  $text" -ForegroundColor Cyan }

function Test-SameDir([string]$a, [string]$b) {
    $x = [Environment]::ExpandEnvironmentVariables($a).TrimEnd('\')
    $y = [Environment]::ExpandEnvironmentVariables($b).TrimEnd('\')
    return $x -ieq $y
}

function Get-UserPathRaw {
    # Raw value: keeps %VAR% references unexpanded.
    return [string](Get-Item 'HKCU:\Environment').GetValue('Path', '', 'DoNotExpandEnvironmentNames')
}

function Set-UserPathRaw([string]$value) {
    Set-ItemProperty -Path 'HKCU:\Environment' -Name 'Path' -Value $value -Type ExpandString
}

function Send-EnvironmentChange {
    if (-not ('Sticksmith.NativeMethods' -as [type])) {
        Add-Type -Namespace Sticksmith -Name NativeMethods -MemberDefinition @'
[DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Auto)]
public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out UIntPtr lpdwResult);
'@
    }
    $result = [UIntPtr]::Zero
    # HWND_BROADCAST, WM_SETTINGCHANGE, SMTO_ABORTIFHUNG, 5 s
    [void][Sticksmith.NativeMethods]::SendMessageTimeout([IntPtr]0xffff, 0x1A, [UIntPtr]::Zero, 'Environment', 2, 5000, [ref]$result)
}

function Test-GuiRunningFrom([string]$dir) {
    foreach ($p in @(Get-Process -Name 'sticksmith-gui' -ErrorAction SilentlyContinue)) {
        $path = $null
        try { $path = $p.Path } catch { }
        # An elevated process hides its path from us; assume it is ours.
        if (-not $path -or (Test-SameDir (Split-Path -Parent $path) $dir)) { return $true }
    }
    return $false
}

try {
    Write-Host ''
    Write-Host 'Sticksmith installer' -ForegroundColor Magenta

    # Validate everything before changing anything.
    foreach ($e in $exes) {
        if (-not (Test-Path -LiteralPath (Join-Path $PSScriptRoot $e))) {
            throw "$e not found next to install.ps1 ($PSScriptRoot). Use the full release zip."
        }
    }
    if (Test-GuiRunningFrom $InstallDir) {
        throw 'sticksmith-gui.exe is running. Close the sticksmith window first, then run install.ps1 again.'
    }

    Write-Step "Copying files to $InstallDir"
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    foreach ($e in $exes) {
        $dest = Join-Path $InstallDir $e
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $e) -Destination $dest -Force
        Unblock-File -LiteralPath $dest
    }
    $completed.Add('files copied')

    Write-Step 'Registering the right-click entry for .iso and .img'
    $cli = Join-Path $InstallDir 'sticksmith.exe'
    & $cli context-menu install | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "sticksmith.exe context-menu install failed (exit code $LASTEXITCODE)." }
    $completed.Add('right-click entry registered')

    $pathNote = 'PATH unchanged (-NoPath)'
    if (-not $NoPath) {
        Write-Step 'Adding the install directory to your user PATH'
        $raw = Get-UserPathRaw
        $parts = @($raw -split ';' | Where-Object { $_ })
        if ($parts | Where-Object { Test-SameDir $_ $InstallDir }) {
            $pathNote = 'already on your user PATH'
        } else {
            Set-UserPathRaw (($parts + $InstallDir) -join ';')
            Send-EnvironmentChange
            $completed.Add('user PATH updated')
            $pathNote = 'added to your user PATH (open a new terminal to use it)'
        }
    }

    Write-Host ''
    Write-Host 'Installed!' -ForegroundColor Green
    Write-Host "  Location : $InstallDir" -ForegroundColor Gray
    Write-Host "  PATH     : $pathNote" -ForegroundColor Gray
    Write-Host '  Next     : right-click any .iso or .img file and choose "Write to USB drive".' -ForegroundColor Yellow
    Write-Host ''
}
catch {
    Write-Host ''
    Write-Host "Installation failed: $($_.Exception.Message)" -ForegroundColor Red
    if ($completed.Count -gt 0) {
        Write-Host ("Steps completed before the failure: " + ($completed -join ', ') + '.') -ForegroundColor Red
        Write-Host 'Run uninstall.ps1 to undo them, or fix the problem and run install.ps1 again.' -ForegroundColor Red
    } else {
        Write-Host 'No changes were made.' -ForegroundColor Red
    }
    exit 1
}
