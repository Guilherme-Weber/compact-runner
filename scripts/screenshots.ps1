<#
.SYNOPSIS
    Regenerates the documentation screenshots (docs/images/run.png, menu.png and their .pt-BR
    variants) from the UI test fixtures.

.DESCRIPTION
    1. Runs the ignored `documentation_screenshot_*` tests, which draw the run screen and the start
       menu (in English and in pt-BR) on a test terminal and write the HTML (Cascadia Mono,
       default theme) to a temporary folder.
    2. Opens each HTML in headless Chrome (or Edge) at 2x DPI and saves the PNG to docs/images.

    Shows nothing from this machine: folders, sizes and progress are the test fixtures.

.PARAMETER Browser
    Browser path. Default: Chrome, else Edge.
#>
#Requires -Version 7.0
[CmdletBinding()]
param(
    [string]$Browser
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'docs\images'
$work = Join-Path ([System.IO.Path]::GetTempPath()) "compact-runner-shots-$PID"
$profileDir = Join-Path $work 'browser-profile'
New-Item -ItemType Directory -Force $work, $out | Out-Null

if (-not $Browser) {
    $Browser = @(
        "$env:ProgramFiles\Google\Chrome\Application\chrome.exe",
        "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $Browser -or -not (Test-Path $Browser)) { throw 'Chrome or Edge not found (use -Browser).' }
if (-not (Test-Path "$env:WINDIR\Fonts\CascadiaMono.ttf")) {
    Write-Warning 'Cascadia Mono is not installed: the screenshots will use another monospace font.'
}

Push-Location $root
try {
    $env:COMPACT_RUNNER_SHOTS_DIR = $work
    # NO_COLOR would make the screenshots monochrome.
    $noColor = $env:NO_COLOR
    Remove-Item Env:NO_COLOR -ErrorAction SilentlyContinue
    cargo test --locked --lib -- --ignored documentation_screenshot --test-threads=1 | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'the documentation_screenshot_* tests failed' }
} finally {
    Remove-Item Env:COMPACT_RUNNER_SHOTS_DIR -ErrorAction SilentlyContinue
    if ($noColor) { $env:NO_COLOR = $noColor }
    Pop-Location
}

foreach ($name in 'run', 'menu', 'run.pt-BR', 'menu.pt-BR') {
    $html = Join-Path $work "$name.html"
    $size = (Get-Content (Join-Path $work "$name.size") -Raw).Trim()
    $png = Join-Path $out "$name.png"
    # The old PNG is deleted first, so a failed capture cannot pass for the old one. One profile
    # per capture (the browser would hand the call to an open instance of the same profile).
    Remove-Item $png -ErrorAction SilentlyContinue
    $browserArgs = @(
        '--headless=new', '--disable-gpu', '--hide-scrollbars', '--force-device-scale-factor=2',
        "--user-data-dir=$profileDir-$name", "--window-size=$size", "--screenshot=$png",
        ([System.Uri]$html).AbsoluteUri
    )
    Start-Process -FilePath $Browser -ArgumentList $browserArgs -Wait -WindowStyle Hidden
    if (-not (Test-Path $png)) { throw "screenshot not generated: $png" }
    Write-Host "$name.png ($size CSS px, 2x)"
}

Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
