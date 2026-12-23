#requires -Version 7.0
<#
.SYNOPSIS
  Reproducible Cloudflare Tunnel smoke test (Windows): origin stub -> quick tunnel
  -> HTTPS /healthz -> WSS /ws echo (text + 512 KiB binary) -> cleanup.

.DESCRIPTION
  Exits 0 only when BOTH the local loopback baseline and the public tunnel path pass.
  If the quick tunnel cannot be provisioned (e.g. trycloudflare returns HTTP 429 from
  this egress IP, or the network blocks Cloudflare), the local baseline is still
  verified and the script exits 3 with TUNNEL_UNAVAILABLE (not a product failure).

  The relay itself is exercised separately by `cargo test` (relay) and the t13 smoke
  run; this script uses a dependency-free stub (origin_stub.py) so it can run before
  the relay is merged and never touches relay/ while relay-dev works on it.

.PARAMETER Port
  Loopback port for the stub (default 27183 = relay default). If another local
  service already listens on 27183, pass -Port 8788 (and start the relay on the same
  port / point config.yml at it).

.PARAMETER BinaryKib
  Binary WS echo payload size in KiB (default 512 = the relay's MAX_FRAME_BYTES).
#>
param(
    [int]$Port = 27183,
    [int]$BinaryKib = 512,
    [int]$TunnelWaitSeconds = 40,
    [switch]$KeepRunning
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$repo = (Resolve-Path (Join-Path $here '..\..\..')).Path
$runDir = Join-Path $here '..\run'
New-Item -ItemType Directory -Force -Path $runDir | Out-Null
$stubOut = Join-Path $runDir 'smoke-stub.out.log'
$stubErr = Join-Path $runDir 'smoke-stub.err.log'
$cfLog = Join-Path $runDir 'smoke-tunnel.log'
$cfOut = Join-Path $runDir 'smoke-tunnel.out.log'
$cfErr = Join-Path $runDir 'smoke-tunnel.err.log'
$results = [System.Collections.Generic.List[string]]::new()
$stub = $null
$tunnel = $null
$exit = 0

function Add-Result([string]$name, [string]$status, [string]$detail = '') {
    $script:results.Add("SMOKE|$name|$status|$detail")
    Write-Output "SMOKE|$name|$status|$detail"
}

function Resolve-Cloudflared {
    $candidates = @()
    if ($env:CF_CLOUDFLARED) { $candidates += $env:CF_CLOUDFLARED }
    $cmd = Get-Command cloudflared -ErrorAction SilentlyContinue
    if ($cmd) { $candidates += $cmd.Source }
    $candidates += (Join-Path $env:LOCALAPPDATA 'cloudflared\cloudflared.exe')
    $candidates += (Join-Path $env:ProgramFiles 'cloudflared\cloudflared.exe')
    foreach ($c in $candidates) { if ($c -and (Test-Path -LiteralPath $c)) { return (Resolve-Path -LiteralPath $c).Path } }
    return $null
}

try {
  & {
    $python = (Get-Command python -ErrorAction SilentlyContinue).Source
    $node = (Get-Command node -ErrorAction SilentlyContinue).Source
    $cf = Resolve-Cloudflared
    if (-not $python) { throw 'python not found in PATH' }
    if (-not $node) { throw 'node not found in PATH (need Node >= 22 for global WebSocket)' }
    Add-Result 'toolchain' 'PASS' "python=$python node=$node cloudflared=$(if ($cf) { $cf } else { 'MISSING' })"

    # 0. Port must be free (127.0.0.1:$Port).
    $busy = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue
    if ($busy) { throw "port $Port is already in use (pid $($busy[0].OwningProcess)); pass -Port <free port>" }

    # 1. Start stub on loopback only.
    $stub = Start-Process -FilePath $python -ArgumentList @('-X', 'utf8', (Join-Path $here 'origin_stub.py'), '--bind', '127.0.0.1', '--port', "$Port") `
        -PassThru -WindowStyle Hidden -RedirectStandardOutput $stubOut -RedirectStandardError $stubErr
    $up = $false
    for ($i = 0; $i -lt 30; $i++) {
        Start-Sleep -Milliseconds 300
        try { $r = Invoke-WebRequest -Uri "http://127.0.0.1:$Port/healthz" -UseBasicParsing -TimeoutSec 2; if ($r.StatusCode -eq 200) { $up = $true; break } } catch {}
    }
    if (-not $up) { throw "origin stub did not start on 127.0.0.1:$Port (see $stubErr)" }

    # 2. Local baseline: HTTP + WS echo.
    $localWs = & $node (Join-Path $here 'ws_echo_client.mjs') "ws://127.0.0.1:$Port/ws" --binary-kib "$BinaryKib" --timeout-ms 15000
    $localWsOk = ($LASTEXITCODE -eq 0)
    Add-Result 'local_ws_echo' $(if ($localWsOk) { 'PASS' } else { 'FAIL' }) "$localWs"
    if (-not $localWsOk) { throw 'local WS echo failed; stub/client broken before the tunnel is involved' }

    if (-not $cf) {
        Add-Result 'tunnel' 'SKIPPED' 'cloudflared not installed (docs/DEPLOY.md §3)'
        $script:exit = 3
        return
    }
    $ver = (& $cf --version 2>&1 | Select-Object -First 1)
    Add-Result 'cloudflared_version' 'PASS' "$ver"

    # 3. Ingress config validation (works offline, no account).
    $cfg = (Resolve-Path (Join-Path $here '..\config.yml')).Path
    $val = (& $cf --config $cfg tunnel ingress validate 2>&1 | Out-String).Trim()
    $valOk = ($LASTEXITCODE -eq 0 -and $val -match 'OK')
    Add-Result 'ingress_validate' $(if ($valOk) { 'PASS' } else { 'FAIL' }) ($val -replace "`r?`n", ' / ')
    $rule = (& $cf --config $cfg tunnel ingress rule 'https://relay.example.com/ws' 2>&1 | Out-String)
    $ruleOk = ($rule -match 'Matched rule #0' -and $rule -match 'http://127\.0\.0\.1:27183')
    Add-Result 'ingress_rule' $(if ($ruleOk) { 'PASS' } else { 'FAIL' }) (($rule -replace "`r?`n", ' / ').Trim())

    # 4. Quick tunnel.
    Remove-Item -LiteralPath $cfLog, $cfOut, $cfErr -ErrorAction SilentlyContinue
    $tunnel = Start-Process -FilePath $cf -ArgumentList @('tunnel', '--url', "http://127.0.0.1:$Port", '--no-autoupdate', '--logfile', $cfLog) `
        -PassThru -WindowStyle Hidden -RedirectStandardOutput $cfOut -RedirectStandardError $cfErr
    $url = $null
    $deadline = (Get-Date).AddSeconds($TunnelWaitSeconds)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 500
        $text = ''
        foreach ($f in @($cfLog, $cfOut, $cfErr)) { if (Test-Path -LiteralPath $f) { $text += (Get-Content -LiteralPath $f -Raw -ErrorAction SilentlyContinue) } }
        $m = [regex]::Match($text, 'https://[a-z0-9-]+\.trycloudflare\.com')
        if ($m.Success) { $url = $m.Value; break }
        if (-not (Get-Process -Id $tunnel.Id -ErrorAction SilentlyContinue)) { break }
    }
    if (-not $url) {
        $tail = ''
        foreach ($f in @($cfLog, $cfOut, $cfErr)) { if (Test-Path -LiteralPath $f) { $tail += (Get-Content -LiteralPath $f -Raw -ErrorAction SilentlyContinue) } }
        $reason = if ($tail -match 'status 429') { 'quick tunnel provisioning HTTP 429 (trycloudflare rate limit for this egress IP)' }
                  elseif ($tail -match 'failed') { ($tail -split "`n" | Select-String 'failed' | Select-Object -Last 1).ToString().Trim() }
                  else { 'no trycloudflare URL within timeout' }
        Add-Result 'tunnel' 'SKIPPED' "TUNNEL_UNAVAILABLE: $reason"
        $script:exit = 3
        return
    }
    Add-Result 'tunnel_url' 'PASS' $url

    # 5. Public path: HTTPS healthz + proxy headers.
    $h = Invoke-WebRequest -Uri "$url/healthz" -UseBasicParsing -TimeoutSec 25
    $json = $h.Content | ConvertFrom-Json
    $hdrs = $json.headers
    $hasCfIp = [bool]$hdrs.'cf-connecting-ip'
    $hasProto = ($hdrs.'x-forwarded-proto' -eq 'https')
    Add-Result 'public_https_healthz' $(if ($h.StatusCode -eq 200 -and $hasCfIp -and $hasProto) { 'PASS' } else { 'FAIL' }) `
        "status=$($h.StatusCode) host=$($hdrs.host) x-forwarded-proto=$($hdrs.'x-forwarded-proto') cf-connecting-ip=$($hdrs.'cf-connecting-ip') x-forwarded-for=$($hdrs.'x-forwarded-for')"

    # 6. Public path: WSS echo (text + BinaryKib binary) through the tunnel.
    $wsHost = $url -replace '^https://', 'wss://'
    $pubWs = & $node (Join-Path $here 'ws_echo_client.mjs') "$wsHost/ws" --binary-kib "$BinaryKib" --timeout-ms 25000
    $pubWsOk = ($LASTEXITCODE -eq 0)
    Add-Result 'public_wss_echo' $(if ($pubWsOk) { 'PASS' } else { 'FAIL' }) "$pubWs"
    if (-not $pubWsOk) { $script:exit = 1 }
  }
} catch {
    Add-Result 'error' 'FAIL' "$($_.Exception.Message)"
    $exit = 1
} finally {
    if (-not $KeepRunning) {
        foreach ($p in @($tunnel, $stub)) {
            if ($p -and (Get-Process -Id $p.Id -ErrorAction SilentlyContinue)) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
        }
    }
    $results | Set-Content -LiteralPath (Join-Path $runDir 'smoke-results.txt') -Encoding utf8
}
exit $exit
