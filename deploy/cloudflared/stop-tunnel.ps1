#requires -Version 7.0
<#
.SYNOPSIS
  Stop the cloudflared process started by start-tunnel.ps1 (Windows).
#>
param(
    [switch]$Quiet
)
$ErrorActionPreference = 'Stop'
$runDir = Join-Path $PSScriptRoot 'run'
$pidFile = Join-Path $runDir 'tunnel.pid'
$stopped = $false
if (Test-Path -LiteralPath $pidFile) {
    $raw = (Get-Content -LiteralPath $pidFile -ErrorAction SilentlyContinue | Select-Object -First 1)
    if ($raw -and $raw.Trim() -match '^\d+$') {
        $pidToStop = [int]$raw.Trim()
        $p = Get-Process -Id $pidToStop -ErrorAction SilentlyContinue
        if ($p) {
            Stop-Process -Id $pidToStop -Force -ErrorAction SilentlyContinue
            $stopped = $true
            if (-not $Quiet) { Write-Output "stopped cloudflared pid=$pidToStop" }
        }
    }
    Remove-Item -LiteralPath $pidFile -ErrorAction SilentlyContinue
}
Remove-Item -LiteralPath (Join-Path $runDir 'quick-url.txt') -ErrorAction SilentlyContinue
if (-not $stopped -and -not $Quiet) { Write-Output 'no tunnel pid file / process not running' }
