<#
.SYNOPSIS
    Compila o binario de release portatil e empacota o ZIP deterministico com SHA-256.

.DESCRIPTION
    Compila `compact-runner.exe` em release com CRT estatico e `--remap-path-prefix` (sem vazar
    caminhos locais), valida o manifesto UAC `requireAdministrator`, ausencia de `vcruntime140.dll`
    e saida de `--version`, copia `compact-runner.exe` para a raiz e gera:
      - dist\compact-runner-<versao>-win64.zip
      - dist\compact-runner-<versao>-win64.zip.sha256
      - dist\notes.md (extraido da secao correspondente do CHANGELOG.md)

.EXAMPLE
    .\scripts\package.ps1
    .\scripts\package.ps1 -RequireNotes
#>
#Requires -Version 7.0
# Windows PowerShell 5.1 le o .ps1 e grava o notes.md em ANSI: acentos do CHANGELOG quebram.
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
if (-not $version) { throw 'versao nao encontrada no Cargo.toml' }

$profileDir = [Environment]::GetFolderPath('UserProfile')
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $profileDir '.cargo' }

if (-not $NoBuild) {
    $r1 = "--remap-path-prefix=$profileDir=~"
    $r2 = "--remap-path-prefix=$cargoHome=cargo"
    $r3 = "--remap-path-prefix=$root=compact-runner"
    # --config soma ao rustflags de .cargo/config.toml (+crt-static), sem substitui-lo.
    cargo build --release --locked --config "target.x86_64-pc-windows-msvc.rustflags=['$r1','$r2','$r3']"
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release --locked falhou' }
}

$exePath = Join-Path $root 'target\release\compact-runner.exe'
if (-not (Test-Path $exePath)) { throw "Binario nao encontrado em $exePath" }

# Checagens de privacidade, CRT estatico e manifesto UAC
$exeText = [System.Text.Encoding]::GetEncoding(28591).GetString([System.IO.File]::ReadAllBytes($exePath))
foreach ($private in @($profileDir, $cargoHome, $root)) {
    if (-not $private) { continue }
    $found = [regex]::Matches($exeText, [regex]::Escape($private), 'IgnoreCase').Count
    if ($found -gt 0) { throw "O executavel ainda referencia $private ($found vez(es))" }
}
if ($exeText -match '(?i)vcruntime140\.dll') {
    throw 'O executavel depende de vcruntime140.dll (sem +crt-static?)'
}
if ($exeText -notmatch 'requireAdministrator') {
    throw 'Manifesto UAC requireAdministrator nao encontrado no executavel'
}

# --version nao precisa de elevacao: RunAsInvoker evita prompt do UAC em terminais comuns.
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
    throw "O executavel reportou '$reported', mas o Cargo.toml diz '$version'"
}

# Copia o .exe pronto para a raiz do projeto (git-ignored via *.exe)
$rootExe = Join-Path $root 'compact-runner.exe'
Copy-Item $exePath $rootExe -Force

# Empacota versao portatil deterministica em dist/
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
Copy-Item (Join-Path $root 'SECURITY.md') $stage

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

# Notas da release: secao "## [<versao>]" do CHANGELOG.md
$notes = Join-Path $dist 'notes.md'
if (Test-Path $notes) { Remove-Item $notes -Force }
$section = [regex]::Match(
    (Get-Content (Join-Path $root 'CHANGELOG.md') -Raw),
    "(?ms)^## \[$([regex]::Escape($version))\][^\n]*\n(.*?)(?=^## \[|\z)"
)
if ($section.Success) {
    $verify = @"

## Instalacao e verificacao

Extraia ``$name.zip`` em uma pasta de sua preferencia e execute ``.\compact-runner.exe`` (o
executavel solicita elevacao via UAC automaticamente e le/cria o ``compact-runner.toml`` na
mesma pasta).

O executavel nao possui assinatura Authenticode: o Windows pode exibir o aviso do SmartScreen
("Mais informacoes" > "Executar assim mesmo") e o UAC indica editor desconhecido. Confira a
integridade do download antes de executar:

``````powershell
(Get-FileHash $name.zip -Algorithm SHA256).Hash   # igual ao $name.zip.sha256
gh attestation verify $name.zip -R Guilherme-Weber/compact-runner
``````
"@
    [IO.File]::WriteAllText($notes, $section.Groups[1].Value.Trim() + "`n" + $verify)
    Write-Host "Notas: $notes"
} elseif ($RequireNotes) {
    throw "CHANGELOG.md sem a secao [$version]"
} else {
    Write-Warning "CHANGELOG.md sem a secao [$version]: sem notas da release"
}

Remove-Item $stage -Recurse -Force

$exeMb = [math]::Round((Get-Item $rootExe).Length / 1MB, 2)
$zipMb = [math]::Round((Get-Item $zip).Length / 1MB, 2)
Write-Host "Pronto: $rootExe ($exeMb MB)"
Write-Host "Pacote: $zip ($zipMb MB)"
Write-Host "SHA256: $hash"
