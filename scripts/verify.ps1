#requires -Version 7.0
<#
.SYNOPSIS
  Run the full local verification suite (Windows) - mirrors .github/workflows/ci.yml.

.DESCRIPTION
  Runs, in order:
    1. cargo test  crates/rd-protocol   (protocol vectors)
    2. cargo test  relay                (relay unit + integration tests)
    3. cargo test  agents/pc --lib      (PC agent unit tests; Windows only, -SkipPc)
    4. node --test clients/web/tests    (PWA unit tests)
    5. node clients/ios/scripts/check-static.mjs      (iOS shell static checks)
    6. node agents/android/scripts/check_phone_static.mjs (Android static checks)
    7. cargo build relay (debug) + node tests/e2e/run.mjs (end-to-end; -SkipE2E)
  Prints a summary and exits 1 if any step failed. Android Gradle builds and the
  Xcode build are NOT run here (they need Android SDK / macOS; see
  agents/android/*/README.md and clients/ios/README.md).

.PARAMETER SkipE2E
  Skip step 7 (needs a working relay build).

.PARAMETER SkipPc
  Skip step 3 (non-Windows hosts).

.PARAMETER SkipCargo
  Skip all cargo steps (1, 2, 3, and the relay build of step 7).

.EXAMPLE
  pwsh -File scripts/verify.ps1
  pwsh -File scripts/verify.ps1 -SkipE2E
#>
[CmdletBinding()]
param(
  [switch]$SkipE2E,
  [switch]$SkipPc,
  [switch]$SkipCargo
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot

$cargo = if ($env:CARGO) { $env:CARGO }
  elseif (Test-Path -LiteralPath (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe')) { Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe' }
  else { 'cargo' }

$results = [System.Collections.Generic.List[object]]::new()

function Invoke-Step([string]$name, [scriptblock]$block) {
  Write-Host ''
  Write-Host "=== $name ==="
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  $code = 0
  try {
    & $block
    $code = $LASTEXITCODE
    if ($null -eq $code) { $code = 0 }
  } catch {
    Write-Host "ERROR: $_" -ForegroundColor Red
    $code = 1
  }
  $sw.Stop()
  $results.Add([pscustomobject]@{ Step = $name; Exit = $code; Seconds = [math]::Round($sw.Elapsed.TotalSeconds, 1) })
  if ($code -ne 0) { Write-Host "FAILED: $name (exit $code)" -ForegroundColor Red }
}

Push-Location $repoRoot
try {
  if (-not $SkipCargo) {
    Invoke-Step 'rd-protocol tests' { & $cargo test --manifest-path (Join-Path $repoRoot 'crates\rd-protocol\Cargo.toml') }
    Invoke-Step 'relay tests' { & $cargo test --manifest-path (Join-Path $repoRoot 'relay\Cargo.toml') }
  }
  if (-not $SkipPc -and $IsWindows) {
    Invoke-Step 'pc agent unit tests' { & $cargo test --manifest-path (Join-Path $repoRoot 'agents\pc\Cargo.toml') --lib }
  }
  Invoke-Step 'web unit tests' { & node --test 'clients/web/tests/*.test.mjs' }
  Invoke-Step 'ios static checks' { & node 'clients/ios/scripts/check-static.mjs' }
  Invoke-Step 'android static checks' { & node 'agents/android/scripts/check_phone_static.mjs' }
  if (-not $SkipE2E) {
    if (-not $SkipCargo) {
      Invoke-Step 'relay debug build' { & $cargo build --manifest-path (Join-Path $repoRoot 'relay\Cargo.toml') }
    }
    Invoke-Step 'e2e (relay + node)' { & node 'tests/e2e/run.mjs' }
  }
} finally {
  Pop-Location
}

Write-Host ''
Write-Host '=== summary ==='
$results | ForEach-Object { '{0,-28} {1,-6} {2,7}s' -f $_.Step, $(if ($_.Exit -eq 0) { 'PASS' } else { "FAIL($($_.Exit))" }), $_.Seconds }
$failed = @($results | Where-Object { $_.Exit -ne 0 })
if ($failed.Count -gt 0) {
  Write-Host "$($failed.Count) step(s) failed." -ForegroundColor Red
  exit 1
}
Write-Host 'all steps passed.'
exit 0
