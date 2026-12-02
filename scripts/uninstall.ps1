<#
.SYNOPSIS
  Removes Sticksmith: the right-click entries, the user PATH entry and the installed files.
.DESCRIPTION
  Only deletes sticksmith.exe and sticksmith-gui.exe from the install directory, and removes
  the directory itself only if it is empty afterwards.
.PARAMETER InstallDir
  Directory Sticksmith was installed to. Default: $env:LOCALAPPDATA\Programs\Sticksmith
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\Sticksmith')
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
    [void][Sticksmith.NativeMethods]::SendMessageTimeout([IntPtr]0xffff, 0x1A, [UIntPtr]::Zero, 'Environment', 2, 5000, [ref]$result)
}

try {
    Write-Host ''
    Write-Host 'Sticksmith uninstaller' -ForegroundColor Magenta

    $cli = Join-Path $InstallDir 'sticksmith.exe'
    if (Test-Path -LiteralPath $cli) {
        Write-Step 'Removing the right-click entries'
        & $cli context-menu uninstall | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "sticksmith.exe context-menu uninstall failed (exit code $LASTEXITCODE)." }
        $completed.Add('right-click entries removed')
    } else {
        Write-Host "  sticksmith.exe not found in $InstallDir; skipping right-click cleanup." -ForegroundColor Yellow
    }

    Write-Step 'Removing the user PATH entry'
    $raw = Get-UserPathRaw
    $parts = @($raw -split ';' | Where-Object { $_ })
    $kept = @($parts | Where-Object { -not (Test-SameDir $_ $InstallDir) })
    if ($kept.Count -ne $parts.Count) {
        Set-UserPathRaw ($kept -join ';')
        Send-EnvironmentChange
        $completed.Add('user PATH entry removed')
    }

    if (Test-Path -LiteralPath $InstallDir) {
        Write-Step "Deleting Sticksmith files from $InstallDir"
        foreach ($e in $exes) {
            $f = Join-Path $InstallDir $e
            if (Test-Path -LiteralPath $f) { Remove-Item -LiteralPath $f -Force }
        }
        $completed.Add('program files deleted')
        $left = @(Get-ChildItem -LiteralPath $InstallDir -Force)
        if ($left.Count -eq 0) {
            Remove-Item -LiteralPath $InstallDir -Force
        } else {
            Write-Host "  Left in place (not ours): $(($left | ForEach-Object Name) -join ', ')" -ForegroundColor Yellow
            Write-Host "  The folder $InstallDir was kept." -ForegroundColor Yellow
        }
    }

    Write-Host ''
    Write-Host 'Sticksmith has been removed.' -ForegroundColor Green
    Write-Host ''
}
catch {
    Write-Host ''
    Write-Host "Uninstall failed: $($_.Exception.Message)" -ForegroundColor Red
    if ($completed.Count -gt 0) {
        Write-Host ("Steps completed before the failure: " + ($completed -join ', ') + '.') -ForegroundColor Red
    }
    Write-Host 'Close any running Sticksmith windows and run uninstall.ps1 again.' -ForegroundColor Red
    exit 1
}
