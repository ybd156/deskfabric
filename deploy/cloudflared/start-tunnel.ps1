#requires -Version 7.0
<#
.SYNOPSIS
  Start a Cloudflare Tunnel in front of the local relay (Windows).

.DESCRIPTION
  quick  : account-less tunnel (https://<random>.trycloudflare.com) for demos/smoke.
           The URL changes on every start; set RELAY_PUBLIC_URL to it before starting
           the relay (the relay also accepts an Origin whose host equals the request
           Host header, so same-origin PWA access works either way).
  named  : stable hostname from deploy/cloudflared/config.yml (needs `cloudflared
           tunnel login` + `tunnel create` + DNS route once; see config.yml).

  The relay must listen on 127.0.0.1 only (RELAY_BIND=127.0.0.1). This script never
  opens an inbound port; cloudflared only dials out to the Cloudflare edge.

.PARAMETER Mode
  quick | named  (default: $env:CF_TUNNEL_MODE or quick)

.PARAMETER RelayPort
  Local relay port (default: $env:RELAY_PORT or 27183).

.PARAMETER TunnelName
  Named tunnel name (named mode only; default: $env:CF_TUNNEL_NAME).

.PARAMETER Config
  cloudflared config.yml (named mode; default: deploy/cloudflared/config.yml).

.PARAMETER Protocol
  Optional: auto | quic | http2. Use http2 when outbound UDP 7844 is blocked.

.PARAMETER WaitSeconds
  How long to wait for the quick-tunnel URL (default 40).
#>
param(
    [ValidateSet('quick', 'named')]
    [string]$Mode = $(if ($env:CF_TUNNEL_MODE) { $env:CF_TUNNEL_MODE } else { 'quick' }),
    [int]$RelayPort = $(if ($env:RELAY_PORT) { [int]$env:RELAY_PORT } else { 27183 }),
    [string]$TunnelName = $env:CF_TUNNEL_NAME,
    [string]$Config = (Join-Path $PSScriptRoot 'config.yml'),
    [string]$Protocol = '',
    [int]$WaitSeconds = 40
)

$ErrorActionPreference = 'Stop'
$runDir = Join-Path $PSScriptRoot 'run'
New-Item -ItemType Directory -Force -Path $runDir | Out-Null
$pidFile = Join-Path $runDir 'tunnel.pid'
$logFile = Join-Path $runDir 'tunnel.log'
$outFile = Join-Path $runDir 'tunnel.out.log'
$errFile = Join-Path $runDir 'tunnel.err.log'

function Resolve-Cloudflared {
    $candidates = @()
    if ($env:CF_CLOUDFLARED) { $candidates += $env:CF_CLOUDFLARED }
    $cmd = Get-Command cloudflared -ErrorAction SilentlyContinue
    if ($cmd) { $candidates += $cmd.Source }
    $candidates += (Join-Path $env:LOCALAPPDATA 'cloudflared\cloudflared.exe')
    $candidates += (Join-Path $env:ProgramFiles 'cloudflared\cloudflared.exe')
    foreach ($c in $candidates) {
        if ($c -and (Test-Path -LiteralPath $c)) { return (Resolve-Path -LiteralPath $c).Path }
    }
    throw "cloudflared not found. Install it (see docs/DEPLOY.md §3) or set CF_CLOUDFLARED."
}

if (Test-Path -LiteralPath $pidFile) {
    $oldPid = (Get-Content -LiteralPath $pidFile -ErrorAction SilentlyContinue | Select-Object -First 1)
    if ($oldPid -and (Get-Process -Id ([int]$oldPid) -ErrorAction SilentlyContinue)) {
        throw "tunnel already running (pid $oldPid). Run stop-tunnel.ps1 first."
    }
    Remove-Item -LiteralPath $pidFile -ErrorAction SilentlyContinue
}

$cf = Resolve-Cloudflared
Remove-Item -LiteralPath $logFile, $outFile, $errFile -ErrorAction SilentlyContinue

if ($Mode -eq 'quick') {
    $argList = @('tunnel')
    if ($Protocol) { $argList += @('--protocol', $Protocol) }
    $argList += @('--url', "http://127.0.0.1:$RelayPort", '--no-autoupdate', '--logfile', $logFile)
} else {
    if (-not $TunnelName) { throw "named mode needs -TunnelName (or CF_TUNNEL_NAME)." }
    if (-not (Test-Path -LiteralPath $Config)) { throw "config not found: $Config" }
    $Config = (Resolve-Path -LiteralPath $Config).Path
    $argList = @('--config', $Config, 'tunnel', 'run', $TunnelName, '--logfile', $logFile)
    if ($Protocol) { $argList += @('--protocol', $Protocol) }
}

$proc = Start-Process -FilePath $cf -ArgumentList $argList -PassThru -WindowStyle Hidden `
    -RedirectStandardOutput $outFile -RedirectStandardError $errFile
Set-Content -LiteralPath $pidFile -Value $proc.Id -Encoding ascii
Write-Output "cloudflared started pid=$($proc.Id) mode=$Mode port=$RelayPort"

if ($Mode -eq 'quick') {
    $url = $null
    $deadline = (Get-Date).AddSeconds($WaitSeconds)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 500
        if (-not (Get-Process -Id $proc.Id -ErrorAction SilentlyContinue)) { break }
        $text = ''
        foreach ($f in @($logFile, $outFile, $errFile)) {
            if (Test-Path -LiteralPath $f) { $text += (Get-Content -LiteralPath $f -Raw -ErrorAction SilentlyContinue) }
        }
        $m = [regex]::Match($text, 'https://[a-z0-9-]+\.trycloudflare\.com')
        if ($m.Success) { $url = $m.Value; break }
    }
    if ($url) {
        Set-Content -LiteralPath (Join-Path $runDir 'quick-url.txt') -Value $url -Encoding ascii
        Write-Output "PUBLIC_URL=$url"
        Write-Output "Set RELAY_PUBLIC_URL=$url (and RELAY_TRUST_PROXY=1, RELAY_BIND=127.0.0.1) before starting the relay."
    } else {
        $tail = ''
        if (Test-Path -LiteralPath $errFile) { $tail = (Get-Content -LiteralPath $errFile -Tail 5 -ErrorAction SilentlyContinue) -join "`n" }
        if (-not $tail -and (Test-Path -LiteralPath $logFile)) { $tail = (Get-Content -LiteralPath $logFile -Tail 5 -ErrorAction SilentlyContinue) -join "`n" }
        Write-Warning "no quick-tunnel URL within $WaitSeconds s (see $logFile). Tail:`n$tail"
        if (-not (Get-Process -Id $proc.Id -ErrorAction SilentlyContinue)) {
            Remove-Item -LiteralPath $pidFile -ErrorAction SilentlyContinue
            exit 2
        }
    }
}
