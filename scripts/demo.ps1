#requires -Version 7.0
<#
.SYNOPSIS
  One-click local demo (Windows): relay + optional PC agent + browser.

.DESCRIPTION
  1. Starts the relay in the background on http://127.0.0.1:<Port> (serves the
     PWA, /api/v1 and /ws from the same origin) via scripts/start-relay.ps1.
  2. With -WithPcAgent: starts the Windows PC host agent against that relay
     and prints a fresh 6-digit pairing code (valid 300 s).
  3. Opens the PWA in the default browser unless -NoBrowser is given.
  -Stop stops the background relay and the demo PC agent.

.PARAMETER Port
  Relay port (default 27183).

.PARAMETER WithPcAgent
  Also start the Windows PC agent (builds agents/pc release if missing) and
  print its pairing code.

.PARAMETER NoBrowser
  Do not open the browser.

.PARAMETER DebugBuild
  Use the relay debug binary (relay/target/debug) instead of release.

.PARAMETER NoBuild
  Never invoke cargo; fail if a required binary is missing.

.PARAMETER Stop
  Stop the relay and PC agent started by this script.

.EXAMPLE
  pwsh -File scripts/demo.ps1 -WithPcAgent
  pwsh -File scripts/demo.ps1 -Stop
#>
[CmdletBinding()]
param(
  [int]$Port = 27183,
  [switch]$WithPcAgent,
  [switch]$NoBrowser,
  [switch]$DebugBuild,
  [switch]$NoBuild,
  [switch]$Stop
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$dataDir = Join-Path $repoRoot 'data'
$pcPidFile = Join-Path $dataDir 'pc-agent.pid'
$startRelay = Join-Path $PSScriptRoot 'start-relay.ps1'

function Stop-DemoPcAgent {
  if (Test-Path -LiteralPath $pcPidFile) {
    $agentPid = [int]((Get-Content -LiteralPath $pcPidFile -Raw).Trim())
    $proc = Get-Process -Id $agentPid -ErrorAction SilentlyContinue
    if ($proc) {
      Stop-Process -Id $agentPid -Force
      Write-Host "[demo] stopped pc agent pid $agentPid"
    }
    Remove-Item -LiteralPath $pcPidFile -Force -ErrorAction SilentlyContinue
  }
}

if ($Stop) {
  Stop-DemoPcAgent
  & $startRelay -Stop
  exit $LASTEXITCODE
}

# 1) relay (background, waits for /healthz)
$relayArgs = @{ Background = $true; Port = $Port }
if ($DebugBuild) { $relayArgs.DebugBuild = $true }
if ($NoBuild) { $relayArgs.NoBuild = $true }
& $startRelay @relayArgs
$healthy = $false
try {
  $h = Invoke-WebRequest -Uri "http://127.0.0.1:$Port/healthz" -TimeoutSec 2 -UseBasicParsing -ErrorAction Stop
  $healthy = ($h.StatusCode -eq 200)
} catch { }
if (-not $healthy) { throw 'relay failed to start (see data/relay.err.log)' }

$relayBase = "http://127.0.0.1:$Port"

# 2) optional PC agent
$pairCodeShown = $false
if ($WithPcAgent) {
  $candidates = @()
  if ($env:RDPC_AGENT_EXE) { $candidates += $env:RDPC_AGENT_EXE }
  $candidates += (Join-Path $repoRoot 'agents\pc\target\release\rd-pc-agent.exe')
  $candidates += (Join-Path $repoRoot 'agents\pc\target\debug\rd-pc-agent.exe')
  $pcExe = $candidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
  if (-not $pcExe) {
    if ($NoBuild) { throw 'rd-pc-agent.exe not found (build agents/pc or set RDPC_AGENT_EXE)' }
    $cargo = if ($env:CARGO) { $env:CARGO }
      elseif (Test-Path -LiteralPath (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe')) { Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe' }
      else { 'cargo' }
    Write-Host '[demo] building Windows PC agent (release) ...'
    & $cargo build --release --manifest-path (Join-Path $repoRoot 'agents\pc\Cargo.toml')
    if ($LASTEXITCODE -ne 0) { throw 'cargo build of agents/pc failed' }
    $pcExe = Join-Path $repoRoot 'agents\pc\target\release\rd-pc-agent.exe'
  }
  Stop-DemoPcAgent
  $pcLog = Join-Path $dataDir 'pc-agent.log'
  $pcErr = Join-Path $dataDir 'pc-agent.err.log'
  $agent = Start-Process -FilePath $pcExe -ArgumentList @('run', '--relay', $relayBase, '--name', 'Demo PC') `
    -PassThru -WindowStyle Hidden -RedirectStandardOutput $pcLog -RedirectStandardError $pcErr
  Set-Content -LiteralPath $pcPidFile -Value $agent.Id -Encoding ascii
  Write-Host "[demo] pc agent pid=$($agent.Id) log=$pcLog"
  for ($i = 0; $i -lt 20; $i++) {
    Start-Sleep -Milliseconds 500
    if ($agent.HasExited) { break }
    $out = & $pcExe pair code --relay $relayBase 2>&1 | Out-String
    if ($LASTEXITCODE -eq 0 -and $out -match '\d{6}') {
      Write-Host '[demo] PC 配对码（300 秒内有效）：'
      Write-Host $out.Trim()
      $pairCodeShown = $true
      break
    }
  }
  if (-not $pairCodeShown) {
    Write-Host "[demo] could not obtain a pairing code automatically; run: `"$pcExe`" pair code --relay $relayBase (see $pcErr)"
  }
}

# 3) browser
if (-not $NoBrowser) {
  Start-Process $relayBase
}

Write-Host ''
Write-Host '[demo] 下一步：'
Write-Host "  1) 浏览器打开 $relayBase （PWA 控制端；iOS 用 WKWebView 壳指向同一 URL）"
if ($pairCodeShown) {
  Write-Host '  2) 输入上面 6 位配对码 → 设备列表出现 “Demo PC” → 点击连接'
} else {
  Write-Host "  2) host 端生成配对码后输入（PC：rd-pc-agent pair code；Android 手机/TV：App 内“配对新设备”）"
}
Write-Host '  3) 会话内可切换 auto / root / nonroot，并观察画面、触摸/鼠标/键盘输入'
Write-Host "  停止：pwsh -File scripts/demo.ps1 -Stop"
Write-Host "  日志：data/relay.log, data/relay.err.log$(if ($WithPcAgent) { ', data/pc-agent.log' })"
