<#
.SYNOPSIS
    Builds the portable release binary and packages the deterministic ZIP with its SHA-256.

.DESCRIPTION
    Builds `compact-runner.exe` in release with the static CRT and `--remap-path-prefix` (no local
    paths leak), checks the UAC `requireAdministrator` manifest, the absence of `vcruntime140.dll`
    and the `--version` output, copies `compact-runner.exe` to the root and writes:
      - dist\compact-runner-<version>-win64.zip (with the portable Windows Terminal in terminal\,
        taken from the official Microsoft ZIP, pinned by SHA-256 in src/terminal.rs)
      - dist\compact-runner-<version>-win64.zip.sha256
      - dist\notes.md (taken from the matching CHANGELOG.md section, with a link to
        CHANGELOG.pt-BR.md; both changelogs must have the section)

.EXAMPLE
    .\scripts\package.ps1
    .\scripts\package.ps1 -RequireNotes
#>
#Requires -Version 7.0
# Windows PowerShell 5.1 reads the .ps1 and writes notes.md as ANSI: non-ASCII text breaks.
[CmdletBinding()]
param(
    [switch]$NoBuild,
    [switch]$RequireNotes
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw 'version not found in Cargo.toml' }

$profileDir = [Environment]::GetFolderPath('UserProfile')
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $profileDir '.cargo' }

if (-not $NoBuild) {
    $r1 = "--remap-path-prefix=$profileDir=~"
    $r2 = "--remap-path-prefix=$cargoHome=cargo"
    $r3 = "--remap-path-prefix=$root=compact-runner"
    # --config adds to the rustflags in .cargo/config.toml (+crt-static) without replacing them.
    cargo build --release --locked --config "target.x86_64-pc-windows-msvc.rustflags=['$r1','$r2','$r3']"
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release --locked failed' }
}

$exePath = Join-Path $root 'target\release\compact-runner.exe'
if (-not (Test-Path $exePath)) { throw "Binary not found at $exePath" }

# Privacy, static CRT and UAC manifest checks
$exeText = [System.Text.Encoding]::GetEncoding(28591).GetString([System.IO.File]::ReadAllBytes($exePath))
foreach ($private in @($profileDir, $cargoHome, $root)) {
    if (-not $private) { continue }
    $found = [regex]::Matches($exeText, [regex]::Escape($private), 'IgnoreCase').Count
    if ($found -gt 0) { throw "The executable still references $private ($found time(s))" }
}
if ($exeText -match '(?i)vcruntime140\.dll') {
    throw 'The executable depends on vcruntime140.dll (missing +crt-static?)'
}
if ($exeText -notmatch 'requireAdministrator') {
    throw 'UAC requireAdministrator manifest not found in the executable'
}

# --version needs no elevation: RunAsInvoker avoids the UAC prompt in regular terminals.
$savedCompat = $env:__COMPAT_LAYER
$env:__COMPAT_LAYER = 'RunAsInvoker'
try {
    $reported = (& $exePath --version).Trim()
} finally {
    if ($null -eq $savedCompat) {
        Remove-Item Env:__COMPAT_LAYER -ErrorAction SilentlyContinue
    } else {
        $env:__COMPAT_LAYER = $savedCompat
    }
}
if ($reported -ne "compact-runner $version") {
    throw "The executable reported '$reported', but Cargo.toml says '$version'"
}

# Copies the finished .exe to the project root (git-ignored through *.exe)
$rootExe = Join-Path $root 'compact-runner.exe'
Copy-Item $exePath $rootExe -Force

# Packages the deterministic portable version in dist/
$name = "compact-runner-$version-win64"
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name
$zip = Join-Path $dist "$name.zip"

Remove-Item $stage, $zip, "$zip.sha256" -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $exePath $stage
Copy-Item (Join-Path $root 'compact-runner.toml') $stage
Copy-Item (Join-Path $root 'LICENSE') $stage
Copy-Item (Join-Path $root 'README.md') $stage
Copy-Item (Join-Path $root 'README.pt-BR.md') $stage
Copy-Item (Join-Path $root 'CHANGELOG.md') $stage
Copy-Item (Join-Path $root 'CHANGELOG.pt-BR.md') $stage
Copy-Item (Join-Path $root 'SECURITY.md') $stage

# Portable Windows Terminal (ADR 0009). src/terminal.rs holds the version, the hash and the files.
$termRs = Get-Content (Join-Path $root 'src\terminal.rs') -Raw
function Get-RustMatch([string]$Name, [string]$Pattern) {
    $m = [regex]::Match($termRs, "(?s)const $Name\s*:\s*$Pattern;")
    if (-not $m.Success) { throw "src/terminal.rs has no const $Name" }
    $m.Groups[1].Value
}
$wtVersion = Get-RustMatch 'WT_VERSION' '&str\s*=\s*"([^"]+)"'
$wtSha256 = Get-RustMatch 'WT_ZIP_SHA256' '&str\s*=\s*"([^"]+)"'
$wtFiles = [regex]::Matches((Get-RustMatch 'WT_ZIP_ALLOWLIST' '&\[&str\]\s*=\s*&\[(.*?)\]'), '"([^"]+)"') |
    ForEach-Object { $_.Groups[1].Value }

$wtCache = Join-Path $root 'target\wt-cache'
$wtName = "Microsoft.WindowsTerminal_${wtVersion}_x64.zip"
$wtZip = Join-Path $wtCache $wtName
if (-not (Test-Path $wtZip)) {
    New-Item -ItemType Directory -Force $wtCache | Out-Null
    Invoke-WebRequest "https://github.com/microsoft/terminal/releases/download/v$wtVersion/$wtName" -OutFile $wtZip
}
$wtHash = (Get-FileHash $wtZip -Algorithm SHA256).Hash.ToLowerInvariant()
if ($wtHash -ne $wtSha256) { throw "$wtName has SHA-256 $wtHash (expected $wtSha256)" }

$wtTmp = Join-Path $dist "wt-$PID"
$wtStage = Join-Path $stage 'terminal'
try {
    Expand-Archive $wtZip $wtTmp -Force
    $wtRoot = (Get-ChildItem $wtTmp -Directory | Select-Object -First 1).FullName
    foreach ($rel in $wtFiles) {
        $from = Join-Path $wtRoot $rel
        if ($rel -match '\.(exe|dll)$') {
            $sig = Get-AuthenticodeSignature -LiteralPath $from
            if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notlike '*CN=Microsoft Corporation*') {
                throw "Authenticode check failed for ${rel}: $($sig.Status)"
            }
        }
        $to = Join-Path $wtStage $rel
        New-Item -ItemType Directory -Force (Split-Path -Parent $to) | Out-Null
        Copy-Item -LiteralPath $from $to
    }
} finally {
    Remove-Item $wtTmp -Recurse -Force -ErrorAction SilentlyContinue
}
[IO.File]::WriteAllText((Join-Path $wtStage '.portable'), '')
[IO.File]::WriteAllText((Join-Path $wtStage 'VERSION'), "$wtVersion`n")

$gitTs = $null
try {
    $rawTs = (git log -1 --format=%ct 2>$null)
    if ($LASTEXITCODE -eq 0 -and $rawTs -match '^\d+$') { $gitTs = [long]$rawTs }
} catch {}
$stamp = if ($gitTs) {
    [DateTimeOffset]::FromUnixTimeSeconds($gitTs)
} else {
    [DateTimeOffset]::new(2026, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
}

Add-Type -AssemblyName System.IO.Compression
$fs = [IO.File]::Open($zip, [IO.FileMode]::CreateNew)
try {
    $archive = [IO.Compression.ZipArchive]::new($fs, [IO.Compression.ZipArchiveMode]::Create)
    $files = [IO.FileInfo[]](Get-ChildItem $stage -Recurse -File)
    $keys = [string[]]($files | ForEach-Object { $_.FullName.Substring($stage.Length + 1).Replace('\', '/') })
    [Array]::Sort($keys, $files, [StringComparer]::Ordinal)
    foreach ($f in $files) {
        $rel = "$name/" + $f.FullName.Substring($stage.Length + 1).Replace('\', '/')
        $entry = $archive.CreateEntry($rel, [IO.Compression.CompressionLevel]::Optimal)
        $entry.LastWriteTime = $stamp
        $out = $entry.Open()
        try {
            $in = [IO.File]::OpenRead($f.FullName)
            try { $in.CopyTo($out) } finally { $in.Dispose() }
        } finally { $out.Dispose() }
    }
    $archive.Dispose()
} finally { $fs.Dispose() }

$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
[IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n")

# Release notes: the "## [<version>]" section of CHANGELOG.md. CHANGELOG.pt-BR.md must have the
# same section, so the Portuguese history never falls behind.
function Get-ChangelogSection([string]$File) {
    [regex]::Match(
        (Get-Content (Join-Path $root $File) -Raw),
        "(?ms)^## \[$([regex]::Escape($version))\][^\n]*\n(.*?)(?=^## \[|\z)"
    )
}
$notes = Join-Path $dist 'notes.md'
if (Test-Path $notes) { Remove-Item $notes -Force }
$section = Get-ChangelogSection 'CHANGELOG.md'
$missing = @(
    if (-not $section.Success) { 'CHANGELOG.md' }
    if (-not (Get-ChangelogSection 'CHANGELOG.pt-BR.md').Success) { 'CHANGELOG.pt-BR.md' }
)
if (-not $missing) {
    $verify = @"

Notas em português: [CHANGELOG.pt-BR.md](https://github.com/Guilherme-Weber/compact-runner/blob/v$version/CHANGELOG.pt-BR.md).

## Install and verify

Extract ``$name.zip`` to a folder of your choice and run ``.\compact-runner.exe`` (the
executable requests elevation through UAC automatically and reads or creates
``compact-runner.toml`` in the same folder).

The executable has no Authenticode signature: Windows may show the SmartScreen warning
("More info" > "Run anyway") and UAC shows an unknown publisher. Check the integrity of the
download before running it:

``````powershell
(Get-FileHash $name.zip -Algorithm SHA256).Hash   # same as $name.zip.sha256
gh attestation verify $name.zip -R Guilherme-Weber/compact-runner
``````
"@
    [IO.File]::WriteAllText($notes, $section.Groups[1].Value.Trim() + "`n" + $verify)
    Write-Host "Notes: $notes"
} elseif ($RequireNotes) {
    throw "No [$version] section in: $($missing -join ', ')"
} else {
    Write-Warning "No [$version] section in: $($missing -join ', '): no release notes"
}

Remove-Item $stage -Recurse -Force

$exeMb = [math]::Round((Get-Item $rootExe).Length / 1MB, 2)
$zipMb = [math]::Round((Get-Item $zip).Length / 1MB, 2)
Write-Host "Done: $rootExe ($exeMb MB)"
Write-Host "Package: $zip ($zipMb MB)"
Write-Host "SHA256: $hash"
