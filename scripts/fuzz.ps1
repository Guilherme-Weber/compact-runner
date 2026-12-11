<#
.SYNOPSIS
    Runs the cargo-fuzz targets (fuzz/) for a fixed time each, with AddressSanitizer.

.DESCRIPTION
    Puts the MSVC ASan runtime (clang_rt.asan_dynamic-x86_64.dll, found through vswhere) on the
    PATH and runs `cargo fuzz run` on each target with the working corpus (fuzz/corpus/<target>,
    outside git) and the versioned seeds (fuzz/seeds/<target>). The nightly toolchain comes from
    fuzz/rust-toolchain.toml. No elevation needed.

    A failure leaves the input in fuzz/artifacts/<target>/ and the script ends with an error. To
    turn the failure into a regression test, copy the file to fuzz/seeds/<target>/ (`cargo test`
    runs every seed).

.EXAMPLE
    .\scripts\fuzz.ps1                       # every target, 60 s each
    .\scripts\fuzz.ps1 -Seconds 600 -Target compact_output
    .\scripts\fuzz.ps1 -Minimize             # shrinks the working corpus at the end
#>
[CmdletBinding()]
param(
    [int]$Seconds = 60,
    [string[]]$Target,
    [switch]$Minimize
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$fuzzDir = Join-Path $root 'fuzz'

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path $vswhere)) { throw 'vswhere.exe not found (install Visual Studio Build Tools)' }
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$asan = Get-ChildItem (Join-Path $vs 'VC\Tools\MSVC\*\bin\Hostx64\x64\clang_rt.asan_dynamic-x86_64.dll') -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1
if (-not $asan) { throw 'MSVC AddressSanitizer runtime not found' }
$env:PATH = "$($asan.DirectoryName);$env:PATH"

Push-Location $fuzzDir
try {
    if (-not $Target) {
        $Target = cargo fuzz list
        if ($LASTEXITCODE -ne 0) { throw 'cargo fuzz list failed (cargo install cargo-fuzz)' }
    }
    foreach ($t in $Target) {
        $corpus = Join-Path 'corpus' $t
        New-Item -ItemType Directory -Force $corpus | Out-Null
        Write-Host "== $t ($Seconds s)"
        cargo fuzz run -O $t $corpus (Join-Path 'seeds' $t) -- "-max_total_time=$Seconds" -print_final_stats=1
        if ($LASTEXITCODE -ne 0) { throw "target ${t} failed: input in fuzz\artifacts\$t\" }
        if ($Minimize) {
            cargo fuzz cmin -O $t $corpus
            if ($LASTEXITCODE -ne 0) { throw "cargo fuzz cmin failed on ${t}" }
        }
    }
} finally {
    Pop-Location
}
