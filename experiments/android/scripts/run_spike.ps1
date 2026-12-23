<#
.SYNOPSIS
  Host-side wrapper for experiments/android/scripts/device_spike.sh (spike t3).

.DESCRIPTION
  Pushes device_spike.sh to an Android phone/emulator over adb, runs it on the
  device, saves the raw SPIKE|... records to a UTF-8 text file under out/ and
  prints a short summary.

  The script never changes system settings and needs no root to start.
  -InjectTest forwards --inject-test to the on-device script (sends one
  harmless swipe/tap to the CURRENT screen); only pass it when that is OK.

.PARAMETER Serial
  adb serial (-s). Optional when exactly one device is connected.

.PARAMETER Adb
  Path to adb(.exe). Defaults to 'adb' on PATH.

.PARAMETER OutDir
  Directory for the raw output file. Default: experiments/android/out.

.PARAMETER TimeoutSec
  Upper bound for the on-device run (adb shell call). Default 180.

.EXAMPLE
  pwsh experiments/android/scripts/run_spike.ps1
  pwsh experiments/android/scripts/run_spike.ps1 -Serial emulator-5554 -InjectTest
#>
[CmdletBinding()]
param(
    [string]$Serial = '',
    [string]$Adb = 'adb',
    [string]$OutDir = '',
    [switch]$InjectTest,
    [switch]$Keep,
    [int]$TimeoutSec = 180
)

$ErrorActionPreference = 'Stop'
function Fail([string]$msg, [int]$code) {
    Write-Host "[run_spike] ERROR: $msg" -ForegroundColor Red
    exit $code
}
$scriptPath = Join-Path $PSScriptRoot 'device_spike.sh'
if (-not (Test-Path -LiteralPath $scriptPath)) {
    Fail "device_spike.sh not found next to this script: $scriptPath" 3
}
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\out'))
}

$adbCmd = Get-Command $Adb -ErrorAction SilentlyContinue
if (-not $adbCmd) {
    Fail "adb not found ('$Adb'). Install Android platform-tools, add it to PATH, or pass -Adb <path>." 3
}
$adbExe = $adbCmd.Source

$adbBase = @()
if ($Serial) { $adbBase = @('-s', $Serial) }

# --- device presence check -------------------------------------------------
$devOut = & $adbExe @adbBase devices 2>&1 | Out-String
$lines = @($devOut -split "`r?`n" | Where-Object { $_ -match "^\S+\s+device$" })
if ($lines.Count -eq 0) {
    Write-Host $devOut
    Fail "No authorised adb device found. Connect the phone (USB debugging on) or start an emulator, then retry." 4
}
if (-not $Serial) {
    if ($lines.Count -gt 1) {
        Fail "More than one device connected; pass -Serial <serial>. Devices: $($lines -join '; ')" 4
    }
    $Serial = ($lines[0] -split '\s+')[0]
}
Write-Host "[run_spike] device: $Serial"

# --- normalise to LF before push (a CRLF script breaks /system/bin/sh) -----
$lf = (Get-Content -LiteralPath $scriptPath -Raw -Encoding utf8) -replace "`r`n", "`n" -replace "`r", "`n"
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("rd_device_spike_{0}.sh" -f [guid]::NewGuid().ToString('N'))
[System.IO.File]::WriteAllText($tmp, $lf, (New-Object System.Text.UTF8Encoding($false)))

$remote = '/data/local/tmp/rd_device_spike.sh'
$runArgs = @()
if ($InjectTest) { $runArgs += '--inject-test' }
if ($Keep) { $runArgs += '--keep' }

try {
    Write-Host "[run_spike] pushing $remote"
    & $adbExe -s $Serial push $tmp $remote | Out-Host
    if ($LASTEXITCODE -ne 0) { Fail "adb push failed (exit $LASTEXITCODE)" 5 }

    Write-Host "[run_spike] running on device (timeout ${TimeoutSec}s) ..."
    $job = Start-Job -ScriptBlock {
        param($exe, $serial, $remote, $runArgs)
        $args2 = @('-s', $serial, 'shell', 'sh', $remote) + $runArgs
        & $exe @args2 2>&1 | Out-String
        "EXIT=$LASTEXITCODE"
    } -ArgumentList $adbExe, $Serial, $remote, $runArgs
    if (-not (Wait-Job -Job $job -Timeout $TimeoutSec)) {
        Stop-Job -Job $job
        Remove-Job -Job $job -Force
        Fail "on-device probe timed out after ${TimeoutSec}s (a root manager prompt may be waiting on the phone screen)." 6
    }
    $raw = Receive-Job -Job $job
    Remove-Job -Job $job -Force
    $rawText = ($raw -join "`n") -replace "`r`n", "`n" -replace "`r", "`n"
} finally {
    Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
}

# --- save + summarise ------------------------------------------------------
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$outFile = Join-Path $OutDir ("spike-{0}-{1}.txt" -f ($Serial -replace '[^A-Za-z0-9_.-]', '_'), $stamp)
$header = "# run_spike.ps1 {0}  serial={1}  inject={2}  keep={3}" -f (Get-Date -Format o), $Serial, [bool]$InjectTest, [bool]$Keep
[System.IO.File]::WriteAllText($outFile, ($header + "`n" + $rawText + "`n"), (New-Object System.Text.UTF8Encoding($false)))

$records = @($rawText -split "`n" | Where-Object { $_ -like 'SPIKE|*' })
$done = @($records | Where-Object { $_ -match '^SPIKE\|meta\|done=1' }).Count -gt 0
Write-Host "[run_spike] saved $($records.Count) SPIKE records -> $outFile"
foreach ($r in $records) {
    if ($r -match '^SPIKE\|(device|tools|root|nonroot|display|inject)\|') { Write-Host "  $r" }
}
if ($done) { Write-Host "[run_spike] probe completed (done=1)." ; exit 0 }
Fail "probe did not report done=1; see $outFile (device may lack /data/local/tmp write access or adb shell failed)." 7
