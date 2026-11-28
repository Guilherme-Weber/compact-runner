<#
.SYNOPSIS
    Roda os alvos do cargo-fuzz (fuzz/) por um tempo fixo cada, com AddressSanitizer.

.DESCRIPTION
    Coloca no PATH o runtime do ASan do MSVC (clang_rt.asan_dynamic-x86_64.dll, achado pelo
    vswhere) e roda `cargo fuzz run` em cada alvo com o corpus de trabalho (fuzz/corpus/<alvo>,
    fora do git) e as sementes versionadas (fuzz/seeds/<alvo>). O toolchain nightly vem do
    fuzz/rust-toolchain.toml. Não precisa de elevação.

    Uma falha deixa a entrada em fuzz/artifacts/<alvo>/ e o script termina com erro. Para
    transformar a falha em regressão, copie o arquivo para fuzz/seeds/<alvo>/ (o `cargo test`
    passa por todas as sementes).

.EXAMPLE
    .\scripts\fuzz.ps1                       # todos os alvos, 60 s cada
    .\scripts\fuzz.ps1 -Seconds 600 -Target compact_output
    .\scripts\fuzz.ps1 -Minimize             # reduz o corpus de trabalho ao final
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
if (-not (Test-Path $vswhere)) { throw 'vswhere.exe não encontrado (instale o Visual Studio Build Tools)' }
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$asan = Get-ChildItem (Join-Path $vs 'VC\Tools\MSVC\*\bin\Hostx64\x64\clang_rt.asan_dynamic-x86_64.dll') -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1
if (-not $asan) { throw 'Runtime do AddressSanitizer do MSVC não encontrado' }
$env:PATH = "$($asan.DirectoryName);$env:PATH"

Push-Location $fuzzDir
try {
    if (-not $Target) {
        $Target = cargo fuzz list
        if ($LASTEXITCODE -ne 0) { throw 'cargo fuzz list falhou (cargo install cargo-fuzz)' }
    }
    foreach ($t in $Target) {
        $corpus = Join-Path 'corpus' $t
        New-Item -ItemType Directory -Force $corpus | Out-Null
        Write-Host "== $t ($Seconds s)"
        cargo fuzz run -O $t $corpus (Join-Path 'seeds' $t) -- "-max_total_time=$Seconds" -print_final_stats=1
        if ($LASTEXITCODE -ne 0) { throw "falha no alvo ${t}: entrada em fuzz\artifacts\$t\" }
        if ($Minimize) {
            cargo fuzz cmin -O $t $corpus
            if ($LASTEXITCODE -ne 0) { throw "cargo fuzz cmin falhou em ${t}" }
        }
    }
} finally {
    Pop-Location
}
