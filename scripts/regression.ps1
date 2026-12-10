<#
.SYNOPSIS
    Compara o comportamento do código atual com o de uma versão publicada (análise de regressão).

.DESCRIPTION
    Monta dois executáveis de teste em uma pasta temporária, um para a versão de referência (tag,
    via `git worktree`) e outro para a árvore atual. Os dois chamam `compact_runner::run()` sem o
    manifesto UAC do binário publicado. Os mesmos casos rodam nos dois, e as saídas são comparadas:
      - dry-run com o compact-runner.toml informado (planejamento, exclusões, junctions, espaço);
      - `--init-config` (TOML padrão gerado);
      - compactação LZX real de dados de teste gerados na hora (texto, binário aleatório e log
        repetitivo em subpasta), com o relatório exportado em JSON.

    Horários, durações, espaço livre e caminhos são normalizados antes da comparação. A pasta de
    trabalho e o worktree são apagados no fim (use -Keep para inspecionar). Não precisa de elevação
    e não toca em arquivos fora da pasta temporária.

.EXAMPLE
    .\scripts\regression.ps1                    # contra a tag mais recente que não é o HEAD
    .\scripts\regression.ps1 -Baseline v0.1.3 -Keep
#>
#Requires -Version 7.0
[CmdletBinding()]
param(
    [string]$Baseline,
    [string]$Config,
    [switch]$Keep
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $Config) { $Config = Join-Path $root 'compact-runner.toml' }
$Config = (Resolve-Path $Config).Path

if (-not $Baseline) {
    $head = git -C $root rev-parse HEAD
    $Baseline = git -C $root tag --list 'v*' --sort=-version:refname |
        Where-Object { (git -C $root rev-list -n 1 $_) -ne $head } | Select-Object -First 1
    if (-not $Baseline) { throw 'nenhuma tag v* anterior ao HEAD' }
}
$toolchain = (Select-String -Path (Join-Path $root 'rust-toolchain.toml') -Pattern '^channel\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value

$work = Join-Path ([IO.Path]::GetTempPath()) "compact-runner-regression-$PID"
$baseTree = Join-Path $work 'baseline-src'
New-Item -ItemType Directory -Force $work | Out-Null
Write-Host "Referência: $Baseline | atual: $(git -C $root rev-parse --short HEAD) (árvore de trabalho) | toolchain $toolchain"

function New-Harness([string]$Name, [string]$Source) {
    $dir = Join-Path $work $Name
    New-Item -ItemType Directory -Force (Join-Path $dir 'src') | Out-Null
    $src = $Source -replace '\\', '/'
    @"
[package]
name = "$Name"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
compact-runner = { path = "$src" }
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }

[workspace]
"@ | Set-Content -Encoding utf8NoBOM (Join-Path $dir 'Cargo.toml')
    @'
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    match compact_runner::run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
'@ | Set-Content -Encoding utf8NoBOM (Join-Path $dir 'src\main.rs')
    Copy-Item (Join-Path $Source 'Cargo.lock') $dir
    Push-Location $dir
    try {
        cargo "+$toolchain" build --quiet
        if ($LASTEXITCODE -ne 0) { throw "build do harness $Name falhou" }
    } finally { Pop-Location }
    Join-Path $dir "target\debug\$Name.exe"
}

function New-TestData([string]$Dir) {
    $rng = [Random]::new(7)
    foreach ($sub in 'Texto', 'Binario', 'Misto\interna') {
        New-Item -ItemType Directory -Force (Join-Path $Dir $sub) | Out-Null
    }
    $words = 0..299 | ForEach-Object { "palavra$_" }
    for ($i = 0; $i -lt 10; $i++) {
        $text = (1..40000 | ForEach-Object { $words[$rng.Next($words.Count)] }) -join ' '
        [IO.File]::WriteAllText((Join-Path $Dir "Texto\t$i.txt"), $text)
        $bytes = [byte[]]::new(200000); $rng.NextBytes($bytes)
        [IO.File]::WriteAllBytes((Join-Path $Dir "Binario\b$i.bin"), $bytes)
        [IO.File]::WriteAllText((Join-Path $Dir "Misto\interna\m$i.log"), "linha de log repetida`n" * 20000)
    }
}

function Get-NormalizedText([string]$Path, [string]$DataDir) {
    (Get-Content -LiteralPath $Path) | ForEach-Object {
        $_ -replace '\[\d{2}:\d{2}:\d{2}\]', '[T]' `
           -replace '\(livre [^)]*\)', '(livre X)' `
           -replace [regex]::Escape($DataDir), '<dados>' `
           -replace [regex]::Escape($Config), '<config>'
    }
}

function Get-NormalizedReport([string]$Path) {
    $volatile = 'started_at', 'finished_at', 'total_duration_secs', 'duration_secs', 'path', 'label',
        'drive_label', 'initial_space', 'final_space', 'volume_free_delta_bytes'
    function Strip($node) {
        if ($node -is [System.Collections.IDictionary]) {
            $out = [ordered]@{}
            foreach ($k in $node.Keys) { if ($k -notin $volatile) { $out[$k] = Strip $node[$k] } }
            return $out
        }
        if ($node -is [System.Collections.IList]) { return , @($node | ForEach-Object { Strip $_ }) }
        $node
    }
    Strip (Get-Content -Raw -LiteralPath $Path | ConvertFrom-Json -AsHashtable) | ConvertTo-Json -Depth 20
}

$failures = 0
function Compare-Case([string]$Case, [string[]]$Old, [string[]]$New) {
    $diff = Compare-Object $Old $New
    if ($diff) {
        $script:failures++
        Write-Host "DIFERENTE  $Case" -ForegroundColor Red
        $diff | ForEach-Object { Write-Host ("  {0} {1}" -f ($_.SideIndicator -eq '<=' ? $Baseline : 'atual'), $_.InputObject) }
    } else {
        Write-Host "igual      $Case" -ForegroundColor Green
    }
}

try {
    git -C $root worktree add --quiet --detach $baseTree $Baseline
    if ($LASTEXITCODE -ne 0) { throw "git worktree add $Baseline falhou" }

    $exe = @{ old = New-Harness 'regression_old' $baseTree; new = New-Harness 'regression_new' $root }
    $common = '--no-tui', '--no-update', '--allow-non-admin'

    $results = @{}
    foreach ($side in 'old', 'new') {
        $out = Join-Path $work $side
        $data = Join-Path $out 'dados'
        New-Item -ItemType Directory -Force $out | Out-Null
        New-TestData $data

        & $exe[$side] --config $Config --dry-run @common *> (Join-Path $out 'dry.txt')
        $dryExit = $LASTEXITCODE
        & $exe[$side] --init-config --config (Join-Path $out 'init.toml') *> $null
        & $exe[$side] --target-dir $data --algorithm lzx --export (Join-Path $out 'report.json') @common *> (Join-Path $out 'run.txt')
        $runExit = $LASTEXITCODE

        $results[$side] = @{
            exit = @("dry-run: $dryExit", "compactação: $runExit")
            dry  = Get-NormalizedText (Join-Path $out 'dry.txt') $data
            init = Get-Content (Join-Path $out 'init.toml')
            json = (Get-NormalizedReport (Join-Path $out 'report.json')) -split "`n"
        }
    }

    Compare-Case 'códigos de saída' $results.old.exit $results.new.exit
    Compare-Case 'dry-run com a configuração' $results.old.dry $results.new.dry
    Compare-Case '--init-config' $results.old.init $results.new.init
    Compare-Case 'compactação LZX (relatório JSON)' $results.old.json $results.new.json
} finally {
    git -C $root worktree remove --force $baseTree 2>$null
    if ($Keep) { Write-Host "Pasta mantida: $work" } else { Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue }
}

if ($failures) { throw "$failures caso(s) com diferença em relação a $Baseline" }
Write-Host "Sem regressões em relação a $Baseline."
