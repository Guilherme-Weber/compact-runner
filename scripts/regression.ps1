<#
.SYNOPSIS
    Compares the behavior of the current code with a published version (regression check).

.DESCRIPTION
    Builds two test executables in a temporary folder, one for the baseline version (a tag, through
    `git worktree`) and one for the current tree. Both call `compact_runner::run()` without the UAC
    manifest of the published binary. The same cases run on both and the outputs are compared:
      - dry run with the given compact-runner.toml (planning, exclusions, junctions, space);
      - `--init-config` (generated default TOML);
      - a real LZX compression of test data generated on the spot (text, random binary and a
        repetitive log in a subfolder), with the report exported as JSON.

    Times, durations, free space and paths are normalized before comparing. The working folder and
    the worktree are deleted at the end (use -Keep to inspect them). No elevation needed, and no
    file outside the temporary folder is touched.

.EXAMPLE
    .\scripts\regression.ps1                    # against the latest tag that is not HEAD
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
    if (-not $Baseline) { throw 'no v* tag before HEAD' }
}
$toolchain = (Select-String -Path (Join-Path $root 'rust-toolchain.toml') -Pattern '^channel\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value

$work = Join-Path ([IO.Path]::GetTempPath()) "compact-runner-regression-$PID"
$baseTree = Join-Path $work 'baseline-src'
New-Item -ItemType Directory -Force $work | Out-Null
Write-Host "Baseline: $Baseline | current: $(git -C $root rev-parse --short HEAD) (working tree) | toolchain $toolchain"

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
        if ($LASTEXITCODE -ne 0) { throw "harness build $Name failed" }
    } finally { Pop-Location }
    Join-Path $dir "target\debug\$Name.exe"
}

function New-TestData([string]$Dir) {
    $rng = [Random]::new(7)
    foreach ($sub in 'Text', 'Binary', 'Mixed\inner') {
        New-Item -ItemType Directory -Force (Join-Path $Dir $sub) | Out-Null
    }
    $words = 0..299 | ForEach-Object { "word$_" }
    for ($i = 0; $i -lt 10; $i++) {
        $text = (1..40000 | ForEach-Object { $words[$rng.Next($words.Count)] }) -join ' '
        [IO.File]::WriteAllText((Join-Path $Dir "Text\t$i.txt"), $text)
        $bytes = [byte[]]::new(200000); $rng.NextBytes($bytes)
        [IO.File]::WriteAllBytes((Join-Path $Dir "Binary\b$i.bin"), $bytes)
        [IO.File]::WriteAllText((Join-Path $Dir "Mixed\inner\m$i.log"), "repeated log line`n" * 20000)
    }
}

function Get-NormalizedText([string]$Path, [string]$DataDir) {
    (Get-Content -LiteralPath $Path) | ForEach-Object {
        $_ -replace '\[\d{2}:\d{2}:\d{2}\]', '[T]' `
           -replace '\((free|livre) [^)]*\)', '(free X)' `
           -replace [regex]::Escape($DataDir), '<data>' `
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
        Write-Host "DIFFERENT  $Case" -ForegroundColor Red
        $diff | ForEach-Object { Write-Host ("  {0} {1}" -f ($_.SideIndicator -eq '<=' ? $Baseline : 'current'), $_.InputObject) }
    } else {
        Write-Host "same       $Case" -ForegroundColor Green
    }
}

try {
    git -C $root worktree add --quiet --detach $baseTree $Baseline
    if ($LASTEXITCODE -ne 0) { throw "git worktree add $Baseline failed" }

    $exe = @{ old = New-Harness 'regression_old' $baseTree; new = New-Harness 'regression_new' $root }
    $common = '--no-tui', '--no-update', '--allow-non-admin'

    $results = @{}
    foreach ($side in 'old', 'new') {
        $out = Join-Path $work $side
        $data = Join-Path $out 'data'
        New-Item -ItemType Directory -Force $out | Out-Null
        New-TestData $data

        & $exe[$side] --config $Config --dry-run @common *> (Join-Path $out 'dry.txt')
        $dryExit = $LASTEXITCODE
        & $exe[$side] --init-config --config (Join-Path $out 'init.toml') *> $null
        & $exe[$side] --target-dir $data --algorithm lzx --export (Join-Path $out 'report.json') @common *> (Join-Path $out 'run.txt')
        $runExit = $LASTEXITCODE

        $results[$side] = @{
            exit = @("dry run: $dryExit", "compression: $runExit")
            dry  = Get-NormalizedText (Join-Path $out 'dry.txt') $data
            init = Get-Content (Join-Path $out 'init.toml')
            json = (Get-NormalizedReport (Join-Path $out 'report.json')) -split "`n"
        }
    }

    Compare-Case 'exit codes' $results.old.exit $results.new.exit
    Compare-Case 'dry run with the configuration' $results.old.dry $results.new.dry
    Compare-Case '--init-config' $results.old.init $results.new.init
    Compare-Case 'LZX compression (JSON report)' $results.old.json $results.new.json
} finally {
    git -C $root worktree remove --force $baseTree 2>$null
    if ($Keep) { Write-Host "Folder kept: $work" } else { Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue }
}

if ($failures) { throw "$failures case(s) differ from $Baseline" }
Write-Host "No regressions compared with $Baseline."
