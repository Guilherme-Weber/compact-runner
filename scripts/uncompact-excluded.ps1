# Uncompresses every folder listed in `excludes` in `compact-runner.toml`
# (Windows folders, temporary folders and per-drive exclusions), so the actual state
# on disk follows the current configuration exactly.
#
# Needs PowerShell as Administrator to uncompress protected folders (e.g. C:\Windows).
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts/uncompact-excluded.ps1 -DryRun
#   powershell -ExecutionPolicy Bypass -File scripts/uncompact-excluded.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/uncompact-excluded.ps1 -Drive C
#   powershell -ExecutionPolicy Bypass -File scripts/uncompact-excluded.ps1 -IncludeNtfs

param(
    [string]$ConfigPath = "",
    [string[]]$Drive = @(),
    [switch]$DryRun,
    [switch]$IncludeNtfs,
    [switch]$SkipCompactOsCheck
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($ConfigPath)) {
    $ConfigPath = Join-Path $root 'compact-runner.toml'
}

if (-not (Test-Path -LiteralPath $ConfigPath)) {
    throw "Configuration file not found: $ConfigPath"
}

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)
if (-not $isAdmin -and -not $DryRun) {
    throw "Run this script in PowerShell as Administrator (or use -DryRun to only simulate)."
}

# Lightweight parser of [[drives]] (letter + excludes = [...]) in compact-runner.toml
function Read-DriveExcludesFromToml {
    param([string]$Path)

    $lines = Get-Content -LiteralPath $Path -Encoding UTF8
    $drives = @()
    $current = $null
    $inExcludes = $false

    foreach ($rawLine in $lines) {
        $line = ($rawLine -replace '#.*$', '').Trim()
        if ([string]::IsNullOrWhiteSpace($line)) { continue }

        if ($line -eq '[[drives]]') {
            if ($null -ne $current) { $drives += $current }
            $current = [PSCustomObject]@{
                Letter   = ''
                Excludes = New-Object System.Collections.Generic.List[string]
            }
            $inExcludes = $false
            continue
        }

        if ($line -match '^\[\[') {
            if ($null -ne $current) { $drives += $current; $current = $null }
            $inExcludes = $false
            continue
        }

        if ($null -eq $current) { continue }

        if ($line -match '^letter\s*=\s*"([^"]+)"') {
            $current.Letter = $Matches[1].Trim().TrimEnd(':', '\', '/').ToUpperInvariant()
            continue
        }

        if ($line -match '^excludes\s*=\s*\[(.*)$') {
            $rest = $Matches[1]
            foreach ($m in [regex]::Matches($rest, '"([^"]+)"')) {
                $val = $m.Groups[1].Value -replace '\\\\', '\'
                $current.Excludes.Add($val)
            }
            if ($rest -notmatch '\]') { $inExcludes = $true }
            continue
        }

        if ($inExcludes) {
            foreach ($m in [regex]::Matches($line, '"([^"]+)"')) {
                $val = $m.Groups[1].Value -replace '\\\\', '\'
                $current.Excludes.Add($val)
            }
            if ($line -match '\]') { $inExcludes = $false }
        }
    }

    if ($null -ne $current) { $drives += $current }
    return $drives
}

$filterSet = @{}
foreach ($d in $Drive) {
    $norm = $d.Trim().TrimEnd(':', '\', '/').ToUpperInvariant()
    if ($norm) { $filterSet[$norm] = $true }
}

$configured = Read-DriveExcludesFromToml -Path $ConfigPath
$targets = New-Object System.Collections.Generic.List[object]

foreach ($drv in $configured) {
    if ([string]::IsNullOrWhiteSpace($drv.Letter)) { continue }
    if ($filterSet.Count -gt 0 -and -not $filterSet.ContainsKey($drv.Letter)) { continue }

    $driveRoot = "$($drv.Letter):\"
    if (-not (Test-Path -LiteralPath $driveRoot)) {
        Write-Host "[WARNING] Drive $driveRoot is not mounted - skipped." -ForegroundColor Yellow
        continue
    }

    foreach ($entry in $drv.Excludes) {
        $fullPath = if ($entry -match '^[A-Za-z]:\\') { $entry } else { Join-Path $driveRoot $entry }
        # Only folders inside this drive: `.`, `..`, `...` or an empty path would open its root.
        $parts = @($fullPath.Substring(2) -split '[\\/]' | Where-Object { $_.Trim() })
        if ($fullPath -notlike "$driveRoot*" -or $parts.Count -eq 0 -or ($parts -match '^[.\s]+$|:')) {
            Write-Host "[SKIP] Not a folder inside ${driveRoot}: $entry" -ForegroundColor DarkGray
            continue
        }
        if (-not (Test-Path -LiteralPath $fullPath -PathType Container)) {
            continue
        }

        $item = Get-Item -LiteralPath $fullPath -Force -ErrorAction SilentlyContinue
        if ($null -eq $item) { continue }
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            Write-Host "[SKIP] Junction/symlink skipped: $fullPath" -ForegroundColor DarkGray
            continue
        }

        $targets.Add([PSCustomObject]@{
            Drive = $drv.Letter
            Path  = $fullPath
        })
    }
}

Write-Host "================================================================================" -ForegroundColor Cyan
Write-Host " uncompact-excluded - following: $ConfigPath" -ForegroundColor Cyan
Write-Host " Admin: $(if ($isAdmin) { 'Yes' } else { 'No' })  |  Mode: $(if ($DryRun) { 'DRY-RUN' } else { 'REAL RUN' })  |  Folders found: $($targets.Count)"
Write-Host "================================================================================" -ForegroundColor Cyan

if ($targets.Count -eq 0) {
    Write-Host "No existing excluded folder found to uncompress."
    exit 0
}

if ($DryRun) {
    $idx = 1
    foreach ($t in $targets) {
        Write-Host ("  {0,2}. (cd `"{1}`") compact /U /S /A /I /Q /EXE" -f $idx, $t.Path)
        if ($IncludeNtfs) {
            Write-Host ("      (cd `"{0}`") compact /U /S /A /I /Q" -f $t.Path) -ForegroundColor DarkGray
        }
        $idx++
    }
    Write-Host "`nNothing changed (-DryRun). Remove -DryRun to uncompress." -ForegroundColor Yellow
    exit 0
}

# If C:\Windows is excluded, make sure CompactOS is off too
if (-not $SkipCompactOsCheck) {
    $hasWindows = $targets | Where-Object { $_.Path -ieq 'C:\Windows' }
    if ($hasWindows) {
        Write-Host "`n[CompactOS] Checking the CompactOS state..." -ForegroundColor Cyan
        $queryOut = (compact /CompactOS:query 2>&1) -join "`n"
        if ($queryOut -match 'is in the Compact state') {
            Write-Host "[CompactOS] Turning CompactOS off (compact /CompactOS:never)..." -ForegroundColor Yellow
            compact /CompactOS:never
        } else {
            Write-Host "[CompactOS] Already off." -ForegroundColor Green
        }
    }
}

$sw = [System.Diagnostics.Stopwatch]::StartNew()
$done = 0

foreach ($t in $targets) {
    $done++
    Write-Host ("`n[{0}/{1}] Uncompressing (/EXE): {2}" -f $done, $targets.Count, $t.Path) -ForegroundColor Cyan
    Push-Location -LiteralPath $t.Path
    try {
        # /Q prints only the final summary (much faster and cleaner in the terminal)
        compact /U /S /A /I /Q /EXE
        if ($IncludeNtfs) {
            Write-Host "    Uncompressing (default NTFS)..." -ForegroundColor DarkGray
            compact /U /S /A /I /Q
        }
    } finally {
        Pop-Location
    }
}

$sw.Stop()
Write-Host "`n================================================================================" -ForegroundColor Green
Write-Host (" Done: {0} folder(s) processed in {1:hh\:mm\:ss}." -f $done, $sw.Elapsed) -ForegroundColor Green
Write-Host "================================================================================" -ForegroundColor Green
