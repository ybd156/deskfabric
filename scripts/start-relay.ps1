#requires -Version 7.0
<#
.SYNOPSIS
  One-click start of the local relay (Windows / PowerShell 7+).

.DESCRIPTION
  - Loads an optional .env file (first existing: -EnvFile, relay/.env,
    deploy/cloudflared/.env). Variables already present in the process
    environment win over the file, so `$env:RELAY_PORT = '...'` still overrides.
  - Fills defaults: RELAY_BIND=127.0.0.1, RELAY_PORT=27183,
    RELAY_STATIC_DIR=<repo>/clients/web, RELAY_DB_PATH=<repo>/data/relay.db,
    RELAY_PUBLIC_URL=http://<bind>:<port>.
  - Builds relay/target/<profile>/relay(.exe) with cargo when missing
    (-NoBuild skips the build, -ForceBuild rebuilds, -DebugBuild uses the
    debug profile).
  - Foreground by default (Ctrl+C stops the relay). -Background starts it
    hidden, writes data/relay.pid + data/relay.log, waits for /healthz.
  - -Stop terminates a background relay started by this script.

.PARAMETER Port
  Listen port (default: RELAY_PORT from env/.env or 27183).

.PARAMETER Bind
  Listen address (default: RELAY_BIND from env/.env or 127.0.0.1).
  Use 0.0.0.0 only on a trusted LAN with RELAY_TRUST_PROXY=0.

.PARAMETER PublicUrl
  Public base URL browsers/clients use (sets RELAY_PUBLIC_URL), e.g.
  https://relay.example.com for a named Cloudflare Tunnel.

.PARAMETER EnvFile
  Explicit .env file path.

.PARAMETER Background
  Start detached and wait for /healthz; PID goes to data/relay.pid.

.PARAMETER Stop
  Stop the background relay recorded in data/relay.pid.

.EXAMPLE
  pwsh -File scripts/start-relay.ps1
  pwsh -File scripts/start-relay.ps1 -Background -Port 27183
  pwsh -File scripts/start-relay.ps1 -PublicUrl https://relay.example.com
  pwsh -File scripts/start-relay.ps1 -Stop
#>
[CmdletBinding()]
param(
  [int]$Port = 0,
  [string]$Bind = '',
  [string]$PublicUrl = '',
  [string]$EnvFile = '',
  [switch]$DebugBuild,
  [switch]$NoBuild,
  [switch]$ForceBuild,
  [switch]$Background,
  [switch]$Stop
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$dataDir = Join-Path $repoRoot 'data'
$pidFile = Join-Path $dataDir 'relay.pid'

function Import-EnvFile([string]$path) {
  if (-not (Test-Path -LiteralPath $path)) { return $false }
  foreach ($line in Get-Content -LiteralPath $path) {
    $t = $line.Trim()
    if ($t -eq '' -or $t.StartsWith('#')) { continue }
    $m = [regex]::Match($t, '^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$')
    if (-not $m.Success) { continue }
    $k = $m.Groups[1].Value
    $v = $m.Groups[2].Value.Trim()
    if ($v.Length -ge 2 -and (($v.StartsWith('"') -and $v.EndsWith('"')) -or ($v.StartsWith("'") -and $v.EndsWith("'")))) {
      $v = $v.Substring(1, $v.Length - 2)
    }
    if ($v -eq '') { continue }
    if ($null -eq [Environment]::GetEnvironmentVariable($k, 'Process')) {
      Set-Item -Path "env:$k" -Value $v
    }
  }
  return $true
}

if ($Stop) {
  if (Test-Path -LiteralPath $pidFile) {
    $relayPid = [int]((Get-Content -LiteralPath $pidFile -Raw).Trim())
    $proc = Get-Process -Id $relayPid -ErrorAction SilentlyContinue
    if ($proc) {
      Stop-Process -Id $relayPid -Force
      Write-Host "[start-relay] stopped pid $relayPid"
    } else {
      Write-Host "[start-relay] pid $relayPid is not running"
    }
    Remove-Item -LiteralPath $pidFile -Force -ErrorAction SilentlyContinue
  } else {
    Write-Host '[start-relay] no data/relay.pid - nothing to stop'
  }
  exit 0
}

# 1) env file (process env wins)
$envPath = ''
if ($EnvFile) { $envPath = $EnvFile }
elseif (Test-Path -LiteralPath (Join-Path $repoRoot 'relay\.env')) { $envPath = Join-Path $repoRoot 'relay\.env' }
elseif (Test-Path -LiteralPath (Join-Path $repoRoot 'deploy\cloudflared\.env')) { $envPath = Join-Path $repoRoot 'deploy\cloudflared\.env' }
if ($envPath) {
  $loaded = Import-EnvFile $envPath
  if ($loaded) { Write-Host "[start-relay] env file: $envPath" }
}

# 2) defaults + parameter overrides
if ($Bind) { $env:RELAY_BIND = $Bind }
if ($Port -gt 0) { $env:RELAY_PORT = [string]$Port }
if ($PublicUrl) { $env:RELAY_PUBLIC_URL = $PublicUrl.TrimEnd('/') }
if (-not $env:RELAY_BIND) { $env:RELAY_BIND = '127.0.0.1' }
if (-not $env:RELAY_PORT) { $env:RELAY_PORT = '27183' }
if (-not $env:RELAY_STATIC_DIR) { $env:RELAY_STATIC_DIR = Join-Path $repoRoot 'clients\web' }
if (-not $env:RELAY_DB_PATH) { $env:RELAY_DB_PATH = Join-Path $dataDir 'relay.db' }
if (-not $env:RELAY_LOG_LEVEL) { $env:RELAY_LOG_LEVEL = 'info' }
if (-not $env:RELAY_PUBLIC_URL) {
  $publicHost = if ($env:RELAY_BIND -eq '0.0.0.0' -or $env:RELAY_BIND -eq '::') { '127.0.0.1' } else { $env:RELAY_BIND }
  $env:RELAY_PUBLIC_URL = "http://${publicHost}:$($env:RELAY_PORT)"
}
if (-not (Test-Path -LiteralPath (Join-Path $env:RELAY_STATIC_DIR 'index.html'))) {
  throw "RELAY_STATIC_DIR=$($env:RELAY_STATIC_DIR) does not contain index.html (PWA would not be served)"
}

# 3) binary
$profileDir = if ($DebugBuild) { 'debug' } else { 'release' }
$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repoRoot 'relay\target' }
$exeName = if ($IsWindows) { 'relay.exe' } else { 'relay' }
$bin = Join-Path $targetRoot (Join-Path $profileDir $exeName)

if ($NoBuild -and -not (Test-Path -LiteralPath $bin)) {
  throw "relay binary not found: $bin (drop -NoBuild or build it first)"
}
if (-not $NoBuild -and ($ForceBuild -or -not (Test-Path -LiteralPath $bin))) {
  $cargo = if ($env:CARGO) { $env:CARGO }
    elseif (Test-Path -LiteralPath (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe')) { Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe' }
    else { 'cargo' }
  $buildArgs = @('build', '--manifest-path', (Join-Path $repoRoot 'relay\Cargo.toml'))
  if (-not $DebugBuild) { $buildArgs += '--release' }
  Write-Host "[start-relay] building relay ($profileDir) ..."
  & $cargo @buildArgs
  if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)" }
}
if (-not (Test-Path -LiteralPath $bin)) { throw "relay binary still missing after build: $bin" }

New-Item -ItemType Directory -Force -Path $dataDir | Out-Null

Write-Host "[start-relay] binary  : $bin"
Write-Host "[start-relay] listen  : $($env:RELAY_BIND):$($env:RELAY_PORT)"
Write-Host "[start-relay] public  : $($env:RELAY_PUBLIC_URL)"
Write-Host "[start-relay] static  : $($env:RELAY_STATIC_DIR)"
Write-Host "[start-relay] db      : $($env:RELAY_DB_PATH)"

if (-not $Background) {
  Write-Host '[start-relay] running in foreground (Ctrl+C stops it)'
  & $bin
  exit $LASTEXITCODE
}

$outLog = Join-Path $dataDir 'relay.log'
$errLog = Join-Path $dataDir 'relay.err.log'
if (Test-Path -LiteralPath $pidFile) {
  $existingPid = 0
  [void][int]::TryParse((Get-Content -LiteralPath $pidFile -Raw).Trim(), [ref]$existingPid)
  $existing = if ($existingPid -gt 0) { Get-Process -Id $existingPid -ErrorAction SilentlyContinue } else { $null }
  if ($existing) {
    Write-Host "[start-relay] already running pid=$existingPid (use -Stop first to restart)"
    exit 0
  }
  Remove-Item -LiteralPath $pidFile -Force -ErrorAction SilentlyContinue
}
$proc = Start-Process -FilePath $bin -PassThru -WindowStyle Hidden -RedirectStandardOutput $outLog -RedirectStandardError $errLog
Set-Content -LiteralPath $pidFile -Value $proc.Id -Encoding ascii

$health = "http://127.0.0.1:$($env:RELAY_PORT)/healthz"
$healthy = $false
for ($i = 0; $i -lt 60; $i++) {
  Start-Sleep -Milliseconds 200
  try {
    $resp = Invoke-WebRequest -Uri $health -TimeoutSec 2 -UseBasicParsing -ErrorAction Stop
    if ($resp.StatusCode -eq 200) { $healthy = $true; break }
  } catch { }
  if ($proc.HasExited) { break }
}
if (-not $healthy) {
  Write-Host "[start-relay] relay did not become healthy on $health (see $errLog)"
  exit 1
}
Write-Host "[start-relay] started pid=$($proc.Id) (health $health OK)"
Write-Host "[start-relay] log: $outLog  err: $errLog"
Write-Host "[start-relay] open: $($env:RELAY_PUBLIC_URL)"
exit 0
