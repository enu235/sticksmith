<#
.SYNOPSIS
  Generates the GitHub release notes, title and SHA256SUMS.txt for a tag.
.DESCRIPTION
  Fills .github/release-notes/template.md with the downloads table (sizes), the checksums,
  the CHANGELOG.md section and the optional per-release file .github/release-notes/<Tag>.md
  (see docs/releasing.md). Works in Windows PowerShell 5.1 and PowerShell 7.
.PARAMETER Tag
  Release tag, e.g. v1.2.3.
.PARAMETER DistDir
  Folder with the four release zips. SHA256SUMS.txt is written there. Default: dist
.PARAMETER Repo
  owner/name. Default: $env:GITHUB_REPOSITORY, else enu235/sticksmith
.PARAMETER OutFile
  Release notes output (UTF-8 without BOM, LF). Default: release-notes.md
.PARAMETER TitleFile
  Release title output (single line). Default: release-title.txt
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Tag,
    [string]$DistDir = 'dist',
    [string]$Repo = $(if ($env:GITHUB_REPOSITORY) { $env:GITHUB_REPOSITORY } else { 'enu235/sticksmith' }),
    [string]$OutFile = 'release-notes.md',
    [string]$TitleFile = 'release-title.txt'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$utf8 = New-Object System.Text.UTF8Encoding($false)
$inv = [Globalization.CultureInfo]::InvariantCulture

function Resolve-RepoPath([string]$p) {
    if ([IO.Path]::IsPathRooted($p)) { return $p }
    return (Join-Path $root $p)
}

function Read-Text([string]$p) {
    return ([IO.File]::ReadAllText($p, $utf8)).Replace("`r`n", "`n")
}

function Write-Text([string]$p, [string]$text) {
    $dir = Split-Path -Parent $p
    if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    [IO.File]::WriteAllText($p, $text, $utf8)
}

function Write-Warn([string]$message) {
    Write-Warning $message
    if ($env:GITHUB_ACTIONS -eq 'true') { Write-Host "::warning::$message" }
}

function Format-Size([long]$bytes) {
    if ($bytes -ge 1048576) { return [string]::Format($inv, '{0:0.0} MB', $bytes / 1048576.0) }
    return [string]::Format($inv, '{0} KB', [Math]::Round($bytes / 1024.0, 0, [MidpointRounding]::AwayFromZero))
}

function Join-Lines([string[]]$lines, [int]$from, [int]$to) {
    if ($to -le $from) { return '' }
    return (($lines[$from..($to - 1)]) -join "`n").Trim()
}

# ---- tag / paths ----
if ($Tag -notmatch '^v\d+\.\d+\.\d+([-.+].*)?$') {
    throw "Tag '$Tag' does not look like a version tag (expected e.g. v1.2.3)."
}
$Version = $Tag.Substring(1)
$dist = Resolve-RepoPath $DistDir
$outPath = Resolve-RepoPath $OutFile
$titlePath = Resolve-RepoPath $TitleFile

# ---- assets ----
$fullX64 = "sticksmith-$Version-windows-x64.zip"
$fullArm = "sticksmith-$Version-windows-arm64.zip"
$cliX64 = "sticksmith-cli-$Version-windows-x64.zip"
$cliArm = "sticksmith-cli-$Version-windows-arm64.zip"
$required = @($fullX64, $fullArm, $cliX64, $cliArm)
$missing = @($required | Where-Object { -not (Test-Path -LiteralPath (Join-Path $dist $_)) })
if ($missing.Count -gt 0) {
    throw "Missing release asset(s) in ${dist}: $($missing -join ', ')"
}

# ---- SHA256SUMS.txt (all zips, ordinal name order, LF) ----
$zipNames = @(Get-ChildItem -LiteralPath $dist -Filter '*.zip' -File | ForEach-Object { $_.Name })
[Array]::Sort($zipNames, [StringComparer]::Ordinal)
$hashes = @{}
$sumLines = @()
foreach ($n in $zipNames) {
    $h = (Get-FileHash -LiteralPath (Join-Path $dist $n) -Algorithm SHA256).Hash.ToLowerInvariant()
    $hashes[$n] = $h
    $sumLines += ('{0}  {1}' -f $h, $n)
}
Write-Text (Join-Path $dist 'SHA256SUMS.txt') (($sumLines -join "`n") + "`n")

# ---- downloads and checksums tables ----
$base = "https://github.com/$Repo/releases/download/$Tag"
function Get-DownloadCell([string]$name) {
    $size = Format-Size (Get-Item -LiteralPath (Join-Path $dist $name)).Length
    return "[$name]($base/$name) $([char]0x00B7) $size"
}
$downloads = @(
    ('| | ' + [char]::ConvertFromUtf32(0x1F5A5) + [char]0xFE0F + ' x64 (Intel / AMD) | ' + [char]::ConvertFromUtf32(0x1F4AA) + ' ARM64 (Snapdragon, Copilot+ PCs) |'),
    '| --- | --- | --- |',
    ('| ' + [char]0x2B50 + ' **Full**: dialog + right-click menu + installer | ' + (Get-DownloadCell $fullX64) + ' | ' + (Get-DownloadCell $fullArm) + ' |'),
    ('| ' + [char]::ConvertFromUtf32(0x1F9F0) + ' **CLI only**: just `sticksmith.exe` | ' + (Get-DownloadCell $cliX64) + ' | ' + (Get-DownloadCell $cliArm) + ' |')
) -join "`n"

$checksums = @('| File | SHA-256 |', '| --- | --- |')
foreach ($n in $required) { $checksums += ('| `{0}` | `{1}` |' -f $n, $hashes[$n]) }
$checksums = $checksums -join "`n"

# ---- changelog section ----
$changelog = ''
$clPath = Join-Path $root 'CHANGELOG.md'
if (Test-Path -LiteralPath $clPath) {
    $clLines = @((Read-Text $clPath) -split "`n")
    $start = -1
    for ($i = 0; $i -lt $clLines.Count; $i++) {
        if ($clLines[$i] -match ('^## \[' + [regex]::Escape($Version) + '\]')) { $start = $i; break }
    }
    if ($start -ge 0) {
        $end = $clLines.Count
        for ($i = $start + 1; $i -lt $clLines.Count; $i++) {
            if ($clLines[$i] -match '^## \[') { $end = $i; break }
        }
        $changelog = Join-Lines $clLines ($start + 1) $end
    }
}
if (-not $changelog) {
    Write-Warn "CHANGELOG.md has no entry for version $Version."
    $changelog = '_No changelog entry for this version._'
}

# ---- per-release file ----
$title = "Sticksmith $Tag"
$intro = "**Sticksmith $Version**"
$top = ''
$bottom = ''
$notesPath = Join-Path (Join-Path $root '.github\release-notes') "$Tag.md"
$hasNotes = Test-Path -LiteralPath $notesPath
if ($hasNotes) {
    $lines = @((Read-Text $notesPath) -split "`n")
    if ($lines.Count -gt 0 -and $lines[0] -match '^# (.+?)\s*$') {
        $title = $Matches[1]
        $lines = @($lines | Select-Object -Skip 1)
    }
    $h2 = -1
    $footer = -1
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($h2 -lt 0 -and $lines[$i] -match '^## ') { $h2 = $i }
        if ($footer -lt 0 -and $lines[$i].Trim() -eq '<!-- footer -->') { $footer = $i }
    }
    if ($h2 -ge 0) { $introEnd = $h2 } elseif ($footer -ge 0) { $introEnd = $footer } else { $introEnd = $lines.Count }
    $parsedIntro = Join-Lines $lines 0 $introEnd
    if ($parsedIntro) { $intro = $parsedIntro }
    if ($h2 -ge 0) {
        if ($footer -gt $h2) { $topEnd = $footer } else { $topEnd = $lines.Count }
        $top = Join-Lines $lines $h2 $topEnd
    }
    if ($footer -gt $h2) { $bottom = Join-Lines $lines ($footer + 1) $lines.Count }
} else {
    $top = "## $([char]0x2728) What's new`n`n$changelog"
}

# ---- template ----
$tpl = Read-Text (Join-Path $root '.github\release-notes\template.md')
$tpl = [regex]::Replace($tpl, '(?s)\A\s*<!--.*?-->\s*', '')
if ($hasNotes) {
    $tpl = $tpl.Replace("<!-- changelog-details -->`n", '').Replace("<!-- /changelog-details -->`n", '')
} else {
    $tpl = [regex]::Replace($tpl, '(?s)<!-- changelog-details -->.*?<!-- /changelog-details -->\n?', '')
}

$out = $tpl
$pairs = @(
    @('{{INTRO}}', $intro), @('{{TOP}}', $top), @('{{BOTTOM}}', $bottom),
    @('{{DOWNLOADS}}', $downloads), @('{{CHECKSUMS}}', $checksums), @('{{CHANGELOG}}', $changelog),
    @('{{VERSION}}', $Version), @('{{TAG}}', $Tag), @('{{REPO}}', $Repo)
)
foreach ($p in $pairs) { $out = $out.Replace($p[0], $p[1]) }
if ($out.Contains('{{')) {
    $idx = $out.IndexOf('{{')
    $snippet = $out.Substring($idx, [Math]::Min(40, $out.Length - $idx))
    throw "Unreplaced placeholder in release notes near: $snippet"
}
$out = [regex]::Replace($out, '\n{3,}', "`n`n").TrimEnd() + "`n"

Write-Text $outPath $out
Write-Text $titlePath ($title + "`n")

Write-Host "Release notes : $outPath" -ForegroundColor Green
Write-Host "Release title : $title" -ForegroundColor Green
foreach ($n in $required) {
    Write-Host ('  {0}  ({1})' -f $n, (Format-Size (Get-Item -LiteralPath (Join-Path $dist $n)).Length))
}
Write-Host "Checksums     : $(Join-Path $dist 'SHA256SUMS.txt')"
